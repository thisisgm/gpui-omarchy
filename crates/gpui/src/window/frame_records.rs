//! Paint retained by the window, with a record for each cache or deferred boundary.

use super::{
    AnyMouseListener, CursorStyleRequest, Hitbox, HitboxId, PaintIndex, PaintedImageTile,
    PlatformInputHandler, PrepaintStateIndex, TooltipRequest, WindowControlArea,
    a11y::A11yRecording, tab_stop::TabStopOperation,
};
#[cfg(any(test, feature = "test-support", feature = "devtools"))]
use crate::Bounds;
#[cfg(any(test, feature = "test-support"))]
use crate::Quad;
use crate::{
    ContentMask, GlobalElementId, Pixels, Point, ScaledPixels, Scene,
    rest::{BufferMarks, TrimLevel},
    scene::{Primitive, SpriteAnimation, shifted_mask},
};
use gpui_util::collections::FxBuildHasher;
use slotmap::{SlotMap, SparseSecondaryMap, new_key_type};
use smallvec::SmallVec;
use std::{any::TypeId, mem, ops::Range, time::Duration};

type ElementStateKey = (GlobalElementId, TypeId);

new_key_type! {
    pub(crate) struct FrameRecordId;
}

#[derive(Clone, Copy)]
pub(crate) struct InputRegistration {
    record: FrameRecordId,
    index: usize,
    pub(super) mirror_scope: Option<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct HitboxShift {
    pub(super) delta: Point<Pixels>,
    pub(super) mask: ContentMask<Pixels>,
}

#[derive(Clone, Copy)]
pub(super) struct PrepaintLink {
    pub(super) record: FrameRecordId,
    pub(super) shift: Option<HitboxShift>,
}

struct PrepaintChild {
    link: PrepaintLink,
    hitbox_offset: usize,
}

struct RecordedHitbox {
    hitbox: Hitbox,
    text_tooltip: bool,
}

pub(super) struct PrepaintCheckpoint {
    record: FrameRecordId,
    hitboxes: usize,
    children: usize,
    tooltips: usize,
    element_states: usize,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PaintShift {
    pub(super) delta: Point<ScaledPixels>,
    pub(super) mask: ContentMask<ScaledPixels>,
}

#[derive(Clone, Copy)]
pub(super) struct PaintLink {
    pub(super) record: FrameRecordId,
    pub(super) shift: Option<PaintShift>,
    pub(super) hitbox_shift: Option<HitboxShift>,
}

#[derive(Clone)]
pub(super) enum PaintEffect {
    Mouse(AnyMouseListener),
    Cursor(CursorStyleRequest),
    Control(WindowControlArea, Hitbox),
    Image(PaintedImageTile),
    Tab(TabStopOperation),
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    DebugBounds(String, Bounds<Pixels>),
}

#[derive(Clone)]
pub(super) enum PaintOperation {
    StartLayer,
    EndLayer,
    Primitive(Primitive),
    AnimatedSprite(crate::MonochromeSprite, SpriteAnimation),
    Child(PaintLink),
    #[cfg(any(test, feature = "test-support"))]
    StartLogicalQuad(Quad),
    #[cfg(any(test, feature = "test-support"))]
    EndLogicalQuad,
}

/// Frame-local indices for the input, dispatch and inspection projections.
/// The scene recording itself lives independently in the record.
pub(super) struct FrameProjection {
    pub(super) frame_id: u64,
    pub(super) prepaint: Range<PrepaintStateIndex>,
    pub(super) paint: Range<PaintIndex>,
}

#[derive(Default)]
pub(super) struct FrameRecord {
    operations: Vec<PaintOperation>,
    hitboxes: Vec<RecordedHitbox>,
    prepaint_children: Vec<PrepaintChild>,
    paint_children: Vec<PaintLink>,
    paint_parent: Option<FrameRecordId>,
    projection: Option<FrameProjection>,
    prepaint_states: Vec<ElementStateKey>,
    paint_states: Vec<ElementStateKey>,
    generation: u64,
    marks: BufferMarks<6>,
}

#[derive(Default)]
pub(crate) struct FrameRecords {
    records: SlotMap<FrameRecordId, FrameRecord>,
    a11y: SparseSecondaryMap<FrameRecordId, A11yRecording, FxBuildHasher>,
    input_handlers: SparseSecondaryMap<
        FrameRecordId,
        SmallVec<[Option<PlatformInputHandler>; 1]>,
        FxBuildHasher,
    >,
    tooltips:
        SparseSecondaryMap<FrameRecordId, SmallVec<[(usize, TooltipRequest); 1]>, FxBuildHasher>,
    effects: SparseSecondaryMap<FrameRecordId, SmallVec<[(usize, PaintEffect); 1]>, FxBuildHasher>,
    pool: Vec<FrameRecord>,
    sweep_stack: Vec<FrameRecordId>,
    current: Option<FrameRecordId>,
    root: Option<FrameRecordId>,
}

impl FrameRecords {
    pub(super) fn begin_frame(&mut self) {
        let root = self.allocate();
        self.root = Some(root);
        self.current = Some(root);
    }

    pub(super) fn allocate(&mut self) -> FrameRecordId {
        self.records.insert(self.pool.pop().unwrap_or_default())
    }

    pub(super) fn current(&self) -> Option<FrameRecordId> {
        self.current
    }

    pub(super) fn enter(&mut self, record: FrameRecordId) -> Option<FrameRecordId> {
        self.attach_paint(PaintLink {
            record,
            shift: None,
            hitbox_shift: None,
        });
        self.current.replace(record)
    }

    fn attach_paint(&mut self, link: PaintLink) {
        self.records[link.record].paint_parent = self.current;
        if let Some(parent) = self.current {
            let parent = &mut self.records[parent];
            parent.paint_children.push(link);
            parent.operations.push(PaintOperation::Child(link));
        }
    }

    pub(super) fn leave(&mut self, parent: Option<FrameRecordId>) {
        self.current = parent;
    }

    pub(super) fn push(&mut self, operation: PaintOperation) {
        if let Some(record) = self.current {
            self.records[record].operations.push(operation);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn start_logical_quad(&mut self, quad: Quad) -> Option<usize> {
        let operations = &mut self.records[self.current?].operations;
        let index = operations.len();
        operations.push(PaintOperation::StartLogicalQuad(quad));
        Some(index)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn end_logical_quad(&mut self, checkpoint: Option<usize>, inserted: bool) {
        if let (Some(index), Some(current)) = (checkpoint, self.current) {
            let operations = &mut self.records[current].operations;
            if inserted {
                operations.push(PaintOperation::EndLogicalQuad);
            } else {
                operations.truncate(index);
            }
        }
    }

    pub(super) fn enter_prepaint(&mut self, id: FrameRecordId) -> Option<FrameRecordId> {
        self.attach_prepaint(PrepaintLink {
            record: id,
            shift: None,
        });
        self.current.replace(id)
    }

    pub(super) fn attach_prepaint(&mut self, link: PrepaintLink) {
        if let Some(parent) = self.current {
            let parent = &mut self.records[parent];
            parent.prepaint_children.push(PrepaintChild {
                link,
                hitbox_offset: parent.hitboxes.len(),
            });
        }
    }

    pub(super) fn record_hitbox(&mut self, hitbox: Hitbox) {
        if let Some(current) = self.current {
            self.records[current].hitboxes.push(RecordedHitbox {
                hitbox,
                text_tooltip: false,
            });
        }
    }

    pub(super) fn track_text_tooltip(&mut self, id: HitboxId) {
        if let Some(current) = self.current
            && let Some(entry) = self.records[current].hitboxes.last_mut()
        {
            debug_assert_eq!(entry.hitbox.id, id);
            entry.text_tooltip = true;
        }
    }

    pub(super) fn record_tooltip(&mut self, tooltip: TooltipRequest) {
        if let Some(current) = self.current {
            let offset = self.records[current].prepaint_children.len();
            self.tooltips
                .entry(current)
                .unwrap()
                .or_default()
                .push((offset, tooltip));
        }
    }

    pub(super) fn replay_hitboxes(&self, link: PrepaintLink, mut visit: impl FnMut(Hitbox, bool)) {
        self.walk_hitboxes(link, &mut SmallVec::new(), &mut visit);
    }

    fn walk_hitboxes(
        &self,
        link: PrepaintLink,
        shifts: &mut SmallVec<[HitboxShift; 4]>,
        visit: &mut impl FnMut(Hitbox, bool),
    ) {
        if let Some(shift) = link.shift {
            shifts.push(shift);
        }
        let record = &self.records[link.record];
        let mut start = 0;
        for child in &record.prepaint_children {
            for entry in &record.hitboxes[start..child.hitbox_offset] {
                let hitbox = shifts
                    .iter()
                    .rev()
                    .fold(entry.hitbox.clone(), |hitbox, shift| {
                        hitbox.shifted(shift.delta, shift.mask)
                    });
                visit(hitbox, entry.text_tooltip);
            }
            self.walk_hitboxes(child.link, shifts, visit);
            start = child.hitbox_offset;
        }
        for entry in &record.hitboxes[start..] {
            let hitbox = shifts
                .iter()
                .rev()
                .fold(entry.hitbox.clone(), |hitbox, shift| {
                    hitbox.shifted(shift.delta, shift.mask)
                });
            visit(hitbox, entry.text_tooltip);
        }
        if link.shift.is_some() {
            shifts.pop();
        }
    }

    pub(super) fn replay_tooltips(&self, id: FrameRecordId, out: &mut Vec<Option<TooltipRequest>>) {
        if self.tooltips.is_empty() {
            return;
        }
        let mut tooltips = self.tooltips.get(id).into_iter().flatten().peekable();
        for (index, child) in self.records[id].prepaint_children.iter().enumerate() {
            while tooltips.peek().is_some_and(|(offset, _)| *offset == index) {
                out.push(Some(tooltips.next().unwrap().1.clone()));
            }
            self.replay_tooltips(child.link.record, out);
        }
        out.extend(tooltips.map(|(_, tooltip)| Some(tooltip.clone())));
    }

    pub(super) fn checkpoint(&self) -> Option<PrepaintCheckpoint> {
        let record = self.current?;
        let prepaint = &self.records[record];
        Some(PrepaintCheckpoint {
            record,
            hitboxes: prepaint.hitboxes.len(),
            children: prepaint.prepaint_children.len(),
            tooltips: self.tooltips.get(record).map_or(0, SmallVec::len),
            element_states: prepaint.prepaint_states.len(),
        })
    }

    pub(super) fn rollback(&mut self, checkpoint: Option<PrepaintCheckpoint>) {
        let Some(checkpoint) = checkpoint else { return };
        let record = &mut self.records[checkpoint.record];
        record.hitboxes.truncate(checkpoint.hitboxes);
        record.prepaint_children.truncate(checkpoint.children);
        if let Some(tooltips) = self.tooltips.get_mut(checkpoint.record) {
            tooltips.truncate(checkpoint.tooltips);
        }
        record.prepaint_states.truncate(checkpoint.element_states);
    }

    pub(super) fn touch_element_state(&mut self, key: ElementStateKey, paint: bool) {
        if let Some(current) = self.current {
            let record = &mut self.records[current];
            if paint {
                record.paint_states.push(key);
            } else {
                record.prepaint_states.push(key);
            }
        }
    }

    pub(super) fn replay_prepaint_states(&self, id: FrameRecordId, out: &mut Vec<ElementStateKey>) {
        let record = &self.records[id];
        out.extend(record.prepaint_states.iter().cloned());
        for child in &record.prepaint_children {
            self.replay_prepaint_states(child.link.record, out);
        }
    }

    pub(super) fn replay_paint_states(&self, id: FrameRecordId, out: &mut Vec<ElementStateKey>) {
        let record = &self.records[id];
        out.extend(record.paint_states.iter().cloned());
        for child in &record.paint_children {
            self.replay_paint_states(child.record, out);
        }
    }

    pub(super) fn add_effect(&mut self, effect: PaintEffect) {
        if let Some(current) = self.current {
            let offset = self.records[current].paint_children.len();
            self.effects
                .entry(current)
                .unwrap()
                .or_default()
                .push((offset, effect));
        }
    }

    pub(super) fn in_paint_subtree(&self, id: FrameRecordId, mut node: FrameRecordId) -> bool {
        loop {
            if id == node {
                return true;
            }
            let Some(parent) = self
                .records
                .get(node)
                .and_then(|record| record.paint_parent)
            else {
                return false;
            };
            node = parent;
        }
    }

    pub(super) fn paint_effects(&self, link: PaintLink, out: &mut Vec<PaintEffect>) {
        if !self.effects.is_empty() {
            self.walk_effects(link, &mut SmallVec::new(), out);
        }
    }

    fn walk_effects(
        &self,
        link: PaintLink,
        shifts: &mut SmallVec<[HitboxShift; 4]>,
        out: &mut Vec<PaintEffect>,
    ) {
        if let Some(shift) = link.hitbox_shift {
            shifts.push(shift);
        }
        let mut effects = self
            .effects
            .get(link.record)
            .into_iter()
            .flatten()
            .peekable();
        let push = |effect: &PaintEffect, shifts: &[HitboxShift], out: &mut Vec<PaintEffect>| {
            let mut effect = effect.clone();
            if let PaintEffect::Mouse(AnyMouseListener::Element { hitbox, .. })
            | PaintEffect::Control(_, hitbox) = &mut effect
                && !shifts.is_empty()
            {
                *hitbox = shifts.iter().rev().fold(hitbox.clone(), |hitbox, shift| {
                    hitbox.shifted(shift.delta, shift.mask)
                });
            }
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            if let PaintEffect::DebugBounds(_, bounds) = &mut effect {
                for shift in shifts {
                    *bounds = *bounds + shift.delta;
                }
            }
            out.push(effect);
        };
        for (index, child) in self.records[link.record].paint_children.iter().enumerate() {
            while effects.peek().is_some_and(|(offset, _)| *offset == index) {
                push(&effects.next().unwrap().1, shifts, out);
            }
            self.walk_effects(*child, shifts, out);
        }
        for (_, effect) in effects {
            push(effect, shifts, out);
        }
        if link.hitbox_shift.is_some() {
            shifts.pop();
        }
    }

    pub(super) fn register_input(&mut self, handler: PlatformInputHandler) -> InputRegistration {
        let record = self.current.expect("drawing frame record");
        let slots = self.input_handlers.entry(record).unwrap().or_default();
        let registration = InputRegistration {
            record,
            index: slots.len(),
            mirror_scope: handler.mirror_scope,
        };
        slots.push(Some(handler));
        registration
    }

    pub(super) fn take_input(&mut self, input: InputRegistration) -> Option<PlatformInputHandler> {
        let mut handler = self
            .input_handlers
            .get_mut(input.record)?
            .get_mut(input.index)?
            .take()?;
        handler.mirror_scope = input.mirror_scope;
        Some(handler)
    }

    pub(super) fn restore_input(
        &mut self,
        input: InputRegistration,
        handler: PlatformInputHandler,
    ) {
        if let Some(slot) = self
            .input_handlers
            .get_mut(input.record)
            .and_then(|slots| slots.get_mut(input.index))
        {
            *slot = Some(handler);
        }
    }

    #[cfg(test)]
    pub(crate) fn input_is_checked_out(&self, input: InputRegistration) -> bool {
        self.input_handlers[input.record][input.index].is_none()
    }

    pub(super) fn a11y(&self, id: FrameRecordId) -> Option<&A11yRecording> {
        self.a11y.get(id)
    }

    pub(super) fn set_a11y(&mut self, id: FrameRecordId, recording: Option<A11yRecording>) {
        if let Some(recording) = recording {
            self.a11y.insert(id, recording);
        } else {
            self.a11y.remove(id);
        }
    }

    pub(super) fn projection(&self, id: FrameRecordId) -> Option<&FrameProjection> {
        self.records.get(id)?.projection.as_ref()
    }

    pub(super) fn invalidate_projection(&mut self, id: FrameRecordId) {
        if let Some(projection) = self.records[id].projection.as_mut() {
            projection.frame_id = 0;
        }
    }

    pub(super) fn set_projection(&mut self, id: FrameRecordId, projection: FrameProjection) {
        self.records[id].projection = Some(projection);
    }

    pub(super) fn replay(&mut self, link: PaintLink, scene: &mut Scene) {
        self.attach_paint(link);
        self.stream(link, scene);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn replay_root(&self, scene: &mut Scene) {
        if let Some(record) = self.root {
            self.stream(
                PaintLink {
                    record,
                    shift: None,
                    hitbox_shift: None,
                },
                scene,
            );
        }
    }

    fn stream(&self, link: PaintLink, scene: &mut Scene) {
        #[cfg(any(test, feature = "test-support"))]
        let mut logical_quad = None;
        self.visit(link, &mut |operation| match operation {
            PaintOperation::StartLayer => scene.push_layer(),
            PaintOperation::EndLayer => scene.pop_layer(),
            PaintOperation::Primitive(primitive) => scene.insert_primitive(primitive),
            PaintOperation::AnimatedSprite(sprite, animation) => {
                scene.insert_animated_sprite(sprite, animation);
            }
            PaintOperation::Child(_) => unreachable!(),
            #[cfg(any(test, feature = "test-support"))]
            PaintOperation::StartLogicalQuad(quad) => {
                logical_quad = Some((quad, scene.len()));
            }
            #[cfg(any(test, feature = "test-support"))]
            PaintOperation::EndLogicalQuad => {
                if let Some((quad, start)) = logical_quad.take()
                    && scene.len() > start
                {
                    scene.record_logical_quad(quad, start);
                }
            }
        });
    }

    pub(super) fn snapshot(&self, id: FrameRecordId, elapsed: Duration) -> Vec<PaintOperation> {
        let mut operations = Vec::new();
        self.visit(
            PaintLink {
                record: id,
                shift: None,
                hitbox_shift: None,
            },
            &mut |operation| match operation {
                PaintOperation::AnimatedSprite(mut sprite, animation) => {
                    animation.apply(&mut sprite, elapsed);
                    sprite.animation = crate::SpriteAnimationId::NONE;
                    operations.push(PaintOperation::Primitive(sprite.into()));
                }
                PaintOperation::Primitive(
                    Primitive::NativeView(_) | Primitive::Surface(_) | Primitive::BackdropBlur(_),
                ) => {}
                #[cfg(any(test, feature = "test-support"))]
                PaintOperation::StartLogicalQuad(_) | PaintOperation::EndLogicalQuad => {}
                operation => operations.push(operation),
            },
        );
        operations
    }

    fn visit(&self, link: PaintLink, visit: &mut impl FnMut(PaintOperation)) {
        for operation in &self.records[link.record].operations {
            if let PaintOperation::Child(child) = operation {
                let shift = match (child.shift, link.shift) {
                    (Some(child), Some(parent)) => Some(PaintShift {
                        delta: child.delta + parent.delta,
                        mask: shifted_mask(child.mask, parent.delta, &parent.mask),
                    }),
                    (child, parent) => child.or(parent),
                };
                self.visit(
                    PaintLink {
                        record: child.record,
                        shift,
                        hitbox_shift: None,
                    },
                    visit,
                );
                continue;
            }
            let mut operation = operation.clone();
            if let Some(shift) = link.shift {
                match &mut operation {
                    PaintOperation::Primitive(primitive) => {
                        primitive.shift(shift.delta, &shift.mask);
                    }
                    PaintOperation::AnimatedSprite(sprite, animation) => {
                        let mut primitive = Primitive::MonochromeSprite(*sprite);
                        primitive.shift(shift.delta, &shift.mask);
                        let Primitive::MonochromeSprite(shifted) = primitive else {
                            unreachable!()
                        };
                        *sprite = shifted;
                        animation.shift_by_device(shift.delta);
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    PaintOperation::StartLogicalQuad(quad) => {
                        quad.bounds = quad.bounds + shift.delta;
                        quad.content_mask =
                            shifted_mask(quad.content_mask, shift.delta, &shift.mask);
                    }
                    _ => {}
                }
            }
            visit(operation);
        }
    }

    pub(super) fn finish_frame(&mut self, generation: u64) {
        self.current = None;
        self.sweep_stack.extend(self.root);
        while let Some(id) = self.sweep_stack.pop() {
            let record = &mut self.records[id];
            if record.generation == generation {
                continue;
            }
            record.generation = generation;
            record.marks.record([
                &mut record.operations,
                &mut record.hitboxes,
                &mut record.prepaint_children,
                &mut record.paint_children,
                &mut record.prepaint_states,
                &mut record.paint_states,
            ]);
            self.sweep_stack.extend(
                record
                    .prepaint_children
                    .iter()
                    .map(|child| child.link.record),
            );
            self.sweep_stack
                .extend(record.operations.iter().filter_map(|op| {
                    if let PaintOperation::Child(child) = op {
                        Some(child.record)
                    } else {
                        None
                    }
                }));
        }
        self.records.retain(|id, record| {
            if record.generation == generation {
                return true;
            }
            self.a11y.remove(id);
            self.input_handlers.remove(id);
            self.tooltips.remove(id);
            self.effects.remove(id);
            record.operations.clear();
            record.hitboxes.clear();
            record.prepaint_children.clear();
            record.paint_children.clear();
            record.prepaint_states.clear();
            record.paint_states.clear();
            record.paint_parent = None;
            record.projection = None;
            if self.pool.len() < 2048 {
                self.pool.push(mem::take(record));
            }
            false
        });
    }

    pub(super) fn trim_to_high_water(&mut self, level: TrimLevel) {
        for record in self.records.values_mut().chain(self.pool.iter_mut()) {
            record.marks.trim(
                [
                    &mut record.operations,
                    &mut record.hitboxes,
                    &mut record.prepaint_children,
                    &mut record.paint_children,
                    &mut record.prepaint_states,
                    &mut record.paint_states,
                ],
                level,
            );
        }
        if level == TrimLevel::Full {
            self.pool.clear();
            self.pool.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_trim_reclaims_recycled_buffers_and_keeps_live_paint() {
        let mut records = FrameRecords::default();
        records.begin_frame();
        for _ in 0..4096 {
            records.push(PaintOperation::StartLayer);
            records.push(PaintOperation::EndLayer);
        }
        records.finish_frame(1);
        records.begin_frame();
        records.push(PaintOperation::StartLayer);
        records.push(PaintOperation::EndLayer);
        records.finish_frame(2);

        assert!(
            records
                .pool
                .iter()
                .any(|record| record.operations.capacity() >= 8192)
        );
        records.trim_to_high_water(TrimLevel::Full);
        assert!(records.pool.is_empty());
        let mut scene = Scene::default();
        records.replay_root(&mut scene);
        assert_eq!(scene.len(), 2);
    }
}
