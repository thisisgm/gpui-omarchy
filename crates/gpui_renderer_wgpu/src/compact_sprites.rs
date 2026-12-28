//! Packs glyphs and icons into 24-byte instances, instead of the 128 bytes of a
//! [`MonochromeSprite`]. What the sprites of a line of text have in common goes into a style.

use bytemuck::{Pod, Zeroable};
use gpui::{
    DevicePixels, MonochromeSprite, PrimitiveBatch, ScaledPixels, Scene, Size,
    TransformationMatrix, trim_buffer,
};
use std::ops::Range;

/// The most styles one batch may use, which bounds the search for a sprite's style.
const MAX_STYLES_PER_BATCH: usize = 64;

/// A sprite that is drawn untransformed, at a whole number of pixels in size. `CompactMonoSprite`
/// in `shaders_storage.wgsl` has to match it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct CompactMonoSprite {
    origin: [f32; 2],
    size: [u16; 2],
    tile_origin: [u16; 2],
    tile_size: [u16; 2],
    pub(crate) style: u32,
}

/// The bits of a sprite's color and content mask. `SpriteStyle` in `shaders_storage.wgsl` has to
/// match it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub(crate) struct SpriteStyle([u32; 8]);

impl SpriteStyle {
    fn of(sprite: &MonochromeSprite) -> Self {
        let color = sprite.color;
        let mask = sprite.content_mask.bounds;
        Self(bytemuck::cast([
            color.h,
            color.s,
            color.l,
            color.a,
            mask.origin.x.0,
            mask.origin.y.0,
            mask.size.width.0,
            mask.size.height.0,
        ]))
    }
}

impl CompactMonoSprite {
    /// Returns `None` if the sprite needs what only a full instance can say.
    fn new(sprite: &MonochromeSprite, style: u32) -> Option<Self> {
        if sprite.transformation != TransformationMatrix::unit() || sprite.edge_fade != [0.; 4] {
            return None;
        }
        let whole = |value: ScaledPixels| {
            let rounded = value.0 as u16;
            (f32::from(rounded) == value.0).then_some(rounded)
        };
        let texels = |value: DevicePixels| u16::try_from(value.0).ok();
        let Size { width, height } = sprite.bounds.size;
        let tile = sprite.tile.bounds;
        Some(Self {
            origin: [sprite.bounds.origin.x.0, sprite.bounds.origin.y.0],
            size: [whole(width)?, whole(height)?],
            tile_origin: [texels(tile.origin.x)?, texels(tile.origin.y)?],
            tile_size: [texels(tile.size.width)?, texels(tile.size.height)?],
            style,
        })
    }
}

/// Consecutive batches of a scene whose sprites are uploaded the same way.
pub(crate) struct SpriteRun {
    /// Where the sprites are in the scene.
    pub(crate) sprites: Range<usize>,
    /// Where they start in [`CompactSprites::sprites`], or `None` if they are uploaded as they are.
    pub(crate) first_compact: Option<u32>,
    /// Where they start in the instance data, once they are written.
    pub(crate) first_instance: u32,
}

/// The monochrome sprites of a frame. A batch is packed as a whole or not at all, so that one
/// draw still covers it.
#[derive(Default)]
pub(crate) struct CompactSprites {
    enabled: bool,
    pub(crate) sprites: Vec<CompactMonoSprite>,
    pub(crate) styles: Vec<SpriteStyle>,
    pub(crate) runs: Vec<SpriteRun>,
}

impl CompactSprites {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub(crate) fn pack(&mut self, scene: &Scene) {
        self.sprites.clear();
        self.styles.clear();
        self.runs.clear();
        if scene.monochrome_sprites.is_empty() {
            return;
        }
        if !self.enabled {
            self.push_run(0..scene.monochrome_sprites.len(), None);
            return;
        }
        for batch in scene.batches() {
            if let PrimitiveBatch::MonochromeSprites { range, .. } = batch {
                let first_compact = self.pack_batch(&scene.monochrome_sprites[range.clone()]);
                self.push_run(range, first_compact);
            }
        }
    }

    /// Returns where the packed batch starts, or `None` with nothing added if it can't be packed.
    fn pack_batch(&mut self, batch: &[MonochromeSprite]) -> Option<u32> {
        let (first_sprite, first_style) = (self.sprites.len(), self.styles.len());
        let mut style_index = first_style;
        for sprite in batch {
            let style = SpriteStyle::of(sprite);
            // Neighbors mostly share a style, so the last one is tried first.
            if self.styles.get(style_index) != Some(&style) {
                let known = self.styles[first_style..]
                    .iter()
                    .position(|known| *known == style);
                style_index = first_style + known.unwrap_or(self.styles.len() - first_style);
            }
            let fits = style_index - first_style < MAX_STYLES_PER_BATCH;
            let packed = CompactMonoSprite::new(sprite, style_index as u32).filter(|_| fits);
            let Some(packed) = packed else {
                self.sprites.truncate(first_sprite);
                self.styles.truncate(first_style);
                return None;
            };
            if style_index == self.styles.len() {
                self.styles.push(style);
            }
            self.sprites.push(packed);
        }
        Some(first_sprite as u32)
    }

    fn push_run(&mut self, sprites: Range<usize>, first_compact: Option<u32>) {
        if let Some(last) = self.runs.last_mut()
            && last.first_compact.is_some() == first_compact.is_some()
        {
            last.sprites.end = sprites.end;
        } else {
            self.runs.push(SpriteRun {
                sprites,
                first_compact,
                first_instance: 0,
            });
        }
    }

    /// How much instance data the sprites take up, without alignment padding.
    pub(crate) fn byte_len(&self) -> usize {
        let full: usize = self
            .runs
            .iter()
            .filter(|run| run.first_compact.is_none())
            .map(|run| run.sprites.len())
            .sum();
        size_of_val(self.sprites.as_slice())
            + size_of_val(self.styles.as_slice())
            + full * size_of::<MonochromeSprite>()
    }

    /// The instances of a batch of the scene, and whether they are compact.
    pub(crate) fn instances(&self, batch: Range<usize>) -> (Range<u32>, bool) {
        let index = self
            .runs
            .partition_point(|run| run.sprites.end <= batch.start);
        let Some(run) = self.runs.get(index) else {
            return (0..0, false);
        };
        let first = run.first_instance + (batch.start - run.sprites.start) as u32;
        (
            first..first + batch.len() as u32,
            run.first_compact.is_some(),
        )
    }

    /// Gives back what the last frame didn't need.
    pub(crate) fn trim(&mut self) {
        let (sprites, styles, runs) = (self.sprites.len(), self.styles.len(), self.runs.len());
        trim_buffer(&mut self.sprites, sprites);
        trim_buffer(&mut self.styles, styles);
        trim_buffer(&mut self.runs, runs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, ContentMask, Hsla, SpriteAnimationId,
        TileId, point, size,
    };

    fn sprite(index: usize, color: Hsla) -> MonochromeSprite {
        let origin = point(ScaledPixels(index as f32 * 8.), ScaledPixels(0.5));
        MonochromeSprite {
            edge_fade: [0.; 4],
            order: 0,
            animation: SpriteAnimationId::NONE,
            tile: AtlasTile {
                texture_id: AtlasTextureId {
                    index: 0,
                    kind: AtlasTextureKind::Monochrome,
                },
                tile_id: TileId(index as u32),
                padding: 0,
                bounds: Bounds {
                    origin: point(DevicePixels(index as i32), DevicePixels(3)),
                    size: size(DevicePixels(7), DevicePixels(9)),
                },
            },
            bounds: Bounds {
                origin,
                size: size(ScaledPixels(7.), ScaledPixels(9.)),
            },
            content_mask: ContentMask {
                bounds: Bounds {
                    origin: point(ScaledPixels(0.), ScaledPixels(0.)),
                    size: size(ScaledPixels(10_000.), ScaledPixels(100.)),
                },
            },
            color,
            transformation: TransformationMatrix::unit(),
        }
    }

    fn shade(index: usize) -> Hsla {
        gpui::hsla(0., 0., index as f32 / 256., 1.)
    }

    fn pack(sprites: impl IntoIterator<Item = MonochromeSprite>) -> CompactSprites {
        let mut scene = Scene::default();
        for sprite in sprites {
            scene.insert_primitive(sprite);
        }
        scene.finish();
        let mut compact = CompactSprites::new(true);
        compact.pack(&scene);
        compact
    }

    #[test]
    fn a_packed_sprite_keeps_every_value() {
        assert_eq!(size_of::<CompactMonoSprite>(), 24);
        assert_eq!(size_of::<SpriteStyle>(), 32);
        let compact = pack([sprite(5, shade(1))]);
        let [packed] = compact.sprites[..] else {
            panic!("one sprite")
        };
        assert_eq!(packed.origin, [40., 0.5]);
        assert_eq!((packed.size, packed.tile_size), ([7, 9], [7, 9]));
        assert_eq!((packed.tile_origin, packed.style), ([5, 3], 0));
        let style: [f32; 8] = bytemuck::cast(compact.styles[0].0);
        assert_eq!(style, [0., 0., 1. / 256., 1., 0., 0., 10_000., 100.]);
    }

    #[test]
    fn sprites_share_styles_until_a_batch_has_too_many() {
        let compact = pack((0..1000).map(|index| sprite(index, shade(index % 64))));
        assert_eq!((compact.sprites.len(), compact.styles.len()), (1000, 64));
        assert!(
            (0..1000).all(|index| compact.sprites[index].style as usize == index % 64),
            "each sprite names its own color"
        );

        let compact = pack((0..1000).map(|index| sprite(index, shade(index % 65))));
        assert!(compact.sprites.is_empty() && compact.styles.is_empty());
        assert_eq!(compact.runs.len(), 1);
        assert_eq!(compact.byte_len(), 1000 * size_of::<MonochromeSprite>());
    }

    #[test]
    fn sprites_that_do_not_fit_stay_as_they_are() {
        let rotated = TransformationMatrix::unit().rotate(gpui::radians(0.1));
        let changes: [fn(&mut MonochromeSprite, TransformationMatrix); 5] = [
            |sprite, rotated| sprite.transformation = rotated,
            |sprite, _| sprite.bounds.size.width.0 = 7.5,
            |sprite, _| sprite.bounds.size.height.0 = 65_536.,
            |sprite, _| sprite.tile.bounds.origin.x.0 = 65_536,
            |sprite, _| sprite.tile.bounds.size.height.0 = -1,
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let mut changed = sprite(1, shade(0));
            change(&mut changed, rotated);
            assert!(
                CompactMonoSprite::new(&changed, 0).is_none(),
                "change {index}"
            );
        }
    }
}
