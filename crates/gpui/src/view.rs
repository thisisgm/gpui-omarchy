use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, AvailableSpace, Bounds, ContentMask, Context,
    Element, ElementId, Entity, EntityId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, PaintIndex, Pixels, PrepaintStateIndex, Render, RenderOnce, ScaledPixels, Size,
    Style, StyleRefinement, Styled, TextRenderingMode, TextStyle, WeakEntity, WindowAppearance,
    window::ReplayOffset,
};
use crate::{Empty, Window};
use anyhow::Result;
use gpui_util::collections::FxHashSet;
use refineable::Refineable;
use std::{
    any::{TypeId, type_name},
    fmt,
    ops::Range,
};

/// A dynamically-typed view handle that can be downcast to a specific `Entity<V>`.
///
/// This is the type-erased counterpart to [`ViewElement`]: it holds an entity plus
/// a function pointer to its render, and is itself a [`View`], so embedding it as an
/// element goes through the same [`ViewElement`] machinery as any other view.
#[derive(Clone, Debug)]
pub struct AnyView {
    entity: AnyEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(value: Entity<V>) -> Self {
        AnyView {
            entity: value.into_any(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl AnyView {
    /// Embed this view as a cached [`ViewElement`] laid out at `style`.
    ///
    /// See [`Entity::cached`] for the reuse and invalidation contract.
    pub fn cached(self, style: StyleRefinement) -> ViewElement<AnyView> {
        self.into_element().cached(style)
    }

    /// Convert this to a weak handle.
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render: self.render,
            view_type_name: self.view_type_name,
        }
    }

    /// Convert this to a [Entity] of a specific type.
    /// If this handle does not contain a view of the specified type, returns itself in an `Err` variant.
    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        match self.entity.downcast() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render: self.render,
                view_type_name: self.view_type_name,
            }),
        }
    }

    /// Gets the [TypeId] of the underlying view.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type
    }

    /// The [`EntityId`] of this view.
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

/// `AnyView` is the type-erased [`View`]: its `render` is a function pointer rather
/// than a concrete type, but it participates in the reactive graph exactly like any
/// other view via [`ViewElement`].
impl View for AnyView {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.entity.entity_id())
    }

    #[cfg(not(gpui_hot_reload))]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        (self.render)(&self, window, cx)
    }

    // The stored function pointer was captured from the original binary, so it must be looked up
    // in the jump table to reach the patched render.
    #[cfg(gpui_hot_reload)]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        subsecond::HotFn::current(self.render).call((&self, window, cx))
    }
}

impl<V: 'static + Render> IntoElement for Entity<V> {
    type Element = ViewElement<Entity<V>>;

    fn into_element(self) -> Self::Element {
        ViewElement::with_type_name(self, type_name::<V>())
    }

    #[inline(never)]
    fn into_any_element(self) -> AnyElement {
        self.into_element().into_any()
    }
}

impl IntoElement for AnyView {
    type Element = ViewElement<AnyView>;

    fn into_element(self) -> Self::Element {
        let view_type_name = self.view_type_name;
        ViewElement::with_type_name(self, view_type_name)
    }
}

/// A weak, dynamically-typed view handle.
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl AnyWeakView {
    /// Upgrade to a strong `AnyView` handle, if the view is still alive.
    pub fn upgrade(&self) -> Option<AnyView> {
        let entity = self.entity.upgrade()?;
        Some(AnyView {
            entity,
            render: self.render,
            view_type_name: self.view_type_name,
        })
    }
}

impl<V: 'static + Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(view: WeakEntity<V>) -> Self {
        AnyWeakView {
            entity: view.into(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl std::fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity_id", &self.entity.entity_id)
            .finish_non_exhaustive()
    }
}

mod any_view {
    use crate::{AnyElement, AnyView, App, IntoElement, Render, Window};

    pub(crate) fn render<V: 'static + Render>(
        view: &AnyView,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let view = view.clone().downcast::<V>().unwrap();
        // Record the view's Render type name so the accessibility debug dump can
        // attribute nodes to the view that produced them.
        #[cfg(any(test, debug_assertions, feature = "test-support", feature = "devtools"))]
        window
            .a11y
            .record_view_type_name(view.entity_id(), std::any::type_name::<V>());
        view.update(cx, |view, cx| view.render(window, cx).into_any_element())
    }
}

/// A renderable that participates in GPUI's reactive graph — the unifying model
/// behind [`Render`] and [`RenderOnce`].
///
/// When `entity_id()` returns `Some`, that id becomes the view's identity: it gets
/// a unique element-id space (so internal `use_state` / `.id(..)` never collide
/// across siblings) and `cx.notify()` on that entity re-renders only this view's
/// subtree. `None` behaves like a stateless component.
///
/// You rarely implement `View` directly. `Entity<T: Render>` and any `T: RenderOnce`
/// get a blanket impl below; implement it by hand only when a component needs both
/// parent-supplied props *and* a backing entity for identity.
pub trait View: 'static + Sized {
    /// This view's identity, if it has one. A view typically holds the backing
    /// entity as a field and returns its [`EntityId`] here.
    ///
    /// The id becomes this view's [`ElementId`], so two views keyed on the same
    /// entity must not be rendered at the same position in the element tree
    /// (e.g. as siblings under the same parent): their internal element state
    /// (`use_state`, scroll offsets, etc.) would silently collide. Nesting is
    /// fine — the id is scoped by the parent path.
    fn entity_id(&self) -> Option<EntityId>;

    /// Render this view into an element tree, consuming `self`.
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// A stateless component (`RenderOnce`) is a `View` with no identity.
impl<T: RenderOnce> View for T {
    fn entity_id(&self) -> Option<EntityId> {
        None
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self, window, cx)
    }
}

/// An entity that renders itself (`Render`) is a `View` keyed on its own id.
impl<T: Render> View for Entity<T> {
    fn entity_id(&self) -> Option<EntityId> {
        Some(Entity::entity_id(self))
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        #[cfg(any(test, debug_assertions, feature = "test-support", feature = "devtools"))]
        window
            .a11y
            .record_view_type_name(Entity::entity_id(&self), type_name::<T>());
        self.update(cx, |this, cx| {
            Render::render(this, window, cx).into_any_element()
        })
    }
}

impl<T: Render> Entity<T> {
    /// Embed this entity as a cached [`ViewElement`] laid out at `style`.
    ///
    /// Notifications to the view, its descendants, or entities read while drawing
    /// invalidate reuse. [`Window::refresh`] bypasses caching for the whole window.
    /// Moving a cached subtree can reuse it at whole device-pixel offsets if every
    /// element opts into [`Element::is_translation_safe`] and the recorded geometry
    /// can be translated safely under the viewport clip.
    ///
    /// A cached view requires a definite size from `style`. Use
    /// [`ViewElement::new`] or `.child(entity)` to measure the contents.
    #[track_caller]
    pub fn cached(self, style: StyleRefinement) -> ViewElement<Entity<T>> {
        ViewElement::with_type_name(self, type_name::<T>()).cached(style)
    }
}

/// The element type for [`View`] implementations. Wraps a `View` and hooks it
/// into layout, prepaint, and paint. Constructed via [`ViewElement::new`].
#[doc(hidden)]
pub struct ViewElement<V: View> {
    view: Option<V>,
    entity_id: Option<EntityId>,
    cached_style: Option<StyleRefinement>,
    #[cfg(feature = "profiler")]
    view_type_name: &'static str,
    #[cfg(debug_assertions)]
    source: &'static core::panic::Location<'static>,
}

impl<V: View> ViewElement<V> {
    /// Wrap a [`View`] as an element.
    #[track_caller]
    pub fn new(view: V) -> Self {
        Self::with_type_name(view, type_name::<V>())
    }

    /// Wraps a view whose draw time profiling attributes to `view_type_name`,
    /// such as an entity's type rather than [`Entity`]'s.
    #[track_caller]
    #[cfg_attr(not(feature = "profiler"), expect(unused_variables))]
    pub(crate) fn with_type_name(view: V, view_type_name: &'static str) -> Self {
        let entity_id = view.entity_id();
        ViewElement {
            entity_id,
            cached_style: None,
            #[cfg(feature = "profiler")]
            view_type_name,
            view: Some(view),
            #[cfg(debug_assertions)]
            source: core::panic::Location::caller(),
        }
    }

    /// Enable caching of this view's rendered subtree, laid out at `style`.
    /// The composer supplies the layout style because caching skips rendering
    /// the contents to measure them.
    ///
    /// Crate-private on purpose: caching is only sound for entity-backed views,
    /// where [`Context::notify`] is the contract that busts the cache. A stateless
    /// view has no such contract, so a frozen subtree could never be invalidated.
    /// Reach this through [`Entity::cached`] or [`AnyView::cached`], which are
    /// entity-backed by construction.
    pub(crate) fn cached(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(style);
        self
    }
}

struct CachedSubtree<S> {
    stamp: S,
    // Both ranges belong to the frame that completed paint.
    frame_id: u64,
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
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

#[cfg(not(gpui_hot_reload))]
#[inline]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    view.render(window, cx).into_any_element()
}

/// Every view and component render passes through this hot-patchable boundary, so the
/// patched code for that render and everything it calls runs on the next frame.
#[cfg(gpui_hot_reload)]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    #[inline(never)]
    fn render_view_impl<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
        view.render(window, cx).into_any_element()
    }

    subsecond::HotFn::current(render_view_impl::<V>).call((view, window, cx))
}

impl<V: View> Element for ViewElement<V> {
    type RequestLayoutState = Option<AnyElement>;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        self.entity_id.map(ElementId::View)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        return Some(self.source);

        #[cfg(not(debug_assertions))]
        return None;
    }

    fn is_translation_safe(&self) -> bool {
        true
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path: create a reactive boundary.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let view = &mut self.view;
            let layout = request_layout_view(
                entity_id,
                self.cached_style.as_ref(),
                window,
                cx,
                &mut |window, cx| render_view(view.take().unwrap(), window, cx),
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::RequestLayout,
            );
            layout
        } else {
            // Stateless path: isolate subtree via type name (no entity identity).
            request_layout_component(type_name::<V>(), window, cx, &mut |window, cx| {
                render_view(self.view.take().unwrap(), window, cx)
            })
        }
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let prepainted = prepaint_view(
                entity_id,
                global_id,
                bounds,
                element,
                window,
                cx,
                &mut |window, cx| render_view(self.view.take().unwrap(), window, cx),
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Prepaint,
            );
            prepainted
        } else {
            // Stateless path: just prepaint the element.
            prepaint_component(type_name::<V>(), element, window, cx)
        }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            paint_view(
                entity_id,
                self.cached_style.is_some(),
                global_id,
                element,
                window,
                cx,
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Paint,
            );
        } else {
            // Stateless path: just paint the element.
            paint_component(std::any::type_name::<V>(), element, window, cx);
        }
    }
}

/// A view that renders nothing
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[inline(never)]
fn request_layout_view(
    entity_id: EntityId,
    cached_style: Option<&StyleRefinement>,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<AnyElement>) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        match cached_style {
            Some(style) if !caching_disabled => (request_cache_layout(style, window, cx), None),
            _ => {
                let mut element = render(window, cx);
                let layout_id = element.request_layout(window, cx);
                (layout_id, Some(element))
            }
        }
    })
}

#[inline(never)]
fn request_layout_component(
    name: &'static str,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<AnyElement>) {
    window.with_id(ElementId::from(name), |window| {
        let mut element = render(window, cx);
        let layout_id = element.request_layout(window, cx);
        (layout_id, Some(element))
    })
}

#[inline(never)]
fn prepaint_view(
    entity_id: EntityId,
    global_id: Option<&GlobalElementId>,
    bounds: Bounds<Pixels>,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> Option<AnyElement> {
    window.set_view_id(entity_id);
    window.with_rendered_view(entity_id, |window| {
        if let Some(mut element) = element.take() {
            element.prepaint(window, cx);
            return Some(element);
        }

        let invalidated = window.dirty_views.contains(&entity_id);
        prepaint_cached(
            global_id.unwrap(),
            bounds,
            (),
            invalidated,
            window,
            cx,
            render,
        )
    })
}

fn request_cache_layout(style: &StyleRefinement, window: &mut Window, cx: &mut App) -> LayoutId {
    let mut root_style = Style::default();
    root_style.refine(style);
    window.request_layout(root_style, None, cx)
}

fn prepaint_cached<S: PartialEq + 'static>(
    id: &GlobalElementId,
    bounds: Bounds<Pixels>,
    stamp: S,
    invalidated: bool,
    window: &mut Window,
    cx: &mut App,
    render: impl FnOnce(&mut Window, &mut App) -> AnyElement,
) -> Option<AnyElement> {
    window.with_element_state::<CachedSubtree<S>, _>(id, |state, window| {
        let mut cache_key = SubtreeCacheKey::new(bounds, window, cx);
        if let Some(mut state) = state
            && state.frame_id != 0
            && state.frame_id == window.rendered_frame.frame_id
            && state.stamp == stamp
            && !invalidated
            && !window.refreshing
            && state
                .accessed_entities
                .is_disjoint(&window.directly_notified)
            && !window
                .invalidator
                .any_pending(window.current_view(), &state.accessed_entities)
            && !window.deferred_draws_are_dirty(&state.prepaint_range)
            && let Some(offset) = cache_key.offset_from(&state.cache_key)
            && window.can_shift_replay(
                &state.prepaint_range,
                &state.paint_range,
                offset,
                state.coverage,
            )
        {
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            {
                window.next_frame.cache_stats.hits += 1;
            }
            let start = window.prepaint_index();
            window.reuse_prepaint(state.prepaint_range.clone(), offset);
            cx.entities
                .extend_accessed(state.accessed_entities.iter().copied());
            state.prepaint_range = start..window.prepaint_index();
            state.frame_id = 0;
            cache_key.unmirrored_region_delta = state.cache_key.unmirrored_region_delta;
            state.cache_key = cache_key;
            state.offset = offset;
            state.coverage = state.coverage + offset.device;
            return (None, state);
        }

        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        {
            window.next_frame.cache_stats.misses += 1;
        }
        let start = window.prepaint_index();
        let (element, accessed_entities) = cx.detect_accessed_entities(|cx| {
            let mut element = render(window, cx);
            element.layout_as_root(Size::<AvailableSpace>::from(bounds.size), window, cx);
            element.prepaint_at(bounds.origin, window, cx);
            element
        });
        (
            Some(element),
            CachedSubtree {
                stamp,
                frame_id: 0,
                accessed_entities,
                prepaint_range: start..window.prepaint_index(),
                paint_range: PaintIndex::default()..PaintIndex::default(),
                cache_key,
                offset: ReplayOffset::default(),
                coverage: Bounds::default(),
            },
        )
    })
}

#[inline(never)]
fn prepaint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    window.with_id(ElementId::from(name), |window| {
        element.as_mut().unwrap().prepaint(window, cx);
    });
    Some(element.take().unwrap())
}

#[inline(never)]
fn paint_view(
    entity_id: EntityId,
    cached: bool,
    global_id: Option<&GlobalElementId>,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        if cached && !caching_disabled {
            paint_cached::<()>(global_id.unwrap(), element, window, cx);
        } else {
            element.as_mut().unwrap().paint(window, cx);
        }
    });
}

fn paint_cached<S: 'static>(
    id: &GlobalElementId,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_element_state::<CachedSubtree<S>, _>(id, |state, window| {
        let mut state = state.unwrap();
        let start = window.paint_index();
        let opacity = window.element_opacity();
        let region_delta = window.unmirrored_region_delta();

        // Hover and outer unmirrored regions are resolved at paint time. As
        // with cached views, a late change forces a fresh frame.
        if let Some(element) = element {
            let outer = window.next_frame.scene.begin_replay_bounds();
            window.record_clipped_paint_bounds(state.cache_key.bounds);
            let ((), accessed_entities) = cx.detect_accessed_entities(|cx| {
                element.paint(window, cx);
            });
            state.coverage = window.next_frame.scene.end_replay_bounds(outer);
            state.accessed_entities.extend(accessed_entities);
            state.cache_key.opacity = opacity;
            state.cache_key.unmirrored_region_delta = region_delta;
        } else {
            window.next_frame.scene.record_replay_bounds(state.coverage);
            window.reuse_paint(state.paint_range.clone(), state.offset, cx);
        }

        state.paint_range = start..window.paint_index();
        if state.cache_key.unmirrored_region_delta == region_delta {
            state.frame_id = window.next_frame.frame_id;
        }
        if state.frame_id == 0 || state.cache_key.opacity.to_bits() != opacity.to_bits() {
            window.request_animation_frame();
        }
        ((), state)
    });
}

/// Caches a subtree under a stable element ID and stamp.
///
/// Notifications to [`Window::current_view`] inside the subtree and to entities
/// read while drawing it invalidate the memo. Moving it follows the same
/// translation rules as [`Entity::cached`].
///
/// The closure runs only when the subtree must be built. Give the memo a layout
/// size with [`Styled`] or let its parent stretch it. Like [`Entity::cached`],
/// its outer box is laid out without measuring the subtree.
///
/// Include every captured input that affects rendering or handlers in the stamp.
/// Use a stable ID unique among siblings. State lasts only while the subtree
/// appears in consecutive frames.
#[track_caller]
pub fn memo<S, F, E>(id: impl Into<ElementId>, stamp: S, build: F) -> Memo<S, F>
where
    S: PartialEq + 'static,
    F: FnOnce(&mut Window, &mut App) -> E + 'static,
    E: IntoElement,
{
    Memo {
        id: id.into(),
        stamp: Some(stamp),
        style: StyleRefinement::default(),
        build: Some(build),
        location: core::panic::Location::caller(),
    }
}

/// A cached element created by [`memo`], with its own notification identity.
pub struct Memo<S, F> {
    id: ElementId,
    stamp: Option<S>,
    style: StyleRefinement,
    build: Option<F>,
    location: &'static core::panic::Location<'static>,
}

struct MemoNotifier;

impl<S, F> Styled for Memo<S, F> {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl<S, F, E> Element for Memo<S, F>
where
    S: PartialEq + 'static,
    F: FnOnce(&mut Window, &mut App) -> E + 'static,
    E: IntoElement,
{
    type RequestLayoutState = (EntityId, Option<AnyElement>);
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        Some(self.location)
    }

    fn is_translation_safe(&self) -> bool {
        true
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        use crate::AppContext as _;

        let view = window.with_element_state(id.unwrap(), |state, _| {
            let notifier = state.unwrap_or_else(|| cx.new(|_| MemoNotifier));
            // Register this identity even when the entire memo is replayed.
            notifier.read(cx);
            (notifier.entity_id(), notifier)
        });

        if window.is_inspector_picking(cx) {
            window.with_rendered_view(view, |window| {
                let mut element = self.build.take().unwrap()(window, cx).into_any_element();
                (element.request_layout(window, cx), (view, Some(element)))
            })
        } else {
            (request_cache_layout(&self.style, window, cx), (view, None))
        }
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (view, element): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = *view;
        window.set_view_id(view);
        #[cfg(any(test, debug_assertions, feature = "test-support", feature = "devtools"))]
        window.a11y.record_view_type_name(view, "Memo");
        window.with_rendered_view(view, |window| {
            if let Some(mut element) = element.take() {
                element.prepaint(window, cx);
                return Some(element);
            }
            let build = self.build.take().unwrap();
            prepaint_cached(
                id.unwrap(),
                bounds,
                self.stamp.take().unwrap(),
                window.dirty_views.contains(&view),
                window,
                cx,
                |window, cx| build(window, cx).into_any_element(),
            )
        })
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (view, _): &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_rendered_view(*view, |window| {
            if window.is_inspector_picking(cx) {
                element.as_mut().unwrap().paint(window, cx);
            } else {
                paint_cached::<S>(id.unwrap(), element, window, cx);
            }
        });
    }
}

#[inline(never)]
fn paint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_id(ElementId::Name(name.into()), |window| {
        element.as_mut().unwrap().paint(window, cx);
    });
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::{
        AppContext, FocusHandle, HitboxBehavior, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _, TestAppContext, WindowControlArea, canvas, div, fill,
        point, px, size, white,
    };
    use accesskit::{Action, ActionRequest, NodeId, Role, TreeId};
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    struct CacheLeaf {
        calls: Rc<Cell<(usize, usize)>>,
    }

    impl Render for CacheLeaf {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (renders, paints) = self.calls.get();
            self.calls.set((renders + 1, paints));
            let calls = self.calls.clone();
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let (renders, paints) = calls.get();
                    calls.set((renders, paints + 1));
                    window.with_global_id("leaf-paint".into(), |id, window| {
                        window.with_element_state::<(), _>(id, |_, _| ((), ()));
                    });
                    window.insert_window_control_hitbox(WindowControlArea::Drag, hitbox);
                    window.paint_quad(fill(bounds, white()));
                },
            )
            .size(px(32.))
        }
    }

    struct CacheParent {
        child: Entity<CacheLeaf>,
        renders: usize,
    }

    impl Render for CacheParent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            self.child
                .clone()
                .cached(StyleRefinement::default().size(px(32.)))
        }
    }

    struct CacheRoot {
        parent: Entity<CacheParent>,
        cached_parent: bool,
        show_sibling: bool,
        mirror_after_child: Option<bool>,
        mouse_x: Option<Rc<Cell<Option<Pixels>>>>,
    }

    fn paint_only_states(name: &'static str, count: usize) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                for index in 0..count {
                    window.with_global_id((name, index).into(), |id, window| {
                        window.with_element_state::<(), _>(id, |_, _| ((), ()));
                    });
                }
            },
        )
        .absolute()
    }

    impl Render for CacheRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let parent = if self.cached_parent {
                self.parent
                    .clone()
                    .cached(StyleRefinement::default().size(px(32.)))
                    .into_any_element()
            } else {
                self.parent.clone().into_any_element()
            };

            div()
                .children(self.show_sibling.then(|| paint_only_states("sibling", 50)))
                .child(parent)
                // Keep frame 2 at 53 state accesses, below the child's old paint start of 54.
                .child(paint_only_states("tail", 48))
                .children(self.mirror_after_child.map(|mirrored| {
                    canvas(
                        move |_, window, _| window.set_layout_mirrored(mirrored),
                        |_, (), _, _| (),
                    )
                    .absolute()
                }))
                .children(self.mouse_x.clone().map(|probe| {
                    canvas(
                        |_, _, _| (),
                        move |_, (), window, _| {
                            window.on_mouse_event(
                                move |event: &crate::MouseMoveEvent, phase, _, _| {
                                    if phase == crate::DispatchPhase::Bubble {
                                        probe.set(Some(event.position.x));
                                    }
                                },
                            );
                        },
                    )
                    .absolute()
                }))
        }
    }

    fn cache_window(
        cx: &mut TestAppContext,
        cached_parent: bool,
        show_sibling: bool,
    ) -> (crate::WindowHandle<CacheRoot>, Rc<Cell<(usize, usize)>>) {
        let calls = Rc::new(Cell::new((0, 0)));
        let window = cx.add_window(|_, cx| {
            let child = cx.new(|_| CacheLeaf {
                calls: calls.clone(),
            });
            CacheRoot {
                parent: cx.new(|_| CacheParent { child, renders: 0 }),
                cached_parent,
                show_sibling,
                mirror_after_child: None,
                mouse_x: None,
            }
        });
        (window, calls)
    }

    fn draw_cache_frame(cx: &mut TestAppContext, window: crate::WindowHandle<CacheRoot>) -> usize {
        cx.update_window(window.into(), |root, window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(window.rendered_frame.scene.quads.len(), 1);
            let root = root.downcast::<CacheRoot>().unwrap();
            root.read(cx).parent.read(cx).renders
        })
        .unwrap()
    }

    #[gpui::test]
    fn cached_view_rebuilds_after_parent_skips_child(cx: &mut TestAppContext) {
        let (window, calls) = cache_window(cx, true, true);
        assert_eq!(calls.get(), (1, 1));

        // The parent replays the child in a shorter paint-state vector.
        window
            .update(cx, |root, _, _| root.show_sibling = false)
            .unwrap();
        assert_eq!(draw_cache_frame(cx, window), 1);
        assert_eq!(calls.get(), (1, 1));

        // The uncached parent now visits the child with the same bounds.
        window
            .update(cx, |root, _, _| root.cached_parent = false)
            .unwrap();
        assert_eq!(draw_cache_frame(cx, window), 2);
        assert_eq!(calls.get(), (2, 2));
    }

    #[gpui::test]
    fn cached_view_reuses_consecutive_paint(cx: &mut TestAppContext) {
        let (window, calls) = cache_window(cx, false, false);
        assert_eq!(calls.get(), (1, 1));

        for parent_renders in 2..=3 {
            assert_eq!(draw_cache_frame(cx, window), parent_renders);
            assert_eq!(calls.get(), (1, 1));
        }
    }

    #[gpui::test]
    fn cached_view_replays_window_control_hitboxes(cx: &mut TestAppContext) {
        let (window, calls) = cache_window(cx, false, false);
        cx.update_window(window.into(), |_, window, cx| {
            for _ in 0..2 {
                window.draw(cx).clear(cx);
                let frame = &window.rendered_frame;
                let [(area, hitbox)] = frame.pointer.window_control_hitboxes.as_slice() else {
                    panic!("expected one window control");
                };
                assert_eq!(*area, WindowControlArea::Drag);
                assert!(
                    frame
                        .hit_test(point(px(1.), px(1.)))
                        .ids
                        .contains(&hitbox.id)
                );
            }
            assert_eq!(calls.get(), (1, 1), "the leaf reused its paint");
        })
        .unwrap();
    }

    #[gpui::test]
    fn cached_view_rebuilds_after_a_late_mirroring_toggle(cx: &mut TestAppContext) {
        use crate::{Modifiers, MouseMoveEvent};

        let (window, calls) = cache_window(cx, false, false);
        let seen_x = Rc::new(Cell::new(None));
        window
            .update(cx, |root, _, _| root.mouse_x = Some(seen_x.clone()))
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.set_layout_mirrored(true);
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (2, 2));
        })
        .unwrap();
        let width = cx
            .update_window(window.into(), |_, window, _| window.viewport_size().width)
            .unwrap();
        for (target, expected_before, expected_after, expected_calls) in [
            (false, px(10.), width - px(10.), (3, 3)),
            (true, width - px(10.), px(10.), (4, 4)),
        ] {
            window
                .update(cx, |root, _, _| {
                    root.mirror_after_child = Some(target);
                })
                .unwrap();
            cx.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                assert_eq!(window.rendered_frame.pointer.mirror_input.enabled, !target);
                let _ = window.dispatch_event(
                    crate::PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(width - px(10.), px(10.)),
                        pressed_button: None,
                        modifiers: Modifiers::none(),
                    }),
                    cx,
                );
                assert_eq!(seen_x.take(), Some(expected_before));

                window.draw(cx).clear(cx);
                assert_eq!(window.rendered_frame.pointer.mirror_input.enabled, target);
                assert_eq!(calls.get(), expected_calls);
                let _ = window.dispatch_event(
                    crate::PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(width - px(10.), px(10.)),
                        pressed_button: None,
                        modifiers: Modifiers::none(),
                    }),
                    cx,
                );
                assert_eq!(seen_x.take(), Some(expected_after));

                window.draw(cx).clear(cx);
                assert_eq!(calls.get(), expected_calls, "the new mode is cacheable");
            })
            .unwrap();
        }
    }

    #[gpui::test]
    fn root_layout_mirroring_applies_immediately_while_stateless_prepaint_defers(
        cx: &mut TestAppContext,
    ) {
        struct MirrorProbeRoot {
            in_render: Option<bool>,
            in_prepaint: Option<bool>,
            seen: Rc<Cell<(bool, bool)>>,
        }

        impl Render for MirrorProbeRoot {
            fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                if let Some(mirrored) = self.in_render {
                    window.set_layout_mirrored(mirrored);
                    assert_eq!(window.layout_mirrored(), mirrored);
                }
                let in_prepaint = self.in_prepaint;
                let seen = self.seen.clone();
                canvas(
                    move |_, window, _| {
                        let before = window.layout_mirrored();
                        if let Some(mirrored) = in_prepaint {
                            window.set_layout_mirrored(mirrored);
                        }
                        before
                    },
                    move |_, before, window, _| seen.set((before, window.layout_mirrored())),
                )
                .size_full()
            }
        }

        let seen = Rc::new(Cell::new((false, false)));
        let window = cx.add_window(|_, _| MirrorProbeRoot {
            in_render: Some(true),
            in_prepaint: None,
            seen: seen.clone(),
        });
        assert_eq!(
            seen.get(),
            (true, true),
            "first frame must paint mirrored without a one-frame delay"
        );
        cx.update_window(window.into(), |_, window, _| {
            assert!(window.rendered_frame.pointer.mirror_input.enabled);
        })
        .unwrap();

        window
            .update(cx, |root, _, _| {
                root.in_render = None;
                root.in_prepaint = Some(false);
            })
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(seen.get(), (true, true), "prepaint cannot flip mid-frame");
            assert!(window.rendered_frame.pointer.mirror_input.enabled);

            window.draw(cx).clear(cx);
            assert_eq!(
                seen.get(),
                (false, false),
                "deferred mode applies next draw"
            );
            assert!(!window.rendered_frame.pointer.mirror_input.enabled);
        })
        .unwrap();
    }

    #[gpui::test]
    fn immediate_mirror_setter_clears_superseded_deferred_request(cx: &mut TestAppContext) {
        use crate::{Modifiers, MouseMoveEvent};

        struct OneShotDeferredMirrorRoot {
            prepaint_request: Rc<Cell<Option<bool>>>,
            mouse_x: Rc<Cell<Option<Pixels>>>,
        }

        impl Render for OneShotDeferredMirrorRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let prepaint_request = self.prepaint_request.clone();
                let mouse_x = self.mouse_x.clone();
                canvas(
                    move |_, window, _| {
                        if let Some(mirrored) = prepaint_request.take() {
                            window.set_layout_mirrored(mirrored);
                        }
                    },
                    move |_, (), window, _| {
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, _| {
                            if phase == crate::DispatchPhase::Bubble {
                                mouse_x.set(Some(event.position.x));
                            }
                        });
                    },
                )
                .size_full()
            }
        }

        let prepaint_request = Rc::new(Cell::new(None));
        let mouse_x = Rc::new(Cell::new(None));
        let window = cx.add_window(|_, _| OneShotDeferredMirrorRoot {
            prepaint_request: prepaint_request.clone(),
            mouse_x: mouse_x.clone(),
        });
        cx.update_window(window.into(), |_, window, cx| {
            let width = window.viewport_size().width;
            for (active, deferred, expected_x) in
                [(false, true, width - px(10.)), (true, false, px(10.))]
            {
                window.set_layout_mirrored(active);
                window.draw(cx).clear(cx);
                assert_eq!(window.rendered_frame.pointer.mirror_input.enabled, active);

                prepaint_request.set(Some(deferred));
                window.draw(cx).clear(cx);
                assert_eq!(window.rendered_frame.pointer.mirror_input.enabled, active);

                // Cancel the queued deferred toggle between draws.
                window.set_layout_mirrored(active);
                window.draw(cx).clear(cx);
                assert_eq!(
                    window.rendered_frame.pointer.mirror_input.enabled, active,
                    "stale deferred toggle must not override newer setter"
                );
                let _ = window.dispatch_event(
                    crate::PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(width - px(10.), px(10.)),
                        pressed_button: None,
                        modifiers: Modifiers::none(),
                    }),
                    cx,
                );
                assert_eq!(mouse_x.take(), Some(expected_x));
            }
        })
        .unwrap();
    }

    #[gpui::test]
    fn cached_view_rebuilds_when_unmirrored_region_shifts(cx: &mut TestAppContext) {
        struct UnmirroredHost {
            child: Entity<CacheLeaf>,
            region_x: Pixels,
        }

        impl Render for UnmirroredHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let child = self.child.clone();
                let region_x = self.region_x;
                div().relative().size_full().child(
                    canvas(
                        move |bounds, window, cx| {
                            let mut el = child
                                .cached(StyleRefinement::default().size(px(40.)))
                                .into_any_element();
                            el.prepaint_as_root(
                                point(px(100.), px(20.)),
                                size(px(40.), px(40.)).into(),
                                window,
                                cx,
                            );
                            (bounds, el)
                        },
                        move |_, (_, mut el), window, cx| {
                            let region =
                                Bounds::new(point(region_x, px(0.)), size(px(200.), px(100.)));
                            window.with_unmirrored(region, |window| el.paint(window, cx));
                        },
                    )
                    .size_full(),
                )
            }
        }

        let calls = Rc::new(Cell::new((0, 0)));
        let window = cx.add_window(|_, cx| UnmirroredHost {
            child: cx.new(|_| CacheLeaf {
                calls: calls.clone(),
            }),
            region_x: px(40.),
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.set_layout_mirrored(true);
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (2, 2));
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (2, 2), "unchanged region reuses cache");
        })
        .unwrap();
        window
            .update(cx, |root, _, _| root.region_x = px(80.))
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (2, 2), "delta shift detected during paint");
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (3, 3), "shifted region forces rebuild");
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (3, 3), "new region delta caches again");
        })
        .unwrap();
    }

    struct RollbackRoot {
        child: Entity<CacheLeaf>,
        retry_prepaint: bool,
    }

    impl Render for RollbackRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let child = self.child.clone();
            let retry_prepaint = self.retry_prepaint;
            canvas(
                move |bounds, window, cx| {
                    let cached_child = || {
                        child
                            .clone()
                            .cached(StyleRefinement::default().size(px(32.)))
                            .into_any_element()
                    };
                    if retry_prepaint {
                        let calls = child.read(cx).calls.clone();
                        let before = calls.get();
                        let discarded = window.transact(|window| {
                            cached_child().prepaint_as_root(
                                bounds.origin,
                                bounds.size.into(),
                                window,
                                cx,
                            );
                            Err::<(), _>(())
                        });
                        assert_eq!(discarded, Err(()));
                        assert_eq!(calls.get(), before, "first prepaint hits the cache");
                    }

                    let mut element = cached_child();
                    element.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                    element
                },
                |_, mut element, window, cx| element.paint(window, cx),
            )
            .size(px(32.))
        }
    }

    #[gpui::test]
    fn cached_view_rebuilds_after_prepaint_rollback(cx: &mut TestAppContext) {
        let calls = Rc::new(Cell::new((0, 0)));
        let window = cx.add_window(|_, cx| RollbackRoot {
            child: cx.new(|_| CacheLeaf {
                calls: calls.clone(),
            }),
            retry_prepaint: false,
        });
        assert_eq!(calls.get(), (1, 1));

        window
            .update(cx, |root, _, _| root.retry_prepaint = true)
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(calls.get(), (2, 2));
            assert_eq!(window.rendered_frame.scene.quads.len(), 1);
        })
        .unwrap();
    }

    #[derive(Clone)]
    enum RedrawOnClick {
        KeepMounted,
        Unmount(Rc<Cell<bool>>),
    }

    struct CachedButton {
        focus: FocusHandle,
        clicks: Rc<Cell<usize>>,
        renders: Rc<Cell<usize>>,
        redraw: Option<RedrawOnClick>,
    }

    impl Render for CachedButton {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let clicks = self.clicks.clone();
            let redraw = self.redraw.clone();
            div()
                .size_full()
                .id("cached-a11y-button")
                .role(Role::Button)
                .aria_label("Cached Action")
                .track_focus(&self.focus)
                .on_a11y_action(Action::Click, move |_, window, cx| {
                    clicks.set(clicks.get() + 1);
                    if clicks.get() == 1
                        && let Some(redraw) = &redraw
                    {
                        if let RedrawOnClick::Unmount(show) = redraw {
                            show.set(false);
                        }
                        window.draw(cx).clear(cx);
                    }
                })
        }
    }

    struct A11yGroup(Entity<CachedButton>);

    impl Render for A11yGroup {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("cached-a11y-group")
                .role(Role::Group)
                .size_full()
                .child(
                    self.0
                        .clone()
                        .cached(StyleRefinement::default().size_full()),
                )
        }
    }

    struct ParentView {
        group: Entity<A11yGroup>,
        focus: FocusHandle,
        show: Rc<Cell<bool>>,
        x: Rc<Cell<Pixels>>,
    }

    impl Render for ParentView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let style = div()
                .absolute()
                .left(self.x.get())
                .top(px(20.))
                .w(px(64.))
                .h(px(32.))
                .style()
                .clone();
            div()
                .relative()
                .size_full()
                .id("a11y-host")
                .role(Role::Group)
                .children(self.show.get().then(|| self.group.clone().cached(style)))
        }
    }

    fn click_button(node: NodeId, window: &mut Window, cx: &mut App) {
        window.handle_a11y_action(
            ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: node,
                data: None,
            },
            cx,
        );
    }

    #[gpui::test]
    fn cached_view_replays_accessibility_and_actions(cx: &mut TestAppContext) {
        for mirrored in [false, true] {
            let clicks = Rc::new(Cell::new(0));
            let renders = Rc::new(Cell::new(0));
            let x = Rc::new(Cell::new(px(20.)));
            let show = Rc::new(Cell::new(true));
            let handle = cx.add_window(|_, cx| {
                let focus = cx.focus_handle();
                let button = cx.new(|_| CachedButton {
                    focus: focus.clone(),
                    clicks: clicks.clone(),
                    renders: renders.clone(),
                    redraw: None,
                });
                ParentView {
                    group: cx.new(|_| A11yGroup(button)),
                    focus,
                    show: show.clone(),
                    x: x.clone(),
                }
            });
            let native = cx.test_window(handle.into());
            let button = cx
                .update_window(handle.into(), |root, window, cx| {
                    let focus = root
                        .downcast::<ParentView>()
                        .unwrap()
                        .read(cx)
                        .focus
                        .clone();
                    window.set_layout_mirrored(mirrored);
                    focus.focus(window, cx);
                    window.a11y.set_active_for_test(true);
                    window.draw(cx).clear(cx);

                    let full = window.last_a11y_update().unwrap().tree.clone();
                    let button = full.focus;
                    let node = &full.nodes.iter().find(|(id, _)| *id == button).unwrap().1;
                    assert_eq!(node.role(), Role::Button);
                    assert_eq!(node.label(), Some("Cached Action"));
                    let before = renders.get();
                    let updates = native.a11y_tree_updates();
                    window.draw(cx).clear(cx);
                    assert!(window.frame_cache_stats().hits > 0);
                    assert_eq!(renders.get(), before);
                    assert_eq!(native.a11y_tree_updates(), updates);
                    let replayed = window.last_a11y_update().unwrap();
                    assert_eq!(replayed.tree.nodes, full.nodes);
                    assert_eq!(replayed.tree.focus, button);
                    assert_eq!(
                        replayed.node_info(button).unwrap().element_id,
                        Some("Name(\"cached-a11y-button\")".into())
                    );
                    click_button(button, window, cx);
                    button
                })
                .unwrap();
            assert_eq!(clicks.get(), 1);

            cx.update_window(handle.into(), |_, window, cx| {
                let origin = window.a11y.node_bounds[&button].origin;
                x.set(x.get() + px(80.));
                let before = renders.get();
                window.draw(cx).clear(cx);
                assert_eq!(renders.get(), before);
                assert!(window.frame_cache_stats().hits > 0);
                let new_x = origin.x + if mirrored { px(-80.) } else { px(80.) };
                assert_eq!(window.a11y.node_bounds[&button].origin.x, new_x);
                let translated = window.last_a11y_update().unwrap().tree.clone();

                window.refresh();
                window.draw(cx).clear(cx);
                let fresh = window.last_a11y_update().unwrap().tree;
                assert_eq!(fresh.nodes, translated.nodes);
                assert_eq!(fresh.focus, translated.focus);

                window.blur(cx);
                window.draw(cx).clear(cx);
                assert_ne!(window.last_a11y_update().unwrap().tree.focus, button);
                window.handle_a11y_action(
                    ActionRequest {
                        action: Action::Focus,
                        target_tree: TreeId::ROOT,
                        target_node: button,
                        data: None,
                    },
                    cx,
                );
                window.draw(cx).clear(cx);
                assert_eq!(window.last_a11y_update().unwrap().tree.focus, button);

                show.set(false);
                window.draw(cx).clear(cx);
                let tree = window.last_a11y_update().unwrap().tree;
                assert!(
                    tree.nodes
                        .iter()
                        .all(|(id, node)| *id != button && !node.children().contains(&button))
                );
                assert!(!window.a11y.node_bounds.contains_key(&button));
                click_button(button, window, cx);
            })
            .unwrap();
            assert_eq!(clicks.get(), 1);
        }
    }

    struct MemoRoot {
        builds: Rc<Cell<usize>>,
        action: Rc<Cell<u32>>,
        x: Rc<Cell<Pixels>>,
        stamp: Rc<Cell<u32>>,
        visible: Rc<Cell<bool>>,
    }

    impl Render for MemoRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let builds = self.builds.clone();
            let action = self.action.clone();
            let stamp = self.stamp.get();
            let x = self.x.get();
            div().size_full().children(self.visible.get().then(|| {
                canvas(
                    move |_, window, cx| {
                        let mut subtree = memo("memo", stamp, move |_, _| {
                            builds.set(builds.get() + 1);
                            div()
                                .size_full()
                                .id("memo-button")
                                .bg(if stamp == 0 { white() } else { crate::black() })
                                .role(Role::Button)
                                .aria_label(format!("Memo {stamp}"))
                                .on_a11y_action(Action::Click, move |_, _, _| action.set(stamp))
                                .on_mouse_down(crate::MouseButton::Left, |_, _, _| {})
                        })
                        .size(px(40.))
                        .into_any_element();
                        subtree.layout_as_root(size(px(40.), px(40.)).into(), window, cx);
                        window.with_element_offset(point(x, px(24.)), |window| {
                            subtree.prepaint(window, cx);
                        });
                        subtree
                    },
                    |_, mut subtree, window, cx| subtree.paint(window, cx),
                )
                .size_full()
            }))
        }
    }

    #[gpui::test]
    fn memo_replays_and_evicts_subtree_state(cx: &mut TestAppContext) {
        let builds = Rc::new(Cell::new(0));
        let action = Rc::new(Cell::new(u32::MAX));
        let x = Rc::new(Cell::new(px(16.)));
        let stamp = Rc::new(Cell::new(0));
        let visible = Rc::new(Cell::new(true));
        let handle = cx.add_window(|_, _| MemoRoot {
            builds: builds.clone(),
            action: action.clone(),
            x: x.clone(),
            stamp: stamp.clone(),
            visible: visible.clone(),
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.draw(cx).clear(cx);
            let a = point(px(24.), px(32.));
            let b = point(px(100.), px(32.));
            let hitboxes = |window: &Window, at| window.rendered_frame.hit_test(at).ids;
            let initial_hit = hitboxes(window, a)[0];
            let initial_builds = builds.get();
            assert_eq!(
                window.rendered_frame.scene.quads[0].background,
                white().into()
            );

            window.draw(cx).clear(cx);
            assert_eq!(window.frame_cache_stats().hits, 1);
            x.set(x.get() + px(76.));
            window.draw(cx).clear(cx);
            assert_eq!(window.frame_cache_stats().hits, 1);
            assert_eq!(builds.get(), initial_builds);
            assert!(hitboxes(window, a).is_empty());
            assert_eq!(hitboxes(window, b).as_slice(), &[initial_hit]);

            x.set(x.get() + px(0.5) / window.scale_factor());
            window.draw(cx).clear(cx);
            assert_eq!(window.frame_cache_stats().misses, 1);
            assert_eq!(builds.get(), initial_builds + 1);

            stamp.set(1);
            window.draw(cx).clear(cx);
            assert_eq!(window.frame_cache_stats().misses, 1);
            assert_eq!(builds.get(), initial_builds + 2);
            assert_eq!(
                window.rendered_frame.scene.quads[0].background,
                crate::black().into()
            );
            let tree = window.last_a11y_update().unwrap().tree;
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button)
                .unwrap();
            assert_eq!(node.label(), Some("Memo 1"));
            let id = *id;
            click_button(id, window, cx);
            assert_eq!(action.get(), 1);

            visible.set(false);
            window.draw(cx).clear(cx);
            for frame in [&window.rendered_frame, &window.next_frame] {
                assert!(
                    !frame
                        .element_states
                        .keys()
                        .any(|(_, ty)| *ty == TypeId::of::<CachedSubtree<u32>>()
                            || *ty == TypeId::of::<Entity<MemoNotifier>>())
                );
            }
            assert!(hitboxes(window, b).is_empty());
            action.set(u32::MAX);
            click_button(id, window, cx);
            assert_eq!(action.get(), u32::MAX);

            visible.set(true);
            window.draw(cx).clear(cx);
            assert_eq!(builds.get(), initial_builds + 3);
        })
        .unwrap();
    }

    struct InputMemoRoot {
        sibling_builds: Rc<Cell<usize>>,
    }

    impl Render for InputMemoRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let sibling_builds = self.sibling_builds.clone();
            div()
                .size_full()
                .flex()
                .flex_row()
                .child(
                    memo("hover", (), |_, _| {
                        div()
                            .id("hover-target")
                            .size_full()
                            .bg(crate::black())
                            .hover(|style| style.bg(white()))
                    })
                    .flex_none()
                    .size(px(40.)),
                )
                .child(
                    memo("scroll", (), |_, _| {
                        div()
                            .id("scroll-target")
                            .size_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .child(div().flex_none().size_full().bg(crate::black()))
                            .child(div().flex_none().size_full().bg(white()))
                    })
                    .flex_none()
                    .size(px(40.)),
                )
                .child(
                    memo("sibling", (), move |_, _| {
                        sibling_builds.set(sibling_builds.get() + 1);
                        div()
                    })
                    .flex_none()
                    .size(px(40.)),
                )
        }
    }

    fn has_white_quad(window: &Window, at: crate::Point<Pixels>) -> bool {
        let at = at.scale(window.scale_factor());
        window.rendered_frame.scene.quads.iter().any(|quad| {
            quad.background == white().into()
                && quad
                    .bounds
                    .intersect(&quad.content_mask.bounds)
                    .contains(&at)
        })
    }

    #[gpui::test]
    fn round2_memo_hover_invalidates_only_its_subtree(cx: &mut TestAppContext) {
        let sibling_builds = Rc::new(Cell::new(0));
        let handle = cx.add_window(|_, _| InputMemoRoot {
            sibling_builds: sibling_builds.clone(),
        });
        cx.update_window(handle.into(), |_, window, cx| {
            let at = point(px(20.), px(20.));
            window.simulate_mouse_move(point(px(150.), px(100.)), cx);
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(!has_white_quad(window, at));
            let before = sibling_builds.get();
            window.simulate_mouse_move(at, cx);
            window.draw(cx).clear(cx);
            let notified = has_white_quad(window, at);
            assert_eq!(sibling_builds.get(), before, "unrelated memo must replay");
            let hits = window.frame_cache_stats().hits;

            window.refresh();
            window.draw(cx).clear(cx);
            assert!(has_white_quad(window, at), "fresh paint must show hover");
            assert_eq!(
                notified,
                has_white_quad(window, at),
                "memo froze hover paint"
            );
            assert_eq!(hits, 2);
        })
        .unwrap();
    }

    #[gpui::test]
    fn round2_memo_wheel_scroll_updates_paint(cx: &mut TestAppContext) {
        let sibling_builds = Rc::new(Cell::new(0));
        let handle = cx.add_window(|_, _| InputMemoRoot {
            sibling_builds: sibling_builds.clone(),
        });
        cx.update_window(handle.into(), |_, window, cx| {
            let at = point(px(60.), px(20.));
            window.simulate_mouse_move(at, cx);
            window.draw(cx).clear(cx);
            assert!(!has_white_quad(window, at));
            let before = sibling_builds.get();
            window.dispatch_event(
                crate::PlatformInput::Scroll(crate::ScrollEvent {
                    position: at,
                    delta: crate::ScrollDelta::Pixels(point(px(0.), px(-40.))),
                    ..Default::default()
                }),
                cx,
            );
            window.draw(cx).clear(cx);
            assert_eq!(sibling_builds.get(), before, "unrelated memo must replay");
            assert!(has_white_quad(window, at), "memo froze the scrolled rows");
        })
        .unwrap();
    }

    struct EntityMemoRoot {
        light: Entity<bool>,
        sibling_builds: Rc<Cell<usize>>,
    }

    impl Render for EntityMemoRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let light = self.light.clone();
            let sibling_builds = self.sibling_builds.clone();
            div()
                .size_full()
                .child(
                    memo("entity-reader", (), move |_, _| {
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, cx| {
                                let color = if *light.read(cx) {
                                    white()
                                } else {
                                    crate::black()
                                };
                                window.paint_quad(fill(bounds, color));
                            },
                        )
                        .size_full()
                    })
                    .size(px(40.)),
                )
                .child(memo("entity-sibling", (), move |_, _| {
                    sibling_builds.set(sibling_builds.get() + 1);
                    div()
                }))
        }
    }

    #[gpui::test]
    fn round2_memo_invalidates_for_entity_read_in_paint(cx: &mut TestAppContext) {
        let light = cx.new(|_| false);
        let sibling_builds = Rc::new(Cell::new(0));
        let handle = cx.add_window(|_, _| EntityMemoRoot {
            light: light.clone(),
            sibling_builds: sibling_builds.clone(),
        });
        cx.update_window(handle.into(), |_, window, cx| {
            let at = point(px(20.), px(20.));
            window.draw(cx).clear(cx);
            assert!(!has_white_quad(window, at));
            let before = sibling_builds.get();
            light.update(cx, |light, cx| {
                *light = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
            assert_eq!(sibling_builds.get(), before, "unrelated memo must replay");
            assert!(has_white_quad(window, at), "memo froze a dirty entity read");
        })
        .unwrap();
    }

    struct ScrollBoundsLeaf {
        scroll: crate::ScrollHandle,
        renders: Rc<Cell<usize>>,
    }

    impl Render for ScrollBoundsLeaf {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div()
                .id("tracked-scroll")
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children((0..2).map(|_| div().flex_none().h(px(20.)).w_full()))
        }
    }

    struct ScrollBoundsParent(Entity<ScrollBoundsLeaf>);

    impl Render for ScrollBoundsParent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0
                .clone()
                .cached(StyleRefinement::default().size_full())
        }
    }

    struct MovingCache {
        x: Rc<Cell<Pixels>>,
        child: AnyView,
    }

    impl Render for MovingCache {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let style = div()
                .absolute()
                .left(self.x.get())
                .top(px(20.))
                .w(px(100.))
                .h(px(60.))
                .style()
                .clone();
            div()
                .relative()
                .size_full()
                .child(self.child.clone().cached(style))
        }
    }

    fn check_tracked_scroll_shift(cx: &mut TestAppContext, nested: bool) {
        let scroll = crate::ScrollHandle::new();
        let x = Rc::new(Cell::new(px(20.)));
        let renders = Rc::new(Cell::new(0));
        let handle = cx.add_window(|_, cx| {
            let leaf = cx.new(|_| ScrollBoundsLeaf {
                scroll: scroll.clone(),
                renders: renders.clone(),
            });
            MovingCache {
                x: x.clone(),
                child: if nested {
                    cx.new(|_| ScrollBoundsParent(leaf)).into()
                } else {
                    leaf.into()
                },
            }
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.set_scale_factor(1.);
            window.simulate_mouse_move(point(px(10.), px(10.)), cx);
            window.draw(cx).clear(cx);
            let before = (scroll.bounds(), scroll.bounds_for_item(0).unwrap());
            let before_renders = renders.get();
            window.draw(cx).clear(cx);
            assert_eq!(
                renders.get(),
                before_renders,
                "unchanged origin must replay"
            );

            x.set(px(100.));
            window.draw(cx).clear(cx);
            let moved = (scroll.bounds(), scroll.bounds_for_item(0).unwrap());
            window.refresh();
            window.draw(cx).clear(cx);
            let fresh = (scroll.bounds(), scroll.bounds_for_item(0).unwrap());
            let delta = point(px(80.), px(0.));
            assert_eq!(fresh, (before.0 + delta, before.1 + delta));
            assert_eq!(
                moved, fresh,
                "shifted cache left scroll bounds at the old origin"
            );
        })
        .unwrap();
    }

    #[gpui::test]
    fn round2_shift_rebuilds_tracked_scroll(cx: &mut TestAppContext) {
        check_tracked_scroll_shift(cx, false);
    }

    #[gpui::test]
    fn round2_shift_rebuilds_nested_tracked_scroll(cx: &mut TestAppContext) {
        check_tracked_scroll_shift(cx, true);
    }

    struct PublishedChildBounds(Rc<RefCell<Vec<Bounds<Pixels>>>>);

    impl Render for PublishedChildBounds {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let recorded = self.0.clone();
            div()
                .size_full()
                .child(div().w_full().h(px(20.)))
                .on_children_prepainted(move |bounds, _, _| *recorded.borrow_mut() = bounds)
        }
    }

    #[gpui::test]
    fn round2_shift_rebuilds_published_child_bounds(cx: &mut TestAppContext) {
        let x = Rc::new(Cell::new(px(20.)));
        let recorded = Rc::new(RefCell::new(Vec::new()));
        let handle = cx.add_window(|_, cx| MovingCache {
            x: x.clone(),
            child: cx.new(|_| PublishedChildBounds(recorded.clone())).into(),
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.set_scale_factor(1.);
            window.simulate_mouse_move(point(px(10.), px(10.)), cx);
            window.draw(cx).clear(cx);
            let before = recorded.borrow()[0];
            window.draw(cx).clear(cx);
            assert_eq!(window.frame_cache_stats().hits, 1);

            x.set(px(100.));
            window.draw(cx).clear(cx);
            let moved = recorded.borrow()[0];
            window.refresh();
            window.draw(cx).clear(cx);
            let fresh = recorded.borrow()[0];
            assert_eq!(fresh, before + point(px(80.), px(0.)));
            assert_eq!(
                moved, fresh,
                "shifted cache skipped publishing child bounds"
            );
        })
        .unwrap();
    }

    fn check_a11y_redraw(cx: &mut TestAppContext, unmount: bool) {
        let show = Rc::new(Cell::new(true));
        let clicks = Rc::new(Cell::new(0));
        let renders = Rc::new(Cell::new(0));
        let handle = cx.add_window(|_, cx| {
            let focus = cx.focus_handle();
            let button = cx.new(|_| CachedButton {
                focus: focus.clone(),
                clicks: clicks.clone(),
                renders: renders.clone(),
                redraw: Some(if unmount {
                    RedrawOnClick::Unmount(show.clone())
                } else {
                    RedrawOnClick::KeepMounted
                }),
            });
            ParentView {
                group: cx.new(|_| A11yGroup(button)),
                focus,
                show,
                x: Rc::new(Cell::new(px(20.))),
            }
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.draw(cx).clear(cx);
            let button = window
                .last_a11y_update()
                .unwrap()
                .tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button)
                .unwrap()
                .0;
            let before = renders.get();
            click_button(button, window, cx);
            assert_eq!(clicks.get(), 1);
            assert_eq!(
                renders.get(),
                before,
                "synchronous draw must skip rendering the button"
            );
            assert_eq!(window.frame_cache_stats().hits, usize::from(!unmount));
            let tree = window.last_a11y_update().unwrap().tree;
            assert_eq!(tree.nodes.iter().any(|(id, _)| *id == button), !unmount);

            click_button(button, window, cx);
            assert_eq!(
                clicks.get(),
                if unmount { 1 } else { 2 },
                "a synchronous draw must keep the handler only while the button is mounted",
            );
        })
        .unwrap();
    }

    #[gpui::test]
    fn round2_a11y_redraw_keeps_mounted_handler(cx: &mut TestAppContext) {
        check_a11y_redraw(cx, false);
    }

    #[gpui::test]
    fn round2_a11y_redraw_drops_unmounted_handler(cx: &mut TestAppContext) {
        check_a11y_redraw(cx, true);
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod round3_tests;

#[cfg(all(test, not(target_family = "wasm")))]
mod round4_tests;
