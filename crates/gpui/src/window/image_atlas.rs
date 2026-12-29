use crate::{
    AtlasKey, AtlasTextureId, DevicePixels, ImageId, PlatformAtlas, RenderImage, RenderImageParams,
    Size,
};
use gpui_util::collections::{FxHashMap, FxHashSet};
use std::{
    collections::hash_map::Entry,
    sync::{Arc, Weak},
};

pub(super) const MAX_INACTIVE_IMAGE_ATLAS_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) struct PaintedImageKey {
    pub(super) image: RenderImageParams,
    pub(super) svg_size: Option<Size<DevicePixels>>,
}

impl PaintedImageKey {
    fn atlas_key(self) -> AtlasKey {
        match self.svg_size {
            Some(size) => AtlasKey::SvgImage(self.image.image_id, size),
            None => AtlasKey::Image(self.image),
        }
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) struct PaintedImageTile {
    key: PaintedImageKey,
    generation: u64,
}

struct ResidentImageTile {
    generation: u64,
    texture_id: AtlasTextureId,
    bytes: usize,
    last_used_frame: u64,
    animation_over_budget: bool,
}

struct LiveImage {
    weak: Weak<RenderImage>,
    tile_count: usize,
    svg_tiles: FxHashSet<PaintedImageKey>,
}

impl LiveImage {
    fn remove_tile(&mut self, key: &PaintedImageKey) {
        self.tile_count -= 1;
        if key.svg_size.is_some() {
            self.svg_tiles.remove(key);
        }
    }
}

#[derive(Default)]
struct InactiveTextureGroup {
    has_active: bool,
    max_last_used_frame: u64,
    tile_bytes_sum: usize,
    inactive_keys: Vec<PaintedImageKey>,
}

pub(super) struct WindowImageAtlasCache {
    frame_counter: u64,
    next_tile_generation: u64,
    pub(super) max_inactive_bytes: usize,
    resident_tiles: FxHashMap<PaintedImageKey, ResidentImageTile>,
    live_images: FxHashMap<ImageId, LiveImage>,
    #[cfg(test)]
    drop_work: usize,
    #[cfg(test)]
    prune_work: usize,
}

impl WindowImageAtlasCache {
    pub(super) fn new(max_inactive_bytes: usize) -> Self {
        Self {
            frame_counter: 0,
            next_tile_generation: 0,
            max_inactive_bytes,
            resident_tiles: FxHashMap::default(),
            live_images: FxHashMap::default(),
            #[cfg(test)]
            drop_work: 0,
            #[cfg(test)]
            prune_work: 0,
        }
    }

    pub(super) fn record_painted(
        &mut self,
        data: &Arc<RenderImage>,
        key: PaintedImageKey,
        texture_id: AtlasTextureId,
        bytes: usize,
    ) -> PaintedImageTile {
        let image = self
            .live_images
            .entry(data.id)
            .or_insert_with(|| LiveImage {
                weak: Arc::downgrade(data),
                tile_count: 0,
                svg_tiles: FxHashSet::default(),
            });
        let frame_count = data.frame_count();
        let animation_over_budget =
            frame_count > 1 && bytes.saturating_mul(frame_count) > self.max_inactive_bytes;
        let entry = self.resident_tiles.entry(key);
        let generation = match &entry {
            Entry::Occupied(entry) => entry.get().generation,
            Entry::Vacant(_) => {
                image.tile_count += 1;
                if key.svg_size.is_some() {
                    image.svg_tiles.insert(key);
                }
                // Atlas slots and image IDs can both be reused after a drop.
                self.next_tile_generation = self.next_tile_generation.wrapping_add(1);
                self.next_tile_generation
            }
        };
        entry.insert_entry(ResidentImageTile {
            generation,
            texture_id,
            bytes,
            last_used_frame: self.frame_counter,
            animation_over_budget,
        });
        PaintedImageTile { key, generation }
    }

    pub(super) fn drop_now(
        &mut self,
        data: &RenderImage,
        sprite_atlas: &dyn PlatformAtlas,
    ) -> bool {
        let mut image = self.live_images.remove(&data.id);
        let mut removed_tiles = false;
        #[cfg(test)]
        {
            self.drop_work += 1;
        }
        for frame_index in 0..data.frame_count() {
            let key = PaintedImageKey {
                image: RenderImageParams {
                    image_id: data.id,
                    frame_index,
                },
                svg_size: None,
            };
            if self.resident_tiles.remove(&key).is_some() {
                removed_tiles = true;
                if let Some(image) = &mut image {
                    image.remove_tile(&key);
                }
            }
            sprite_atlas.remove(&key.atlas_key());
            #[cfg(test)]
            {
                self.drop_work += 1;
            }
        }
        if let Some(mut image) = image {
            image.tile_count -= image.svg_tiles.len();
            for key in image.svg_tiles.drain() {
                self.resident_tiles.remove(&key);
                sprite_atlas.remove(&key.atlas_key());
                removed_tiles = true;
                #[cfg(test)]
                {
                    self.drop_work += 1;
                }
            }
            // A caller can reuse an ID with a shorter raster animation.
            if image.tile_count != 0 {
                self.live_images.insert(data.id, image);
            }
        }
        removed_tiles
    }

    pub(super) fn has_evicted_tiles(&self, painted: &[PaintedImageTile]) -> bool {
        painted.iter().any(|paint| {
            self.resident_tiles
                .get(&paint.key)
                .is_none_or(|tile| tile.generation != paint.generation)
        })
    }

    #[cfg(test)]
    pub(super) fn drop_stats(&self) -> (usize, usize, usize) {
        (self.live_images.len(), self.drop_work, self.prune_work)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn contains_frame(
        &self,
        image: RenderImageParams,
        sprite_atlas: &dyn PlatformAtlas,
    ) -> bool {
        sprite_atlas.contains(&image.into())
            || self
                .resident_tiles
                .keys()
                .any(|key| key.image == image && sprite_atlas.contains(&key.atlas_key()))
    }

    pub(super) fn finish_frame(
        &mut self,
        sprite_atlas: &dyn PlatformAtlas,
        rendered_painted: &[PaintedImageTile],
    ) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
        if self.resident_tiles.is_empty() {
            return;
        }
        let current_frame = self.frame_counter;

        for paint in rendered_painted {
            if let Some(tile) = self.resident_tiles.get_mut(&paint.key)
                && tile.generation == paint.generation
            {
                tile.last_used_frame = current_frame;
            }
        }

        let live_images = &mut self.live_images;
        let mut has_inactive = false;
        self.resident_tiles.retain(|params, tile| {
            if tile.last_used_frame == current_frame {
                return true;
            }
            let image = live_images
                .get_mut(&params.image.image_id)
                .expect("resident image");
            if tile.animation_over_budget || image.weak.strong_count() == 0 {
                sprite_atlas.remove(&params.atlas_key());
                image.remove_tile(params);
                return false;
            }
            has_inactive = true;
            true
        });

        if has_inactive {
            let mut texture_groups = FxHashMap::<AtlasTextureId, InactiveTextureGroup>::default();
            for (params, tile) in &self.resident_tiles {
                let group = texture_groups.entry(tile.texture_id).or_default();
                if tile.last_used_frame == current_frame {
                    group.has_active = true;
                } else {
                    group.max_last_used_frame = group.max_last_used_frame.max(tile.last_used_frame);
                    group.tile_bytes_sum = group.tile_bytes_sum.saturating_add(tile.bytes);
                    group.inactive_keys.push(*params);
                }
            }

            let mut total_inactive_bytes = 0usize;
            let mut inactive_groups = Vec::new();
            for (texture_id, group) in texture_groups {
                if group.inactive_keys.is_empty() {
                    continue;
                }
                let retained_bytes = if group.has_active {
                    group.tile_bytes_sum
                } else {
                    match sprite_atlas.texture_bytes(texture_id) {
                        0 => group.tile_bytes_sum,
                        bytes => bytes,
                    }
                };
                total_inactive_bytes = total_inactive_bytes.saturating_add(retained_bytes);
                inactive_groups.push((
                    group.max_last_used_frame,
                    retained_bytes,
                    group.inactive_keys,
                ));
            }

            if total_inactive_bytes > self.max_inactive_bytes {
                inactive_groups.sort_unstable_by_key(|(last_used_frame, _, _)| *last_used_frame);
                for (_, retained_bytes, keys) in inactive_groups {
                    if total_inactive_bytes <= self.max_inactive_bytes {
                        break;
                    }
                    for params in keys {
                        self.resident_tiles.remove(&params);
                        sprite_atlas.remove(&params.atlas_key());
                        self.live_images
                            .get_mut(&params.image.image_id)
                            .expect("resident image")
                            .remove_tile(&params);
                    }
                    total_inactive_bytes = total_inactive_bytes.saturating_sub(retained_bytes);
                }
            }
        }

        self.prune_dead_live_images();
    }

    pub(super) fn reap_dropped_images(
        &mut self,
        sprite_atlas: &dyn PlatformAtlas,
        rendered_painted: &[PaintedImageTile],
        next_painted: &[PaintedImageTile],
    ) {
        if !self
            .live_images
            .values()
            .any(|image| image.weak.strong_count() == 0)
        {
            return;
        }
        let painted: FxHashSet<_> = rendered_painted
            .iter()
            .chain(next_painted)
            .copied()
            .collect();
        let live_images = &mut self.live_images;
        self.resident_tiles.retain(|params, tile| {
            let image = live_images
                .get_mut(&params.image.image_id)
                .expect("resident image");
            if image.weak.strong_count() > 0
                || painted.contains(&PaintedImageTile {
                    key: *params,
                    generation: tile.generation,
                })
            {
                return true;
            }
            sprite_atlas.remove(&params.atlas_key());
            image.remove_tile(params);
            false
        });
        self.prune_dead_live_images();
    }

    fn prune_dead_live_images(&mut self) {
        // Dead images with painted tiles stay tracked until those tiles can be reaped.
        #[cfg(test)]
        {
            self.prune_work += self.live_images.len();
        }
        self.live_images
            .retain(|_, image| image.tile_count != 0 || image.weak.strong_count() > 0);
    }
}
