use super::frame_records::PaintOperation;
use super::*;

/// Paint recorded in one window, in its final painted coordinate space.
///
/// A snapshot contains no input, focus, or accessibility state. Native views,
/// external surfaces, and backdrop effects cannot be represented as ghosts.
pub struct SceneSnapshot {
    operations: Vec<PaintOperation>,
    images: Vec<PaintedImageTile>,
    window: WindowId,
    atlas_generation: u64,
    viewport: Size<Pixels>,
    scale_factor: f32,
    bounds: Bounds<Pixels>,
}

impl SceneSnapshot {
    /// The subtree's bounds in painted window coordinates, before any replay transform.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}

impl Window {
    /// Paints a subtree and captures its visual operations for replay on later frames.
    ///
    /// The callback always runs. Capture is skipped under reduced motion, with
    /// an unsupported atlas, or if there is no retained paint.
    pub fn capture_scene_snapshot(
        &mut self,
        bounds: Bounds<Pixels>,
        cx: &mut App,
        paint: impl FnOnce(&mut Self, &mut App),
    ) -> Option<SceneSnapshot> {
        self.invalidator.debug_assert_paint();
        let atlas_generation = (!cx.reduce_motion())
            .then(|| self.sprite_atlas.snapshot_generation())
            .flatten();
        let start = self.next_frame.painted_images.len();
        let Some(atlas_generation) = atlas_generation else {
            paint(self, cx);
            return None;
        };
        let record = self.frame_records.allocate();
        let parent = self.frame_records.enter(record);
        let bounds = self.painted_bounds(bounds);
        paint(self, cx);
        self.frame_records.leave(parent);
        if self.sprite_atlas.snapshot_generation() != Some(atlas_generation) {
            return None;
        }

        let elapsed = self
            .frame_time()
            .saturating_duration_since(cx.synced_animation_epoch);
        let operations = self.frame_records.snapshot(record, elapsed);
        if !operations
            .iter()
            .any(|op| matches!(op, PaintOperation::Primitive(_)))
        {
            return None;
        }
        Some(SceneSnapshot {
            operations,
            images: self.next_frame.painted_images[start..].to_vec(),
            window: self.handle.id,
            atlas_generation,
            viewport: self.viewport_size(),
            scale_factor: self.scale_factor(),
            bounds,
        })
    }

    /// Paints a snapshot with multiplicative opacity, in painted window coordinates.
    ///
    /// The optional scale is about its painted origin. Offset is applied after
    /// scaling. Returns false when the caller should discard the snapshot,
    /// including zero opacity, reduced motion, or stale window or atlas geometry.
    pub fn replay_scene_snapshot(
        &mut self,
        snapshot: &SceneSnapshot,
        opacity: f32,
        transform: Option<PresentTransform>,
        offset: Point<Pixels>,
        cx: &App,
    ) -> bool {
        self.invalidator.debug_assert_paint();
        let opacity = opacity.clamp(0., 1.);
        if opacity.is_nan()
            || opacity == 0.
            || cx.reduce_motion()
            || snapshot.window != self.handle.id
            || self.sprite_atlas.snapshot_generation() != Some(snapshot.atlas_generation)
            || snapshot.viewport != self.viewport_size()
            || snapshot.scale_factor != self.scale_factor()
        {
            return false;
        }

        let mut map = PresentMap::from_transform(transform.unwrap_or(PresentTransform {
            scale: 1.,
            origin: Point::default(),
        }));
        map.offset += offset;
        let map = (map.valid() && (map.scale != 1. || !map.offset.is_zero())).then_some(map);
        let clip = self.cover_bounds(
            self.present_scope
                .map_or_else(|| self.physical_content_bounds(), |scope| scope.clip),
        );
        for operation in &snapshot.operations {
            match operation {
                PaintOperation::StartLayer => self.push_recorded_layer(),
                PaintOperation::EndLayer => self.pop_recorded_layer(),
                PaintOperation::Primitive(primitive) => {
                    let mut primitive = primitive.clone();
                    match &mut primitive {
                        Primitive::Shadow(shadow) => shadow.color.a *= opacity,
                        Primitive::Quad(quad) => {
                            quad.background = quad.background.opacity(opacity);
                            quad.border_color.a *= opacity;
                        }
                        Primitive::Path(path) => {
                            path.paint.color = path.paint.color.opacity(opacity)
                        }
                        Primitive::Underline(underline) => underline.color.a *= opacity,
                        Primitive::MonochromeSprite(sprite) => sprite.color.a *= opacity,
                        Primitive::SubpixelSprite(sprite) => sprite.color.a *= opacity,
                        Primitive::PolychromeSprite(sprite) => sprite.opacity *= opacity,
                        Primitive::NativeView(_)
                        | Primitive::Surface(_)
                        | Primitive::BackdropBlur(_) => {
                            continue;
                        }
                    }
                    if let Some(map) = map {
                        let painted_clip = map
                            .device_bounds(primitive.content_mask().bounds, snapshot.scale_factor)
                            .intersect(&clip);
                        if let Primitive::Path(path) = &mut primitive {
                            path.apply_snapshot_transform(map, snapshot.scale_factor, painted_clip);
                        } else {
                            primitive.apply_present(map, snapshot.scale_factor, painted_clip);
                        }
                    } else {
                        let mask = primitive.content_mask_mut();
                        mask.bounds = mask.bounds.intersect(&clip);
                    }
                    self.insert_recorded_primitive(primitive);
                }
                _ => unreachable!("snapshots contain flattened paint"),
            }
        }

        // Use the regular image residency accounting and keep cached views from
        // reusing this time-dependent paint without checking snapshot validity.
        for &tile in &snapshot.images {
            self.record_image_tile(tile);
        }
        self.next_frame.replay_barrier_count += 1;
        true
    }
}
