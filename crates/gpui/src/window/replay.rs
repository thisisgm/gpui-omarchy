use super::{
    ReplayOffset, Window,
    frame_records::{
        FrameProjection, FrameRecordId, HitboxShift, PaintLink, PaintShift, PrepaintLink,
    },
};
use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, EntityId, GlobalElementId, IsZero,
    Pixels, ScaledPixels, Size, TextRenderingMode, TextStyle, WindowAppearance,
};
use gpui_util::collections::FxHashSet;

/// Paint state for one occurrence of a cached view or memo.
#[doc(hidden)]
pub struct CachedPrepaint<S> {
    pub(crate) element: Option<AnyElement>,
    state: Option<Box<CachedSubtree<S>>>,
}

impl<S> CachedPrepaint<S> {
    pub(crate) fn uncached(element: AnyElement) -> Self {
        Self {
            element: Some(element),
            state: None,
        }
    }
}

pub(crate) struct CachedSubtree<S> {
    stamp: S,
    record: FrameRecordId,
    shift: Option<PaintShift>,
    hitbox_shift: Option<HitboxShift>,
    prepaint_start: super::PrepaintStateIndex,
    prepaint_end: super::PrepaintStateIndex,
    cache_key: SubtreeCacheKey,
    offset: ReplayOffset,
    coverage: Bounds<ScaledPixels>,
    /// The entities the view accessed while it was last drawn, in any phase,
    /// restored when its prepaint is reused so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
}

struct SubtreeCacheKey {
    bounds: Bounds<Pixels>,
    raw_origin: crate::Point<ScaledPixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    opacity: f32,
    appearance: WindowAppearance,
    scale: f32,
    rem_size: Pixels,
    font_generation: usize,
    text_rendering_mode: TextRenderingMode,
    viewport: Size<Pixels>,
    mirror_enabled: bool,
    a11y_active: bool,
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    a11y_inspected: bool,
    unmirrored_region_delta: Option<Pixels>,
}

impl SubtreeCacheKey {
    fn new(bounds: Bounds<Pixels>, window: &Window, cx: &App) -> Self {
        Self {
            bounds,
            raw_origin: window.raw_cache_origin(),
            content_mask: window.content_mask(),
            text_style: window.text_style(),
            opacity: window.element_opacity(),
            appearance: window.appearance(),
            scale: window.scale_factor(),
            rem_size: window.rem_size(),
            font_generation: window.text_system().font_generation(),
            text_rendering_mode: cx.text_rendering_mode(),
            viewport: window.viewport_size(),
            mirror_enabled: window.layout_mirrored(),
            a11y_active: window.is_a11y_active(),
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            a11y_inspected: window.a11y.is_inspected(),
            unmirrored_region_delta: None,
        }
    }

    fn offset_from(&self, old: &Self) -> Option<ReplayOffset> {
        if self.bounds.size != old.bounds.size
            || self.content_mask != old.content_mask
            || self.text_style != old.text_style
            || self.opacity.to_bits() != old.opacity.to_bits()
            || self.appearance != old.appearance
            || self.scale != old.scale
            || self.rem_size != old.rem_size
            || self.font_generation != old.font_generation
            || self.text_rendering_mode != old.text_rendering_mode
            || self.viewport != old.viewport
            || self.mirror_enabled != old.mirror_enabled
            || self.a11y_active != old.a11y_active
        {
            return None;
        }
        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        if self.a11y_inspected != old.a11y_inspected {
            return None;
        }
        let delta = self.bounds.origin - old.bounds.origin;
        // An outer unmirrored unit is installed at paint time. Its translation
        // cannot be predicted during prepaint.
        if self.bounds.origin != old.bounds.origin && old.unmirrored_region_delta.is_some() {
            return None;
        }
        ReplayOffset::new(
            delta,
            self.raw_origin - old.raw_origin,
            self.mirror_enabled,
            self.scale,
        )
    }
}

pub(crate) fn prepaint_cached<S: PartialEq + 'static>(
    id: &GlobalElementId,
    bounds: Bounds<Pixels>,
    stamp: S,
    invalidated: bool,
    window: &mut Window,
    cx: &mut App,
    render: impl FnOnce(&mut Window, &mut App) -> AnyElement,
) -> CachedPrepaint<S> {
    window.with_element_state::<Option<Box<CachedSubtree<S>>>, _>(id, |state, window| {
        let mut cache_key = SubtreeCacheKey::new(bounds, window, cx);
        if let Some(mut state) = state.flatten()
            && let Some(projected) = window.frame_records.projection(state.record)
            && projected.frame_id == window.rendered_frame.frame_id
            && state.stamp == stamp
            && !invalidated
            && !window.refreshing
            && state
                .accessed_entities
                .is_disjoint(&window.directly_notified)
            && !window
                .invalidator
                .any_pending(window.current_view(), &state.accessed_entities)
            && !window.deferred_draws_are_dirty(&projected.prepaint)
            && let Some(offset) = cache_key.offset_from(&state.cache_key)
            && window.can_shift_replay(
                &projected.prepaint,
                &projected.paint,
                offset,
                state.coverage,
            )
        {
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            {
                window.next_frame.cache_stats.hits += 1;
            }
            let start = window.prepaint_index();
            let prepaint = projected.prepaint.clone();
            window.frame_records.invalidate_projection(state.record);
            if !offset.logical.is_zero() {
                state.hitbox_shift = Some(HitboxShift {
                    delta: state
                        .hitbox_shift
                        .map_or(offset.logical, |old| old.delta + offset.logical),
                    mask: window.content_mask(),
                });
            }
            // The accessibility recording stays in the original frame's coordinates.
            let device_delta = state
                .shift
                .map_or(offset.device, |shift| shift.delta + offset.device);
            window.reuse_prepaint(
                prepaint,
                device_delta,
                PrepaintLink {
                    record: state.record,
                    shift: state.hitbox_shift,
                },
            );
            cx.entities
                .extend_accessed(state.accessed_entities.iter().copied());
            state.prepaint_start = start;
            state.prepaint_end = window.prepaint_index();
            cache_key.unmirrored_region_delta = state.cache_key.unmirrored_region_delta;
            state.cache_key = cache_key;
            state.offset = offset;
            state.coverage = state.coverage + offset.device;
            return (
                CachedPrepaint {
                    element: None,
                    state: Some(state),
                },
                None,
            );
        }

        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        {
            window.next_frame.cache_stats.misses += 1;
        }
        let start = window.prepaint_index();
        let record = window.frame_records.allocate();
        let a11y_start = window.a11y.prepaint_index();
        let parent = window.frame_records.enter_prepaint(record);
        let (element, accessed_entities) = cx.detect_accessed_entities(|cx| {
            let mut element = render(window, cx);
            element.layout_as_root(Size::<AvailableSpace>::from(bounds.size), window, cx);
            element.prepaint_at(bounds.origin, window, cx);
            element
        });
        window.finish_prepaint_record(record, parent, a11y_start);
        (
            CachedPrepaint {
                element: Some(element),
                state: Some(Box::new(CachedSubtree {
                    stamp,
                    record,
                    accessed_entities,
                    prepaint_start: start,
                    prepaint_end: window.prepaint_index(),
                    shift: None,
                    hitbox_shift: None,
                    cache_key,
                    offset: ReplayOffset::default(),
                    coverage: Bounds::default(),
                })),
            },
            None,
        )
    })
}

pub(crate) fn paint_cached<S: 'static>(
    id: &GlobalElementId,
    prepared: &mut CachedPrepaint<S>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_element_state::<Option<Box<CachedSubtree<S>>>, _>(id, |_, window| {
        // The same entity can appear twice under anonymous parents.
        let mut state = prepared.state.take().unwrap();
        let start = window.paint_index();
        let opacity = window.element_opacity();
        let region_delta = window.unmirrored_region_delta();

        // Hover and outer unmirrored regions are resolved at paint time. As
        // with cached views, a late change forces a fresh frame.
        if let Some(element) = &mut prepared.element {
            let parent = window.frame_records.enter(state.record);
            let outer = window.next_frame.scene.begin_replay_bounds();
            window.record_clipped_paint_bounds(state.cache_key.bounds);
            let ((), accessed_entities) = cx.detect_accessed_entities(|cx| {
                element.paint(window, cx);
            });
            state.coverage = window.next_frame.scene.end_replay_bounds(outer);
            window.frame_records.leave(parent);
            state.accessed_entities.extend(accessed_entities);
            state.cache_key.opacity = opacity;
            state.cache_key.unmirrored_region_delta = region_delta;
        } else {
            window.next_frame.scene.record_replay_bounds(state.coverage);
            let old_paint = window
                .frame_records
                .projection(state.record)
                .unwrap()
                .paint
                .clone();
            if !state.offset.device.is_zero() {
                let mask = window.replay_mask();
                state.shift = Some(PaintShift {
                    delta: state
                        .shift
                        .map_or(state.offset.device, |old| old.delta + state.offset.device),
                    mask: state.shift.map_or(mask, |old| {
                        crate::scene::shifted_mask(old.mask, state.offset.device, &mask)
                    }),
                });
            }
            let link = PaintLink {
                record: state.record,
                shift: state.shift,
                hitbox_shift: state.hitbox_shift,
            };
            window.reuse_paint(old_paint, state.offset, link, cx);
            window
                .frame_records
                .replay(link, &mut window.next_frame.scene);
        }

        let complete = state.cache_key.unmirrored_region_delta == region_delta;
        let projection = FrameProjection {
            frame_id: if complete {
                window.next_frame.frame_id
            } else {
                0
            },
            prepaint: state.prepaint_start.clone()..state.prepaint_end.clone(),
            paint: start..window.paint_index(),
        };
        window
            .frame_records
            .set_projection(state.record, projection);
        if !complete || state.cache_key.opacity.to_bits() != opacity.to_bits() {
            window.request_animation_frame();
        }
        ((), Some(state))
    });
}
