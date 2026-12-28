use super::*;
use crate::ScrollDelta;

/// A uniform presentation scale about an origin in window coordinates.
///
/// The origin is in the window's painted coordinate space, including in a mirrored window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentTransform {
    /// Positive scale factor. One leaves geometry in place.
    pub scale: f32,
    /// The point that stays fixed as the group scales.
    pub origin: Point<Pixels>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PresentMap {
    pub(crate) scale: f32,
    pub(crate) offset: Point<Pixels>,
}

impl PresentMap {
    fn compose(self, child: Self) -> Self {
        Self {
            scale: self.scale * child.scale,
            offset: self.point(child.offset),
        }
    }

    fn valid(self) -> bool {
        self.scale > 0.
            && self.scale.is_finite()
            && self.scale.recip().is_finite()
            && self.offset.x.0.is_finite()
            && self.offset.y.0.is_finite()
    }

    pub(crate) fn point(self, point: Point<Pixels>) -> Point<Pixels> {
        point * self.scale + self.offset
    }

    pub(crate) fn inverse(self, point: Point<Pixels>) -> Point<Pixels> {
        (point - self.offset) / self.scale
    }

    pub(crate) fn bounds(self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds::new(
            self.point(bounds.origin),
            bounds.size.map(|value| value * self.scale),
        )
    }

    pub(crate) fn device_bounds(
        self,
        bounds: Bounds<ScaledPixels>,
        dpi: f32,
    ) -> Bounds<ScaledPixels> {
        Bounds::new(
            bounds.origin * self.scale + self.offset.scale(dpi),
            bounds.size.map(|value| value * self.scale),
        )
    }

    fn scroll(self, delta: ScrollDelta) -> ScrollDelta {
        match delta {
            ScrollDelta::Pixels(delta) => ScrollDelta::Pixels(delta / self.scale),
            ScrollDelta::Lines(_) => delta,
        }
    }

    fn device_rect(self, rect: accesskit::Rect, dpi: f32) -> accesskit::Rect {
        let scale = self.scale as f64;
        let offset = self.offset.scale(dpi);
        accesskit::Rect::new(
            rect.x0 * scale + offset.x.0 as f64,
            rect.y0 * scale + offset.y.0 as f64,
            rect.x1 * scale + offset.x.0 as f64,
            rect.y1 * scale + offset.y.0 as f64,
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PresentScope {
    pub(crate) map: PresentMap,
    pub(crate) clip: Bounds<Pixels>,
}

impl PresentScope {
    pub(crate) fn visible_bounds(self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        self.map.bounds(bounds).intersect(&self.clip)
    }
}

impl Window {
    /// Applies a post-layout scale during the prepaint or paint of a subtree.
    ///
    /// Enter the same scope during both phases to keep paint, hitboxes, and accessibility
    /// in sync. Invalid scales and origins leave the current transform in place.
    pub fn with_present_transform<R>(
        &mut self,
        transform: PresentTransform,
        draw: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if transform.scale == 1. {
            return draw(self);
        }
        let map = PresentMap {
            scale: transform.scale,
            offset: transform.origin * (1. - transform.scale),
        };
        let parent = self.present_scope;
        let map = parent.map_or(map, |parent| parent.map.compose(map));
        if !map.valid() {
            return draw(self);
        }

        let clip = parent.map_or_else(|| self.physical_content_bounds(), |parent| parent.clip);
        self.with_present_scope(Some(PresentScope { map, clip }), draw)
    }

    pub(super) fn with_present_scope<R>(
        &mut self,
        scope: Option<PresentScope>,
        draw: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let Some(scope) = scope else {
            return draw(self);
        };
        self.invalidator.debug_assert_paint_or_prepaint();
        self.next_frame.present_scope_count += 1;
        let previous = self.present_scope.replace(scope);
        let value = draw(self);
        self.present_scope = previous;
        value
    }

    pub(super) fn physical_content_bounds(&self) -> Bounds<Pixels> {
        if self.mirror.enabled {
            self.mirror.physical_mask()
        } else {
            self.content_mask().bounds
        }
    }

    pub(super) fn present_a11y_rect(&self, rect: accesskit::Rect) -> accesskit::Rect {
        self.present_scope.map_or(rect, |scope| {
            scope.map.device_rect(rect, self.scale_factor())
        })
    }

    pub(super) fn presented_pointer_map(&self, position: Point<Pixels>) -> Option<PresentMap> {
        if let Some(dispatch) = self.mouse_dispatch_for_read() {
            return dispatch.present;
        }
        self.present_scope.map(|scope| scope.map).or_else(|| {
            let frame = self.pointer_for_read();
            if frame.presented_hitboxes.is_empty() {
                return None;
            }
            let hitbox = self
                .pointer_capture_for_read()
                .map(|capture| capture.hitbox)
                .or_else(|| {
                    if position == self.pointer_position_for_read() {
                        self.pointer_hits_for_read().ids.first().copied()
                    } else {
                        frame.hit_test(position).ids.first().copied()
                    }
                })?;
            frame.presented_hitboxes.get(&hitbox).map(|scope| scope.map)
        })
    }

    pub(super) fn present_scroll_delta(&self, delta: ScrollDelta) -> ScrollDelta {
        self.mouse_dispatch_for_read()
            .and_then(|dispatch| dispatch.present)
            .map_or(delta, |map| map.scroll(delta))
    }

    pub(super) fn present_primitive(&self, primitive: &mut Primitive) {
        if let Some(scope) = self.present_scope {
            primitive.apply_present(
                scope.map,
                self.scale_factor(),
                self.cover_bounds(scope.clip),
            );
        }
    }
}

impl PointerFrame {
    pub(super) fn presented_hit_bounds(
        &self,
        index: usize,
        hitbox: &Hitbox,
    ) -> Option<Bounds<Pixels>> {
        let scope = self.presented_hitboxes.get(&hitbox.id)?;
        let mut bounds = hitbox.bounds;
        if self.mirror_input.enabled {
            let delta = self
                .mirror_input
                .hits
                .get(index)
                .and_then(Option::as_ref)
                .and_then(|hit| self.mirror_input.scopes[hit.scope].delta)
                .unwrap_or(self.mirror_input.width - bounds.left() - bounds.right());
            bounds.origin.x += delta;
        }
        Some(scope.visible_bounds(bounds))
    }
}
