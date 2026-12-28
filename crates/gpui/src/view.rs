use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, AvailableSpace, Bounds, ContentMask, Context,
    Element, ElementId, Entity, EntityId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, PaintIndex, Pixels, PrepaintStateIndex, Render, RenderOnce, Size, Style,
    StyleRefinement, TextStyle, WeakEntity,
};
use crate::{Empty, Window};
use anyhow::Result;
use gpui_util::collections::FxHashSet;
use refineable::Refineable;
use std::mem;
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
    /// The rendered subtree is recycled from the previous frame unless
    /// [Context::notify] was called on the backing entity since it was rendered
    /// (or [Window::refresh] is called, which ignores caching).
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
            .view_type_names
            .insert(view.entity_id(), std::any::type_name::<V>());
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
            .view_type_names
            .insert(Entity::entity_id(&self), type_name::<T>());
        self.update(cx, |this, cx| {
            Render::render(this, window, cx).into_any_element()
        })
    }
}

impl<T: Render> Entity<T> {
    /// Embed this entity as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is reused until the entity is notified (or the
    /// cached bounds / text style change). Caching requires a definite size:
    /// a cached view is laid out from `style` and is *not* measured from its
    /// contents. Use [`ViewElement::new`] (or `.child(entity)`) for the
    /// uncached case.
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

struct ViewElementState {
    // Both ranges belong to the frame that completed paint.
    frame_id: u64,
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
    cache_key: ViewElementCacheKey,
    /// The entities the view accessed while it was last drawn, in any phase,
    /// restored when its prepaint is reused so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
}

struct ViewElementCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    opacity: f32,
    mirror_enabled: bool,
    unmirrored_region_delta: Option<Pixels>,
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
            Some(style) if !caching_disabled => {
                let mut root_style = Style::default();
                root_style.refine(style);
                let layout_id = window.request_layout(root_style, None, cx);
                (layout_id, None)
            }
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

        window.with_element_state::<ViewElementState, _>(
            global_id.unwrap(),
            |element_state, window| {
                let content_mask = window.content_mask();
                let text_style = window.text_style();
                let opacity = window.element_opacity();
                let mirror_enabled = window.layout_mirrored();

                // Opacity is compared by bits so that a NaN opacity still matches itself
                // and the view keeps using its cache.
                if let Some(mut element_state) = element_state
                    && element_state.frame_id != 0
                    && element_state.frame_id == window.rendered_frame.frame_id
                    && element_state.cache_key.bounds == bounds
                    && element_state.cache_key.content_mask == content_mask
                    && element_state.cache_key.text_style == text_style
                    && element_state.cache_key.opacity.to_bits() == opacity.to_bits()
                    && element_state.cache_key.mirror_enabled == mirror_enabled
                    && !window.dirty_views.contains(&entity_id)
                    && !window.refreshing
                    && !window.is_a11y_active()
                {
                    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
                    {
                        window.next_frame.cache_stats.hits += 1;
                    }
                    let prepaint_start = window.prepaint_index();
                    window.reuse_prepaint(element_state.prepaint_range.clone());
                    cx.entities
                        .extend_accessed(element_state.accessed_entities.iter().copied());
                    let prepaint_end = window.prepaint_index();
                    element_state.prepaint_range = prepaint_start..prepaint_end;
                    element_state.frame_id = 0;

                    return (None, element_state);
                }

                #[cfg(any(test, feature = "test-support", feature = "devtools"))]
                {
                    window.next_frame.cache_stats.misses += 1;
                }
                let refreshing = mem::replace(&mut window.refreshing, true);
                let prepaint_start = window.prepaint_index();
                let (element, accessed_entities) = cx.detect_accessed_entities(|cx| {
                    let mut element = render(window, cx);
                    element.layout_as_root(Size::<AvailableSpace>::from(bounds.size), window, cx);
                    element.prepaint_at(bounds.origin, window, cx);
                    element
                });

                let prepaint_end = window.prepaint_index();
                window.refreshing = refreshing;

                (
                    Some(element),
                    ViewElementState {
                        frame_id: 0,
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key: ViewElementCacheKey {
                            bounds,
                            content_mask,
                            text_style,
                            opacity,
                            mirror_enabled,
                            unmirrored_region_delta: None,
                        },
                    },
                )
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
            window.with_element_state::<ViewElementState, _>(
                global_id.unwrap(),
                |element_state, window| {
                    let mut element_state = element_state.unwrap();

                    let paint_start = window.paint_index();
                    let opacity = window.element_opacity();
                    let unmirrored_region_delta = window.unmirrored_region_delta();

                    // Prepaint can only predict the opacity paint applies: an ancestor's
                    // hover or drag-over style depends on this frame's hit test, which
                    // isn't known until prepaint finishes. The key records what was
                    // actually painted, and output replayed under a different opacity is
                    // redrawn on the next frame.
                    if let Some(element) = element {
                        let refreshing = mem::replace(&mut window.refreshing, true);
                        let ((), accessed_entities) =
                            cx.detect_accessed_entities(|cx| element.paint(window, cx));
                        element_state.accessed_entities.extend(accessed_entities);
                        window.refreshing = refreshing;
                        element_state.cache_key.opacity = opacity;
                        element_state.cache_key.unmirrored_region_delta = unmirrored_region_delta;
                    } else {
                        window.reuse_paint(element_state.paint_range.clone());
                    }

                    let paint_end = window.paint_index();
                    element_state.paint_range = paint_start..paint_end;
                    // Rebuild next frame when an outer paint-time unmirrored region shifted.
                    if element_state.cache_key.unmirrored_region_delta == unmirrored_region_delta {
                        element_state.frame_id = window.next_frame.frame_id;
                    }
                    if element_state.frame_id == 0
                        || element_state.cache_key.opacity.to_bits() != opacity.to_bits()
                    {
                        window.request_animation_frame();
                    }

                    ((), element_state)
                },
            )
        } else {
            element.as_mut().unwrap().paint(window, cx);
        }
    });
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
        StatefulInteractiveElement as _, Styled as _, TestAppContext, WindowControlArea, canvas,
        div, fill, point, px, size, white,
    };
    use accesskit::{Action, ActionRequest, NodeId, Role, TreeId};
    use std::{cell::Cell, rc::Rc};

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
                let [(area, hitbox)] = frame.window_control_hitboxes.as_slice() else {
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
                assert_eq!(window.rendered_frame.mirror_input.enabled, !target);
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
                assert_eq!(window.rendered_frame.mirror_input.enabled, target);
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
            assert!(window.rendered_frame.mirror_input.enabled);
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
            assert!(window.rendered_frame.mirror_input.enabled);

            window.draw(cx).clear(cx);
            assert_eq!(
                seen.get(),
                (false, false),
                "deferred mode applies next draw"
            );
            assert!(!window.rendered_frame.mirror_input.enabled);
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
                assert_eq!(window.rendered_frame.mirror_input.enabled, active);

                prepaint_request.set(Some(deferred));
                window.draw(cx).clear(cx);
                assert_eq!(window.rendered_frame.mirror_input.enabled, active);

                // Cancel the queued deferred toggle between draws.
                window.set_layout_mirrored(active);
                window.draw(cx).clear(cx);
                assert_eq!(
                    window.rendered_frame.mirror_input.enabled, active,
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

    struct CachedButton {
        focus: FocusHandle,
        clicks: Rc<Cell<usize>>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for CachedButton {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let clicks = self.clicks.clone();
            div()
                .size_full()
                .id("cached-a11y-button")
                .role(Role::Button)
                .aria_label("Cached Action")
                .track_focus(&self.focus)
                .on_a11y_action(Action::Click, move |_, _, _| clicks.set(clicks.get() + 1))
        }
    }

    struct ParentView {
        child: Entity<CachedButton>,
        tick: usize,
    }

    impl Render for ParentView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let style = div().w(px(64.)).h(px(32.)).style().clone();
            div()
                .child(div().id(("tick", self.tick)))
                .child(self.child.clone().cached(style))
        }
    }

    fn focused_button(window: &Window) -> Option<NodeId> {
        let tree: serde_json::Value =
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        let (id, node) = tree["nodes"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, node)| node["aria"]["label"] == "Cached Action")?;
        assert_eq!(node["aria"]["role"], "Button");
        assert_eq!(tree["gpui_focus"], id.as_str());
        Some(NodeId(
            node["accesskit_id"].as_str().unwrap().parse().unwrap(),
        ))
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
    fn cached_view_rebuilds_accessibility_each_frame(cx: &mut TestAppContext) {
        let clicks = Rc::new(Cell::new(0));
        let renders = Rc::new(Cell::new(0));
        let window = cx.add_window(|_, cx| ParentView {
            child: cx.new(|cx| CachedButton {
                focus: cx.focus_handle(),
                clicks: clicks.clone(),
                renders: renders.clone(),
            }),
            tick: 0,
        });

        window
            .update(cx, |parent, window, cx| {
                let focus = parent.child.read(cx).focus.clone();
                focus.focus(window, cx);
            })
            .unwrap();
        let button = cx
            .update_window(window.into(), |_, window, cx| {
                window.a11y.set_active_for_test(true);
                window.refresh();
                window.draw(cx).clear(cx);
                let button = focused_button(window).expect("first frame exposes the button");
                assert_eq!(
                    window.a11y.node_bounds[&button].size,
                    size(px(64.), px(32.))
                );
                click_button(button, window, cx);
                button
            })
            .unwrap();
        assert_eq!(clicks.get(), 1, "first frame registers the click listener");

        window
            .update(cx, |parent, _, cx| {
                parent.tick += 1;
                cx.notify();
            })
            .unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            let second_button = focused_button(window);
            click_button(button, window, cx);
            assert_eq!(
                (second_button, clicks.get()),
                (Some(button), 2),
                "second frame retains the button and its click listener"
            );
            assert_eq!(
                window.a11y.node_bounds[&button].size,
                size(px(64.), px(32.))
            );
            window.a11y.set_active_for_test(false);
        })
        .unwrap();

        let before = renders.get();
        for _ in 0..2 {
            window
                .update(cx, |parent, _, cx| {
                    parent.tick += 1;
                    cx.notify();
                })
                .unwrap();
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
        assert_eq!(
            renders.get(),
            before,
            "inactive frames reuse the view cache"
        );
    }
}
