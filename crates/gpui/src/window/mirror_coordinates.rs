use super::*;

#[derive(Clone, Copy)]
pub(crate) struct MirrorCapture {
    pub(crate) hitbox: HitboxId,
    pub(crate) reflected: bool,
    pub(crate) delta: Pixels,
    pub(crate) unmirrored: bool,
}

impl Window {
    pub(crate) fn mirror_point_for_scope(
        &self,
        position: Point<Pixels>,
        owner: Option<usize>,
    ) -> Point<Pixels> {
        self.mirror_coordinates(position, owner, false).0
    }

    pub(crate) fn mirror_coordinates(
        &self,
        position: Point<Pixels>,
        owner: Option<usize>,
        scroll: bool,
    ) -> (Point<Pixels>, bool) {
        self.mirror_coordinates_with_map(position, owner, scroll, self.presented_pointer_map())
    }

    pub(crate) fn text_input_point(
        &self,
        position: Point<Pixels>,
        owner: Option<usize>,
        present_map: Option<PresentMap>,
    ) -> Point<Pixels> {
        self.mirror_coordinates_with_map(position, owner, false, present_map)
            .0
    }

    fn mirror_coordinates_with_map(
        &self,
        position: Point<Pixels>,
        owner: Option<usize>,
        scroll: bool,
        present_map: Option<PresentMap>,
    ) -> (Point<Pixels>, bool) {
        let frame = self.pointer_for_read();
        let logical = present_map.map_or(position, |map| map.inverse(position));
        if !frame.mirror_input.enabled {
            return (logical, true);
        }
        let queried;
        let hits = if position == self.pointer_position_for_read() {
            self.pointer_hits_for_read()
        } else {
            queried = frame.hit_test(position);
            &queried
        };
        let (point, unmirrored, _) = frame.mirror_mapping(
            logical,
            owner,
            scroll,
            self.pointer_capture_for_read(),
            hits,
        );
        (point, unmirrored)
    }

    pub(super) fn mouse_position_for_hitbox(
        &self,
        hitbox: HitboxId,
        index: usize,
    ) -> Point<Pixels> {
        let frame = self.pointer_for_read();
        let Some(hit) = frame.presented_hitboxes.get(&hitbox) else {
            return self.mouse_position();
        };
        let owner = frame
            .mirror_input
            .hits
            .get(index)
            .and_then(Option::as_ref)
            .map(|hit| hit.scope);
        self.mirror_coordinates_with_map(
            self.pointer_position_for_read(),
            owner,
            false,
            Some(hit.scope.map),
        )
        .0
    }

    pub(crate) fn record_mirror_quad(&mut self, logical: Bounds<ScaledPixels>, quad: Quad) {
        if quad.background.is_transparent()
            && (quad.border_color.a == 0.
                || [
                    quad.border_widths.left,
                    quad.border_widths.right,
                    quad.border_widths.top,
                    quad.border_widths.bottom,
                ]
                .iter()
                .all(|width| width.0 == 0.))
        {
            return;
        }
        let before = self.next_frame.pointer.mirror_units.len();
        self.record_mirror_surface(logical, quad.bounds);
        if self.next_frame.pointer.mirror_units.len() > before {
            let scale = self.scale_factor();
            let pointer = &mut self.next_frame.pointer;
            let index = pointer.mirror_input.quads.len();
            pointer.mirror_input.quads.push(MirrorQuad { quad, scale });
            pointer.mirror_units.last_mut().unwrap().quad = Some(index);
        }
    }

    pub(crate) fn record_mirror_surface(
        &mut self,
        logical: Bounds<ScaledPixels>,
        physical: Bounds<ScaledPixels>,
    ) {
        if !self.mirror.enabled || self.mirror.in_unit() {
            return;
        }
        let scale = self.scale_factor();
        let logical = Bounds::new(
            point(
                px(logical.origin.x.0 / scale),
                px(logical.origin.y.0 / scale),
            ),
            size(
                px(logical.size.width.0 / scale),
                px(logical.size.height.0 / scale),
            ),
        );
        let delta = px(physical.origin.x.0 / scale) - logical.origin.x;
        let unit = MirrorUnit {
            logical,
            delta,
            region: false,
            scope: self.mirror.scope,
            reflected: true,
            quad: None,
        };
        let visible = self.mirror.visible(unit);
        if !visible.logical.is_empty() {
            self.next_frame.pointer.mirror_units.push(visible);
        }
    }
}

impl PointerFrame {
    pub(super) fn capture_at(&self, hitbox: HitboxId, position: Point<Pixels>) -> MirrorCapture {
        let physical = position;
        let position = self
            .presented_hitboxes
            .get(&hitbox)
            .map_or(physical, |hit| hit.scope.map.inverse(physical));
        let (logical, unmirrored, reflected) = if self.mirror_input.enabled {
            let owner = self.mirror_input.hit_scope(&self.hitboxes, hitbox);
            self.mirror_mapping(position, owner, false, None, &self.hit_test(physical))
        } else {
            (position, false, false)
        };
        MirrorCapture {
            hitbox,
            reflected,
            delta: position.x - logical.x,
            unmirrored,
        }
    }

    fn mirror_mapping(
        &self,
        position: Point<Pixels>,
        owner: Option<usize>,
        scroll: bool,
        capture: Option<MirrorCapture>,
        hits: &HitTest,
    ) -> (Point<Pixels>, bool, bool) {
        if !self.mirror_input.enabled {
            return (position, false, false);
        }
        let input = &self.mirror_input;
        let captured = capture
            .and_then(|capture| {
                input
                    .hit_scope(&self.hitboxes, capture.hitbox)
                    .map(|scope| (scope, capture))
            })
            .filter(|(scope, _)| input.branches(owner, Some(*scope)));
        let count = if scroll {
            hits.indices.len()
        } else {
            hits.hover_hitbox_count
        };
        let anchor = captured
            .map(|(scope, _)| scope)
            .or_else(|| {
                hits.indices.iter().take(count).find_map(|index| {
                    let scope = input
                        .hits
                        .get(*index)
                        .and_then(Option::as_ref)
                        .map(|hit| hit.scope);
                    scope.filter(|scope| input.branches(owner, Some(*scope)))
                })
            })
            .or(owner);
        input.point(
            position,
            owner,
            &self.mirror_units,
            captured.map(|(_, capture)| capture),
            anchor,
        )
    }
}
