use crate::{
    AtlasKey, AtlasTextureId, DevicePixels, ImageId, PlatformAtlas, RenderImage, RenderImageParams,
    Size,
};
use gpui_util::collections::FxHashMap;
use std::{collections::hash_map::Entry, sync::Arc};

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

struct ResidentImageTile {
    texture_id: AtlasTextureId,
    bytes: usize,
    last_used_frame: u64,
    animation_over_budget: bool,
    drop_requested: bool,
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
    pub(super) max_inactive_bytes: usize,
    resident_tiles: FxHashMap<PaintedImageKey, ResidentImageTile>,
    live_images: FxHashMap<ImageId, std::sync::Weak<RenderImage>>,
}

impl WindowImageAtlasCache {
    pub(super) fn new(max_inactive_bytes: usize) -> Self {
        Self {
            frame_counter: 0,
            max_inactive_bytes,
            resident_tiles: FxHashMap::default(),
            live_images: FxHashMap::default(),
        }
    }

    pub(super) fn record_painted(
        &mut self,
        data: &Arc<RenderImage>,
        params: PaintedImageKey,
        texture_id: AtlasTextureId,
        bytes: usize,
    ) {
        self.live_images
            .entry(data.id)
            .or_insert_with(|| Arc::downgrade(data));
        let frame_count = data.frame_count();
        let animation_over_budget =
            frame_count > 1 && bytes.saturating_mul(frame_count) > self.max_inactive_bytes;
        let entry = self.resident_tiles.entry(params);
        let drop_requested = match &entry {
            Entry::Occupied(entry) => entry.get().drop_requested,
            Entry::Vacant(_) => false,
        };
        entry.insert_entry(ResidentImageTile {
            texture_id,
            bytes,
            last_used_frame: self.frame_counter,
            animation_over_budget,
            drop_requested,
        });
    }

    pub(super) fn request_drop(
        &mut self,
        data: &RenderImage,
        sprite_atlas: &dyn PlatformAtlas,
        rendered_painted: &[PaintedImageKey],
        next_painted: &[PaintedImageKey],
    ) {
        for frame_index in 0..data.frame_count() {
            let image = RenderImageParams {
                image_id: data.id,
                frame_index,
            };
            let key = PaintedImageKey {
                image,
                svg_size: None,
            };
            if rendered_painted.contains(&key) || next_painted.contains(&key) {
                if let Some(tile) = self.resident_tiles.get_mut(&key) {
                    tile.drop_requested = true;
                }
            } else {
                self.resident_tiles.remove(&key);
                sprite_atlas.remove(&key.atlas_key());
            }
        }
        if data.svg.is_some() {
            self.resident_tiles.retain(|key, tile| {
                if key.image.image_id != data.id || key.svg_size.is_none() {
                    return true;
                }
                if rendered_painted.contains(key) || next_painted.contains(key) {
                    tile.drop_requested = true;
                    return true;
                }
                sprite_atlas.remove(&key.atlas_key());
                false
            });
        }
        self.prune_dead_live_images();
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
        rendered_painted: &[PaintedImageKey],
    ) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
        if self.resident_tiles.is_empty() {
            return;
        }
        let current_frame = self.frame_counter;

        for params in rendered_painted {
            if let Some(tile) = self.resident_tiles.get_mut(params) {
                tile.last_used_frame = current_frame;
            }
        }

        let live_images = &self.live_images;
        let mut has_inactive = false;
        self.resident_tiles.retain(|params, tile| {
            if tile.last_used_frame == current_frame {
                return true;
            }
            let image_dropped = live_images
                .get(&params.image.image_id)
                .is_some_and(|weak| weak.strong_count() == 0);
            if tile.drop_requested || tile.animation_over_budget || image_dropped {
                sprite_atlas.remove(&params.atlas_key());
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
        rendered_painted: &[PaintedImageKey],
        next_painted: &[PaintedImageKey],
    ) {
        if !self
            .live_images
            .values()
            .any(|weak| weak.strong_count() == 0)
        {
            return;
        }
        let live_images = &self.live_images;
        self.resident_tiles.retain(|params, _| {
            let image_dropped = live_images
                .get(&params.image.image_id)
                .is_some_and(|weak| weak.strong_count() == 0);
            if !image_dropped || rendered_painted.contains(params) || next_painted.contains(params)
            {
                return true;
            }
            sprite_atlas.remove(&params.atlas_key());
            false
        });
        self.prune_dead_live_images();
    }

    fn prune_dead_live_images(&mut self) {
        let resident_tiles = &self.resident_tiles;
        self.live_images.retain(|image_id, weak| {
            weak.strong_count() > 0
                || resident_tiles
                    .keys()
                    .any(|params| params.image.image_id == *image_id)
        });
    }
}
