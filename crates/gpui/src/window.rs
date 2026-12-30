mod pointer;
#[cfg(feature = "profiler")]
use crate::DebugFrameOverlayMode;
#[cfg(any(feature = "inspector", debug_assertions))]
use crate::Inspector;
#[cfg(feature = "profiler")]
use crate::profiler;
use crate::subscription::SingleSubscriberSet;
use crate::taffy::{LeafMeasurement, TaffyLayoutEngine};
use crate::{
    Action, AnyDrag, AnyElement, AnyImageCache, AnyTooltip, AnyView, App, AppContext, Arena, Asset,
    AsyncWindowContext, AtlasKey, AtlasTile, AvailableSpace, BackdropBlur, Background, BorderStyle,
    Bounds, BoxShadow, Capslock, Context, Corners, CursorHideMode, CursorStyle, Decorations,
    DevicePixels, DispatchNodeId, DispatchTree, DisplayId, Edges, Effect, ElementHoverState,
    Entity, EntityId, EventEmitter, FileDropEvent, FontId, FrameFeedbackEvent, Global,
    GlobalElementId, GlyphId, GpuCompletion, GpuSpecs, GroupHitbox, GroupHitboxes, Hsla,
    InputHandler, InputPreference, IsZero, KeyBinding, KeyContext, KeyDownEvent, KeyEvent,
    Keystroke, LayoutId, LineLayout, LineLayoutIndex, Modifiers, ModifiersChangedEvent,
    MonochromeSprite, MouseButton, MouseEvent, MouseMoveEvent, MouseUpEvent, PaintedPath, Path,
    PathHash, Pixels, PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler,
    PlatformWindow, Point, PointerHoverChange, PolychromeSprite, PresentedFrames, Primitive,
    Priority, PromptButton, PromptLevel, Quad, Render, RenderGlyphParams, RenderImage,
    RenderImageParams, RenderSvgParams, Replay, ResizeEdge, SMOOTH_SVG_SCALE_FACTOR,
    SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y, ScaledPixels, Scene, Shadow, SharedString, Size,
    SpriteAnimation, SpriteAnimationId, StrikethroughStyle, Style, SubpixelSprite, Subscription,
    Task, TextInputConfiguration, TextInputStateChange, TextRenderingMode, TextStyle,
    TextStyleRefinement, ThermalState, TransformationMatrix, Underline, UnderlineStyle,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControls, WindowDecorations,
    WindowInsets, WindowOptions, WindowParams, WindowTextSystem, WindowVisibility, point,
    prelude::*,
    px, rems,
    rest::{BufferMarks, Rest, TrimBuffer, TrimLevel},
    size, transparent_black,
};
use crate::{ElementClickedState, MouseDownEvent};
#[cfg(target_os = "macos")]
use crate::{SystemWindowTab, SystemWindowTabController};
use pointer::Pointer;

use crate::gestures::{GestureTuning, RecognizedTouchGesture, TouchGestureRecognizer};
use crate::interactive::TouchEvent;
use anyhow::{Context as _, Result, anyhow};
use derive_more::{Deref, DerefMut};
use futures::channel::oneshot;
use gpui_scheduler::Instant;
use gpui_util::{
    ResultExt,
    collections::{FxHashMap, FxHashSet},
    measure, post_inc,
};
use itertools::FoldWhile::{Continue, Done};
use itertools::Itertools;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_foundation::CFRetained;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_video::CVPixelBuffer;
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};
use refineable::Refineable;
use smallvec::SmallVec;
use std::{
    any::{Any, TypeId},
    borrow::Cow,
    cell::{Cell, Ref, RefCell},
    cmp,
    fmt::{Debug, Display},
    hash::{Hash, Hasher},
    marker::PhantomData,
    mem,
    ops::Range,
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    thread::AccessError,
    time::Duration,
};
use uuid::Uuid;

pub(crate) mod a11y;
#[cfg(test)]
mod first_draw_tests;
#[cfg(test)]
mod glyph_run_tests;
mod image_atlas;
use image_atlas::{
    MAX_INACTIVE_IMAGE_ATLAS_BYTES, PaintedImageKey, PaintedImageTile, WindowImageAtlasCache,
};
#[cfg(test)]
mod inspection_tests;
mod memory;
#[cfg(test)]
mod memory_tests;
mod mirror;
mod present;
mod scene_snapshot;
#[cfg(test)]
mod svg_tests;
mod text_fade;
pub use present::PresentTransform;
use present::PresentedHitbox;
pub(crate) use present::{PresentMap, PresentScope};
pub use scene_snapshot::SceneSnapshot;
use text_fade::text_edge_fade;
mod dispatch;
mod focus;
pub(crate) mod frame_records;
mod mirror_coordinates;
mod mirror_dash;
mod mirror_event;
mod mirror_input;
mod mirror_quad;
#[cfg(test)]
mod mirror_tests;
mod modal;
pub(crate) mod replay;
use frame_records::{
    FrameRecordId, FrameRecords, InputRegistration, PaintEffect, PaintLink, PaintOperation,
    PrepaintLink,
};
mod style;
pub(crate) mod tab_stop;
use crate::{ContentMask, FocusHandle, FocusId, HitboxId, NativeViewId, WeakFocusHandle};
pub(crate) use focus::FocusGeneration;
pub use focus::Focusable;
mod native_view;
#[cfg(test)]
mod present_hitbox_tests;
mod prompts;
#[cfg(test)]
mod round2_tests;

pub use a11y::A11ySubtreeBuilder;
#[cfg(any(test, feature = "test-support", feature = "devtools"))]
pub use a11y::debug::{A11yUpdate, NodeDebugInfo};
pub use native_view::NativeView;
use native_view::NativeViewState;
#[cfg(debug_assertions)]
pub use style::DebugBelow;
use tab_stop::{TabStopMap, TabStopOperation};

#[cfg(not(target_family = "wasm"))]
use self::a11y::ROOT_NODE_ID;
use self::a11y::{A11y, PrepaintIndex, PrepaintSpan, RecordedPaint};
use self::mirror::{Mirror, MirrorUnit, PresentedRawMask};
use self::mirror_coordinates::MirrorCapture;
use self::mirror_input::MirrorInput;
use self::mirror_quad::MirrorQuad;
pub use prompts::*;

use crate::util::{
    ceil_to_device_pixel, floor_to_device_pixel, round_half_toward_zero,
    round_half_toward_zero_f64, round_stroke_to_device_pixel, round_to_device_pixel,
};

/// Default window size used when no explicit size is provided.
pub const DEFAULT_WINDOW_SIZE: Size<Pixels> = size(px(1536.), px(1095.));

impl crate::Rems {
    /// Converts pixels to rems at the window's current rem size.
    pub fn from_pixels(length: Pixels, window: &Window) -> Self {
        Self(length / window.rem_size())
    }
}

/// Represents the two different phases when dispatching events.
#[derive(Default, Copy, Clone, Debug, Eq, PartialEq)]
pub enum DispatchPhase {
    /// After the capture phase comes the bubble phase, in which mouse event listeners are
    /// invoked front to back and keyboard event listeners are invoked from the focused element
    /// to the root of the element tree. This is the phase you'll most commonly want to use when
    /// registering event listeners.
    #[default]
    Bubble,
    /// During the initial capture phase, mouse event listeners are invoked back to front, and keyboard
    /// listeners are invoked from the root of the tree downward toward the focused element. This phase
    /// is used for special purposes such as clearing the "pressed" state for click events. If
    /// you stop event propagation during this phase, you need to know what you're doing. Handlers
    /// outside of the immediate region may rely on detecting non-local events during this phase.
    Capture,
}

impl DispatchPhase {
    /// Returns true if this represents the "bubble" phase.
    #[inline]
    pub fn bubble(self) -> bool {
        self == DispatchPhase::Bubble
    }

    /// Returns true if this represents the "capture" phase.
    #[inline]
    pub fn capture(self) -> bool {
        self == DispatchPhase::Capture
    }
}

struct WindowInvalidatorInner {
    #[cfg(feature = "profiler")]
    pub window_id: WindowId,
    pub dirty: bool,
    pub draw_phase: DrawPhase,
    pub dirty_views: FxHashSet<EntityId>,
    pub update_count: usize,
    #[cfg(feature = "profiler")]
    pub frame_dirty: FrameDirtyAccumulator,
    pub platform_waker: Option<Rc<dyn Fn()>>,
}

/// Per-frame invalidation bookkeeping, drained at draw time and emitted to the
/// frame profiler. Tracks when the current frame first became dirty and how
/// many invalidations were coalesced into it, whenever the profiler is
/// compiled in. Retention of the resulting per-frame records is what
/// `profiler::trace_enabled()` controls, not this measurement.
#[cfg(feature = "profiler")]
#[derive(Default)]
struct FrameDirtyAccumulator {
    dirty_at: Option<Instant>,
    invalidations: u64,
}

#[derive(Clone)]
pub(crate) struct WindowInvalidator {
    inner: Rc<RefCell<WindowInvalidatorInner>>,
}

impl WindowInvalidator {
    pub fn new(#[allow(unused_variables)] window_id: WindowId) -> Self {
        WindowInvalidator {
            inner: Rc::new(RefCell::new(WindowInvalidatorInner {
                #[cfg(feature = "profiler")]
                window_id,
                dirty: true,
                draw_phase: DrawPhase::None,
                dirty_views: FxHashSet::default(),
                update_count: 0,
                #[cfg(feature = "profiler")]
                frame_dirty: FrameDirtyAccumulator::default(),
                platform_waker: None,
            })),
        }
    }

    pub fn invalidate_view(&self, entity: EntityId, cx: &mut App) -> bool {
        let mut inner = self.inner.borrow_mut();
        inner.update_count += 1;
        inner.dirty_views.insert(entity);
        if inner.draw_phase == DrawPhase::None {
            #[cfg(feature = "profiler")]
            let dirty_at = Self::record_frame_dirty(&mut inner);
            let became_dirty = !inner.dirty;
            inner.dirty = true;
            let waker = became_dirty.then(|| inner.platform_waker.clone()).flatten();
            #[cfg(feature = "profiler")]
            let window_id = inner.window_id;
            drop(inner);
            #[cfg(feature = "profiler")]
            if became_dirty {
                profiler::journal::record_frame_pending(window_id, dirty_at);
            }
            cx.push_effect(Effect::Notify { emitter: entity });
            if let Some(waker) = waker {
                waker();
            }
            true
        } else {
            false
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.inner.borrow().dirty
    }

    fn pending_views(&self) -> Ref<'_, FxHashSet<EntityId>> {
        Ref::map(self.inner.borrow(), |inner| &inner.dirty_views)
    }

    pub(crate) fn any_pending(&self, view: EntityId, entities: &FxHashSet<EntityId>) -> bool {
        let pending = self.pending_views();
        pending.contains(&view) || !pending.is_disjoint(entities)
    }

    pub fn set_dirty(&self, dirty: bool) {
        let mut inner = self.inner.borrow_mut();
        let became_dirty = dirty && !inner.dirty;
        inner.dirty = dirty;
        if dirty {
            inner.update_count += 1;
        }
        #[cfg(feature = "profiler")]
        let dirty_at = dirty.then(|| Self::record_frame_dirty(&mut inner));
        let waker = became_dirty.then(|| inner.platform_waker.clone()).flatten();
        #[cfg(feature = "profiler")]
        let window_id = inner.window_id;
        drop(inner);
        #[cfg(feature = "profiler")]
        if became_dirty && let Some(dirty_at) = dirty_at {
            profiler::journal::record_frame_pending(window_id, dirty_at);
        }
        if let Some(waker) = waker {
            waker();
        }
    }

    pub fn set_platform_waker(&self, waker: Option<Rc<dyn Fn()>>) {
        let mut inner = self.inner.borrow_mut();
        inner.platform_waker = waker;
        let waker = inner.dirty.then(|| inner.platform_waker.clone()).flatten();
        drop(inner);
        if let Some(waker) = waker {
            waker();
        }
    }

    /// Wakes the platform's frame-request source so a frame request is
    /// delivered even if the platform stops requesting frames for idle
    /// windows. No-op on platforms without a frame waker.
    pub fn wake_platform(&self) {
        let waker = self.inner.borrow().platform_waker.clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    pub fn set_phase(&self, phase: DrawPhase) {
        self.inner.borrow_mut().draw_phase = phase
    }

    pub fn update_count(&self) -> usize {
        self.inner.borrow().update_count
    }

    #[cfg(feature = "profiler")]
    fn record_frame_dirty(inner: &mut WindowInvalidatorInner) -> Instant {
        let dirty_at = *inner.frame_dirty.dirty_at.get_or_insert_with(Instant::now);
        inner.frame_dirty.invalidations += 1;
        dirty_at
    }

    #[cfg(feature = "profiler")]
    fn take_frame_dirty(&self) -> FrameDirtyAccumulator {
        mem::take(&mut self.inner.borrow_mut().frame_dirty)
    }

    pub fn take_views(&self) -> FxHashSet<EntityId> {
        mem::take(&mut self.inner.borrow_mut().dirty_views)
    }

    pub fn replace_views(&self, views: FxHashSet<EntityId>) {
        self.inner.borrow_mut().dirty_views = views;
    }

    pub fn not_drawing(&self) -> bool {
        self.inner.borrow().draw_phase == DrawPhase::None
    }

    fn painting_frame(&self) -> bool {
        matches!(
            self.inner.borrow().draw_phase,
            DrawPhase::Prepaint | DrawPhase::Paint
        )
    }

    #[track_caller]
    pub fn debug_assert_paint(&self) {
        debug_assert!(
            matches!(self.inner.borrow().draw_phase, DrawPhase::Paint),
            "this method can only be called during paint"
        );
    }

    #[track_caller]
    pub fn debug_assert_prepaint(&self) {
        debug_assert!(
            matches!(self.inner.borrow().draw_phase, DrawPhase::Prepaint),
            "this method can only be called during request_layout, or prepaint"
        );
    }

    #[track_caller]
    pub fn debug_assert_paint_or_prepaint(&self) {
        debug_assert!(
            matches!(
                self.inner.borrow().draw_phase,
                DrawPhase::Paint | DrawPhase::Prepaint
            ),
            "this method can only be called during request_layout, prepaint, or paint"
        );
    }
}

type AnyObserver = Box<dyn FnMut(&mut Window, &mut App) -> bool + 'static>;

pub(crate) type AnyWindowFocusListener =
    Box<dyn FnMut(&WindowFocusEvent, &mut Window, &mut App) -> bool + 'static>;

pub(crate) struct WindowFocusEvent {
    pub(crate) previous_focus_path: SmallVec<[FocusId; 8]>,
    pub(crate) current_focus_path: SmallVec<[FocusId; 8]>,
}

impl WindowFocusEvent {
    pub(crate) fn gained_focus(&self, id: FocusId) -> bool {
        self.previous_focus_path.last() != Some(&id) && self.current_focus_path.last() == Some(&id)
    }

    pub(crate) fn lost_focus(&self, id: FocusId) -> bool {
        self.previous_focus_path.last() == Some(&id) && self.current_focus_path.last() != Some(&id)
    }

    pub(crate) fn focus_out(&self, id: FocusId, cx: &App) -> Option<FocusOutEvent> {
        if self.is_focus_out(id) {
            Some(FocusOutEvent {
                blurred: cx.weak_focus_handle(*self.previous_focus_path.last()?),
            })
        } else {
            None
        }
    }

    pub fn is_focus_in(&self, focus_id: FocusId) -> bool {
        !self.previous_focus_path.contains(&focus_id) && self.current_focus_path.contains(&focus_id)
    }

    pub fn is_focus_out(&self, focus_id: FocusId) -> bool {
        self.previous_focus_path.contains(&focus_id) && !self.current_focus_path.contains(&focus_id)
    }
}

/// This is provided when subscribing for `Context::on_focus_out` events.
pub struct FocusOutEvent {
    /// A weak focus handle representing what was blurred.
    pub blurred: WeakFocusHandle,
}

thread_local! {
    /// Fallback arena used when no app-specific arena is active.
    /// In production, each window draw sets CURRENT_ELEMENT_ARENA to the app's arena.
    pub(crate) static ELEMENT_ARENA: RefCell<Arena> = RefCell::new(Arena::new(1024 * 1024));

    /// Points to the current App's element arena during draw operations.
    /// This allows multiple test Apps to have isolated arenas, preventing
    /// cross-session corruption when the scheduler interleaves their tasks.
    static CURRENT_ELEMENT_ARENA: Cell<Option<*const RefCell<Arena>>> = const { Cell::new(None) };
    // Restored by a scope guard even if a draw panics or opens a nested window.
    static CURRENT_DRAW_ID: Cell<Option<(WindowId, u64)>> = const { Cell::new(None) };
}

/// Whether a window draw is currently in progress on this thread.
///
/// This holds exactly while an `ElementArenaScope` is active: nested scopes
/// restore the previous (still set) arena pointer, so `CURRENT_ELEMENT_ARENA`
/// is `Some` from the outermost draw's start to its end.
///
/// The `on_request_frame` callback uses this to defer draw requests that
/// arrive re-entrantly while a draw is already on the stack (e.g. via nested
/// message pumping in the Windows window procedure), instead of running a
/// nested draw or panicking on the already-borrowed App.
pub(crate) fn draw_in_progress() -> bool {
    CURRENT_ELEMENT_ARENA.with(|current| current.get().is_some())
}

/// Allocates an element in the current arena. Uses the app-specific arena if one
/// is active (during draw), otherwise falls back to the thread-local ELEMENT_ARENA.
#[inline(always)]
pub(crate) fn with_element_arena<R>(callback: impl FnOnce(&mut Arena) -> R) -> R {
    let mut callback = Some(callback);
    let mut result = None;
    let access = with_element_arena_erased(&mut |arena| {
        result = Some(callback.take().expect("arena callback runs once")(arena));
    });
    drop(callback);
    access.expect("cannot access a Thread Local Storage value during or after destruction");
    result.expect("arena callback produces a result")
}

/// Keeps allocations live until the outermost drawing scope ends.
pub(crate) struct ElementArenaScope {
    entered: Rc<RefCell<Arena>>,
    previous: Option<*const RefCell<Arena>>,
}

impl ElementArenaScope {
    pub(crate) fn enter(arena: &Rc<RefCell<Arena>>) -> Self {
        arena.borrow_mut().begin_scope();
        let previous =
            CURRENT_ELEMENT_ARENA.with(|current| current.replace(Some(Rc::as_ptr(arena))));
        Self {
            entered: Rc::clone(arena),
            previous,
        }
    }
}

impl Drop for ElementArenaScope {
    fn drop(&mut self) {
        CURRENT_ELEMENT_ARENA.with(|current| current.set(self.previous));
        let mut arena = self.entered.borrow_mut();
        arena.end_scope();
        arena.clear();
    }
}

/// ManagedView is a view (like a Modal, Popover, Menu, etc.)
/// where the lifecycle of the view is handled by another view.
pub trait ManagedView: Focusable + EventEmitter<DismissEvent> + Render {}

impl<M: Focusable + EventEmitter<DismissEvent> + Render> ManagedView for M {}

/// Emitted by implementers of [`ManagedView`] to indicate the view should be dismissed, such as when a view is presented as a modal.
pub struct DismissEvent;

type FrameCallback = Box<dyn FnOnce(&mut Window, &mut App)>;

type WindowMouseCallback = dyn FnMut(&dyn Any, DispatchPhase, &mut Window, &mut App);

#[derive(Clone)]
pub(crate) enum AnyMouseListener {
    Window {
        callback: Rc<RefCell<WindowMouseCallback>>,
        replayable: bool,
    },
    Element {
        hitbox: Hitbox,
        listener: Rc<ElementMouseListener>,
    },
    Hover(HoverMouseListener),
    GroupHover(GroupHoverListener),
    Active(ActiveMouseListener),
}

#[derive(Clone)]
pub(crate) struct HoverMouseListener {
    hitbox: HitboxId,
    view: EntityId,
    painted_hover: bool,
    was_hovered: bool,
    state: Option<Rc<RefCell<ElementHoverState>>>,
}

impl HoverMouseListener {
    fn paints_hover(hovered: bool, window: &Window, cx: &App) -> bool {
        hovered && !window.last_input_was_touch() && !cx.has_active_drag()
    }
}

#[derive(Clone)]
struct GroupMouseBinding {
    name: SharedString,
    hitbox: Option<GroupHitbox>,
}

impl GroupMouseBinding {
    fn new(name: SharedString, cx: &mut App) -> Self {
        let hitbox = GroupHitboxes::binding(&name, cx);
        Self { name, hitbox }
    }

    fn reuse(&mut self, is_internal: impl FnOnce(FrameRecordId) -> bool, cx: &mut App) {
        let internal = self
            .hitbox
            .and_then(|hitbox| hitbox.owner)
            .is_some_and(is_internal);
        if !internal {
            self.hitbox = GroupHitboxes::binding(&self.name, cx);
        }
    }
}

#[derive(Clone)]
pub(crate) struct GroupHoverListener {
    group: GroupMouseBinding,
    own_hitbox: Option<HitboxId>,
    view: EntityId,
    painted_hover: bool,
    was_hovered: bool,
    state: Option<Rc<RefCell<ElementHoverState>>>,
}

impl GroupHoverListener {
    fn is_hovered(&self, window: &Window) -> bool {
        self.group
            .hitbox
            .map(|hitbox| hitbox.id)
            .or(self.own_hitbox)
            .is_some_and(|hitbox| hitbox.is_hovered(window))
    }

    fn set_hovered(&mut self, hovered: bool) {
        self.was_hovered = hovered;
        if let Some(state) = &self.state {
            state.borrow_mut().group = hovered;
        }
    }
}

#[derive(Clone)]
pub(crate) struct ActiveMouseListener {
    group: Option<GroupMouseBinding>,
    element: HitboxId,
    view: EntityId,
    state: Rc<RefCell<ElementClickedState>>,
}

impl ActiveMouseListener {
    fn dispatch(&self, event: &dyn Any, phase: DispatchPhase, window: &mut Window, cx: &mut App) {
        let next = if phase == DispatchPhase::Bubble
            && event.is::<MouseDownEvent>()
            && !window.default_prevented()
        {
            let group = self
                .group
                .as_ref()
                .and_then(|group| group.hitbox)
                .is_some_and(|hitbox| hitbox.id.is_hovered(window));
            let element = self.element.is_hovered(window);
            let clicked = ElementClickedState { group, element };
            if !clicked.is_clicked() {
                return;
            }
            clicked
        } else if phase == DispatchPhase::Capture
            && event.is::<MouseUpEvent>()
            && self.state.borrow().is_clicked()
        {
            ElementClickedState::default()
        } else {
            return;
        };

        *self.state.borrow_mut() = next;
        cx.notify(self.view);
    }
}

/// Share the callback across cached generations without sharing their geometry.
pub(crate) struct ElementMouseListener<
    F: ?Sized = dyn Fn(&dyn Any, DispatchPhase, &Hitbox, &mut Window, &mut App),
> {
    callback: F,
}

impl ElementMouseListener {
    pub(crate) fn new<E: MouseEvent>(
        listener: impl Fn(&E, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static,
    ) -> Rc<Self> {
        Rc::new(ElementMouseListener {
            callback: move |event: &dyn Any,
                            phase,
                            hitbox: &Hitbox,
                            window: &mut Window,
                            cx: &mut App| {
                if let Some(event) = event.downcast_ref() {
                    listener(event, phase, hitbox, window, cx);
                }
            },
        })
    }
}

impl AnyMouseListener {
    fn dispatch(
        &mut self,
        event: &dyn Any,
        phase: DispatchPhase,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mapped = window.mirror_event(event);
        let event = mapped
            .as_ref()
            .and_then(PlatformInput::mouse_event)
            .unwrap_or(event);
        match self {
            Self::Window { callback, .. } => {
                if let Ok(mut callback) = callback.try_borrow_mut() {
                    callback(event, phase, window, cx);
                }
            }
            Self::Element { hitbox, listener } => {
                (listener.callback)(event, phase, hitbox, window, cx);
            }
            Self::Hover(listener)
                if phase == DispatchPhase::Capture && event.is::<MouseMoveEvent>() =>
            {
                let hovered = listener.hitbox.is_hovered(window);
                if hovered != listener.was_hovered
                    || listener
                        .state
                        .as_ref()
                        .is_some_and(|state| state.borrow().element != hovered)
                {
                    listener.was_hovered = hovered;
                    if let Some(state) = &listener.state {
                        state.borrow_mut().element = hovered;
                    }
                    cx.notify(listener.view);
                }
            }
            Self::GroupHover(listener)
                if phase == DispatchPhase::Capture && event.is::<MouseMoveEvent>() =>
            {
                let hovered = listener.is_hovered(window);
                if hovered != listener.was_hovered
                    || listener
                        .state
                        .as_ref()
                        .is_some_and(|state| state.borrow().group != hovered)
                {
                    listener.set_hovered(hovered);
                    cx.notify(listener.view);
                }
            }
            Self::Active(listener) => listener.dispatch(event, phase, window, cx),
            Self::Hover(_) | Self::GroupHover(_) => {}
        }
    }
}

#[derive(Clone)]
pub(crate) struct CursorStyleRequest {
    pub(crate) hitbox_id: Option<HitboxId>,
    pub(crate) style: CursorStyle,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub(crate) struct HitTest {
    pub(crate) ids: SmallVec<[HitboxId; 8]>,
    pub(crate) indices: SmallVec<[usize; 8]>,
    pub(crate) hover_hitbox_count: usize,
}

/// A type of window control area that corresponds to the platform window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowControlArea {
    /// An area that allows dragging of the platform window.
    Drag,
    /// An area that allows closing of the platform window.
    Close,
    /// An area that allows maximizing of the platform window.
    Max,
    /// An area that allows minimizing of the platform window.
    Min,
}

impl HitboxId {
    /// Checks if the hitbox with this ID is currently hovered. Returns `false` during keyboard
    /// input modality so that keyboard navigation suppresses hover highlights. Except when handling
    /// `ScrollEvent`, this is typically what you want when determining whether to handle mouse
    /// events or paint hover styles.
    ///
    /// See [`Hitbox::is_hovered`] for details.
    pub fn is_hovered(self, window: &Window) -> bool {
        // If this hitbox has captured the pointer, it's always considered hovered
        if window.captured_hitbox() == Some(self) {
            return true;
        }
        let keyboard = window.mouse_dispatch_for_read().map_or_else(
            || window.last_input_was_keyboard(),
            |dispatch| dispatch.keyboard,
        );
        if keyboard {
            return false;
        }
        self.hit_test(window)
    }

    /// Checks if the hitbox with this ID is currently hovered, regardless of the last
    /// input modality used.
    ///
    /// See [`HitboxId::is_hovered`] for more details.
    pub(crate) fn is_hovered_ignoring_last_input(self, window: &Window) -> bool {
        // If this hitbox has captured the pointer, it's always considered hovered
        if window.captured_hitbox() == Some(self) {
            return true;
        }
        self.hit_test(window)
    }

    fn hit_test(self, window: &Window) -> bool {
        let hit_test = window.pointer_hits_for_read();
        for id in hit_test.ids.iter().take(hit_test.hover_hitbox_count) {
            if self == *id {
                return true;
            }
        }
        false
    }

    /// Checks if the hitbox with this ID contains the mouse and should handle scroll events.
    /// Typically this should only be used when handling `ScrollEvent`, and otherwise
    /// `is_hovered` should be used. See the documentation of `Hitbox::is_hovered` for details about
    /// this distinction.
    pub fn should_handle_scroll(self, window: &Window) -> bool {
        window.pointer_hits_for_read().ids.contains(&self)
    }
}

/// A rectangular region that potentially blocks hitboxes inserted prior.
/// See [Window::insert_hitbox] for more details.
#[derive(Clone, Debug, Deref)]
pub struct Hitbox {
    /// A unique identifier for the hitbox.
    pub id: HitboxId,
    /// The bounds of the hitbox.
    #[deref]
    pub bounds: Bounds<Pixels>,
    /// The content mask when the hitbox was inserted.
    pub content_mask: ContentMask<Pixels>,
    /// Flags that specify hitbox behavior.
    pub behavior: HitboxBehavior,
}

impl Hitbox {
    fn shifted(mut self, delta: Point<Pixels>, parent: ContentMask<Pixels>) -> Self {
        if !delta.is_zero() {
            self.bounds = self.bounds + delta;
            if self.content_mask != parent {
                self.content_mask.bounds =
                    (self.content_mask.bounds + delta).intersect(&parent.bounds);
            }
        }
        self
    }

    /// Checks if the hitbox is currently hovered. Returns `false` during keyboard input modality
    /// so that keyboard navigation suppresses hover highlights. Except when handling
    /// `ScrollEvent`, this is typically what you want when determining whether to handle mouse
    /// events or paint hover styles.
    ///
    /// This can return `false` even when the hitbox contains the mouse, if a hitbox in front of
    /// this sets `HitboxBehavior::BlockMouse` (`InteractiveElement::occlude`) or
    /// `HitboxBehavior::BlockMouseExceptScroll` (`InteractiveElement::block_mouse_except_scroll`),
    /// or if the current input modality is keyboard (see [`Window::last_input_was_keyboard`]).
    ///
    /// Handling of `ScrollEvent` should typically use `should_handle_scroll` instead.
    /// Concretely, this is due to use-cases like overlays that cause the elements under to be
    /// non-interactive while still allowing scrolling. More abstractly, this is because
    /// `is_hovered` is about element interactions directly under the mouse - mouse moves, clicks,
    /// hover styling, etc. In contrast, scrolling is about finding the current outer scrollable
    /// container.
    pub fn is_hovered(&self, window: &Window) -> bool {
        self.id.is_hovered(window)
    }

    /// Checks whether this hitbox would be hovered at `position`, regardless of the current input
    /// modality or mouse position.
    pub fn is_hovered_at(&self, position: Point<Pixels>, window: &Window) -> bool {
        let frame = window.pointer_for_read();
        let position = if frame.mirror_input.enabled {
            let scope = frame.mirror_input.hit_scope(&frame.hitboxes, self.id);
            frame
                .mirror_input
                .physical_bounds(
                    Bounds::new(position, Size::default()),
                    scope,
                    &frame.mirror_units,
                )
                .origin
        } else {
            position
        };
        let position = frame
            .presented_hitboxes
            .get(&self.id)
            .map_or(position, |hit| hit.scope.map.point(position));
        let hit_test = frame.hit_test(position);
        hit_test
            .ids
            .iter()
            .take(hit_test.hover_hitbox_count)
            .any(|id| self.id == *id)
    }

    /// Checks if the hitbox contains the mouse and should handle scroll events. Typically this
    /// should only be used when handling `ScrollEvent`, and otherwise `is_hovered` should be
    /// used. See the documentation of `Hitbox::is_hovered` for details about this distinction.
    ///
    /// This can return `false` even when the hitbox contains the mouse, if a hitbox in front of
    /// this sets `HitboxBehavior::BlockMouse` (`InteractiveElement::occlude`).
    pub fn should_handle_scroll(&self, window: &Window) -> bool {
        self.id.should_handle_scroll(window)
    }
}

/// How the hitbox affects mouse behavior.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum HitboxBehavior {
    /// Normal hitbox mouse behavior, doesn't affect mouse handling for other hitboxes.
    #[default]
    Normal,

    /// All hitboxes behind this hitbox will be ignored and so will have `hitbox.is_hovered() ==
    /// false` and `hitbox.should_handle_scroll() == false`. Typically for elements this causes
    /// skipping of all mouse events, hover styles, and tooltips. This flag is set by
    /// [`InteractiveElement::occlude`].
    ///
    /// For mouse handlers that check those hitboxes, this behaves the same as registering a
    /// bubble-phase handler for every mouse event type:
    ///
    /// ```ignore
    /// window.on_mouse_event(move |_: &EveryMouseEventTypeHere, phase, window, cx| {
    ///     if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
    ///         cx.stop_propagation();
    ///     }
    /// })
    /// ```
    ///
    /// This has effects beyond event handling - any use of hitbox checking, such as hover
    /// styles and tooltips. These other behaviors are the main point of this mechanism. An
    /// alternative might be to not affect mouse event handling - but this would allow
    /// inconsistent UI where clicks and moves interact with elements that are not considered to
    /// be hovered.
    BlockMouse,

    /// All hitboxes behind this hitbox will have `hitbox.is_hovered() == false`, even when
    /// `hitbox.should_handle_scroll() == true`. Typically for elements this causes all mouse
    /// interaction except scroll events to be ignored - see the documentation of
    /// [`Hitbox::is_hovered`] for details. This flag is set by
    /// [`InteractiveElement::block_mouse_except_scroll`].
    ///
    /// For mouse handlers that check those hitboxes, this behaves the same as registering a
    /// bubble-phase handler for every mouse event type **except** `ScrollEvent`:
    ///
    /// ```ignore
    /// window.on_mouse_event(move |_: &EveryMouseEventTypeExceptScroll, phase, window, cx| {
    ///     if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
    ///         cx.stop_propagation();
    ///     }
    /// })
    /// ```
    ///
    /// See the documentation of [`Hitbox::is_hovered`] for details of why `ScrollEvent` is
    /// handled differently than other mouse events. If also blocking these scroll events is
    /// desired, then a `cx.stop_propagation()` handler like the one above can be used.
    ///
    /// This has effects beyond event handling - this affects any use of `is_hovered`, such as
    /// hover styles and tooltips. These other behaviors are the main point of this mechanism.
    /// An alternative might be to not affect mouse event handling - but this would allow
    /// inconsistent UI where clicks and moves interact with elements that are not considered to
    /// be hovered.
    BlockMouseExceptScroll,
}

/// An identifier for a tooltip.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TooltipId(usize);

impl TooltipId {
    /// Checks if the tooltip is currently hovered.
    pub fn is_hovered(&self, window: &Window) -> bool {
        window
            .tooltip_bounds
            .as_ref()
            .is_some_and(|tooltip_bounds| {
                tooltip_bounds.id == *self
                    && tooltip_bounds.bounds.contains(&window.mouse_position())
            })
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct TooltipSourceBounds {
    bounds: Bounds<Pixels>,
    presented: bool,
}

pub(crate) struct TooltipBounds {
    id: TooltipId,
    bounds: Bounds<Pixels>,
}

#[derive(Clone)]
pub(crate) struct TooltipRequest {
    id: TooltipId,
    tooltip: AnyTooltip,
}

/// The ids of the elements being drawn, root first, with the hash of every
/// prefix alongside: a [`GlobalElementId`] for the current element is then
/// the ids cloned out and the hash on top of the stack, without walking the
/// path — the ids of every ancestor, string names byte by byte — for each
/// element on every frame.
#[derive(Clone, Default)]
pub(crate) struct ElementIdStack {
    ids: SmallVec<[ElementId; 32]>,
    hashes: SmallVec<[PathHash; 32]>,
}

impl ElementIdStack {
    pub(crate) fn push(&mut self, id: ElementId) {
        self.hashes.push(self.hash().extend(&id));
        self.ids.push(id);
    }

    pub(crate) fn pop(&mut self) -> Option<ElementId> {
        self.hashes.pop();
        self.ids.pop()
    }

    pub(crate) fn clear(&mut self) {
        self.ids.clear();
        self.hashes.clear();
    }

    /// The hash of the whole path on the stack.
    fn hash(&self) -> PathHash {
        self.hashes.last().copied().unwrap_or(PathHash::EMPTY)
    }

    pub(crate) fn global_id(&self) -> GlobalElementId {
        GlobalElementId::with_hash(&self.ids, self.hash())
    }
}

impl std::ops::Deref for ElementIdStack {
    type Target = [ElementId];

    fn deref(&self) -> &Self::Target {
        &self.ids
    }
}

pub(crate) struct DeferredDraw {
    current_view: EntityId,
    priority: usize,
    parent_node: DispatchNodeId,
    element_id_stack: ElementIdStack,
    text_style_stack: Vec<TextStyleRefinement>,
    content_mask: Option<ContentMask<Pixels>>,
    present_scope: Option<PresentScope>,
    rem_size: Pixels,
    element: Option<AnyElement>,
    absolute_offset: Point<Pixels>,
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
    paint_record: Option<FrameRecordId>,
    /// The entities the deferred element accessed while it was last drawn, in
    /// any phase, restored when its prepaint is reused.
    accessed_entities: FxHashSet<EntityId>,
}

/// How many cached views a frame reused, from [`Window::frame_cache_stats`].
///
/// Only subtrees that ask for caching count, such as [`Entity::cached`] and [`crate::memo`]. A reused subtree counts once,
/// whatever cached views it contains.
#[cfg(any(test, feature = "test-support", feature = "devtools"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheStats {
    /// Views whose previous output was reused.
    pub hits: usize,
    /// Views that rendered again.
    pub misses: usize,
}

#[cfg(any(test, feature = "test-support", feature = "devtools"))]
/// A line of text that the last frame painted, see [`Window::rendered_texts`].
#[derive(Clone, Debug)]
pub struct PaintedText {
    /// The whole line as shaped, with an ellipsis if it was truncated.
    pub text: SharedString,
    /// The font size of the line.
    pub font_size: Pixels,
    /// The painted bounds of each visual row: one, or more if the line wrapped.
    pub rows: SmallVec<[Bounds<Pixels>; 1]>,
    /// What the text was clipped to.
    pub clip: Bounds<Pixels>,
}

pub(crate) struct Frame {
    pub(crate) frame_id: u64,
    image_atlas_epoch: Cell<u64>,
    pub(crate) focus: Option<FocusId>,
    pub(crate) window_active: bool,
    pub(crate) element_states: FxHashMap<(GlobalElementId, TypeId), ElementStateBox>,
    accessed_element_states: Vec<(GlobalElementId, TypeId)>,
    pub(crate) dispatch_tree: DispatchTree,
    pub(crate) scene: Scene,
    pub(crate) pointer: PointerFrame,
    modal_hosts: Vec<modal::ModalHost>,
    pointer_capture_request: Option<PointerCaptureRequest>,
    pub(crate) deferred_draws: Vec<DeferredDraw>,
    non_translatable_prepaint_count: usize,
    replay_barrier_count: usize,
    pub(crate) input_handlers: Vec<Option<InputRegistration>>,
    pub(crate) tooltip_requests: Vec<Option<TooltipRequest>>,
    painted_images: Vec<PaintedImageTile>,
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub(crate) debug_bounds: FxHashMap<String, Bounds<Pixels>>,
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    debug_bounds_records: Vec<(String, Bounds<Pixels>)>,
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub(crate) cache_stats: FrameCacheStats,
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    painted_texts: Vec<PaintedText>,
    #[cfg(any(feature = "inspector", debug_assertions))]
    next_inspector_instance_ids: FxHashMap<Rc<crate::InspectorElementPath>, usize>,
    #[cfg(any(feature = "inspector", debug_assertions))]
    inspector_hitboxes: FxHashMap<HitboxId, crate::InspectorElementId>,
    pub(crate) tab_stops: TabStopMap,
    buffer_marks: BufferMarks<FRAME_BUFFERS>,
}

/// How many buffers [`Frame::buffers`] returns.
const FRAME_BUFFERS: usize = 12;

#[derive(Clone, Default)]
pub(crate) struct PrepaintStateIndex {
    hitboxes_index: usize,
    modal_hosts_index: usize,
    tooltips_index: usize,
    deferred_draws_index: usize,
    non_translatable_prepaint_count: usize,
    replay_barrier_count: usize,
    dispatch_tree_index: usize,
    dispatch_parent: Option<DispatchNodeId>,
    accessed_element_states_index: usize,
    line_layout_index: LineLayoutIndex,
}

#[derive(Clone, Default)]
pub(crate) struct PaintIndex {
    replay_barrier_count: usize,
    mouse_listeners_index: usize,
    input_handlers_index: usize,
    mirror_units_index: usize,
    mirror_quads_index: usize,
    mirror_hitbox_end: usize,
    mirror_hitbox_start: usize,
    mirror_scope: Option<usize>,
    mirror_scopes_index: usize,
    line_layout_index: LineLayoutIndex,
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    painted_texts_index: usize,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ReplayOffset {
    pub(crate) logical: Point<Pixels>,
    pub(crate) physical: Point<Pixels>,
    pub(crate) device: Point<ScaledPixels>,
}

impl ReplayOffset {
    pub(crate) fn new(
        logical: Point<Pixels>,
        raw_device: Point<ScaledPixels>,
        mirrored: bool,
        scale: f32,
    ) -> Option<Self> {
        // Permit only the arithmetic error of subtracting/scaling logical positions.
        const EPSILON: f32 = 0.0001;
        let physical = point(if mirrored { -logical.x } else { logical.x }, logical.y);
        let scaled = logical.map(|value| value.0 * scale);
        let device = scaled.map(f32::round);
        let matches = |raw: f32, snapped: f32| (raw - snapped).abs() <= EPSILON;
        if !matches(scaled.x, device.x)
            || !matches(scaled.y, device.y)
            || !matches(raw_device.x.0, device.x)
            || !matches(raw_device.y.0, device.y)
        {
            return None;
        }
        // A nonzero logical move that rounds to zero still changes hit testing.
        if (logical.x != px(0.) && device.x == 0.) || (logical.y != px(0.) && device.y == 0.) {
            return None;
        }
        let device = point(
            ScaledPixels(if mirrored { -device.x } else { device.x }),
            ScaledPixels(device.y),
        );
        Some(Self {
            logical,
            physical,
            device,
        })
    }
}

/// Geometry and listeners from the same paint pass. The last presented
/// generation survives frame swaps while the renderer recovers.
#[derive(Default)]
pub(crate) struct PointerFrame {
    pub(crate) mouse_listeners: Vec<AnyMouseListener>,
    present_listeners: FxHashMap<usize, PresentMap>,
    presented_hitboxes: FxHashMap<HitboxId, PresentedHitbox>,
    presented_raw_masks: Vec<PresentedRawMask>,
    text_tooltip_hitboxes: FxHashMap<HitboxId, usize>,
    pub(crate) hitboxes: Vec<Hitbox>,
    hitbox_order: Vec<usize>,
    inert_hitboxes: FxHashSet<HitboxId>,
    capture: Cell<Option<MirrorCapture>>,
    pub(crate) window_control_hitboxes: Vec<(WindowControlArea, Hitbox)>,
    cursor_styles: Vec<CursorStyleRequest>,
    pub(crate) mirror_units: Vec<MirrorUnit>,
    pub(crate) mirror_input: MirrorInput,
}

impl PointerFrame {
    fn can_capture(&self, hitbox: HitboxId) -> bool {
        !self.inert_hitboxes.contains(&hitbox) && self.hitboxes.iter().any(|hit| hit.id == hitbox)
    }

    fn resolve_capture(
        &self,
        request: Option<PointerCaptureRequest>,
        carried: Option<MirrorCapture>,
    ) {
        let capture = match request {
            Some(PointerCaptureRequest::Capture { hitbox, position }) => self
                .can_capture(hitbox)
                .then(|| self.capture_at(hitbox, position)),
            Some(PointerCaptureRequest::Release) => None,
            None => carried.filter(|capture| self.can_capture(capture.hitbox)),
        };
        self.capture.set(capture);
    }

    fn clear(&mut self) {
        self.mouse_listeners.clear();
        self.present_listeners.clear();
        self.presented_hitboxes.clear();
        self.presented_raw_masks.clear();
        self.text_tooltip_hitboxes.clear();
        self.hitboxes.clear();
        self.hitbox_order.clear();
        self.inert_hitboxes.clear();
        self.capture.set(None);
        self.window_control_hitboxes.clear();
        self.cursor_styles.clear();
        self.mirror_units.clear();
        self.mirror_input.clear();
    }
}

#[derive(Clone, Copy)]
enum PointerCaptureRequest {
    Capture {
        hitbox: HitboxId,
        position: Point<Pixels>,
    },
    Release,
}

struct MouseDispatch {
    frame_id: u64,
    position: Point<Pixels>,
    hits: HitTest,
    keyboard: bool,
    scope: Option<usize>,
    present: Option<PresentMap>,
    retired: Option<Rc<PointerFrame>>,
}

impl MouseDispatch {
    fn retain_retired(dispatches: &mut [Self], frame_id: u64, pointer: &mut PointerFrame) {
        let mut retired = None;
        for dispatch in dispatches
            .iter_mut()
            .filter(|dispatch| dispatch.frame_id == frame_id)
        {
            let frame = retired.get_or_insert_with(|| Rc::new(mem::take(pointer)));
            dispatch.retired = Some(frame.clone());
        }
    }
}

#[derive(Default)]
struct PresentedPointer {
    frame_id: u64,
    failed: bool,
    redraw_for_capture: bool,
    previous: PointerFrame,
}

impl PresentedPointer {
    fn preserve(&mut self, frame: &mut Frame) -> bool {
        if self.frame_id != 0 && self.frame_id == frame.frame_id {
            mem::swap(&mut self.previous, &mut frame.pointer);
            true
        } else {
            false
        }
    }

    fn uses_previous(&self, frame: &Frame) -> bool {
        // A capture on the shown frame takes precedence. A press accepted
        // only by the drawn frame still needs that frame's release listener.
        self.failed
            && self.frame_id != 0
            && self.frame_id != frame.frame_id
            && (self.previous.capture.get().is_some() || frame.pointer.capture.get().is_none())
    }
}

impl HitTest {
    fn at<'a>(
        position: Point<Pixels>,
        hitboxes: impl DoubleEndedIterator<Item = (usize, &'a Hitbox, Bounds<Pixels>, bool)>,
    ) -> Self {
        let mut hit_test = Self::default();
        let mut hover_blocked = false;
        for (index, hitbox, bounds, inert) in hitboxes.rev() {
            if !bounds.contains(&position) {
                continue;
            }
            if !inert {
                hit_test.ids.push(hitbox.id);
                hit_test.indices.push(index);
            }
            if !hover_blocked && hitbox.behavior == HitboxBehavior::BlockMouseExceptScroll {
                hit_test.hover_hitbox_count = hit_test.ids.len();
                hover_blocked = true;
            }
            if hitbox.behavior == HitboxBehavior::BlockMouse {
                break;
            }
        }
        if !hover_blocked {
            hit_test.hover_hitbox_count = hit_test.ids.len();
        }
        hit_test
    }
}

impl Frame {
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub(crate) fn record_debug_bounds(&mut self, selector: String, bounds: Bounds<Pixels>) {
        self.debug_bounds.insert(selector.clone(), bounds);
        self.debug_bounds_records.push((selector, bounds));
    }

    pub(crate) fn new(dispatch_tree: DispatchTree) -> Self {
        Frame {
            frame_id: 0,
            image_atlas_epoch: Cell::new(0),
            focus: None,
            window_active: false,
            element_states: FxHashMap::default(),
            accessed_element_states: Vec::new(),
            dispatch_tree,
            scene: Scene::default(),
            pointer: PointerFrame::default(),
            modal_hosts: Vec::new(),
            pointer_capture_request: None,
            deferred_draws: Vec::new(),
            non_translatable_prepaint_count: 0,
            replay_barrier_count: 0,
            input_handlers: Vec::new(),
            tooltip_requests: Vec::new(),
            painted_images: Vec::new(),

            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            debug_bounds: FxHashMap::default(),
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            debug_bounds_records: Vec::new(),
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            cache_stats: FrameCacheStats::default(),
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            painted_texts: Vec::new(),

            #[cfg(any(feature = "inspector", debug_assertions))]
            next_inspector_instance_ids: FxHashMap::default(),

            #[cfg(any(feature = "inspector", debug_assertions))]
            inspector_hitboxes: FxHashMap::default(),
            tab_stops: TabStopMap::default(),
            buffer_marks: BufferMarks::default(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.frame_id = 0;
        self.element_states.clear();
        self.accessed_element_states.clear();
        self.dispatch_tree.clear();
        self.scene.clear();
        self.pointer.clear();
        self.input_handlers.clear();
        self.tooltip_requests.clear();
        self.painted_images.clear();
        self.modal_hosts.clear();
        self.pointer_capture_request = None;
        self.deferred_draws.clear();
        self.non_translatable_prepaint_count = 0;
        self.replay_barrier_count = 0;
        self.tab_stops.clear();
        self.focus = None;

        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        {
            self.debug_bounds.clear();
            self.debug_bounds_records.clear();
            self.cache_stats = FrameCacheStats::default();
            self.painted_texts.clear();
        }

        #[cfg(any(feature = "inspector", debug_assertions))]
        {
            self.next_inspector_instance_ids.clear();
            self.inspector_hitboxes.clear();
        }
    }
}

impl PointerFrame {
    pub(crate) fn cursor_style(&self, window: &Window) -> Option<CursorStyle> {
        self.cursor_styles
            .iter()
            .rev()
            .fold_while(None, |style, request| match request.hitbox_id {
                None => Done(Some(request.style)),
                Some(hitbox_id) => Continue(style.or_else(|| {
                    hitbox_id
                        .is_hovered_ignoring_last_input(window)
                        .then_some(request.style)
                })),
            })
            .into_inner()
    }

    pub(crate) fn hit_test(&self, position: Point<Pixels>) -> HitTest {
        let order = self.hitbox_order.iter().copied();
        self.hit_test_indices(
            position,
            order.chain(self.hitbox_order.len()..self.hitboxes.len()),
        )
    }

    fn hit_test_indices(
        &self,
        position: Point<Pixels>,
        indices: impl DoubleEndedIterator<Item = usize>,
    ) -> HitTest {
        let hitboxes = indices.map(|index| {
            let hitbox = &self.hitboxes[index];
            let bounds = self.effective_hit_bounds(index, hitbox);
            let inert = self.inert_hitboxes.contains(&hitbox.id);
            (index, hitbox, bounds, inert)
        });
        HitTest::at(position, hitboxes)
    }

    fn effective_hit_bounds(&self, index: usize, hitbox: &Hitbox) -> Bounds<Pixels> {
        self.presented_hit_bounds(index, hitbox).unwrap_or_else(|| {
            if self.mirror_input.enabled {
                self.mirror_input.bounds(index, hitbox)
            } else {
                hitbox.bounds.intersect(&hitbox.content_mask.bounds)
            }
        })
    }
}

impl Frame {
    pub(crate) fn hit_test(&self, position: Point<Pixels>) -> HitTest {
        self.pointer.hit_test(position)
    }

    pub(crate) fn focus_path(&self) -> SmallVec<[FocusId; 8]> {
        self.focus
            .map(|focus_id| self.dispatch_tree.focus_path(focus_id))
            .unwrap_or_default()
    }

    pub(crate) fn finish(&mut self, prev_frame: &mut Self) {
        for element_state_key in &self.accessed_element_states {
            if let Some((element_state_key, element_state)) =
                prev_frame.element_states.remove_entry(element_state_key)
            {
                self.element_states.insert(element_state_key, element_state);
            }
        }

        self.scene.finish();
        let (buffers, marks) = self.buffers();
        marks.record(buffers);
    }

    /// Makes a full trim keep what `latest` needed, instead of what this frame last did.
    pub(crate) fn expect_same_use(&mut self, latest: &Self) {
        self.scene.expect_same_use(&latest.scene);
        self.buffer_marks.expect_same_use(&latest.buffer_marks);
    }

    /// Gives back capacity that recent frames didn't need. What the frame holds stays the same.
    pub(crate) fn trim_buffers(&mut self, level: TrimLevel) {
        self.scene.trim_to_high_water(level);
        let (buffers, marks) = self.buffers();
        marks.trim(buffers, level);
    }

    /// The buffers that grow with the number of elements, and how much of each recent frames used.
    fn buffers(
        &mut self,
    ) -> (
        [&mut dyn TrimBuffer; FRAME_BUFFERS],
        &mut BufferMarks<FRAME_BUFFERS>,
    ) {
        let buffers: [&mut dyn TrimBuffer; FRAME_BUFFERS] = [
            &mut self.element_states,
            &mut self.accessed_element_states,
            &mut self.pointer.mouse_listeners,
            &mut self.dispatch_tree.nodes,
            &mut self.pointer.hitboxes,
            &mut self.pointer.window_control_hitboxes,
            &mut self.deferred_draws,
            &mut self.input_handlers,
            &mut self.tooltip_requests,
            &mut self.pointer.cursor_styles,
            &mut self.painted_images,
            &mut self.pointer.mirror_units,
        ];
        (buffers, &mut self.buffer_marks)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Ord, PartialOrd)]
enum InputModality {
    Mouse,
    Keyboard,
    Touch,
}

#[derive(Clone, Copy)]
pub(crate) struct GlyphPaintStyle {
    font_id: FontId,
    font_size: Pixels,
    color: Hsla,
    subpixel: bool,
    dilation: u8,
}

const MAX_GLYPH_CACHE_ENTRIES: usize = 16_384;

#[derive(Clone, Copy)]
struct CachedGlyph {
    raster_bounds: Bounds<DevicePixels>,
    tile: Option<AtlasTile>,
}

/// Foreground-only cache for glyph raster bounds and atlas tiles.
///
/// Every entry in the cache is valid; the window clears it on scale-factor
/// changes or when [`PlatformAtlas::take_glyphs_invalidated`] reports that the
/// atlas was cleared or glyph tiles were removed.
struct WindowGlyphCache {
    entries: FxHashMap<RenderGlyphParams, CachedGlyph>,
}

impl WindowGlyphCache {
    fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn resolve_glyph(
        &mut self,
        params: RenderGlyphParams,
        text_system: &WindowTextSystem,
        sprite_atlas: &Rc<dyn PlatformAtlas>,
    ) -> Result<(Bounds<DevicePixels>, Option<AtlasTile>)> {
        self.resolve_glyph_where(params, text_system, sprite_atlas, |_| true)
    }

    fn resolve_glyph_where(
        &mut self,
        params: RenderGlyphParams,
        text_system: &WindowTextSystem,
        sprite_atlas: &Rc<dyn PlatformAtlas>,
        visible: impl FnOnce(Bounds<DevicePixels>) -> bool,
    ) -> Result<(Bounds<DevicePixels>, Option<AtlasTile>)> {
        let cached = self.entries.get(&params).copied();
        let raster_bounds = if let Some(entry) = cached {
            entry.raster_bounds
        } else {
            text_system.raster_bounds(&params)?
        };
        let show = !raster_bounds.is_zero() && visible(raster_bounds);
        if let Some(entry) = cached
            && (!show || entry.tile.is_some())
        {
            return Ok((raster_bounds, entry.tile.filter(|_| show)));
        }

        let tile = if show {
            let tile = sprite_atlas
                .get_or_insert_with(params.clone().into(), &mut || {
                    let (size, bytes) =
                        text_system.rasterize_glyph_with_bounds(&params, raster_bounds)?;
                    Ok(Some((size, Cow::Owned(bytes))))
                })?
                .context("missing atlas tile for glyph")?;
            Some(tile)
        } else {
            None
        };

        if self.entries.len() >= MAX_GLYPH_CACHE_ENTRIES {
            self.entries.clear();
        }
        self.entries.insert(
            params,
            CachedGlyph {
                raster_bounds,
                tile,
            },
        );
        Ok((raster_bounds, tile))
    }
}

/// The CSS radius of a shadow corner whose edges lie `spread` outside the element.
fn spread_corner_radius(radius: Pixels, spread: Pixels) -> Pixels {
    // A radius smaller than the spread grows by less, so sharp corners stay sharp.
    let growth = if radius < spread {
        1. + (radius / spread - 1.).powi(3)
    } else {
        1.
    };
    (radius + spread * growth).max(Pixels::ZERO)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingPresentation {
    None,
    Ready,
    Deferred,
}

impl PendingPresentation {
    pub(crate) fn is_pending(self) -> bool {
        self != Self::None
    }
}

/// Holds the state for a specific window.
pub struct Window {
    pub(crate) handle: AnyWindowHandle,
    pub(crate) invalidator: WindowInvalidator,
    pub(crate) removed: bool,
    pub(crate) platform_window: Box<dyn PlatformWindow>,
    frame_time: Instant,
    scroll_event_timestamp_ms: Option<u32>,
    pub(crate) display_id: Option<DisplayId>,
    pub(crate) display_observers: SingleSubscriberSet<AnyObserver>,
    is_resizable: bool,
    is_minimizable: bool,
    sprite_atlas: Rc<dyn PlatformAtlas>,
    image_atlas_cache: WindowImageAtlasCache,
    image_atlas_epoch: u64,
    last_atlas_scale_factor: f32,
    text_system: Rc<WindowTextSystem>,
    glyph_cache: WindowGlyphCache,
    /// Decides when the window gives memory back.
    rest: Rest,
    text_rendering_mode: Rc<Cell<TextRenderingMode>>,
    rem_size: Pixels,
    /// The stack of override values for the window's rem size.
    ///
    /// This is used by `with_rem_size` to allow rendering an element tree with
    /// a given rem size.
    rem_size_override_stack: SmallVec<[Pixels; 8]>,
    viewport_size: Size<Pixels>,
    layout_engine: Option<TaffyLayoutEngine>,
    prepaint_layout_id: Option<LayoutId>,
    #[cfg(test)]
    pub(crate) anchored_remeasurements: usize,
    pub(crate) root: Option<AnyView>,
    pub(crate) element_id_stack: ElementIdStack,
    pub(crate) text_style_stack: Vec<TextStyleRefinement>,
    pub(crate) rendered_entity_stack: Vec<EntityId>,
    pub(crate) element_offset_stack: Vec<Point<Pixels>>,
    present_scope: Option<PresentScope>,
    text_fade_clip: Option<(Bounds<Pixels>, Pixels)>,
    text_edge_fade: [f32; 4],
    pub(crate) element_opacity: f32,
    pub(crate) content_mask_stack: Vec<ContentMask<Pixels>>,
    mirror: Mirror,
    in_root_layout: bool,
    pending_layout_mirrored: Option<bool>,
    pub(crate) requested_autoscroll: Option<Bounds<Pixels>>,
    /// The [`TextInputConfiguration`] most recently forwarded to the platform
    /// window, so that only actual changes are forwarded (reconfiguring a live
    /// input session can restart the IME connection).
    last_text_input_configuration: Option<TextInputConfiguration>,
    focused_text_input: Option<FocusId>,
    taken_input_handler: Option<InputRegistration>,
    pub(crate) image_cache_stack: Vec<AnyImageCache>,
    pub(crate) rendered_frame: Frame,
    pub(crate) next_frame: Frame,
    pub(crate) frame_records: FrameRecords,
    replayed_paint_effects: Vec<PaintEffect>,
    next_draw_id: u64,
    mouse_dispatches: SmallVec<[MouseDispatch; 1]>,
    hover_repaints: SmallVec<[EntityId; 4]>,
    /// The app asked for another size, which the platform may apply later.
    resize_requested: bool,
    next_hitbox_id: HitboxId,
    native_views: Vec<std::rc::Weak<NativeViewState>>,
    next_native_view_id: NativeViewId,
    next_tooltip_id: TooltipId,
    tooltip_bounds: Option<TooltipBounds>,
    pub(crate) next_frame_callbacks: Rc<RefCell<Vec<FrameCallback>>>,
    pub(crate) dirty_views: FxHashSet<EntityId>,
    pub(crate) directly_notified: FxHashSet<EntityId>,
    focus_listeners: SingleSubscriberSet<AnyWindowFocusListener>,
    focus_lost_listeners: SingleSubscriberSet<AnyObserver>,
    focus_lost_path: SmallVec<[FocusId; 8]>,
    default_prevented: bool,
    pointer: Pointer,
    mouse_hit_test: HitTest,
    modifiers: Modifiers,
    // The pointer leave taken at the start of a platform drag over this window, delivered when the drag leaves.
    held_drag_exit: Option<crate::MouseExitEvent>,
    /// The drag that was active when the current mouse up began, the only one that it drops or ends, until it is taken.
    released_drag_id: Option<u64>,
    /// The platform's drag that the current event moves or drops. A drag that a listener starts is not moved by it.
    pub(crate) platform_drag_id: Option<u64>,
    capslock: Capslock,
    scale_factor: f32,
    pub(crate) bounds_observers: SingleSubscriberSet<AnyObserver>,
    appearance: WindowAppearance,
    pub(crate) appearance_observers: SingleSubscriberSet<AnyObserver>,
    pub(crate) button_layout_observers: SingleSubscriberSet<AnyObserver>,
    pub(crate) frame_presented_observers: SingleSubscriberSet<AnyObserver>,
    frame_presented_hooked: bool,
    frame_feedback_hooked: bool,
    presented_pointer: PresentedPointer,
    gpu_completion_hooked: bool,
    gpu_completion_observers:
        SingleSubscriberSet<Box<dyn FnMut(GpuCompletion, &mut Window, &mut App) -> bool>>,
    frame_feedback_observers:
        SingleSubscriberSet<Box<dyn FnMut(FrameFeedbackEvent, &mut Window, &mut App) -> bool>>,
    active: Rc<Cell<bool>>,
    visibility: WindowVisibility,
    pub(crate) visibility_observers:
        SingleSubscriberSet<Box<dyn FnMut(WindowVisibility, &mut Window, &mut App) -> bool>>,
    hovered: Rc<Cell<bool>>,
    pub(crate) needs_present: Rc<Cell<PendingPresentation>>,
    /// The rendered scene's [`Scene::animation_frame_interval`]. While it is
    /// `Some`, the scene must keep being presented even when nothing is redrawn.
    scene_animation_interval: Rc<Cell<Option<Duration>>>,
    /// Tracks recent input event timestamps to determine if input is arriving at a high rate.
    /// Used to selectively enable VRR optimization only when input rate exceeds 60fps.
    pub(crate) input_rate_tracker: Rc<RefCell<InputRateTracker>>,
    #[cfg(feature = "profiler")]
    pub(crate) window_profiler: profiler::WindowProfiler,
    last_input_modality: InputModality,
    touch_gestures: TouchGestureRecognizer,
    touch_prediction_enabled: bool,
    long_press_timer: Option<Task<()>>,
    long_press_capture: Option<EntityId>,
    pub(crate) refreshing: bool,
    pub(crate) activation_observers: SingleSubscriberSet<AnyObserver>,
    focus: Option<FocusId>,
    focus_enabled: bool,
    /// Incremented every time focus moves. Used to invalidate a
    /// pending keyboard activation state when focus changes.
    focus_generation: FocusGeneration,
    pending_input: Option<PendingInput>,
    pending_modifier: ModifierState,
    pub(crate) pending_input_observers: SingleSubscriberSet<AnyObserver>,
    prompt: Option<RenderablePromptHandle>,
    pub(crate) client_inset: Option<Pixels>,
    /// The hitbox that has captured the pointer, if any.
    /// While captured, mouse events route to this hitbox regardless of hit testing.
    #[cfg(any(feature = "inspector", debug_assertions))]
    inspector: Option<Entity<Inspector>>,
    #[cfg(feature = "profiler")]
    debug_frame_overlay: crate::debug_overlay::DebugFrameOverlay,
    pub(crate) a11y: A11y,
}

#[derive(Clone, Debug, Default)]
struct ModifierState {
    modifiers: Modifiers,
    saw_other_input: bool,
}

impl ModifierState {
    fn reset(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
        self.saw_other_input = true;
    }
}

/// Tracks input event timestamps to determine if input is arriving at a high rate.
/// Used for selective VRR (Variable Refresh Rate) optimization.
#[derive(Clone, Debug)]
pub(crate) struct InputRateTracker {
    timestamps: Vec<Instant>,
    window: Duration,
    inputs_per_second: u32,
    sustain_until: Instant,
    sustain_duration: Duration,
}

const FRAME_INTERVAL_TOLERANCE: Duration = Duration::from_millis(1);

/// Keeps throttled frames on a stable cadence despite callback delivery jitter.
#[derive(Default)]
struct FramePacer {
    last_frame: Option<Instant>,
}

impl FramePacer {
    fn should_defer(&mut self, now: Instant, minimum_interval: Option<Duration>) -> bool {
        if let Some(interval) = minimum_interval
            && let Some(last_frame) = self.last_frame
        {
            let deadline = last_frame + interval;
            if now + FRAME_INTERVAL_TOLERANCE < deadline {
                return true;
            }
            // Correct small dispatch delays without shifting subsequent deadlines,
            // but bound the correction to a quarter interval. Larger delays restart
            // the cadence so recovery cannot produce closely spaced catch-up frames.
            self.last_frame = Some(if now.saturating_duration_since(deadline) <= interval / 4 {
                deadline
            } else {
                now
            });
        } else {
            self.last_frame = Some(now);
        }
        false
    }
}

fn minimum_frame_interval(
    should_throttle: bool,
    inactive_without_high_rate_input: bool,
    inactive_frame_interval: Option<Duration>,
    low_power_frame_interval: Option<Duration>,
    thermal_frame_interval: Option<Duration>,
    thermal_state: ThermalState,
    power_mode: crate::PowerMode,
) -> Option<Duration> {
    if !should_throttle {
        return None;
    }

    [
        inactive_frame_interval.filter(|_| inactive_without_high_rate_input),
        low_power_frame_interval.filter(|_| power_mode == crate::PowerMode::LowPower),
        thermal_frame_interval.filter(|_| {
            matches!(
                thermal_state,
                ThermalState::Critical | ThermalState::Serious
            )
        }),
    ]
    .into_iter()
    .flatten()
    .max()
}

impl Default for InputRateTracker {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl InputRateTracker {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            timestamps: Vec::new(),
            window: Duration::from_millis(100),
            inputs_per_second: 60,
            sustain_until: now,
            sustain_duration: Duration::from_secs(1),
        }
    }

    pub fn record_input(&mut self, now: Instant) {
        self.timestamps.push(now);
        self.prune_old_timestamps(now);

        let min_events = self.inputs_per_second as u128 * self.window.as_millis() / 1000;
        if self.timestamps.len() as u128 >= min_events {
            self.sustain_until = now + self.sustain_duration;
        }
    }

    pub fn is_high_rate(&self, now: Instant) -> bool {
        now < self.sustain_until
    }

    fn prune_old_timestamps(&mut self, now: Instant) {
        self.timestamps
            .retain(|&t| now.saturating_duration_since(t) <= self.window);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DrawPhase {
    None,
    Prepaint,
    Paint,
    Focus,
}

pub(crate) const PENDING_INPUT_TIMEOUT: Duration = Duration::from_secs(1);

/// Pending input for a potential multi-stroke key binding.
pub struct PendingInputStatus<'a> {
    keystrokes: &'a [Keystroke],
    timeout: Option<PendingInputTimeoutStatus>,
}

impl<'a> PendingInputStatus<'a> {
    /// Returns the keystrokes entered so far.
    pub fn keystrokes(&self) -> &'a [Keystroke] {
        self.keystrokes
    }

    /// Returns the timeout state for flushing this input, if it needs a timeout.
    pub fn timeout(&self) -> Option<PendingInputTimeoutStatus> {
        self.timeout
    }
}

/// The timeout state for pending input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingInputTimeoutStatus {
    duration: Duration,
    remaining: Duration,
    started_at: Option<Instant>,
    paused: bool,
}

impl PendingInputTimeoutStatus {
    /// Returns the full timeout duration.
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the duration remaining before pending input is flushed.
    pub fn remaining(&self, cx: &App) -> Duration {
        self.started_at
            .map(|started_at| {
                self.remaining
                    .saturating_sub(cx.background_executor().now() - started_at)
            })
            .unwrap_or(self.remaining)
    }

    /// Returns whether the timeout is paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }
}

#[derive(Debug)]
struct PendingInputTimeout {
    duration: Duration,
    remaining: Duration,
    state: PendingInputTimeoutState,
}

#[derive(Debug)]
enum PendingInputTimeoutState {
    Running { started_at: Instant, task: Task<()> },
    Paused { pause: PendingInputTimeoutPause },
}

#[derive(Debug)]
struct PendingInputTimeoutPause {
    owner_id: EntityId,
    _release_subscription: Subscription,
}

impl PendingInputTimeout {
    fn is_paused(&self) -> bool {
        matches!(&self.state, PendingInputTimeoutState::Paused { .. })
    }

    fn pause(&mut self, pause: PendingInputTimeoutPause, now: Instant) -> bool {
        match std::mem::replace(&mut self.state, PendingInputTimeoutState::Paused { pause }) {
            PendingInputTimeoutState::Running { started_at, task } => {
                self.remaining = self.remaining.saturating_sub(now - started_at);
                drop(task);
                true
            }
            previous_state @ PendingInputTimeoutState::Paused { .. } => {
                self.state = previous_state;
                false
            }
        }
    }

    fn pause_owner_id(&self) -> Option<EntityId> {
        match &self.state {
            PendingInputTimeoutState::Running { .. } => None,
            PendingInputTimeoutState::Paused { pause } => Some(pause.owner_id),
        }
    }

    fn resume(&mut self, owner_id: EntityId, started_at: Instant, task: Task<()>) -> bool {
        match std::mem::replace(
            &mut self.state,
            PendingInputTimeoutState::Running { started_at, task },
        ) {
            PendingInputTimeoutState::Paused { pause } if pause.owner_id == owner_id => true,
            previous_state => {
                self.state = previous_state;
                false
            }
        }
    }

    fn reset_duration(&mut self, duration: Duration) {
        self.duration = duration;
        self.remaining = duration;
    }

    fn status(&self) -> PendingInputTimeoutStatus {
        let (started_at, paused) = match &self.state {
            PendingInputTimeoutState::Running { started_at, .. } => (Some(*started_at), false),
            PendingInputTimeoutState::Paused { .. } => (None, true),
        };
        PendingInputTimeoutStatus {
            duration: self.duration,
            remaining: self.remaining,
            started_at,
            paused,
        }
    }
}

#[derive(Default, Debug)]
struct PendingInput {
    keystrokes: SmallVec<[Keystroke; 1]>,
    focus: Option<FocusId>,
    timeout: Option<PendingInputTimeout>,
}

pub(crate) struct ElementStateBox {
    pub(crate) inner: Box<dyn Any>,
    #[cfg(debug_assertions)]
    pub(crate) type_name: &'static str,
}

fn default_bounds(
    active_window_bounds: Option<WindowBounds>,
    display: Option<&dyn PlatformDisplay>,
) -> WindowBounds {
    const CASCADE_OFFSET: f32 = 25.0;

    let default_placement = || Bounds::new(point(px(0.), px(0.)), DEFAULT_WINDOW_SIZE);

    // Use visible_bounds to exclude taskbar/dock areas
    let display_bounds = display
        .map(|d| d.visible_bounds())
        .unwrap_or_else(default_placement);

    let (
        Bounds {
            origin: base_origin,
            size: base_size,
        },
        window_bounds_ctor,
    ): (_, fn(Bounds<Pixels>) -> WindowBounds) = match active_window_bounds {
        Some(bounds) => match bounds {
            WindowBounds::Windowed(bounds) => (bounds, WindowBounds::Windowed),
            WindowBounds::Maximized(bounds) => (bounds, WindowBounds::Maximized),
            WindowBounds::Fullscreen(bounds) => (bounds, WindowBounds::Fullscreen),
        },
        None => (
            display
                .map(|d| d.default_bounds())
                .unwrap_or_else(default_placement),
            WindowBounds::Windowed,
        ),
    };

    let cascade_offset = point(px(CASCADE_OFFSET), px(CASCADE_OFFSET));
    let proposed_origin = base_origin + cascade_offset;
    let proposed_bounds = Bounds::new(proposed_origin, base_size);

    let display_right = display_bounds.origin.x + display_bounds.size.width;
    let display_bottom = display_bounds.origin.y + display_bounds.size.height;
    let window_right = proposed_bounds.origin.x + proposed_bounds.size.width;
    let window_bottom = proposed_bounds.origin.y + proposed_bounds.size.height;

    let fits_horizontally = window_right <= display_right;
    let fits_vertically = window_bottom <= display_bottom;

    let final_origin = match (fits_horizontally, fits_vertically) {
        (true, true) => proposed_origin,
        (false, true) => point(display_bounds.origin.x, base_origin.y),
        (true, false) => point(base_origin.x, display_bounds.origin.y),
        (false, false) => display_bounds.origin,
    };
    window_bounds_ctor(Bounds::new(final_origin, base_size))
}

impl Window {
    pub(crate) fn new(
        handle: AnyWindowHandle,
        options: WindowOptions,
        cx: &mut App,
    ) -> Result<Self> {
        let WindowOptions {
            window_bounds,
            titlebar,
            focus,
            show,
            kind,
            is_movable,
            app_owns_titlebar_drag,
            inactive_frame_interval,
            low_power_frame_interval,
            thermal_frame_interval,
            sustain_high_rate_presents,
            is_resizable,
            is_minimizable,
            display_id,
            window_background,
            app_id,
            window_min_size,
            #[cfg_attr(
                not(any(target_os = "linux", target_os = "freebsd")),
                allow(unused_variables)
            )]
            window_decorations,
            #[cfg_attr(
                not(any(target_os = "linux", target_os = "freebsd")),
                allow(unused_variables)
            )]
            icon,
            #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
            tabbing_identifier,
            #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
            use_display_p3,
        } = options;

        let initial_window_title = titlebar
            .as_ref()
            .and_then(|titlebar| titlebar.title.clone());

        // Explicit bounds only make sense on the display they were computed for.
        let active_window = cx
            .active_window()
            .filter(|_| window_bounds.is_none())
            .and_then(|handle| cx.windows.get(handle.window_id())?.as_deref());
        let target_display_id = display_id.or_else(|| active_window.and_then(Window::display_id));
        let display = target_display_id
            .and_then(|display_id| cx.find_display(display_id))
            .or_else(|| cx.primary_display());
        let display_id = display
            .as_ref()
            .map(|display| display.id())
            .or(target_display_id);
        let window_bounds = window_bounds.unwrap_or_else(|| {
            let active_window_bounds = active_window
                .filter(|window| window.display_id() == display_id)
                .map(Window::window_bounds);
            default_bounds(active_window_bounds, display.as_deref())
        });
        let window_decorations = window_decorations.unwrap_or(WindowDecorations::Server);
        let mut platform_window = cx.platform.open_window(
            handle,
            WindowParams {
                window_bounds,
                titlebar,
                kind,
                is_movable,
                app_owns_titlebar_drag,
                is_resizable,
                is_minimizable,
                focus,
                show,
                display_id,
                window_min_size,
                app_id: app_id.clone(),
                icon,
                window_background,
                window_decorations,
                #[cfg(target_os = "macos")]
                tabbing_identifier,
                #[cfg(target_os = "macos")]
                use_display_p3,
            },
        )?;

        #[cfg(target_os = "macos")]
        {
            SystemWindowTabController::init_visible(cx, platform_window.tab_bar_visible());
            if let Some(tabs) = platform_window.tabbed_windows() {
                SystemWindowTabController::add_tab(cx, handle.window_id(), tabs);
            }
        }

        let display_id = platform_window.display().map(|display| display.id());
        let sprite_atlas = platform_window.sprite_atlas();
        let modifiers = platform_window.modifiers();
        let capslock = platform_window.capslock();
        let content_size = platform_window.content_size();
        let scale_factor = platform_window.scale_factor();
        let appearance = platform_window.appearance();
        let text_system = Rc::new(WindowTextSystem::new(cx.text_system().clone()));
        let invalidator = WindowInvalidator::new(handle.window_id());
        let active = Rc::new(Cell::new(platform_window.is_active()));
        let visibility = platform_window.visibility();
        #[cfg(feature = "profiler")]
        profiler::journal::record_window_visibility(handle.window_id(), visibility);
        let hovered = Rc::new(Cell::new(platform_window.is_hovered()));
        let mouse_position = platform_window.mouse_position();
        let pointer = if hovered.get() {
            Pointer::Inside(mouse_position)
        } else {
            Pointer::Outside {
                last_position: mouse_position,
            }
        };
        let needs_present = Rc::new(Cell::new(PendingPresentation::None));
        let scene_animation_interval = Rc::new(Cell::new(None::<Duration>));
        let next_frame_callbacks: Rc<RefCell<Vec<FrameCallback>>> = Default::default();
        let input_rate_tracker = Rc::new(RefCell::new(InputRateTracker::new(
            cx.background_executor().now(),
        )));

        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        platform_window.request_decorations(window_decorations);
        platform_window.set_background_appearance(window_background);

        if !platform_window.applies_initial_window_bounds() {
            match window_bounds {
                WindowBounds::Fullscreen(_) => platform_window.toggle_fullscreen(),
                WindowBounds::Maximized(_) => platform_window.zoom(),
                WindowBounds::Windowed(_) => {}
            }
        }

        let accessibility_force_disabled = cx.accessibility_force_disabled;
        let a11y_active_flag = Arc::new(AtomicBool::new(false));
        let a11y_adapter_reset = Arc::new(AtomicBool::new(false));

        #[cfg(not(target_family = "wasm"))]
        if !accessibility_force_disabled {
            use std::sync::atomic::Ordering::SeqCst;

            let mut initial_root_node = accesskit::Node::new(accesskit::Role::Window);
            if let Some(title) = &initial_window_title {
                initial_root_node.set_label(title.to_string());
            }
            let initial_tree = accesskit::TreeUpdate {
                nodes: vec![(ROOT_NODE_ID, initial_root_node)],
                tree: Some(accesskit::TreeInfo::new(ROOT_NODE_ID)),
                tree_id: accesskit::TreeId::ROOT,
                focus: ROOT_NODE_ID,
            };
            let (activation_sender, activation_receiver) = async_channel::unbounded::<()>();
            let (deactivation_sender, deactivation_receiver) = async_channel::unbounded::<()>();
            let (action_sender, action_receiver) =
                async_channel::unbounded::<accesskit::ActionRequest>();

            platform_window.a11y_init(crate::A11yCallbacks {
                activation: {
                    let active_flag = a11y_active_flag.clone();
                    let adapter_reset = a11y_adapter_reset.clone();
                    Box::new(move || {
                        log::info!("Accessibility activated");
                        adapter_reset.store(true, SeqCst);
                        active_flag.store(true, SeqCst);
                        activation_sender
                            .send_blocking(())
                            .with_context(|| {
                                format!(
                                    "queuing accessibility activation for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                        Some(initial_tree.clone())
                    })
                },
                action: Box::new(move |request| {
                    action_sender
                        .send_blocking(request)
                        .with_context(|| {
                            format!(
                                "queuing accessibility action for window {:?}",
                                handle.window_id()
                            )
                        })
                        .log_err();
                }),
                deactivation: {
                    let active_flag = a11y_active_flag.clone();
                    Box::new(move || {
                        log::info!("Accessibility deactivated");
                        active_flag.store(false, SeqCst);
                        deactivation_sender
                            .send_blocking(())
                            .with_context(|| {
                                format!(
                                    "queuing accessibility deactivation for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                    })
                },
            });

            // A11y can be activated at any time, and so we cannot compute a
            // correct `TreeUpdate` on-demand. When this happens, we return a
            // default empty `TreeUpdate`.
            //
            // So we force a new frame, which will then send a correct `TreeUpdate`.
            let mut async_cx = cx.to_async();
            cx.foreground_executor()
                .spawn(async move {
                    while activation_receiver.recv().await.is_ok() {
                        handle
                            .update(&mut async_cx, |_, window, _| window.refresh())
                            .with_context(|| {
                                format!(
                                    "handling accessibility activation for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                    }
                })
                .detach();

            let mut async_cx = cx.to_async();
            cx.foreground_executor()
                .spawn(async move {
                    while deactivation_receiver.recv().await.is_ok() {
                        handle
                            .update(&mut async_cx, |_, window, _| window.refresh())
                            .with_context(|| {
                                format!(
                                    "handling accessibility deactivation for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                    }
                })
                .detach();

            let mut async_cx = cx.to_async();
            cx.foreground_executor()
                .spawn(async move {
                    while let Ok(request) = action_receiver.recv().await {
                        handle
                            .update(&mut async_cx, |_, window, cx| {
                                window.handle_a11y_action(request, cx);
                            })
                            .with_context(|| {
                                format!(
                                    "handling accessibility action for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                    }
                })
                .detach();
        }

        platform_window.on_close(Box::new({
            let window_id = handle.window_id();
            let cx = cx.to_async();
            move || {
                // Native destruction can re-enter while the app is borrowed.
                // Schedule both operations without borrowing the app here.
                cx.spawn(async move |cx| {
                    cx.update(|cx| {
                        // App-driven closure may already have removed the window.
                        if cx.windows.contains_key(window_id) {
                            handle
                                .update(cx, |_, window, _| window.remove_window())
                                .with_context(|| format!("handling close for window {window_id:?}"))
                                .log_err();
                        }
                        #[cfg(target_os = "macos")]
                        SystemWindowTabController::remove_tab(cx, window_id);
                    });
                })
                .detach();
            }
        }));
        platform_window.on_first_draw_needed(Box::new({
            let mut cx = cx.to_async();
            move || {
                handle
                    .update(&mut cx, |_, window, cx| window.draw_if_never_drawn(cx))
                    .with_context(|| {
                        format!("drawing window {:?} for the first time", handle.window_id())
                    })
                    .log_err();
            }
        }));
        platform_window.on_request_frame(Box::new({
            let mut cx = cx.to_async();
            let invalidator = invalidator.clone();
            let active = active.clone();
            let needs_present = needs_present.clone();
            let scene_animation_interval = scene_animation_interval.clone();
            let next_frame_callbacks = next_frame_callbacks.clone();
            let input_rate_tracker = input_rate_tracker.clone();
            let background_executor = cx.background_executor().clone();
            let mut deferred_force_render = false;
            let mut frame_pacer = FramePacer::default();
            move |request_frame_options| {
                #[cfg(feature = "profiler")]
                let (_foreground_turn, window_id) = {
                    let foreground_turn = profiler::journal::foreground_turn();
                    let window_id = handle.window_id();
                    profiler::journal::record_platform_signal(profiler::journal::PlatformSignal {
                        window_id,
                        signal_at: request_frame_options.signal_at,
                        handled_at: Instant::now(),
                        source: request_frame_options.signal_source,
                    });
                    (foreground_turn, window_id)
                };
                // This must be checked before accessing App: if this request
                // arrived re-entrantly while a draw is on this thread's stack
                // (e.g. via a nested message pump in the Windows window
                // procedure), drawing would nest draws, and even touching the
                // App would panic on its already-mutable borrow. Skip instead;
                // the platform leaves the window invalidated (or re-invalidates
                // it), so a fresh request arrives once the in-progress draw
                // unwinds. Remember force_render so the deferred frame still
                // bypasses the view cache.
                //
                // Returning here skips `complete_frame`, which on Wayland would
                // stall the window's frame callbacks (no `surface.commit()`) —
                // but calling it would hit the App borrow panic above, and this
                // branch is unreachable there in practice: only Windows pumps
                // platform events (and thus requests frames) mid-draw.
                if draw_in_progress() {
                    log::debug!("deferring re-entrant window draw request");
                    deferred_force_render |= request_frame_options.force_render;
                    #[cfg(feature = "profiler")]
                    profiler::journal::record_reentrant_frame_skipped(window_id, Instant::now());
                    return;
                }
                // Take the deferred flag first: `||` short-circuits, and leaving
                // the flag set when this request already forces a render would
                // force a second, redundant render on the next frame.
                let force_render =
                    mem::take(&mut deferred_force_render) || request_frame_options.force_render;

                let power_state = handle
                    .update(&mut cx, |_, window, cx| {
                        // `open_window` left the first draw to this request. As there, the draw
                        // comes before the next-frame callbacks and isn't presented by itself:
                        // whatever it asks for is still served below before the window is shown.
                        let first_draw = !window.has_drawn();
                        if first_draw {
                            #[cfg(feature = "profiler")]
                            window
                                .window_profiler
                                .record_frame_signal(request_frame_options.signal_at);
                            window.resize_requested = false;
                            window.draw_if_never_drawn(cx);
                        }
                        (first_draw, cx.thermal_state(), cx.power_mode())
                    })
                    .with_context(|| {
                        format!(
                            "reading power state for frame request for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();

                let (first_draw, thermal_state, power_mode) = power_state.unwrap_or((
                    false,
                    ThermalState::Nominal,
                    crate::PowerMode::Unknown,
                ));
                // Nothing that first draw painted can be stale yet.
                let force_render = force_render && !first_draw;
                if first_draw {
                    let resized = handle
                        .update(&mut cx, |_, window, _| {
                            let resized = mem::take(&mut window.resize_requested);
                            if resized {
                                window.platform_window.schedule_frame();
                            }
                            resized
                        })
                        .with_context(|| {
                            format!(
                                "finishing the first draw of window {:?}",
                                handle.window_id()
                            )
                        })
                        .log_err();
                    // A window that sizes itself to its content is first shown at that size, which
                    // the platform applies after this turn.
                    if resized == Some(true) {
                        invalidator.wake_platform();
                        return;
                    }
                }

                // Keep presenting briefly after high-rate input to prevent display
                // underclocking, but subject to the same power limits as redraws.
                let high_rate_input = input_rate_tracker
                    .borrow()
                    .is_high_rate(background_executor.now());
                let sustain_present = high_rate_input && sustain_high_rate_presents;
                let has_next_frame_callbacks = !next_frame_callbacks.borrow().is_empty();
                let has_demand_besides_animation = invalidator.is_dirty()
                    || force_render
                    || has_next_frame_callbacks
                    || request_frame_options.require_presentation
                    || needs_present.get().is_pending()
                    || sustain_present;
                let has_frame_demand =
                    has_demand_besides_animation || scene_animation_interval.get().is_some();

                let should_throttle = !request_frame_options.require_presentation;
                let inactive_without_high_rate_input = should_throttle
                    && !request_frame_options.bypass_inactive_throttling
                    && !active.get()
                    && !high_rate_input;
                let min_frame_interval = minimum_frame_interval(
                    should_throttle,
                    inactive_without_high_rate_input,
                    inactive_frame_interval,
                    low_power_frame_interval,
                    thermal_frame_interval,
                    thermal_state,
                    power_mode,
                );
                let animation_frame_interval = scene_animation_interval
                    .get()
                    .filter(|interval| !has_demand_besides_animation && !interval.is_zero());
                let min_frame_interval = min_frame_interval.max(animation_frame_interval);

                let now = background_executor.now();
                // Idle display-link ticks must neither consume a frame slot nor
                // wake a demand-driven frame source.
                if has_frame_demand && frame_pacer.should_defer(now, min_frame_interval) {
                    // Don't lose a pending forced render to throttling.
                    deferred_force_render |= force_render;
                    // Deferred by throttling: ask demand-driven platforms to retry.
                    handle
                        .update(&mut cx, |_, window, _| {
                            // Animation limits only apply without other demand,
                            // so no input or invalidation waits on them.
                            #[cfg(feature = "profiler")]
                            if animation_frame_interval.is_none()
                                || animation_frame_interval != min_frame_interval
                            {
                                window.window_profiler.record_frame_throttled();
                            }
                            window.platform_window.schedule_frame();
                        })
                        .with_context(|| {
                            format!(
                                "rescheduling throttled frame for window {:?}",
                                handle.window_id()
                            )
                        })
                        .log_err();
                    // The demand is still unserved; platforms that stop
                    // requesting frames for idle windows need a wakeup to retry.
                    invalidator.wake_platform();
                    #[cfg(feature = "profiler")]
                    profiler::journal::record_frame_skipped(
                        window_id,
                        Instant::now(),
                        if animation_frame_interval.is_some()
                            && animation_frame_interval == min_frame_interval
                        {
                            profiler::journal::FrameSkipReason::AnimationFrameRateLimit
                        } else if inactive_without_high_rate_input
                            && inactive_frame_interval == min_frame_interval
                        {
                            profiler::journal::FrameSkipReason::InactiveFrameRateLimit
                        } else if power_mode == crate::PowerMode::LowPower
                            && low_power_frame_interval == min_frame_interval
                        {
                            profiler::journal::FrameSkipReason::LowPowerFrameRateLimit
                        } else {
                            profiler::journal::FrameSkipReason::ThermalFrameRateLimit
                        },
                    );
                    return;
                }

                let pending_next_frame_callbacks = next_frame_callbacks.take();
                if !pending_next_frame_callbacks.is_empty() {
                    handle
                        .update(&mut cx, |_, window, cx| {
                            for callback in pending_next_frame_callbacks {
                                callback(window, cx);
                            }
                        })
                        .with_context(|| {
                            format!(
                                "running next-frame callbacks for window {:?}",
                                handle.window_id()
                            )
                        })
                        .log_err();
                }

                let should_draw = invalidator.is_dirty() || force_render;
                #[cfg(feature = "profiler")]
                let retrying_present = needs_present.get() == PendingPresentation::Deferred;
                let should_present = request_frame_options.require_presentation
                    || needs_present.get().is_pending()
                    || scene_animation_interval.get().is_some()
                    || sustain_present;
                if should_draw {
                    measure("frame duration", || {
                        handle
                            .update(&mut cx, |_, window, cx| {
                                #[cfg(feature = "profiler")]
                                window
                                    .window_profiler
                                    .record_frame_signal(request_frame_options.signal_at);
                                if force_render {
                                    // Bypass cached view reuse so we don't replay stale
                                    // atlas tile references after a GPU device recovery.
                                    window.refresh();
                                }
                                window.draw(cx);
                                window.advance_scene_animations(cx);
                                window.present(cx);
                            })
                            .with_context(|| {
                                format!(
                                    "drawing and presenting frame for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                    })
                } else if should_present {
                    handle
                        .update(&mut cx, |_, window, cx| {
                            window.tick_scene_animations(cx);
                            window.present_scene(cx, true);
                        })
                        .with_context(|| {
                            format!("presenting frame for window {:?}", handle.window_id())
                        })
                        .log_err();
                }

                handle
                    .update(&mut cx, |_, window, _| {
                        if window.invalidator.is_dirty()
                            || !window.next_frame_callbacks.borrow().is_empty()
                            || window.scene_animation_interval.get().is_some()
                        {
                            window.platform_window.schedule_frame();
                        }
                    })
                    .with_context(|| {
                        format!(
                            "scheduling follow-up frame for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();

                // Platforms that stop requesting frames for idle windows only
                // deliver another request after a wakeup. If demand remains
                // after this frame (the window was re-invalidated mid-draw, or
                // animations scheduled next-frame callbacks), re-arm the frame
                // source explicitly.
                if invalidator.is_dirty()
                    || !next_frame_callbacks.borrow().is_empty()
                    || scene_animation_interval.get().is_some()
                {
                    invalidator.wake_platform();
                }
                #[cfg(feature = "profiler")]
                if !should_draw
                    && !first_draw
                    && !retrying_present
                    && needs_present.get() != PendingPresentation::Deferred
                {
                    profiler::journal::record_frame_skipped(
                        window_id,
                        Instant::now(),
                        profiler::journal::FrameSkipReason::NoRenderNeeded,
                    );
                }
            }
        }));
        invalidator.set_platform_waker(platform_window.frame_waker());
        platform_window.on_visual_viewport_changed(Box::new({
            let mut cx = cx.to_async();
            move || {
                handle
                    .update(&mut cx, |_, window, _| window.refresh())
                    .with_context(|| {
                        format!(
                            "handling visual viewport change for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();
            }
        }));
        platform_window.on_insets_changed(Box::new({
            let mut cx = cx.to_async();
            move |_| {
                handle
                    .update(&mut cx, |_, window, _| window.refresh())
                    .with_context(|| {
                        format!("handling insets change for window {:?}", handle.window_id())
                    })
                    .log_err();
            }
        }));
        platform_window.on_resize(Box::new({
            let mut cx = cx.to_async();
            move |_, _| {
                handle
                    .update(&mut cx, |_, window, cx| window.bounds_changed(cx))
                    .with_context(|| format!("handling resize for window {:?}", handle.window_id()))
                    .log_err();
            }
        }));
        platform_window.on_moved(Box::new({
            let mut cx = cx.to_async();
            move || {
                handle
                    .update(&mut cx, |_, window, cx| window.bounds_changed(cx))
                    .with_context(|| format!("handling move for window {:?}", handle.window_id()))
                    .log_err();
            }
        }));
        platform_window.on_display_changed(Box::new({
            let cx = cx.to_async();
            move || cx.update(|cx| Window::display_changed(handle, cx))
        }));
        platform_window.on_appearance_changed(Box::new({
            let cx = cx.to_async();
            let foreground_executor = cx.foreground_executor().clone();
            move || {
                let mut cx = cx.clone();
                // Defer the update because changing the AppKit appearance may
                // synchronously invoke this callback while App is already borrowed.
                foreground_executor
                    .spawn(async move {
                        handle
                            .update(&mut cx, |_, window, cx| window.appearance_changed(cx))
                            .with_context(|| {
                                format!(
                                    "handling appearance change for window {:?}",
                                    handle.window_id()
                                )
                            })
                            .log_err();
                    })
                    .detach();
            }
        }));
        platform_window.on_button_layout_changed(Box::new({
            let mut cx = cx.to_async();
            move || {
                handle
                    .update(&mut cx, |_, window, cx| window.button_layout_changed(cx))
                    .with_context(|| {
                        format!(
                            "handling button layout change for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();
            }
        }));
        platform_window.on_active_status_change(Box::new({
            let mut cx = cx.to_async();
            move |active| {
                handle
                    .update(&mut cx, |_, window, cx| {
                        window.active.set(active);
                        #[cfg(target_os = "macos")]
                        if active && let Some(tabs) = window.platform_window.tabbed_windows() {
                            SystemWindowTabController::sync_tab_group(cx, tabs);
                        }
                        window.modifiers = window.platform_window.modifiers();
                        window.capslock = window.platform_window.capslock();
                        window.pending_modifier.reset(window.modifiers);
                        window
                            .activation_observers
                            .clone()
                            .retain(|callback| callback(window, cx));

                        window.bounds_changed(cx);
                        window.refresh();

                        #[cfg(target_os = "macos")]
                        SystemWindowTabController::update_last_active(cx, window.handle.id);
                    })
                    .with_context(|| {
                        format!(
                            "handling active status change for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();
            }
        }));
        platform_window.on_visibility_change(Box::new({
            let mut cx = cx.to_async();
            move |_| {
                handle
                    .update(&mut cx, |_, window, cx| {
                        window.refresh_visibility(cx);
                    })
                    .with_context(|| {
                        format!(
                            "handling visibility change for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();
            }
        }));
        platform_window.on_pointer_hover_change(Box::new({
            let mut cx = cx.to_async();
            move |change| {
                handle
                    .update(&mut cx, |_, window, _| {
                        window
                            .hovered
                            .set(matches!(change, PointerHoverChange::Entered(_)));
                        match change {
                            PointerHoverChange::Entered(position) => window.pointer.move_to(
                                position.unwrap_or_else(|| window.platform_window.mouse_position()),
                            ),
                            PointerHoverChange::Exited if window.held_drag_exit.is_none() => {
                                // A modal child can block MouseExited while hover status still changes.
                                window.clear_pointer_hover();
                            }
                            PointerHoverChange::Exited | PointerHoverChange::ExitPending => {}
                        }
                        window.refresh();
                    })
                    .with_context(|| {
                        format!(
                            "handling hover status change for window {:?}",
                            handle.window_id()
                        )
                    })
                    .log_err();
            }
        }));
        platform_window.on_input_with_timestamp({
            let mut cx = cx.to_async();
            Box::new(move |event, timestamp_ms| {
                handle
                    .update(&mut cx, |_, window, cx| {
                        window.dispatch_event_with_timestamp(event, timestamp_ms, cx)
                    })
                    .with_context(|| {
                        format!("dispatching input for window {:?}", handle.window_id())
                    })
                    .log_err()
                    .unwrap_or(DispatchEventResult::default())
            })
        });
        platform_window.on_hit_test_window_control({
            let mut cx = cx.to_async();
            Box::new(move || {
                handle
                    .update(&mut cx, |_, window, _| {
                        window
                            .pointer_frame()
                            .window_control_hitboxes
                            .iter()
                            .find(|(_, hitbox)| window.mouse_hit_test.ids.contains(&hitbox.id))
                            .map(|(area, _)| *area)
                    })
                    .log_err()
                    .flatten()
            })
        });
        platform_window.on_hit_test_native_view({
            let mut cx = cx.to_async();
            Box::new(move |position| {
                // The platform can ask while this window is already being
                // updated, in which case the event stays with GPUI.
                handle
                    .update(&mut cx, |_, window, _| {
                        window.hit_test_native_view(position)
                    })
                    .ok()
                    .flatten()
            })
        });
        platform_window.on_key_down_before_native_view({
            let mut cx = cx.to_async();
            Box::new(move |event| {
                handle
                    .update(&mut cx, |_, window, cx| {
                        window.dispatch_key_down_before_native_view(event, cx)
                    })
                    .unwrap_or(false)
            })
        });
        platform_window.on_native_view_focused({
            let mut cx = cx.to_async();
            Box::new(move |id| {
                handle
                    .update(&mut cx, |_, window, cx| window.focus_native_view(id, cx))
                    .with_context(|| {
                        format!("focusing a native view in window {:?}", handle.window_id())
                    })
                    .log_err();
            })
        });
        #[cfg(target_os = "macos")]
        Self::register_tab_callbacks(platform_window.as_ref(), handle, cx);

        if let Some(app_id) = app_id {
            platform_window.set_app_id(&app_id);
        }

        #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "x11"))]
        platform_window.map_window().unwrap();

        Ok(Window {
            handle,
            invalidator,
            removed: false,
            platform_window,
            frame_time: cx.background_executor().now(),
            scroll_event_timestamp_ms: None,
            display_id,
            display_observers: SingleSubscriberSet::new(),
            is_resizable,
            is_minimizable,
            sprite_atlas,
            image_atlas_cache: WindowImageAtlasCache::new(MAX_INACTIVE_IMAGE_ATLAS_BYTES),
            image_atlas_epoch: 0,
            last_atlas_scale_factor: scale_factor,
            text_system,
            glyph_cache: WindowGlyphCache::new(),
            rest: Rest::new(cx.background_executor().now(), visibility.is_visible()),
            text_rendering_mode: cx.text_rendering_mode.clone(),
            rem_size: px(16.),
            rem_size_override_stack: SmallVec::new(),
            viewport_size: content_size,
            layout_engine: Some(TaffyLayoutEngine::new()),
            prepaint_layout_id: None,
            #[cfg(test)]
            anchored_remeasurements: 0,
            root: None,
            element_id_stack: ElementIdStack::default(),
            text_style_stack: Vec::new(),
            rendered_entity_stack: Vec::new(),
            element_offset_stack: Vec::new(),
            content_mask_stack: Vec::new(),
            mirror: Mirror::default(),
            in_root_layout: false,
            pending_layout_mirrored: None,
            present_scope: None,
            text_fade_clip: None,
            text_edge_fade: [0.; 4],
            element_opacity: 1.0,
            requested_autoscroll: None,
            last_text_input_configuration: None,
            focused_text_input: None,
            taken_input_handler: None,
            rendered_frame: Frame::new(DispatchTree::new(cx.keymap.clone(), cx.actions.clone())),
            next_frame: Frame::new(DispatchTree::new(cx.keymap.clone(), cx.actions.clone())),
            frame_records: FrameRecords::default(),
            replayed_paint_effects: Vec::new(),
            next_draw_id: 0,
            mouse_dispatches: SmallVec::new(),
            hover_repaints: SmallVec::new(),
            resize_requested: false,
            next_frame_callbacks,
            next_hitbox_id: HitboxId::FIRST,
            native_views: Vec::new(),
            next_native_view_id: NativeViewId::FIRST,
            next_tooltip_id: TooltipId::default(),
            tooltip_bounds: None,
            dirty_views: FxHashSet::default(),
            directly_notified: FxHashSet::default(),
            focus_listeners: SingleSubscriberSet::new(),
            focus_lost_listeners: SingleSubscriberSet::new(),
            focus_lost_path: SmallVec::new(),
            default_prevented: true,
            pointer,
            mouse_hit_test: HitTest::default(),
            modifiers,
            held_drag_exit: None,
            released_drag_id: None,
            platform_drag_id: None,
            capslock,
            scale_factor,
            bounds_observers: SingleSubscriberSet::new(),
            appearance,
            appearance_observers: SingleSubscriberSet::new(),
            button_layout_observers: SingleSubscriberSet::new(),
            frame_presented_observers: SingleSubscriberSet::new(),
            frame_presented_hooked: false,
            frame_feedback_hooked: false,
            presented_pointer: PresentedPointer::default(),
            gpu_completion_hooked: false,
            gpu_completion_observers: SingleSubscriberSet::new(),
            frame_feedback_observers: SingleSubscriberSet::new(),
            active,
            visibility,
            visibility_observers: SingleSubscriberSet::new(),
            hovered,
            needs_present,
            scene_animation_interval,
            input_rate_tracker,
            #[cfg(feature = "profiler")]
            window_profiler: profiler::WindowProfiler::new(handle.window_id())?,
            last_input_modality: InputModality::Mouse,
            touch_gestures: TouchGestureRecognizer::new(
                cx.platform
                    .gestures()
                    .map_or_else(GestureTuning::default, |gestures| gestures.tuning()),
            ),
            touch_prediction_enabled: true,
            long_press_timer: None,
            long_press_capture: None,
            refreshing: false,
            activation_observers: SingleSubscriberSet::new(),
            focus: None,
            focus_enabled: true,
            focus_generation: FocusGeneration::INITIAL,
            pending_input: None,
            pending_modifier: ModifierState::default(),
            pending_input_observers: SingleSubscriberSet::new(),
            prompt: None,
            client_inset: None,
            image_cache_stack: Vec::new(),
            #[cfg(any(feature = "inspector", debug_assertions))]
            inspector: None,
            #[cfg(feature = "profiler")]
            debug_frame_overlay: crate::debug_overlay::DebugFrameOverlay::new(),
            a11y: A11y::new(
                a11y_active_flag,
                a11y_adapter_reset,
                accessibility_force_disabled,
                initial_window_title,
            ),
        })
    }
}

/// A shaped line whose glyph tiles a window looks up once and keeps between frames.
///  [`Window::paint_glyph_run`] pushes exactly the sprites [`Window::paint_glyph`] and
/// [`Window::paint_emoji`] push for the line's glyphs, but takes each glyph's raster bounds and
/// atlas tile from the previous paint while nothing that selects them has changed: the origin's x,
/// the scale factor, each run's rendering mode, the color's dilation and the atlas generation.
/// Moving the origin vertically only moves the sprites, because glyphs have one vertical subpixel
/// variant. A list that keeps one run per visible line paints a scrolled frame without a lookup per
/// glyph.
pub struct GlyphRun {
    line: Arc<LineLayout>,
    resolved: RefCell<ResolvedGlyphs>,
    resolves: Cell<usize>,
}

impl GlyphRun {
    /// Wraps a shaped line; its tiles are looked up on the first paint. The room for them is
    /// reserved here, so painting the run never allocates.
    pub fn new(line: Arc<LineLayout>) -> Self {
        let glyphs = line.runs.iter().map(|run| run.glyphs.len()).sum();
        let resolved = ResolvedGlyphs {
            key: None,
            subpixel_rendering: SmallVec::with_capacity(line.runs.len()),
            sprites: Vec::with_capacity(glyphs),
        };
        Self {
            line,
            resolved: RefCell::new(resolved),
            resolves: Cell::new(0),
        }
    }

    /// The shaped line this run paints.
    pub fn line(&self) -> &Arc<LineLayout> {
        &self.line
    }

    /// How many paints of this run looked its tiles up: the first, then each one after a change to
    /// what selects them. A run painted again under the same conditions adds nothing.
    pub fn resolves(&self) -> usize {
        self.resolves.get()
    }
}

impl Debug for GlyphRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphRun")
            .field("line", &self.line)
            .finish_non_exhaustive()
    }
}

// Sprites are offset vertically by whole device pixels, which holds only while there is one
// vertical variant.
const _: () = assert!(SUBPIXEL_VARIANTS_Y == 1);

struct ResolvedGlyphs {
    key: Option<ResolvedKey>,
    subpixel_rendering: SmallVec<[bool; 4]>,
    sprites: Vec<ResolvedSprite>,
}

#[derive(Clone, Copy, PartialEq)]
struct ResolvedKey {
    origin_x: Pixels,
    scale_factor: f32,
    dilation: u8,
    atlas_generation: u64,
}

#[derive(Clone, Copy)]
enum ResolvedKind {
    Monochrome,
    Subpixel,
    Polychrome,
}

#[derive(Clone, Copy)]
struct ResolvedSprite {
    kind: ResolvedKind,
    x: ScaledPixels,
    glyph_y: Pixels,
    raster_y: ScaledPixels,
    size: Size<ScaledPixels>,
    tile: AtlasTile,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(missing_docs)]
pub struct DispatchEventResult {
    pub propagate: bool,
    pub default_prevented: bool,
    /// Whether a [`FileDropEvent::Submit`] released the platform's drag in the window, even if no listener wanted it.
    /// It is false if the app had stopped or replaced that drag, so its source must not hear of a success.
    pub file_drop_accepted: bool,
}

impl Window {
    pub(crate) fn was_view_rendered(&self, view_id: EntityId) -> bool {
        self.rendered_frame
            .dispatch_tree
            .view_path_reversed(view_id)
            .next()
            .is_some()
    }

    fn mark_view_dirty(&mut self, view_id: EntityId) {
        // Entities read during a draw may have no dispatch node of their own.
        if self.dirty_views.insert(view_id) {
            for ancestor in self
                .rendered_frame
                .dispatch_tree
                .view_path_reversed(view_id)
                .skip(1)
            {
                if !self.dirty_views.insert(ancestor) {
                    break;
                }
            }
        }
    }

    pub(crate) fn refresh_visibility(&mut self, cx: &mut App) {
        let visibility = self.platform_window.visibility();
        if self.visibility != visibility {
            self.visibility = visibility;
            self.memory_visibility_changed(visibility, cx);
            #[cfg(feature = "profiler")]
            profiler::journal::record_window_visibility(self.handle.window_id(), visibility);
            self.visibility_observers
                .clone()
                .retain(|callback| callback(visibility, self, cx));
        }
        #[cfg(feature = "profiler")]
        if self.invalidator.is_dirty() || self.needs_present.get().is_pending() {
            profiler::journal::record_frame_pending(self.handle.window_id(), Instant::now());
        }
    }

    /// This window's part of [`App::debug_state`].
    ///
    /// Values GPUI caches are reported next to what the platform reports now,
    /// so a stale cache shows up as a mismatch.
    pub(crate) fn debug_state(&self) -> serde_json::Value {
        let platform_window = &self.platform_window;
        serde_json::json!({
            "id": self.handle.window_id().as_u64(),
            "title": platform_window.get_title(),
            "bounds": platform_window.bounds(),
            "window_bounds": format!("{:?}", platform_window.window_bounds()),
            "content_size": platform_window.content_size(),
            "viewport_size": self.viewport_size,
            "scale_factor": {
                "cached": self.scale_factor,
                "platform": platform_window.scale_factor(),
            },
            "display_id": {
                "cached": self.display_id.map(u64::from),
                "platform": platform_window.display().map(|display| u64::from(display.id())),
            },
            "active": {
                "cached": self.active.get(),
                "platform": platform_window.is_active(),
            },
            "hovered": {
                "cached": self.hovered.get(),
                "platform": platform_window.is_hovered(),
            },
            "visibility": {
                "cached": format!("{:?}", self.visibility),
                "platform": format!("{:?}", platform_window.visibility()),
            },
            "appearance": {
                "cached": format!("{:?}", self.appearance),
                "platform": format!("{:?}", platform_window.appearance()),
            },
            "is_fullscreen": platform_window.is_fullscreen(),
            "is_maximized": platform_window.is_maximized(),
            "mouse_position": {
                "cached": self.pointer.last_position(),
                "platform": platform_window.mouse_position(),
            },
            "modifiers": {
                "cached": self.modifiers,
                "platform": platform_window.modifiers(),
            },
            "cursor_style": self.pointer_frame().cursor_style(self),
            "frame": {
                "dirty": self.invalidator.is_dirty(),
                "needs_present": self.needs_present.get().is_pending(),
                "refreshing": self.refreshing,
                "next_frame_callbacks": self.next_frame_callbacks.borrow().len(),
            },
            "gpu": platform_window.gpu_specs(),
            "platform": platform_window.debug_state(),
        })
    }

    /// Whether the platform is presenting this window's frames (see
    /// [`WindowVisibility`]).
    pub fn visibility(&self) -> WindowVisibility {
        self.visibility
    }

    /// Whether frames drawn for this window will be shown.
    ///
    /// This is not the window's shown/hidden state: a shown window that is
    /// fully behind another window, minimized, or on a sleeping display is not
    /// visible here.
    pub fn is_visible(&self) -> bool {
        self.visibility.is_visible()
    }

    /// Registers a callback to be invoked when the window's visibility changes.
    pub fn observe_window_visibility(
        &self,
        mut callback: impl FnMut(WindowVisibility, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.visibility_observers
            .insert(Box::new(move |visibility, window, cx| {
                callback(visibility, window, cx);
                true
            }))
    }

    /// Registers a callback to be invoked when the window appearance changes.
    pub fn observe_window_appearance(
        &self,
        mut callback: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.appearance_observers
            .insert(Box::new(move |window, cx| {
                callback(window, cx);
                true
            }))
    }

    /// Registers a callback to be invoked when the window button layout changes.
    pub fn observe_button_layout_changed(
        &self,
        mut callback: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.button_layout_observers
            .insert(Box::new(move |window, cx| {
                callback(window, cx);
                true
            }))
    }

    /// Replaces the root entity of the window with a new one.
    pub fn replace_root<E>(
        &mut self,
        cx: &mut App,
        build_view: impl FnOnce(&mut Window, &mut Context<E>) -> E,
    ) -> Entity<E>
    where
        E: 'static + Render,
    {
        let view = cx.new(|cx| build_view(self, cx));
        self.root = Some(view.clone().into());
        self.refresh();
        view
    }

    /// Returns the root entity of the window, if it has one.
    pub fn root<E>(&self) -> Option<Option<Entity<E>>>
    where
        E: 'static + Render,
    {
        self.root
            .as_ref()
            .map(|view| view.clone().downcast::<E>().ok())
    }

    /// Obtain a handle to the window that belongs to this context.
    pub fn window_handle(&self) -> AnyWindowHandle {
        self.handle
    }

    /// Mark the window as dirty, scheduling it to be redrawn on the next frame.
    pub fn refresh(&mut self) {
        if self.invalidator.not_drawing() {
            self.refreshing = true;
            self.invalidator.set_dirty(true);
        }
    }

    /// Close this window.
    pub fn remove_window(&mut self) {
        self.removed = true;
        self.frame_feedback_observers
            .remove()
            .into_iter()
            .for_each(drop);
        self.gpu_completion_observers
            .remove()
            .into_iter()
            .for_each(drop);
    }

    /// Register a listener to be called when the given focus handle or one of its descendants receives focus.
    /// This does not fire if the given focus handle - or one of its descendants - was previously focused.
    /// Returns a subscription and persists until the subscription is dropped.
    pub fn on_focus_in(
        &mut self,
        handle: &FocusHandle,
        cx: &mut App,
        mut listener: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        let focus_id = handle.id;
        let (subscription, activate) =
            self.new_focus_listener(Box::new(move |event, window, cx| {
                if event.is_focus_in(focus_id) {
                    listener(window, cx);
                }
                true
            }));
        cx.defer(move |_| activate());
        subscription
    }

    /// Register a listener to be called when the given focus handle or one of its descendants loses focus.
    /// Returns a subscription and persists until the subscription is dropped.
    pub fn on_focus_out(
        &mut self,
        handle: &FocusHandle,
        cx: &mut App,
        mut listener: impl FnMut(FocusOutEvent, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        let focus_id = handle.id;
        let (subscription, activate) =
            self.new_focus_listener(Box::new(move |event, window, cx| {
                if let Some(blurred_id) = event.previous_focus_path.last().copied()
                    && event.is_focus_out(focus_id)
                {
                    let event = FocusOutEvent {
                        blurred: cx.weak_focus_handle(blurred_id),
                    };
                    listener(event, window, cx)
                }
                true
            }));
        cx.defer(move |_| activate());
        subscription
    }

    pub(crate) fn focus_id(&self) -> Option<FocusId> {
        self.focus
    }

    pub(crate) fn has_focus_in(&self, ids: &[FocusId]) -> bool {
        self.focus.is_some_and(|id| ids.contains(&id))
    }

    pub(crate) fn new_focus_listener(
        &mut self,
        listener: AnyWindowFocusListener,
    ) -> (Subscription, impl FnOnce() + 'static + use<>) {
        self.focus_listeners.insert_pending(listener)
    }

    pub(crate) fn new_focus_lost_listener(
        &mut self,
        listener: AnyObserver,
    ) -> (Subscription, impl FnOnce() + 'static + use<>) {
        self.focus_lost_listeners.insert_pending(listener)
    }

    /// Obtain the currently focused [`FocusHandle`]. If no elements are focused, returns `None`.
    pub fn focused(&self, cx: &App) -> Option<FocusHandle> {
        self.focus.and_then(|id| cx.focus_handle_for_id(id))
    }

    /// While focus-lost listeners are being dispatched, returns the closest ancestor of the
    /// previously focused element that can still receive focus, making it a suitable target
    /// for focus restoration. Returns `None` at all other times, or when no such ancestor exists.
    pub fn focus_lost_restore_target(&self, cx: &App) -> Option<FocusHandle> {
        let (_leaf, ancestors) = self.focus_lost_path.split_last()?;
        ancestors.iter().rev().find_map(|id| {
            self.rendered_frame.dispatch_tree.focusable_node_id(*id)?;
            cx.focus_handle_for_id(*id)
        })
    }

    /// Move focus to the element associated with the given [`FocusHandle`].
    pub fn focus(&mut self, handle: &FocusHandle, cx: &mut App) {
        self.set_focused_handle(handle, cx);
    }

    fn set_focused_handle(&mut self, handle: &FocusHandle, cx: &mut App) {
        if !self.focus_enabled || self.focus == Some(handle.id) {
            return;
        }

        self.end_composition_before_focusing_native_view(handle.id, cx);
        self.focus = Some(handle.id);
        self.sync_native_view_focus();
        self.focus_generation.advance();
        self.clear_pending_keystrokes(cx);

        self.refresh();
    }

    /// Remove focus from all elements within this context's window.
    pub fn blur(&mut self, cx: &mut App) {
        self.clear_pending_keystrokes(cx);

        if !self.focus_enabled {
            return;
        }

        if self.focus.is_some() {
            self.focus_generation.advance();
        }
        self.focus = None;
        self.sync_native_view_focus();
        self.refresh();
    }

    /// Blur the window and don't allow anything in it to be focused again.
    pub fn disable_focus(&mut self, cx: &mut App) {
        self.blur(cx);
        self.focus_enabled = false;
    }

    /// Move focus to next tab stop.
    pub fn focus_next(&mut self, cx: &mut App) {
        if !self.focus_enabled {
            return;
        }
        if !self.has_drawn() {
            if self.root.is_some() {
                let window = self.handle;
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        if !window.focus_enabled {
                            return;
                        }
                        window.draw_if_never_drawn(cx);
                        if let Some(handle) = window.tab_target(false) {
                            window.focus(&handle, cx);
                        }
                    });
                });
            }
            return;
        }

        if let Some(handle) = self.tab_target(false) {
            self.focus(&handle, cx)
        }
    }

    /// Move focus to previous tab stop.
    pub fn focus_prev(&mut self, cx: &mut App) {
        if !self.focus_enabled {
            return;
        }
        if !self.has_drawn() {
            if self.root.is_some() {
                let window = self.handle;
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        if !window.focus_enabled {
                            return;
                        }
                        window.draw_if_never_drawn(cx);
                        if let Some(handle) = window.tab_target(true) {
                            window.focus(&handle, cx);
                        }
                    });
                });
            }
            return;
        }

        if let Some(handle) = self.tab_target(true) {
            self.focus(&handle, cx)
        }
    }

    /// Accessor for the text system.
    pub fn text_system(&self) -> &Rc<WindowTextSystem> {
        &self.text_system
    }

    /// The current text style. Which is composed of all the style refinements provided to `with_text_style`.
    pub fn text_style(&self) -> TextStyle {
        let mut style = TextStyle::default();
        for refinement in &self.text_style_stack {
            style.refine(refinement);
        }
        style
    }

    pub(crate) fn text_trim(&self) -> crate::TextTrim {
        self.text_style_stack
            .iter()
            .rev()
            .find_map(|style| style.text_trim)
            .unwrap_or_default()
    }

    pub(crate) fn with_text_fade<R>(
        &mut self,
        bounds: Bounds<Pixels>,
        width: Pixels,
        paint: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let mut physical_clip = self.physical_content_bounds();
        if let Some(scope) = self.present_scope {
            physical_clip = Bounds::from_corners(
                scope.map.inverse(scope.clip.origin),
                scope.map.inverse(scope.clip.bottom_right()),
            );
        }
        // Inverse-map the vertical extent before with_content_mask applies the scope.
        let mask = Bounds::from_corners(
            point(bounds.left(), physical_clip.top()),
            point(bounds.right(), physical_clip.bottom()),
        );
        let visible = self.mirror.bounds(bounds).intersect(&physical_clip);
        let previous = self.text_fade_clip.replace((visible, width));
        let previous_fade = mem::take(&mut self.text_edge_fade);
        let value = self.with_content_mask(Some(ContentMask { bounds: mask }), paint);
        self.text_edge_fade = previous_fade;
        self.text_fade_clip = previous;
        value
    }

    pub(crate) fn align_faded_text(&self) -> bool {
        self.text_fade_clip.is_some()
            && (!self.mirror.enabled || self.mirror.region_delta().is_some())
    }

    pub(crate) fn set_text_fade_row(&mut self, row: Bounds<Pixels>) {
        if let Some((clip, width)) = self.text_fade_clip {
            // Mirroring snaps translations. Other coordinate shifts can still round in f32.
            let tolerance = if self.mirror.enabled && self.mirror.region_delta().is_none() {
                px(0.5 / self.scale_factor() + 0.001)
            } else {
                px(0.01)
            };
            self.text_edge_fade = text_edge_fade(clip, self.mirror.bounds(row), width, tolerance)
                .map(|value| value * self.scale_factor());
        }
    }

    /// Check if the platform window is maximized.
    ///
    /// On some platforms (namely Windows) this is different than the bounds being the size of the display
    pub fn is_maximized(&self) -> bool {
        self.platform_window.is_maximized()
    }

    /// Requests a window decoration style on X11 or Wayland.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub fn request_decorations(&self, decorations: WindowDecorations) {
        self.platform_window.request_decorations(decorations);
    }

    /// Set the exclusive zone for a layer-shell surface: how much screen space it
    /// reserves so other surfaces avoid occluding it (e.g. a panel reserving space).
    /// Positive values reserve that distance from the anchored edge, 0 lets the
    /// surface be moved out of others' exclusive zones, and -1 ignores reserved
    /// space and may extend under other surfaces. (Wayland layer-shell windows only)
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    pub fn set_exclusive_zone(&self, zone: Pixels) {
        self.platform_window.set_exclusive_zone(zone);
    }

    /// Set which anchored edge a layer-shell surface's exclusive zone applies to.
    /// This is only needed to disambiguate a corner-anchored surface; otherwise the
    /// edge is deduced from the anchor. The edge must be a single edge the surface
    /// is anchored to, or it is ignored. (Wayland layer-shell windows only)
    #[cfg(all(target_os = "linux", feature = "wayland"))]
    pub fn set_exclusive_edge(&self, edge: crate::layer_shell::Anchor) {
        self.platform_window.set_exclusive_edge(edge);
    }

    /// Start an interactive window resize operation if this window is resizable.
    pub fn start_window_resize(&self, edge: ResizeEdge) {
        if self.is_resizable {
            self.platform_window.start_window_resize(edge);
        }
    }

    /// Sets the window's input region, the area that receives pointer
    /// and touch input. Events outside it pass through to whatever is below the window.
    /// Supported on Wayland and X11 with the SHAPE input extension.
    ///
    /// - `Some(rects)` restricts input to the union of `rects`, in window coordinates.
    /// - `Some(&[])` is an empty region, so the window receives no pointer or touch input.
    /// - `None` resets the region to the default, so the whole window receives input again.
    pub fn set_input_region(&self, region: Option<&[Bounds<Pixels>]>) {
        self.platform_window.set_input_region(region);
    }

    /// Return the `WindowBounds` to indicate that how a window should be opened
    /// after it has been closed
    pub fn window_bounds(&self) -> WindowBounds {
        self.platform_window.window_bounds()
    }

    pub(crate) fn display_id(&self) -> Option<DisplayId> {
        self.display_id
    }

    /// Returns the window bounds excluding client-side decoration insets.
    pub fn inner_window_bounds(&self) -> WindowBounds {
        self.platform_window.inner_window_bounds()
    }

    /// Encode the window's native restorable state into an opaque blob.
    /// Returns `None` on platforms without native state restoration or if encoding fails.
    pub fn native_window_state(&self) -> Option<Vec<u8>> {
        self.platform_window.native_window_state()
    }

    /// Restore the window's native state from a blob previously produced
    /// by [`Window::native_window_state`]. A no-op on platforms without native state restoration.
    pub fn restore_native_window_state(&self, state: &[u8]) {
        self.platform_window.restore_native_window_state(state);
    }

    /// Dispatch the given action on the currently focused element.
    pub fn dispatch_action(&mut self, action: Box<dyn Action>, cx: &mut App) {
        let focus_id = self.focused(cx).map(|handle| handle.id);

        let window = self.handle;
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    window.draw_if_never_drawn(cx);
                    let node_id = window.focus_node_id_in_rendered_frame(focus_id);
                    window.dispatch_action_on_node(node_id, action.as_ref(), cx);
                })
                .with_context(|| format!("dispatching action for window {:?}", window.window_id()))
                .log_err();
        })
    }

    /// Schedules the given function to be run at the end of the current effect cycle, allowing entities
    /// that are currently on the stack to be returned to the app.
    pub fn defer(&self, cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
        let handle = self.handle;
        cx.defer(move |cx| {
            handle.update(cx, |_, window, cx| f(window, cx)).ok();
        });
    }

    /// Subscribe to events emitted by a entity.
    /// The entity to which you're subscribing must implement the [`EventEmitter`] trait.
    /// The callback will be invoked a handle to the emitting entity, the event, and a window context for the current window.
    pub fn observe<T: 'static>(
        &mut self,
        observed: &Entity<T>,
        cx: &mut App,
        mut on_notify: impl FnMut(Entity<T>, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        let entity_id = observed.entity_id();
        let observed = observed.downgrade();
        let window_handle = self.handle;
        cx.new_observer(
            entity_id,
            Box::new(move |cx| {
                window_handle
                    .update(cx, |_, window, cx| {
                        if let Some(handle) = observed.upgrade() {
                            on_notify(handle, window, cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
            }),
        )
    }

    /// Subscribe to events emitted by a entity.
    /// The entity to which you're subscribing must implement the [`EventEmitter`] trait.
    /// The callback will be invoked a handle to the emitting entity, the event, and a window context for the current window.
    pub fn subscribe<Emitter, Evt>(
        &mut self,
        entity: &Entity<Emitter>,
        cx: &mut App,
        mut on_event: impl FnMut(Entity<Emitter>, &Evt, &mut Window, &mut App) + 'static,
    ) -> Subscription
    where
        Emitter: EventEmitter<Evt>,
        Evt: 'static,
    {
        let entity_id = entity.entity_id();
        let handle = entity.downgrade();
        let window_handle = self.handle;
        cx.new_subscription(
            entity_id,
            (
                TypeId::of::<Evt>(),
                Box::new(move |event, cx| {
                    window_handle
                        .update(cx, |_, window, cx| {
                            if let Some(entity) = handle.upgrade() {
                                let event = event.downcast_ref().expect("invalid event type");
                                on_event(entity, event, window, cx);
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false)
                }),
            ),
        )
    }

    /// Register a callback to be invoked when the given `Entity` is released.
    pub fn observe_release<T>(
        &self,
        entity: &Entity<T>,
        cx: &mut App,
        on_release: impl FnOnce(&mut T, &mut Window, &mut App) + 'static,
    ) -> Subscription
    where
        T: 'static,
    {
        let entity_id = entity.entity_id();
        let window_handle = self.handle;
        cx.release_listeners.insert(
            entity_id,
            Box::new(move |entity, cx| {
                let entity = entity.downcast_mut().expect("invalid entity type");
                let _ = window_handle.update(cx, |_, window, cx| on_release(entity, window, cx));
            }),
        )
    }

    /// Creates an [`AsyncWindowContext`], which has a static lifetime and can be held across
    /// await points in async code.
    pub fn to_async(&self, cx: &App) -> AsyncWindowContext {
        AsyncWindowContext::new_context(cx.to_async(), self.handle)
    }

    /// Schedule the given closure to be run directly after the current frame is rendered.
    pub fn on_next_frame(&self, callback: impl FnOnce(&mut Window, &mut App) + 'static) {
        RefCell::borrow_mut(&self.next_frame_callbacks).push(Box::new(callback));
        self.platform_window.schedule_frame();
        // Next-frame callbacks create frame demand without dirtying the
        // window, so the platform's frame source must be woken explicitly.
        self.invalidator.wake_platform();
    }

    /// Schedule a frame to be drawn on the next animation frame.
    ///
    /// This is useful for elements that need to animate continuously, such as a video player or an animated GIF.
    /// It will cause the window to redraw on the next frame, even if no other changes have occurred.
    ///
    /// If called from within a view, it will notify that view on the next frame. Otherwise, it will refresh the entire window.
    ///
    /// Callers driving purely decorative animations (spinners, pulses, and the
    /// like) should prefer [`AnimationExt::with_animation`](crate::AnimationExt::with_animation),
    /// which automatically respects [`App::reduce_motion`]. When using this
    /// method directly for decorative motion, check [`App::reduce_motion`]
    /// and skip the frame request when it is set.
    pub fn request_animation_frame(&self) {
        let entity = self.current_view();
        self.on_next_frame(move |_, cx| cx.notify(entity));
    }

    /// Starts a frame that presents the rendered scene again, with its animations at the new time.
    pub(crate) fn tick_scene_animations(&mut self, cx: &App) {
        self.frame_time = cx.background_executor().now();
        self.advance_scene_animations(cx);
    }

    /// Moves the scene's animations to this frame's time. A drawn frame keeps the time it drew at.
    fn advance_scene_animations(&mut self, cx: &App) {
        let elapsed = self
            .frame_time()
            .saturating_duration_since(cx.synced_animation_epoch);
        self.rendered_frame.scene.advance_animations(elapsed);
    }

    /// Runs all callbacks scheduled via [`Self::on_next_frame`], returning how many ran.
    ///
    /// This only runs callbacks. Use [`crate::TestAppContext::run_frame`]
    /// to deliver a scheduled platform frame including drawing and presentation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn run_next_frame_callbacks(&mut self, cx: &mut App) -> usize {
        let callbacks = self.next_frame_callbacks.take();
        let count = callbacks.len();
        for callback in callbacks {
            callback(self, cx);
        }
        count
    }

    /// Runs queued callbacks without delivering a platform frame.
    #[cfg(any(test, feature = "test-support"))]
    #[deprecated(
        since = "0.4.0",
        note = "use run_next_frame_callbacks for callbacks only, or TestAppContext::run_frame between updates for scheduled frames"
    )]
    pub fn simulate_next_frame(&mut self, cx: &mut App) -> usize {
        self.run_next_frame_callbacks(cx)
    }

    /// Spawn the future returned by the given closure on the application thread pool.
    /// The closure is provided a handle to the current window and an `AsyncWindowContext` for
    /// use within your future.
    #[track_caller]
    pub fn spawn<AsyncFn, R>(&self, cx: &App, f: AsyncFn) -> Task<R>
    where
        R: 'static,
        AsyncFn: AsyncFnOnce(&mut AsyncWindowContext) -> R + 'static,
    {
        let handle = self.handle;
        cx.spawn(async move |app| {
            let mut async_window_cx = AsyncWindowContext::new_context(app.clone(), handle);
            f(&mut async_window_cx).await
        })
    }

    /// Spawn the future returned by the given closure on the application thread
    /// pool, with the given priority. The closure is provided a handle to the
    /// current window and an `AsyncWindowContext` for use within your future.
    #[track_caller]
    pub fn spawn_with_priority<AsyncFn, R>(
        &self,
        priority: Priority,
        cx: &App,
        f: AsyncFn,
    ) -> Task<R>
    where
        R: 'static,
        AsyncFn: AsyncFnOnce(&mut AsyncWindowContext) -> R + 'static,
    {
        let handle = self.handle;
        cx.spawn_with_priority(priority, async move |app| {
            let mut async_window_cx = AsyncWindowContext::new_context(app.clone(), handle);
            f(&mut async_window_cx).await
        })
    }

    /// Notify the window that its bounds have changed.
    ///
    /// This updates internal state like `viewport_size` and `scale_factor` from
    /// the platform window, then notifies observers. Normally called automatically
    /// by the platform's resize callback, but exposed publicly for test infrastructure.
    pub fn bounds_changed(&mut self, cx: &mut App) {
        let scale_factor = self.platform_window.scale_factor();
        if self.scale_factor != scale_factor {
            self.scale_factor = scale_factor;
            if let Some(layout_engine) = self.layout_engine.as_mut() {
                layout_engine.clear_layout_cache();
            }
        }
        self.viewport_size = self.platform_window.content_size();
        cx.sync_window_update_display(self);
        self.pointer
            .sync_position(self.platform_window.mouse_position());

        self.refresh();

        self.bounds_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    fn display_changed(handle: AnyWindowHandle, cx: &mut App) {
        let moved_to = handle
            .update(cx, |_, window, _| {
                let display_id = window.platform_window.display().map(|display| display.id());
                let moved = display_id != window.display_id;
                window.display_id = display_id;
                moved.then_some(display_id)
            })
            .with_context(|| {
                format!(
                    "handling display change for window {:?}",
                    handle.window_id()
                )
            })
            .log_err()
            .flatten();
        let Some(display_id) = moved_to else {
            return;
        };
        // The platform's notifications about the window and about displays
        // arrive in no guaranteed order, so make sure App knows the display
        // before the window's observers read its state.
        if let Some(display_id) = display_id
            && !cx.knows_display(display_id)
        {
            cx.displays_changed();
        }
        handle
            .update(cx, |_, window, cx| window.notify_display_observers(cx))
            .with_context(|| {
                format!(
                    "notifying display observers for window {:?}",
                    handle.window_id()
                )
            })
            .log_err();
    }

    pub(crate) fn notify_display_observers(&mut self, cx: &mut App) {
        self.display_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    /// The time between refreshes of the display the window is on, as of the
    /// platform's last display change notification. Variable refresh rate
    /// displays report their maximum rate. Returns `None` when the platform
    /// doesn't report it.
    pub fn refresh_interval(&self, cx: &App) -> Option<Duration> {
        cx.display_refresh_interval(self.display_id?)
    }

    /// Registers a callback invoked when the window moves to another display
    /// or its display's properties change, for example its refresh
    /// interval. [`Self::refresh_interval`] already returns the new value
    /// when the callback runs.
    pub fn observe_window_display(
        &self,
        mut callback: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.display_observers.insert(Box::new(move |window, cx| {
            callback(window, cx);
            true
        }))
    }

    /// Returns the window's bounds as the platform reports them.
    ///
    /// What they cover and which coordinate space they use depends on the
    /// platform:
    /// - macOS: the outer frame, including a native titlebar, relative to the
    ///   window's display.
    /// - Windows: the client area, in the scaled virtual-desktop coordinates
    ///   that [`PlatformDisplay::bounds`] also uses.
    /// - X11: the window including client-side decoration insets, in X screen
    ///   coordinates.
    /// - Wayland: the surface. Compositors don't report where they place a
    ///   window, so the origin can be the one requested at creation rather than
    ///   the actual position.
    /// - Web: the canvas, with a zero origin.
    ///
    /// The size equals [`Self::viewport_size`] except on macOS when the
    /// window has an opaque native titlebar.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.platform_window.bounds()
    }

    /// Returns the regions of this window obscured by system UI and the keyboard.
    pub fn insets(&self) -> WindowInsets {
        self.platform_window.insets()
    }

    /// Renders the current frame's scene to a texture without presenting it to the screen.
    /// Draw a fresh frame first if a tile used by this scene was evicted.
    #[cfg(any(test, feature = "headless-renderer"))]
    pub fn render_to_image(&self) -> anyhow::Result<crate::BgraImage> {
        anyhow::ensure!(
            !self.rendered_images_evicted(),
            "redraw required after image eviction"
        );
        self.platform_window
            .render_to_image(&self.rendered_frame.scene)
    }

    /// Re-encodes the rendered frame's paint records into a cleared scene.
    #[cfg(any(test, feature = "test-support"))]
    pub fn replay_rendered_paint(&self, scene: &mut Scene) {
        self.frame_records.replay_root(scene);
    }

    /// Borrows the most recently rendered frame's scene, so benchmarks can validate their
    /// output and report batch counts without cloning it, and tools can inspect it.
    #[cfg(any(
        test,
        feature = "test-support",
        feature = "bench-support",
        feature = "devtools"
    ))]
    pub fn rendered_scene(&self) -> &Scene {
        &self.rendered_frame.scene
    }

    /// Returns the most recently rendered frame's hitboxes, back to front.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn rendered_hitboxes(&self) -> &[Hitbox] {
        &self.rendered_frame.pointer.hitboxes
    }

    /// Returns the bounds of each element painted with a
    /// [`debug_selector`](crate::InteractiveElement::debug_selector) in the most recently rendered
    /// frame, in paint order. Release builds only record them with the `devtools` feature.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn rendered_debug_bounds(&self) -> impl Iterator<Item = (&str, Bounds<Pixels>)> {
        self.rendered_frame
            .debug_bounds_records
            .iter()
            .map(|(selector, bounds)| (selector.as_str(), *bounds))
    }

    /// Returns how many cached views the most recently rendered frame reused.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn frame_cache_stats(&self) -> FrameCacheStats {
        self.rendered_frame.cache_stats
    }

    /// Returns a number that identifies the most recently rendered frame and grows with each one.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn rendered_frame_id(&self) -> u64 {
        self.rendered_frame.frame_id
    }

    /// Returns the text of the most recently rendered frame, in paint order.
    ///
    /// Windows only record it while [`Self::set_a11y_inspected`] is on.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn rendered_texts(&self) -> &[PaintedText] {
        &self.rendered_frame.painted_texts
    }

    /// Makes room in this window's frame statistics for frames of up to an hour, so that a slow
    /// frame allocates no more than a fast one. Without the `profiler` feature there are no such
    /// statistics.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn reserve_frame_statistics(&mut self) {
        #[cfg(feature = "profiler")]
        self.window_profiler.reserve_durations();
    }

    #[cfg(any(
        test,
        feature = "devtools",
        all(debug_assertions, feature = "test-support")
    ))]
    pub(crate) fn record_debug_bounds(&mut self, selector: String, bounds: Bounds<Pixels>) {
        self.frame_records
            .add_effect(PaintEffect::DebugBounds(selector.clone(), bounds));
        self.next_frame.record_debug_bounds(selector, bounds);
    }

    /// Starts the record of a line of text and returns its index, with which
    /// [`Self::record_text_row`] adds rows. `None` while no text is recorded.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub(crate) fn record_text(&mut self, text: &SharedString, font_size: Pixels) -> Option<usize> {
        if !self.a11y.is_inspected() {
            return None;
        }
        let clip = if self.mirror.enabled {
            self.mirror.physical_mask()
        } else {
            self.content_mask().bounds
        };
        self.next_frame.painted_texts.push(PaintedText {
            text: text.clone(),
            font_size,
            rows: SmallVec::new(),
            clip,
        });
        Some(self.next_frame.painted_texts.len() - 1)
    }

    /// Adds the painted bounds of a visual row to the text that [`Self::record_text`] started.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub(crate) fn record_text_row(&mut self, record: Option<usize>, row: Bounds<Pixels>) {
        let row = self.mirror.bounds(row);
        if let Some(text) = record.and_then(|index| self.next_frame.painted_texts.get_mut(index)) {
            text.rows.push(row);
        }
    }

    #[cfg(not(any(test, feature = "test-support", feature = "devtools")))]
    pub(crate) fn record_text(&mut self, _: &SharedString, _: Pixels) -> Option<usize> {
        None
    }

    #[cfg(not(any(test, feature = "test-support", feature = "devtools")))]
    pub(crate) fn record_text_row(&mut self, _: Option<usize>, _: Bounds<Pixels>) {}

    /// Acts on an accessibility node of the most recently rendered frame, as assistive technology
    /// would. Unknown nodes and actions without a listener are ignored.
    #[cfg(all(
        not(target_family = "wasm"),
        any(test, feature = "test-support", feature = "devtools")
    ))]
    pub fn perform_a11y_action(&mut self, request: accesskit::ActionRequest, cx: &mut App) {
        self.handle_a11y_action(request, cx);
    }

    /// Returns the last accessibility tree this window built, with what made each node.
    ///
    /// Windows only build it while assistive technology is connected or
    /// [`Self::set_a11y_inspected`] is on.
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn last_a11y_update(&self) -> Option<A11yUpdate<'_>> {
        self.a11y.last_update()
    }

    /// Builds the accessibility tree from the next frame on, even without assistive technology, for
    /// [`Self::last_a11y_update`]. The platform doesn't receive a tree it didn't request.
    ///
    /// It does nothing in an app made by
    /// [`Application::new_inaccessible`](crate::Application::new_inaccessible).
    #[cfg(any(test, feature = "test-support", feature = "devtools"))]
    pub fn set_a11y_inspected(&mut self, inspected: bool) {
        self.a11y.set_inspected(inspected);
        self.refresh();
    }

    /// Returns the quads in the most recently rendered frame's scene, so tests can assert on
    /// painted output without rasterizing the frame. Quad bounds are in scaled pixels and are
    /// not clipped; each quad carries the content mask it will be clipped to when drawn. Quads
    /// whose bounds don't intersect their content mask are culled at paint time and won't appear.
    /// Each quad is returned as painted, before the scene's border split, at its first piece's order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn painted_quads(&self) -> Vec<Quad> {
        self.rendered_frame.scene.logical_quads()
    }

    /// Returns the underlines in the most recently rendered frame's scene.
    #[cfg(any(test, feature = "test-support"))]
    pub fn painted_underlines(&self) -> Vec<Underline> {
        self.rendered_frame.scene.underlines.clone()
    }

    /// Requests a new size for the window's content area without requesting a
    /// move.
    ///
    /// The size has the same meaning as [`Self::viewport_size`]. The platform
    /// or window manager may still move the window. To restore geometry read
    /// from [`Self::bounds`], use [`Self::set_bounds`] instead.
    pub fn resize(&mut self, size: Size<Pixels>) {
        self.resize_requested |= size != self.viewport_size;
        self.platform_window.resize(size);
    }

    /// Requests new bounds (origin and size) for the window.
    ///
    /// `bounds` uses the same terms as [`Self::bounds`], so passing back saved
    /// bounds restores them. The size can therefore differ from the one
    /// [`Self::resize`] takes. How `display_id` is used depends on the platform:
    /// - macOS: `bounds` is relative to that display (the window's current
    ///   display when `None`), so it chooses where the window goes.
    /// - Windows: `bounds` is in virtual-desktop coordinates, so its origin
    ///   chooses where the window goes. `display_id` only selects the scale
    ///   factor used to convert it (the window's current one when `None`).
    /// - X11: ignored. The move is best-effort within the window's X screen.
    ///
    /// Bounds updates are asynchronous on native desktop backends and subject
    /// to platform and window-manager constraints. On backends that honor
    /// `display_id` (macOS, Windows, and `TestWindow`), ignored when an
    /// explicit `Some(display_id)` is not currently connected. Ignored while
    /// the window is fullscreen (and while maximized or minimized on Windows,
    /// or maximized on X11 and `TestWindow`). Platforms that cannot position top-level windows
    /// (such as Wayland, web, and iOS) delegate to [`Self::resize`] when not
    /// fullscreen, which may itself be a no-op (for example on iOS).
    pub fn set_bounds(&mut self, bounds: Bounds<Pixels>, display_id: Option<DisplayId>) {
        self.resize_requested |= bounds.size != self.bounds().size;
        self.platform_window.set_bounds(bounds, display_id);
    }

    /// Returns whether or not the window is currently fullscreen
    pub fn is_fullscreen(&self) -> bool {
        self.platform_window.is_fullscreen()
    }

    /// Returns whether the window is currently in simple (borderless) fullscreen,
    /// where it covers the entire screen including the menu bar and notch area.
    /// Always `false` on platforms other than macOS.
    #[cfg(target_os = "macos")]
    pub fn is_simple_fullscreen(&self) -> bool {
        self.platform_window.is_simple_fullscreen()
    }

    pub(crate) fn appearance_changed(&mut self, cx: &mut App) {
        self.appearance = self.platform_window.appearance();

        self.appearance_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    pub(crate) fn button_layout_changed(&mut self, cx: &mut App) {
        self.button_layout_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    pub(crate) fn frame_presented(&mut self, cx: &mut App) {
        self.frame_presented_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    /// Returns committed and presented frames, or `None` without feedback (all but Wayland).
    pub fn presented_frames(&self) -> Option<PresentedFrames> {
        self.platform_window.presented_frames()
    }

    /// Registers a callback for when [`Self::presented_frames`] advances; free until used.
    pub fn observe_frame_presented(
        &mut self,
        cx: &App,
        mut callback: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        if !self.frame_presented_hooked {
            self.frame_presented_hooked = true;
            let handle = self.handle;
            let mut cx = cx.to_async();
            self.platform_window.on_frame_presented(Box::new(move || {
                handle
                    .update(&mut cx, |_, window, cx| window.frame_presented(cx))
                    .log_err();
            }));
        }
        let (subscription, activate) =
            self.frame_presented_observers
                .insert_pending(Box::new(move |window, cx| {
                    callback(window, cx);
                    true
                }));
        activate();
        subscription
    }

    /// The ID of this window's actual draw traversal, or `None` outside it. Capture immutable painted-content metadata with this ID; submission later reports the token retained with the scene, including when that scene is replayed.
    pub fn current_draw_id(&self) -> Option<u64> {
        CURRENT_DRAW_ID
            .with(|current| current.get())
            .filter(|(window, _)| *window == self.handle.window_id())
            .map(|(_, draw)| draw)
    }

    /// Observes successful scene submissions and exact per-ID terminal outcomes. Returns `None` on unsupported backends/compositors. Keep one subscription per window lifetime and bound any application metadata retained for missing feedback. Missing feedback is unavailable, never a synthetic discard.
    pub fn observe_frame_feedback(
        &mut self,
        cx: &App,
        mut callback: impl FnMut(FrameFeedbackEvent, &mut Window, &mut App) + 'static,
    ) -> Option<Subscription> {
        if self.removed || !self.platform_window.frame_feedback_supported() {
            return None;
        }
        if !self.frame_feedback_hooked {
            self.frame_feedback_hooked = true;
            let handle = self.handle;
            let mut cx = cx.to_async();
            self.platform_window
                .on_frame_terminal(Box::new(move |terminal| {
                    // A terminal event arriving after window removal has no subscriber.
                    let _ = handle.update(&mut cx, |_, window, cx| {
                        window.frame_feedback(FrameFeedbackEvent::Terminal(terminal), cx);
                    });
                }));
        }
        let (subscription, activate) =
            self.frame_feedback_observers
                .insert_pending(Box::new(move |event, window, cx| {
                    callback(event, window, cx);
                    true
                }));
        activate();
        Some(subscription)
    }

    /// Observes per-frame GPU completion. Returns `None` where the backend reports none; the fence watcher runs only while observed.
    pub fn observe_gpu_completion(
        &mut self,
        cx: &App,
        mut callback: impl FnMut(GpuCompletion, &mut Window, &mut App) + 'static,
    ) -> Option<Subscription> {
        if self.removed || !self.platform_window.gpu_completion_supported() {
            return None;
        }
        if !self.gpu_completion_hooked {
            self.gpu_completion_hooked = true;
            let handle = self.handle;
            let mut cx = cx.to_async();
            self.platform_window
                .on_gpu_completion(Some(Box::new(move |completion| {
                    let _ = handle.update(&mut cx, |_, window, cx| {
                        window.gpu_completion(completion, cx);
                    });
                })));
        }
        let (subscription, activate) = self.gpu_completion_observers.insert_pending(Box::new(
            move |completion, window, cx| {
                callback(completion, window, cx);
                true
            },
        ));
        activate();
        Some(subscription)
    }

    fn gpu_completion(&mut self, completion: GpuCompletion, cx: &mut App) {
        let mut live = 0;
        self.gpu_completion_observers.clone().retain(|callback| {
            let keep = !self.removed && callback(completion, self, cx);
            live += usize::from(keep);
            keep
        });
        // The last observer left, so the platform stops tracking frames until someone observes again.
        if live == 0 && self.gpu_completion_hooked {
            self.gpu_completion_hooked = false;
            self.platform_window.on_gpu_completion(None);
        }
    }

    fn frame_feedback(&mut self, event: FrameFeedbackEvent, cx: &mut App) {
        self.frame_feedback_observers.clone().retain(|callback| {
            if self.removed {
                return false;
            }
            callback(event, self, cx) && !self.removed
        });
        if self.removed {
            self.frame_feedback_observers
                .remove()
                .into_iter()
                .for_each(drop);
        }
    }

    /// Returns the appearance of the current window.
    pub fn appearance(&self) -> WindowAppearance {
        self.appearance
    }

    /// Returns the size of the drawable area within the window.
    pub fn viewport_size(&self) -> Size<Pixels> {
        self.viewport_size
    }

    /// Returns the platform's visible viewport in window-local logical pixels.
    ///
    /// Unlike `viewport_size`, this can shrink or move when the keyboard opens.
    /// During drawing this is a consistent frame snapshot. Outside drawing it
    /// reflects the latest platform sample, not a synchronous geometry query.
    pub fn visual_viewport_bounds(&self) -> Bounds<Pixels> {
        self.platform_window.visual_viewport_bounds()
    }

    /// Returns a conservative rectangle avoiding platform-known obscured content.
    ///
    /// Intersects the visual viewport with the full layout area inset by system
    /// safe areas and keyboard occlusion. Unknown overlays cannot be excluded.
    pub fn fully_visible_bounds(&self) -> Bounds<Pixels> {
        let insets = self.platform_window.insets().effective();
        let viewport = self.viewport_size();
        let left = insets.left.max(Pixels::ZERO).min(viewport.width);
        let top = insets.top.max(Pixels::ZERO).min(viewport.height);
        let right = (viewport.width - insets.right.max(Pixels::ZERO)).max(left);
        let bottom = (viewport.height - insets.bottom.max(Pixels::ZERO)).max(top);
        let safe_bounds = Bounds::from_corners(point(left, top), point(right, bottom));
        let mut visible = safe_bounds.intersect(&self.visual_viewport_bounds());
        visible.size.width = visible.size.width.max(Pixels::ZERO);
        visible.size.height = visible.size.height.max(Pixels::ZERO);
        visible
    }

    /// Requests the virtual keyboard for the currently focused text input.
    ///
    /// Call from a user gesture on platforms that require one. The platform may
    /// decline the request; this does not change focus or the layout viewport.
    pub fn request_virtual_keyboard(&self) {
        self.platform_window.show_soft_keyboard();
    }

    /// Requests dismissal of the virtual keyboard without changing GPUI focus.
    pub fn dismiss_virtual_keyboard(&self) {
        self.platform_window.hide_soft_keyboard();
    }

    /// Returns whether this window is focused by the operating system (receiving key events).
    pub fn is_window_active(&self) -> bool {
        self.active.get()
    }

    /// Returns whether this window is considered to be the window
    /// that currently owns the mouse cursor.
    /// On mac, this is equivalent to `is_window_active`.
    pub fn is_window_hovered(&self) -> bool {
        self.hovered.get()
    }

    /// Toggle zoom on the window.
    pub fn zoom_window(&self) {
        self.platform_window.zoom();
    }

    /// Opens the native title bar context menu, useful when implementing client side decorations (Wayland and X11)
    pub fn show_window_menu(&self, position: Point<Pixels>) {
        self.platform_window.show_window_menu(position)
    }

    /// Handle window movement for Linux and macOS.
    /// Tells the compositor to take control of window movement (Wayland and X11)
    ///
    /// Events may not be received during a move operation.
    pub fn start_window_move(&self) {
        self.platform_window.start_window_move()
    }

    /// Sets the width of invisible client-side decorations.
    pub fn set_client_inset(&mut self, inset: Pixels) {
        self.client_inset = Some(inset);
        self.platform_window.set_client_inset(inset);
    }

    /// Sets the client-drawn corner radii so platform effects can match the window's shape.
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), feature = "wayland"))]
    pub fn set_client_corner_radii(&mut self, radii: Corners<Pixels>) {
        self.platform_window.set_client_corner_radii(radii);
    }

    /// Returns the client_inset value by [`Self::set_client_inset`].
    pub fn client_inset(&self) -> Option<Pixels> {
        self.client_inset
    }

    /// Returns whether the application or the window system draws the decorations.
    pub fn window_decorations(&self) -> Decorations {
        self.platform_window.window_decorations()
    }

    /// Returns whether this window is resizable.
    pub fn is_resizable(&self) -> bool {
        self.is_resizable
    }

    /// Returns whether this window is minimizable.
    pub fn is_minimizable(&self) -> bool {
        self.is_minimizable
    }

    /// Returns the controls supported by the platform.
    pub fn window_controls(&self) -> WindowControls {
        self.platform_window.window_controls()
    }

    /// Updates the window's title at the platform level.
    pub fn set_window_title(&mut self, title: &str) {
        self.platform_window.set_title(title);
        self.a11y.set_window_title(title.to_string());
    }

    /// Sets the position of the macOS traffic light buttons.
    #[cfg(target_os = "macos")]
    pub fn set_traffic_light_position(&self, position: Point<Pixels>) {
        self.platform_window.set_traffic_light_position(position);
    }

    /// Shows or hides the native titlebar where supported. Currently only macOS
    /// supports this, and the change includes the traffic light buttons.
    pub fn set_native_titlebar_visibility(&self, visible: bool) {
        self.platform_window.set_native_titlebar_visibility(visible);
    }

    /// Sets the application identifier.
    pub fn set_app_id(&mut self, app_id: &str) {
        self.platform_window.set_app_id(app_id);
    }

    /// Sets the window background appearance.
    pub fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        self.platform_window
            .set_background_appearance(background_appearance);
    }

    /// Mark the window as dirty at the platform level.
    #[cfg(target_os = "macos")]
    pub fn set_window_edited(&mut self, edited: bool) {
        self.platform_window.set_edited(edited);
    }

    /// Set the path of the file this window represents.
    /// On macOS, this sets the window's accessibility document property (AXDocument).
    #[cfg(target_os = "macos")]
    pub fn set_document_path(&self, path: Option<&std::path::Path>) {
        self.platform_window.set_document_path(path);
    }

    /// Returns whether `preview_file` can show a preview in this window.
    pub fn can_preview_files(&self) -> bool {
        self.platform_window.can_preview_files()
    }

    /// Shows the platform's preview of a local file. Does nothing on platforms without one.
    /// Previewing the same file again closes the preview, and so do single-keystroke
    /// bindings for `toggle_action` while the preview has focus.
    /// On macOS, calls made during a key repeat are ignored, so holding the shortcut
    /// doesn't reopen the preview it just closed.
    pub fn preview_file(&self, path: &std::path::Path, toggle_action: &dyn Action) {
        // `Window::bindings_for_action` uses the stack from building the frame, which is
        // empty in an action handler, so look up the focused element's contexts instead.
        let dismiss_keystrokes = self
            .rendered_frame
            .dispatch_tree
            .bindings_for_action(toggle_action, &self.context_stack())
            .into_iter()
            .filter_map(|binding| match binding.keystrokes() {
                [keystroke] => Some(keystroke.clone()),
                _ => None,
            })
            .collect();
        self.platform_window.preview_file(path, dismiss_keystrokes);
    }

    /// Determine the display on which the window is visible.
    pub fn display(&self, cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
        cx.platform
            .displays()
            .into_iter()
            .find(|display| Some(display.id()) == self.display_id)
    }

    /// Show the platform character palette.
    #[cfg(target_os = "macos")]
    pub fn show_character_palette(&self) {
        self.platform_window.show_character_palette();
    }

    /// The scale factor of the display associated with the window. For example, it could
    /// return 2.0 for a "retina" display, indicating that each logical pixel should actually
    /// be rendered as two pixels on screen.
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Overrides the display scale factor for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        if self.scale_factor != scale_factor {
            self.scale_factor = scale_factor;
            if let Some(layout_engine) = self.layout_engine.as_mut() {
                layout_engine.clear_layout_cache();
            }
        }
        self.refresh();
    }

    /// The size of an em for the base font of the application. Adjusting this value allows the
    /// UI to scale, just like zooming a web page.
    pub fn rem_size(&self) -> Pixels {
        self.rem_size_override_stack
            .last()
            .copied()
            .unwrap_or(self.rem_size)
    }

    /// Sets the size of an em for the base font of the application. Adjusting this value allows the
    /// UI to scale, just like zooming a web page.
    pub fn set_rem_size(&mut self, rem_size: impl Into<Pixels>) {
        self.rem_size = rem_size.into();
    }

    /// Acquire a globally unique identifier for the given ElementId.
    /// Only valid for the duration of the provided closure.
    pub fn with_global_id<R>(
        &mut self,
        element_id: ElementId,
        f: impl FnOnce(&GlobalElementId, &mut Self) -> R,
    ) -> R {
        self.with_id(element_id, |this| {
            let global_id = this.element_id_stack.global_id();

            f(&global_id, this)
        })
    }

    /// Calls the provided closure with the element ID pushed on the stack.
    #[inline]
    pub fn with_id<R>(
        &mut self,
        element_id: impl Into<ElementId>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.element_id_stack.push(element_id.into());
        let result = f(self);
        self.element_id_stack.pop();
        result
    }

    /// Executes the provided function with the specified rem size.
    ///
    /// This method must only be called as part of element drawing.
    // This function is called in a highly recursive manner in editor
    // prepainting, make sure its inlined to reduce the stack burden
    #[inline]
    pub fn with_rem_size<F, R>(&mut self, rem_size: Option<impl Into<Pixels>>, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        self.invalidator.debug_assert_paint_or_prepaint();

        if let Some(rem_size) = rem_size {
            self.rem_size_override_stack.push(rem_size.into());
            let result = f(self);
            self.rem_size_override_stack.pop();
            result
        } else {
            f(self)
        }
    }

    /// The line height associated with the current text style.
    pub fn line_height(&self) -> Pixels {
        self.text_style().line_height_in_pixels(self.rem_size())
    }

    /// Rounds a logical value to the nearest device pixel.
    #[inline]
    pub fn pixel_snap(&self, value: Pixels) -> Pixels {
        px(round_to_device_pixel(value.0, self.scale_factor()) / self.scale_factor())
    }

    /// f64 variant of [`Self::pixel_snap`].
    #[inline]
    pub fn pixel_snap_f64(&self, value: f64) -> f64 {
        let scale_factor = f64::from(self.scale_factor());
        round_half_toward_zero_f64(value * scale_factor) / scale_factor
    }

    /// Snaps a bounds' origin and size to the nearest device pixel.
    #[inline]
    pub fn pixel_snap_bounds(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        bounds.map(|c| self.pixel_snap(c))
    }

    /// Snaps a point's coordinates to the nearest device pixel.
    #[inline]
    pub fn pixel_snap_point(&self, position: Point<Pixels>) -> Point<Pixels> {
        position.map(|c| self.pixel_snap(c))
    }

    /// Returns the device-space bounds used to paint an underline.
    ///
    /// The origin, the width and a straight underline's height snap to device pixels. A wavy
    /// underline is three times its unrounded thickness tall, so its wave scales with the
    /// requested thickness rather than with the rounded stroke.
    pub fn underline_bounds(
        &self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &UnderlineStyle,
    ) -> Bounds<ScaledPixels> {
        let scale_factor = self.scale_factor();
        let height = if style.wavy {
            self.wave_thickness(style.thickness) * 3.
        } else {
            self.snap_stroke(style.thickness)
        };
        Bounds {
            origin: origin.map(|c| ScaledPixels(round_to_device_pixel(c.0, scale_factor))),
            size: size(self.snap_stroke(width), height),
        }
    }

    /// Paints an underline excluding absolute device-space horizontal spans.
    pub fn paint_underline_with_exclusions(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &UnderlineStyle,
        exclusions: &[Range<ScaledPixels>],
    ) {
        self.invalidator.debug_assert_paint();
        let mut underline = self.underline(origin, width, style);
        let exclusions: SmallVec<[Range<ScaledPixels>; 4]> = if self.mirror.enabled {
            self.mirror.underline(&mut underline, self.mirror_mask());
            exclusions
                .iter()
                .map(|span| self.mirror.scaled_span(span.clone()))
                .collect()
        } else {
            exclusions.iter().cloned().collect()
        };
        let mut exclusions = exclusions;
        if let Some(scope) = self.present_scope {
            let mut primitive = Primitive::Underline(underline);
            self.present_primitive(&mut primitive);
            let Primitive::Underline(presented) = primitive else {
                unreachable!()
            };
            underline = presented;
            let offset = scope.map.offset.x.scale(self.scale_factor());
            for span in &mut exclusions {
                *span = span.start * scope.map.scale + offset..span.end * scope.map.scale + offset;
            }
        }
        if exclusions.is_empty() {
            self.insert_recorded_primitive(underline);
            return;
        }

        self.next_frame.scene.record_replay_bounds(underline.bounds);
        let bounds = underline.bounds.intersect(&underline.content_mask.bounds);
        if bounds.is_empty() {
            return;
        }

        let mut exclusions = exclusions
            .iter()
            .filter_map(|span| {
                let start = span.start.max(bounds.left());
                let end = span.end.min(bounds.right());
                (start < end).then_some(start..end)
            })
            .collect::<SmallVec<[_; 4]>>();
        if exclusions.is_empty() {
            self.insert_recorded_primitive(underline);
            return;
        }
        exclusions.sort_unstable_by_key(|span| span.start);

        let mut paint_span = |start, end| {
            self.insert_recorded_primitive(Underline {
                content_mask: ContentMask {
                    bounds: Bounds::from_corners(
                        point(start, bounds.top()),
                        point(end, bounds.bottom()),
                    ),
                },
                ..underline
            });
        };
        let mut start = bounds.left();
        for exclusion in exclusions {
            if start < exclusion.start {
                paint_span(start, exclusion.start);
            }
            start = start.max(exclusion.end);
        }
        if start < bounds.right() {
            paint_span(start, bounds.right());
        }
    }

    fn underline(&self, origin: Point<Pixels>, width: Pixels, style: &UnderlineStyle) -> Underline {
        Underline {
            order: 0,
            wave_thickness: self.wave_thickness(style.thickness),
            bounds: self.underline_bounds(origin, width, style),
            content_mask: self.snapped_content_mask(),
            color: style
                .color
                .unwrap_or_default()
                .opacity(self.element_opacity()),
            thickness: self.snap_stroke(style.thickness),
            wavy: style.wavy.into(),
        }
    }

    #[inline]
    fn snap_bounds(&self, bounds: Bounds<Pixels>) -> Bounds<ScaledPixels> {
        let scale_factor = self.scale_factor();
        let left = round_to_device_pixel(bounds.left().0, scale_factor);
        let top = round_to_device_pixel(bounds.top().0, scale_factor);
        let right = round_to_device_pixel(bounds.right().0, scale_factor).max(left);
        let bottom = round_to_device_pixel(bounds.bottom().0, scale_factor).max(top);
        Bounds::from_corners(
            point(ScaledPixels(left), ScaledPixels(top)),
            point(ScaledPixels(right), ScaledPixels(bottom)),
        )
    }

    /// Rounds half-to-zero but clamps any non-zero input up to 1 dp so thin strokes do not disappear.
    #[inline]
    fn snap_stroke(&self, value: Pixels) -> ScaledPixels {
        ScaledPixels(round_stroke_to_device_pixel(value.0, self.scale_factor()))
    }

    /// Scales a stroke to device pixels without rounding, for the geometry of a wavy underline.
    #[inline]
    fn wave_thickness(&self, value: Pixels) -> ScaledPixels {
        value.max(px(0.)).scale(self.scale_factor())
    }

    /// Scales `corner_radii` to device pixels. Radii that fit within `size` are clamped to fit
    /// within `snapped_size`, since rounding the edges can make the painted quad smaller. Larger
    /// radii are kept, as `paint_quad` allows radii to exceed the bounds.
    #[inline]
    fn snap_corner_radii(
        &self,
        corner_radii: Corners<Pixels>,
        size: Size<Pixels>,
        snapped_size: Size<ScaledPixels>,
    ) -> Corners<ScaledPixels> {
        let scale_factor = self.scale_factor();
        let max = size.width.min(size.height) / 2.;
        let snapped_max = snapped_size.width.min(snapped_size.height) / 2.;
        corner_radii.map(|radius| {
            let scaled = radius.scale(scale_factor);
            if *radius <= max {
                scaled.min(snapped_max)
            } else {
                scaled
            }
        })
    }

    #[inline]
    fn snap_border_widths(&self, edges: Edges<Pixels>) -> Edges<ScaledPixels> {
        edges.map(|e| self.snap_stroke(*e))
    }

    /// Floors the near edge and ceils the far edge, producing a strict superset of the raw region.
    #[inline]
    fn cover_bounds(&self, bounds: Bounds<Pixels>) -> Bounds<ScaledPixels> {
        Self::cover_bounds_at_scale(bounds, self.scale_factor())
    }

    #[inline]
    fn cover_bounds_at_scale(bounds: Bounds<Pixels>, scale_factor: f32) -> Bounds<ScaledPixels> {
        let left = floor_to_device_pixel(bounds.left().0, scale_factor);
        let top = floor_to_device_pixel(bounds.top().0, scale_factor);
        // Rounding outward would turn an empty region into a 1px strip at
        // fractional positions, so return a zero size instead. Negative
        // sizes become zero too, because the blurred shadow shader draws a
        // negative-size hole the same as a positive one.
        if bounds.is_empty() {
            return Bounds::new(
                point(ScaledPixels(left), ScaledPixels(top)),
                Size::default(),
            );
        }
        let right = ceil_to_device_pixel(bounds.right().0, scale_factor).max(left);
        let bottom = ceil_to_device_pixel(bounds.bottom().0, scale_factor).max(top);
        Bounds::from_corners(
            point(ScaledPixels(left), ScaledPixels(top)),
            point(ScaledPixels(right), ScaledPixels(bottom)),
        )
    }

    #[inline]
    pub(crate) fn snapped_content_mask(&self) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: self.cover_bounds(self.content_mask().bounds),
        }
    }

    fn mirror_mask(&self) -> ContentMask<ScaledPixels> {
        self.mirror.scaled_mask(|bounds| self.cover_bounds(bounds))
    }

    /// Inserts a primitive at its painted place, which differs from its logical one in a mirrored window.
    #[inline]
    fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        let mut primitive = primitive.into();
        if self.mirror.enabled {
            let logical = *primitive.bounds();
            self.mirror.primitive(&mut primitive, self.mirror_mask());
            match &primitive {
                Primitive::Quad(quad) => self.record_mirror_quad(logical, *quad),
                Primitive::Shadow(_) => {}
                _ => self.record_mirror_surface(logical, *primitive.bounds()),
            }
        }
        self.present_primitive(&mut primitive);
        self.insert_recorded_primitive(primitive);
    }

    /// Moves an animated sprite to its painted place, returning the logical x shift applied.
    fn mirrored_sprite(&mut self, sprite: MonochromeSprite) -> (MonochromeSprite, Pixels) {
        if !self.mirror.enabled {
            return (sprite, Pixels::ZERO);
        }
        let mut primitive = Primitive::MonochromeSprite(sprite);
        let logical = *primitive.bounds();
        self.mirror.primitive(&mut primitive, self.mirror_mask());
        self.record_mirror_surface(logical, *primitive.bounds());
        let Primitive::MonochromeSprite(mirrored) = primitive else {
            return (sprite, Pixels::ZERO);
        };
        let shift = (mirrored.bounds.origin.x - sprite.bounds.origin.x).0 / self.scale_factor();
        (mirrored, px(shift))
    }

    /// Mirrors the window for a right-to-left locale, as Qt's `LayoutMirroring` with inherited children.
    pub fn set_layout_mirrored(&mut self, mirrored: bool) {
        if !self.invalidator.not_drawing() && !self.in_root_layout {
            // A late mode change must apply at the start of the next frame so input stays aligned.
            self.pending_layout_mirrored = Some(mirrored);
            return;
        }
        self.pending_layout_mirrored = None;
        if self.mirror.enabled != mirrored {
            self.mirror.enabled = mirrored;
            if self.in_root_layout {
                self.refreshing = true;
            } else {
                self.refresh();
            }
        }
    }

    /// Whether the window paints mirrored, see [`Self::set_layout_mirrored`].
    pub fn layout_mirrored(&self) -> bool {
        self.mirror.enabled
    }

    pub(crate) fn unmirrored_region_delta(&self) -> Option<Pixels> {
        self.mirror.region_delta()
    }

    /// Paints `f` left to right in `bounds`, moved whole to its mirrored place, with pointer input; the outermost call wins.
    pub fn with_unmirrored<R>(
        &mut self,
        bounds: Bounds<Pixels>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint();
        let previous_scope = self.mirror.scope;
        let mut entered = self.mirror.enter(bounds, true);
        if let Some(unit) = entered.as_mut() {
            let scope = self
                .next_frame
                .pointer
                .mirror_input
                .push_scope(previous_scope, Some(unit.delta));
            self.mirror.scope = Some(scope);
            unit.scope = Some(scope);
            self.mirror.unit_scope(scope);
            self.next_frame
                .pointer
                .mirror_units
                .push(self.mirror.visible(*unit));
            self.stamp_mirror_hits(
                self.mirror.hitbox_start..self.mirror.hitbox_end,
                Some(bounds),
            );
        }
        let result = f(self);
        self.mirror.exit(entered);
        self.mirror.scope = previous_scope;
        result
    }

    /// One visual line of text moves as a unit; `hit` records it so a click maps to its own glyph.
    pub(crate) fn enter_text_unit(
        &mut self,
        line: Bounds<Pixels>,
        hit: bool,
    ) -> Option<MirrorUnit> {
        let entered = self.mirror.enter(line, false);
        if let Some(unit) = entered.filter(|_| hit) {
            let unit = self.mirror.visible(unit);
            self.next_frame.pointer.mirror_units.push(unit);
        }
        entered
    }

    pub(crate) fn exit_text_unit(&mut self, entered: Option<MirrorUnit>) {
        self.mirror.exit(entered);
    }

    /// Call to prevent the default action of an event. Currently only used to prevent
    /// parent elements from becoming focused on mouse down.
    pub fn prevent_default(&mut self) {
        self.default_prevented = true;
    }

    /// Obtain whether default has been prevented for the event currently being dispatched.
    pub fn default_prevented(&self) -> bool {
        self.default_prevented
    }

    /// Determine whether the given action is available along the dispatch path to the currently
    /// focused element, or is handled by a global action listener.
    pub fn is_action_available(&self, action: &dyn Action, cx: &App) -> bool {
        let node_id =
            self.focus_node_id_in_rendered_frame(self.focused(cx).map(|handle| handle.id));
        self.is_action_available_on_node(action, node_id, cx)
    }

    /// Determine whether the given action is available along the dispatch path to the given
    /// focus_handle, or is handled by a global action listener. Returns false if the focus_handle
    /// was not rendered in the last frame, since actions can't be dispatched to it.
    pub fn is_action_available_in(
        &self,
        action: &dyn Action,
        focus_handle: &FocusHandle,
        cx: &App,
    ) -> bool {
        self.rendered_frame
            .dispatch_tree
            .focusable_node_id(focus_handle.id)
            .is_some_and(|node_id| self.is_action_available_on_node(action, node_id, cx))
    }

    fn is_action_available_on_node(
        &self,
        action: &dyn Action,
        node_id: DispatchNodeId,
        cx: &App,
    ) -> bool {
        let tree = &self.rendered_frame.dispatch_tree;
        !tree.node(node_id).modal_inert
            && (tree.is_action_available(action, node_id)
                || (tree.node(node_id).modal_root.is_none()
                    && cx.has_global_action_listener(action)))
    }

    /// The position of the mouse relative to the window.
    pub fn mouse_position(&self) -> Point<Pixels> {
        let position = self.pointer_position_for_read();
        if !self.pointer_for_read().mirror_input.enabled {
            return self
                .presented_pointer_map()
                .map_or(position, |map| map.inverse(position));
        }
        let event_scope = self
            .mouse_dispatch_for_read()
            .and_then(|dispatch| dispatch.scope);
        let scope = self
            .mirror
            .scope
            .or(event_scope)
            .or_else(|| self.mirror_owner(position));
        self.mirror_point_for_scope(position, scope)
    }

    pub(crate) fn track_text_tooltip_hitbox(&mut self, id: HitboxId) {
        self.frame_records.track_text_tooltip(id);
        let pointer = &mut self.next_frame.pointer;
        pointer
            .text_tooltip_hitboxes
            .insert(id, pointer.hitboxes.len() - 1);
    }

    pub(crate) fn has_text_tooltip_hitbox(&self, id: HitboxId) -> bool {
        self.pointer_frame().text_tooltip_hitboxes.contains_key(&id)
    }

    pub(crate) fn text_tooltip_pointer_position(&self, id: HitboxId) -> Option<Point<Pixels>> {
        let frame = self.pointer_for_read();
        let &index = frame.text_tooltip_hitboxes.get(&id)?;
        let hits = self.pointer_hits_for_read();
        // Hit testing visits slots in descending order. The last hovered slot
        // bounds the prefix admitted by the frontmost hover blocker.
        let last_hovered = hits.indices.get(..hits.hover_hitbox_count)?.last()?;
        let position = self.pointer_position_for_read();
        let keyboard = self.mouse_dispatch_for_read().map_or_else(
            || self.last_input_was_keyboard(),
            |dispatch| dispatch.keyboard,
        );
        if index < *last_hovered
            || keyboard
            || frame.inert_hitboxes.contains(&id)
            || !frame
                .effective_hit_bounds(index, &frame.hitboxes[index])
                .contains(&position)
        {
            return None;
        }
        Some(self.mouse_position_for_hitbox(id, index))
    }

    pub(crate) fn tooltip_source_bounds(&self, hitbox: &Hitbox) -> TooltipSourceBounds {
        if let Some(scope) = self.present_scope {
            TooltipSourceBounds {
                bounds: scope.visible_bounds(self.mirror.bounds(hitbox.bounds)),
                presented: true,
            }
        } else {
            TooltipSourceBounds {
                bounds: hitbox.bounds.intersect(&hitbox.content_mask.bounds),
                presented: false,
            }
        }
    }

    pub(crate) fn is_over_tooltip_source(&self, source: TooltipSourceBounds) -> bool {
        let position = if source.presented {
            self.pointer_position_for_read()
        } else {
            self.mouse_position()
        };
        source.bounds.contains(&position)
    }

    pub(crate) fn tooltip_anchor(&self) -> Point<Pixels> {
        let frame = self.pointer_for_read();
        let presented = self.presented_pointer_map().is_some()
            || self
                .pointer_hits_for_read()
                .ids
                .first()
                .is_some_and(|id| frame.presented_hitboxes.contains_key(id));
        if !presented {
            return self.mouse_position();
        }
        let mut position = self.pointer_position_for_read();
        if frame.mirror_input.enabled {
            position.x = frame.mirror_input.width - position.x;
        }
        position
    }

    pub(crate) fn presented_drag_offset(&self, offset: Point<Pixels>) -> Point<Pixels> {
        self.presented_pointer_map()
            .map_or(offset, |map| offset * map.scale)
    }

    /// Captures the pointer for the given hitbox. While captured, all mouse move and mouse up
    /// events will be routed to listeners that check this hitbox's `is_hovered` status,
    /// regardless of actual hit testing. This enables drag operations that continue
    /// even when the pointer moves outside the element's bounds.
    ///
    /// The capture is automatically released on mouse up.
    pub fn capture_pointer(&mut self, hitbox_id: HitboxId) {
        if self.invalidator.painting_frame() {
            self.next_frame.pointer_capture_request = Some(PointerCaptureRequest::Capture {
                hitbox: hitbox_id,
                position: self.pointer.last_position(),
            });
        } else {
            let position = self.pointer.last_position();
            let retained = self.presented_pointer.uses_previous(&self.rendered_frame);
            let frame = self.pointer_frame_mut();
            frame
                .capture
                .set(Some(frame.capture_at(hitbox_id, position)));

            // Replayed hitbox IDs belong to both frames. A retained-frame press
            // with a new ID needs a fresh draw so the control can recapture.
            let request = Some(PointerCaptureRequest::Capture {
                hitbox: hitbox_id,
                position,
            });
            if retained {
                let drawn = &self.rendered_frame.pointer;
                drawn.resolve_capture(request, None);
                self.presented_pointer.redraw_for_capture = drawn.capture.get().is_none();
                self.needs_present.set(PendingPresentation::Ready);
            } else if self.presented_pointer.previous.can_capture(hitbox_id) {
                self.presented_pointer
                    .previous
                    .resolve_capture(request, None);
            }
        }
    }

    /// Releases any active pointer capture.
    pub fn release_pointer(&mut self) {
        if self.invalidator.painting_frame() {
            self.next_frame.pointer_capture_request = Some(PointerCaptureRequest::Release);
        } else {
            let frame_id = self.pointer_frame_id();
            self.rendered_frame.pointer.capture.set(None);
            self.presented_pointer.previous.capture.set(None);
            self.presented_pointer.redraw_for_capture = false;
            if self.pointer_frame_id() != frame_id {
                self.update_pointer_hit_test();
            }
            for dispatch in &self.mouse_dispatches {
                if let Some(retired) = &dispatch.retired {
                    retired.capture.set(None);
                }
            }
        }
    }

    /// Returns the hitbox that has captured the pointer, if any.
    pub fn captured_hitbox(&self) -> Option<HitboxId> {
        match self.next_frame.pointer_capture_request {
            Some(PointerCaptureRequest::Capture { hitbox, .. }) => Some(hitbox),
            Some(PointerCaptureRequest::Release) => None,
            None => self.active_pointer_capture().map(|capture| capture.hitbox),
        }
    }

    /// Captures the current long press for the given entity.
    ///
    /// The capture is released when the gesture ends or is cancelled, or when
    /// a replacement touch begins. A listener must also call
    /// [`Self::prevent_default`] on the started event to claim the gesture.
    pub fn capture_long_press<T: 'static>(&mut self, entity: &Entity<T>) {
        self.long_press_capture = Some(entity.entity_id());
    }

    /// Returns whether the given entity has captured the current long press.
    pub fn has_long_press_capture<T: 'static>(&self, entity: &Entity<T>) -> bool {
        self.long_press_capture == Some(entity.entity_id())
    }

    /// The current state of the keyboard's modifiers
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Returns true if the last input event was keyboard-based (key press, tab navigation, etc.)
    /// This is used for focus-visible styling to show focus indicators only for keyboard navigation.
    pub fn last_input_was_keyboard(&self) -> bool {
        self.last_input_modality == InputModality::Keyboard
    }

    /// Returns whether the last input event came from a touch screen.
    pub fn last_input_was_touch(&self) -> bool {
        self.last_input_modality == InputModality::Touch
    }

    /// The current state of the keyboard's capslock
    pub fn capslock(&self) -> Capslock {
        self.capslock
    }

    /// Returns the target presentation time for this frame, or the application clock at frame start.
    pub fn frame_time(&self) -> Instant {
        self.platform_window.frame_time().unwrap_or(self.frame_time)
    }

    /// Returns the device time in wrapping milliseconds during a timestamped wheel event.
    pub fn scroll_event_timestamp_ms(&self) -> Option<u32> {
        self.scroll_event_timestamp_ms
    }

    /// Completes the platform's part of opening this window, once its root view is built.
    pub(crate) fn finish_opening(&mut self) -> Result<()> {
        self.platform_window.finish_opening()?;
        self.sprite_atlas = self.platform_window.sprite_atlas();
        Ok(())
    }

    /// Leaves the first draw to the first frame request if the platform can't show one before it.
    pub(crate) fn defer_first_draw(&mut self) -> bool {
        if !self.platform_window.defers_first_draw() {
            return false;
        }
        // Until then the window answers dispatch queries as one with an empty element tree does.
        self.rendered_frame.dispatch_tree.push_node();
        self.rendered_frame.dispatch_tree.pop_node();
        true
    }

    fn has_drawn(&self) -> bool {
        self.next_draw_id != 0
    }

    /// Draws the frame `open_window` left out, for work that needs an element tree now.
    fn draw_if_never_drawn(&mut self, cx: &mut App) {
        if !self.has_drawn() {
            self.draw(cx);
        }
    }

    /// Returns the last painted bounds of an element with this debug selector.
    /// Returns `None` when debug selectors are not recorded.
    #[cfg(any(test, feature = "test-support"))]
    pub fn debug_bounds(&self, selector: &str) -> Option<Bounds<Pixels>> {
        cfg_select! {
            any(test, debug_assertions) => self.rendered_frame.debug_bounds.get(selector).copied(),
            _ => {
                let _ = selector;
                None
            }
        }
    }

    /// Paints an isolated element into the window for input and layout tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn draw_element_for_test<E: Element>(
        &mut self,
        origin: Point<Pixels>,
        space: Size<AvailableSpace>,
        f: impl FnOnce(&mut Window, &mut App) -> E,
        cx: &mut App,
    ) -> (E::RequestLayoutState, E::PrepaintState) {
        let arena_scope = ElementArenaScope::enter(&cx.element_arena);

        self.invalidator.set_phase(DrawPhase::Prepaint);
        let mut element = crate::Drawable::new(f(self, cx));
        element.layout_as_root(space, self, cx);
        self.with_absolute_element_offset(origin, |window| element.prepaint(window, cx));

        self.invalidator.set_phase(DrawPhase::Paint);
        let (request_layout_state, prepaint_state) = element.paint(self, cx);

        self.invalidator.set_phase(DrawPhase::None);
        self.refresh();

        drop(element);
        drop(arena_scope);
        self.draw(cx);

        (request_layout_state, prepaint_state)
    }

    pub(crate) fn draw_if_dirty(&mut self, cx: &mut App) {
        if self.invalidator.is_dirty() {
            self.draw(cx);
        }
    }

    /// Redraws pending changes before capturing the scene of an offscreen window.
    #[cfg(any(test, feature = "test-support"))]
    pub fn capture_screenshot(&mut self, cx: &mut App) -> anyhow::Result<crate::BgraImage> {
        self.draw_if_dirty(cx);
        self.render_to_image()
    }

    /// Produces a new frame and assigns it to `rendered_frame`. To actually show
    /// the contents of the new [`Scene`], use [`Self::present`].
    pub fn draw(&mut self, cx: &mut App) {
        self.draw_frame(cx);
        if !self.invalidate_hover_repaints() {
            return;
        }

        // Sibling hitboxes are only known after prepaint. Correct stale replay
        // before presenting, with at most one extra pass for this draw.
        self.draw_frame(cx);
        if self.invalidate_hover_repaints() {
            self.invalidator.set_dirty(true);
        }
    }

    fn invalidate_hover_repaints(&mut self) -> bool {
        let views = mem::take(&mut self.hover_repaints);
        for &view in &views {
            self.directly_notified.insert(view);
            self.mark_view_dirty(view);
        }
        !views.is_empty()
    }

    #[profiling::function]
    fn draw_frame(&mut self, cx: &mut App) {
        let _arena_scope = ElementArenaScope::enter(&cx.element_arena);
        self.frame_time = cx.background_executor().now();
        #[cfg(test)]
        {
            self.anchored_remeasurements = 0;
        }
        self.next_draw_id = self.next_draw_id.wrapping_add(1).max(1);
        self.next_frame.frame_id = self.next_draw_id;
        self.frame_records.begin_frame();
        self.next_frame.scene.draw_id = self.next_draw_id;
        self.next_frame
            .image_atlas_epoch
            .set(self.image_atlas_epoch);
        let previous_draw = CURRENT_DRAW_ID
            .with(|current| current.replace(Some((self.handle.window_id(), self.next_draw_id))));
        let _draw_scope =
            gpui_util::defer(move || CURRENT_DRAW_ID.with(|current| current.set(previous_draw)));
        // Drain every draw in profiler builds so a previous frame's
        // first-invalidation timestamp can't be attributed to this one.
        #[cfg(feature = "profiler")]
        let frame_dirty = self.invalidator.take_frame_dirty();
        #[cfg(feature = "profiler")]
        self.window_profiler.begin_draw();

        if self.platform_window.prepare_frame() {
            self.refresh();
        }
        // A retained press with a different hitbox ID needs the owner to recapture.
        self.refreshing |= self.presented_pointer.redraw_for_capture;
        // Cached paint stores atlas coordinates, including those of deferred subtrees.
        self.refreshing |= self.rendered_images_evicted();
        // Dispatch holds the old frame's mouse callbacks, including deferred ranges.
        self.refreshing |= self
            .mouse_dispatches
            .iter()
            .any(|dispatch| dispatch.frame_id == self.rendered_frame.frame_id);
        self.invalidate_entities();
        cx.entities.clear_accessed();
        debug_assert!(self.rendered_entity_stack.is_empty());
        self.invalidator.set_dirty(false);
        if let Some(mirrored) = self.pending_layout_mirrored.take() {
            if self.mirror.enabled != mirrored {
                self.mirror.enabled = mirrored;
                self.refreshing = true;
            }
        }
        self.mirror
            .begin_frame(self.viewport_size, self.scale_factor);
        self.requested_autoscroll = None;

        let input = self.taken_input_handler.take();
        let handler = self.platform_window.take_input_handler();
        if let (Some(input), Some(handler)) = (input, handler) {
            self.frame_records.restore_input(input, handler);
        }

        {
            self.layout_engine
                .as_mut()
                .unwrap()
                .clear_if_scale_factor_changed(self.scale_factor);
            if self.scale_factor != self.last_atlas_scale_factor && self.refreshing {
                let scale_factor = self.scale_factor;
                self.sprite_atlas.remove_where(&mut |key| match key {
                    AtlasKey::Glyph(params) => params.scale_factor != scale_factor,
                    AtlasKey::Svg(_) | AtlasKey::SvgBytes(_) | AtlasKey::SvgExternal(_) => true,
                    AtlasKey::Image(_) | AtlasKey::SvgImage(..) => false,
                });
                self.sprite_atlas.take_glyphs_invalidated();
                self.glyph_cache.clear();
                self.last_atlas_scale_factor = scale_factor;
            } else if self.sprite_atlas.take_glyphs_invalidated() {
                self.glyph_cache.clear();
                self.refreshing = true;
            }
            self.draw_roots(cx);
            #[cfg(feature = "profiler")]
            {
                let viewport_size = self.viewport_size;
                let scale_factor = self.scale_factor();
                self.debug_frame_overlay.paint(
                    &mut self.next_frame.scene,
                    viewport_size,
                    scale_factor,
                );
            }
        }
        self.dirty_views.clear();
        self.directly_notified.clear();
        self.next_frame.window_active = self.active.get();

        let focused_text_input = self
            .next_frame
            .input_handlers
            .iter()
            .rev()
            .flatten()
            .find_map(|&slot| {
                self.frame_records
                    .take_input(slot)
                    .map(|handler| (slot, handler))
            });
        let focused_text_input = if let Some((slot, mut input_handler)) = focused_text_input {
            self.taken_input_handler = Some(slot);
            let accepts_text_input = input_handler.accepts_text_input(self, cx);
            self.platform_window.set_input_handler(input_handler);
            self.focus.filter(|_| accepts_text_input)
        } else {
            None
        };
        self.apply_text_input_configuration(cx);
        let previous = mem::replace(&mut self.focused_text_input, focused_text_input);
        if previous.is_some() != focused_text_input.is_some() {
            self.platform_window
                .text_input_state_changed(if focused_text_input.is_some() {
                    TextInputStateChange::FocusGained
                } else {
                    TextInputStateChange::FocusLost
                });
        }

        self.layout_engine.as_mut().unwrap().clear();
        self.text_system().finish_frame();
        self.next_frame.finish(&mut self.rendered_frame);

        self.invalidator.set_phase(DrawPhase::Focus);
        let previous_focus_path = self.rendered_frame.focus_path();
        let previous_window_active = self.rendered_frame.window_active;
        // Resolve capture with the hitboxes that receive input as soon as this
        // draw takes over. The last presented frame keeps its capture for rollback.
        let carried = self.rendered_frame.pointer.capture.get();
        let carried = if self.presented_pointer.uses_previous(&self.rendered_frame) {
            carried
                .filter(|capture| self.next_frame.pointer.can_capture(capture.hitbox))
                .or(self.presented_pointer.previous.capture.get())
        } else {
            carried
        };
        self.next_frame
            .pointer
            .resolve_capture(self.next_frame.pointer_capture_request.take(), carried);
        self.presented_pointer.redraw_for_capture = false;
        mem::swap(&mut self.rendered_frame, &mut self.next_frame);
        self.scene_animation_interval
            .set(self.rendered_frame.scene.animation_frame_interval());
        if !self.presented_pointer.preserve(&mut self.next_frame) {
            MouseDispatch::retain_retired(
                &mut self.mouse_dispatches,
                self.next_frame.frame_id,
                &mut self.next_frame.pointer,
            );
        }
        self.next_frame.clear();
        self.frame_records.finish_frame(self.next_draw_id);
        if self.presented_pointer.failed {
            self.update_pointer_hit_test();
        }
        self.image_atlas_cache.finish_frame(
            self.sprite_atlas.as_ref(),
            &self.rendered_frame.painted_images,
        );
        self.stamp_shown_tiles_sometimes();
        let current_focus_path = self.rendered_frame.focus_path();
        let current_window_active = self.rendered_frame.window_active;
        let mut focus_before_listeners = self.focus;

        if previous_focus_path != current_focus_path
            || previous_window_active != current_window_active
        {
            if !previous_focus_path.is_empty() && current_focus_path.is_empty() {
                self.focus_lost_path = previous_focus_path.clone();
                self.focus_lost_listeners
                    .clone()
                    .retain(|listener| listener(self, cx));
                self.focus_lost_path = SmallVec::new();
                // The focus-lost fallback (e.g. a workspace refocusing itself) may target
                // an element that isn't part of the element tree, in which case scheduling
                // a redraw below would dispatch focus-lost again, looping forever. Only
                // track focus movement caused by the focus listeners.
                focus_before_listeners = self.focus;
            }

            let event = WindowFocusEvent {
                previous_focus_path: if previous_window_active {
                    previous_focus_path
                } else {
                    Default::default()
                },
                current_focus_path: if current_window_active {
                    current_focus_path
                } else {
                    Default::default()
                },
            };
            self.focus_listeners
                .clone()
                .retain(|listener| listener(&event, self, cx));
        }

        debug_assert!(self.rendered_entity_stack.is_empty());
        self.record_entities_accessed(cx);
        self.reset_cursor_style(cx);
        self.refreshing = false;
        self.invalidator.set_phase(DrawPhase::None);
        // Focus listeners may move focus (e.g. a dock forwarding focus to its active
        // panel). `Window::focus` suppresses `refresh` while a draw is in progress, so
        // schedule another frame here to render the new focus state and dispatch the
        // resulting focus events.
        if self.focus != focus_before_listeners {
            self.refresh();
        }
        if self
            .pending_layout_mirrored
            .is_some_and(|mirrored| mirrored != self.mirror.enabled)
        {
            self.refresh();
        }
        self.needs_present.set(PendingPresentation::Ready);
        self.memory_used(self.frame_time, cx);

        #[cfg(feature = "profiler")]
        {
            self.window_profiler
                .set_refresh_interval(self.refresh_interval(cx));
            let draw_duration = self
                .window_profiler
                .end_draw(frame_dirty.dirty_at, frame_dirty.invalidations);
            self.debug_frame_overlay.record_frame(draw_duration);
        }
    }

    fn record_entities_accessed(&mut self, cx: &mut App) {
        let entities = cx.entities.take_accessed();
        let handle = self.handle;
        cx.record_entities_accessed(
            handle,
            // Try moving window invalidator into the Window
            self.invalidator.clone(),
            &entities,
        );
        cx.entities.restore_accessed(entities);
    }

    fn invalidate_entities(&mut self) {
        let mut views = self.invalidator.take_views();
        for entity in views.drain() {
            self.directly_notified.insert(entity);
            self.mark_view_dirty(entity);
        }
        self.invalidator.replace_views(views);
    }

    fn present(&mut self, cx: &mut App) {
        self.present_scene(cx, false);
    }

    #[profiling::function]
    fn present_scene(&mut self, cx: &mut App, reuse_scene: bool) {
        let redraw_for_capture = self.presented_pointer.redraw_for_capture;
        if redraw_for_capture {
            self.draw(cx);
        }
        self.memory_used(cx.background_executor().now(), cx);
        let mut images_evicted = self.rendered_images_evicted();
        if reuse_scene && images_evicted && !redraw_for_capture {
            self.draw(cx);
            self.advance_scene_animations(cx);
            images_evicted = self.rendered_images_evicted();
        }
        #[cfg(feature = "profiler")]
        let high_rate_input = self
            .input_rate_tracker
            .borrow()
            .is_high_rate(cx.background_executor().now());
        let event = self.submit_scene(
            images_evicted,
            #[cfg(feature = "profiler")]
            high_rate_input,
        );
        if let Some(event) = event {
            self.frame_feedback(event, cx);
        }
    }

    fn submit_scene(
        &mut self,
        images_evicted: bool,
        #[cfg(feature = "profiler")] high_rate_input: bool,
    ) -> Option<FrameFeedbackEvent> {
        #[cfg(feature = "profiler")]
        let _foreground_turn = profiler::journal::foreground_turn();
        #[cfg(feature = "profiler")]
        let present_start = Instant::now();
        let submission = if images_evicted {
            // Paint itself can evict a tile after another element has used it.
            self.refresh();
            crate::FrameSubmission::Failed
        } else {
            self.platform_window
                .submit_frame(&self.rendered_frame.scene)
        };
        let presented = submission.outcome() == crate::DrawOutcome::Presented;
        let was_failed = std::mem::replace(&mut self.presented_pointer.failed, !presented);
        if presented {
            let frame = &mut self.rendered_frame;
            let previous = &mut self.presented_pointer.previous;
            let old_id = self.presented_pointer.frame_id;
            if frame.frame_id != old_id {
                MouseDispatch::retain_retired(&mut self.mouse_dispatches, old_id, previous);
            }
            self.presented_pointer.frame_id = frame.frame_id;
            previous.clear();
        }
        if !presented || was_failed {
            self.update_pointer_hit_test();
        }
        let receipt = if self.frame_feedback_hooked {
            submission.receipt()
        } else {
            None
        };
        #[cfg(feature = "profiler")]
        self.window_profiler.record_submission(
            present_start..Instant::now(),
            self.active.get(),
            !self.next_frame_callbacks.borrow().is_empty()
                || self.scene_animation_interval.get().is_some(),
            self.scene_animation_interval.get().is_some(),
            high_rate_input,
            presented,
        );
        self.needs_present.set(if presented {
            PendingPresentation::None
        } else {
            PendingPresentation::Deferred
        });
        profiling::finish_frame!();
        Some(FrameFeedbackEvent::Submitted {
            draw_id: (self.rendered_frame.frame_id != 0).then_some(self.rendered_frame.frame_id)?,
            frame_id: receipt?,
        })
    }

    /// Presents the most recently drawn frame if it hasn't been presented yet.
    #[cfg(all(test, feature = "profiler"))]
    pub(crate) fn present_if_needed(&mut self, cx: &mut App) {
        if self.needs_present.get().is_pending() {
            self.present(cx);
        }
    }

    /// The most recent frame-stage samples, from oldest to newest.
    #[cfg(feature = "profiler")]
    pub fn frame_stage_samples(
        &self,
    ) -> impl ExactSizeIterator<Item = &profiler::FrameStageSample> {
        self.window_profiler.frame_stage_samples()
    }

    /// Writes the retained frame stages in Chrome Trace Event format.
    #[cfg(feature = "profiler")]
    pub fn write_frame_trace(&self, writer: impl std::io::Write) -> serde_json::Result<()> {
        self.window_profiler.write_frame_trace(writer)
    }

    /// Returns a snapshot of the current input-latency histograms.
    #[cfg(feature = "profiler")]
    pub fn input_latency_snapshot(&self) -> profiler::InputLatencySnapshot {
        self.window_profiler.input_latency_snapshot()
    }

    /// Returns a snapshot of the current frame-duration histograms.
    #[cfg(feature = "profiler")]
    pub fn frame_duration_snapshot(&self) -> profiler::FrameDurationSnapshot {
        self.window_profiler.frame_duration_snapshot()
    }

    /// Returns the current mode of the debug frame overlay.
    #[cfg(feature = "profiler")]
    pub fn debug_frame_overlay_mode(&self) -> DebugFrameOverlayMode {
        self.debug_frame_overlay.mode()
    }

    /// Sets the mode of the debug frame overlay and schedules a redraw.
    #[cfg(feature = "profiler")]
    pub fn set_debug_frame_overlay_mode(&mut self, mode: DebugFrameOverlayMode) {
        self.debug_frame_overlay.set_mode(mode);
        self.refresh();
    }

    /// Advances the debug frame overlay through its hidden, frame-time-only,
    /// and detailed modes.
    #[cfg(feature = "profiler")]
    pub fn cycle_debug_frame_overlay_mode(&mut self) {
        self.set_debug_frame_overlay_mode(self.debug_frame_overlay.mode().next());
    }

    /// Clears the debug frame overlay's frame-time statistics, except for the
    /// total frame count, and schedules a redraw.
    #[cfg(feature = "profiler")]
    pub fn reset_debug_frame_overlay_stats(&mut self) {
        self.debug_frame_overlay.reset_stats();
        self.refresh();
    }

    fn draw_roots(&mut self, cx: &mut App) {
        self.invalidator.set_phase(DrawPhase::Prepaint);
        self.tooltip_bounds.take();

        self.a11y.sync_active_flag();
        if self.a11y.is_active() {
            // Covers the whole window, so mirroring leaves it in place.
            let viewport = Bounds::new(Point::default(), self.viewport_size);
            self.a11y.begin_frame(crate::element::a11y_device_rect(
                viewport,
                self.scale_factor(),
            ));
        }

        let _inspector_width: Pixels = rems(30.0).to_pixels(self.rem_size());
        let root_size = {
            #[cfg(any(feature = "inspector", debug_assertions))]
            {
                if self.inspector.is_some() {
                    let mut size = self.viewport_size;
                    size.width = (size.width - _inspector_width).max(px(0.0));
                    size
                } else {
                    self.viewport_size
                }
            }
            #[cfg(not(any(feature = "inspector", debug_assertions)))]
            {
                self.viewport_size
            }
        };

        // Layout all root elements. Like the root element on the web, which
        // stretches to fill the viewport unless explicitly sized, window roots
        // fill the window when their size is `auto`.
        let scale_factor = self.scale_factor();
        #[cfg(feature = "profiler")]
        let request_layout_start = Instant::now();
        let mut root_element = self.root.as_ref().unwrap().clone().into_any_element();
        self.in_root_layout = true;
        let root_layout_id = root_element.request_layout(self, cx);
        self.in_root_layout = false;
        self.layout_engine
            .as_mut()
            .unwrap()
            .stretch_auto_size_to_fill(root_layout_id, root_size, scale_factor);
        #[cfg(feature = "profiler")]
        let prepaint_start = {
            root_element.layout_as_root(root_size.into(), self, cx);
            Instant::now()
        };
        root_element.prepaint_as_root(Point::default(), root_size.into(), self, cx);

        #[cfg(any(feature = "inspector", debug_assertions))]
        let inspector_element = self.prepaint_inspector(_inspector_width, cx);

        self.prepaint_deferred_draws_from(0, cx);
        self.reconcile_modal_focus(cx);
        let overlay_deferred_start = self.next_frame.deferred_draws.len();

        let mut prompt_element = None;
        let mut active_drag_element = None;
        let mut tooltip_element = None;
        if let Some(prompt) = self.prompt.take() {
            let mut element = prompt.view.any_view().into_any_element();
            let prompt_layout_id = element.request_layout(self, cx);
            self.layout_engine
                .as_mut()
                .unwrap()
                .stretch_auto_size_to_fill(prompt_layout_id, root_size, scale_factor);
            element.prepaint_as_root(Point::default(), root_size.into(), self, cx);
            prompt_element = Some(element);
            self.prompt = Some(prompt);
        } else if cx.platform_draws_drag_in(self.handle.window_id()) {
            // The platform already draws the payload's image under the pointer.
        } else if let Some(element) = cx.with_active_drag(|active_drag, cx| {
            let mut element = active_drag.view.clone().into_any_element();
            let offset = self.mouse_position() - active_drag.cursor_offset;
            element.prepaint_as_root(offset, AvailableSpace::min_size(), self, cx);
            element
        }) {
            active_drag_element = Some(element);
        } else {
            tooltip_element = self.prepaint_tooltip(cx);
        }

        self.prepaint_deferred_draws_from(overlay_deferred_start, cx);
        self.next_frame.pointer.mirror_input.enabled = self.mirror.enabled;
        self.next_frame.pointer.mirror_input.width = self.viewport_size.width;
        self.mouse_hit_test = self
            .pointer
            .position()
            .map(|position| self.next_frame.hit_test(position))
            .unwrap_or_default();

        // Now actually paint the elements.
        #[cfg(feature = "profiler")]
        let paint_start = Instant::now();
        self.invalidator.set_phase(DrawPhase::Paint);
        root_element.paint(self, cx);

        #[cfg(any(feature = "inspector", debug_assertions))]
        self.paint_inspector(inspector_element, cx);

        self.paint_deferred_draws(0..overlay_deferred_start, cx);

        if let Some(mut prompt_element) = prompt_element {
            prompt_element.paint(self, cx);
        } else if let Some(mut drag_element) = active_drag_element {
            drag_element.paint(self, cx);
        } else if let Some(mut tooltip_element) = tooltip_element {
            tooltip_element.paint(self, cx);
        }

        self.paint_deferred_draws(
            overlay_deferred_start..self.next_frame.deferred_draws.len(),
            cx,
        );

        #[cfg(any(feature = "inspector", debug_assertions))]
        self.paint_inspector_hitbox(cx);

        self.mouse_hit_test = self
            .pointer
            .position()
            .map(|position| self.next_frame.hit_test(position))
            .unwrap_or_default();

        #[cfg(feature = "profiler")]
        self.window_profiler
            .record_draw_phases(profiler::DrawPhases {
                request_layout: prepaint_start.duration_since(request_layout_start),
                prepaint: paint_start.duration_since(prepaint_start),
                paint: Instant::now().duration_since(paint_start),
            });

        // a11y may have been activated/deactivated halfway through the frame
        let a11y_active_start_of_frame = self.a11y.is_active();
        self.a11y.sync_active_flag();
        let a11y_active_end_of_frame = self.a11y.is_active();

        let should_send_a11y_update = a11y_active_start_of_frame && a11y_active_end_of_frame;
        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        let should_send_a11y_update =
            should_send_a11y_update && self.a11y.is_requested_by_platform();

        if a11y_active_start_of_frame {
            // Harvest frame metadata for the debug dump while the live window
            // and frame are still in scope.
            let frame_info = crate::window::a11y::debug::FrameDebugInfo {
                viewport_size: self.viewport_size,
                scale_factor: self.scale_factor,
                tab_stop_count: self.next_frame.tab_stops.tab_stop_count(),
            };
            if let Some(tree_update) = self.a11y.end_frame(frame_info, should_send_a11y_update) {
                log::debug!(
                    "Sending a11y tree update: {} nodes",
                    tree_update.nodes.len()
                );
                self.platform_window.a11y_tree_update(tree_update);
            }
        } else {
            self.a11y.clear_inactive();
        }
    }

    fn prepaint_tooltip(&mut self, cx: &mut App) -> Option<AnyElement> {
        // Use indexing instead of iteration to avoid borrowing self for the duration of the loop.
        for tooltip_request_index in (0..self.next_frame.tooltip_requests.len()).rev() {
            let Some(Some(tooltip_request)) = self
                .next_frame
                .tooltip_requests
                .get(tooltip_request_index)
                .cloned()
            else {
                log::error!("Unexpectedly absent TooltipRequest");
                continue;
            };
            let mut element = tooltip_request.tooltip.view.clone().into_any_element();
            let mouse_position = tooltip_request.tooltip.mouse_position;
            let tooltip_size = element.layout_as_root(AvailableSpace::min_size(), self, cx);

            let mut tooltip_bounds =
                Bounds::new(mouse_position + point(px(1.), px(1.)), tooltip_size);
            let window_bounds = Bounds {
                origin: Point::default(),
                size: self.viewport_size(),
            };

            if tooltip_bounds.right() > window_bounds.right() {
                let new_x = mouse_position.x - tooltip_bounds.size.width - px(1.);
                if new_x >= Pixels::ZERO {
                    tooltip_bounds.origin.x = new_x;
                } else {
                    tooltip_bounds.origin.x = cmp::max(
                        Pixels::ZERO,
                        window_bounds.right() - tooltip_bounds.size.width,
                    );
                }
            }

            if tooltip_bounds.bottom() > window_bounds.bottom() {
                let new_y = mouse_position.y - tooltip_bounds.size.height - px(1.);
                if new_y >= Pixels::ZERO {
                    tooltip_bounds.origin.y = new_y;
                } else {
                    tooltip_bounds.origin.y = cmp::max(
                        Pixels::ZERO,
                        window_bounds.bottom() - tooltip_bounds.size.height,
                    );
                }
            }

            // It's possible for an element to have an active tooltip while not being painted (e.g.
            // via the `visible_on_hover` method). Since mouse listeners are not active in this
            // case, instead update the tooltip's visibility here.
            let is_visible =
                (tooltip_request.tooltip.check_visible_and_update)(tooltip_bounds, self, cx);
            if !is_visible {
                continue;
            }

            self.with_absolute_element_offset(tooltip_bounds.origin, |window| {
                element.prepaint(window, cx)
            });

            self.tooltip_bounds = Some(TooltipBounds {
                id: tooltip_request.id,
                bounds: tooltip_bounds,
            });
            return Some(element);
        }
        None
    }

    fn prepaint_deferred_draws_from(&mut self, mut round_start: usize, cx: &mut App) {
        assert_eq!(self.element_id_stack.len(), 0);

        // Process deferred draws in multiple rounds to support nesting.
        // Each round processes all current deferred draws, which may push new ones.
        //
        // The draws are processed in place rather than being moved out of
        // `next_frame.deferred_draws`: `prepaint_index` snapshots that vector's
        // length, so any prepaint range recorded during a round (view caches,
        // nested deferred draws) must index the same vector `reuse_prepaint`
        // slices on the next frame. Moving the draws out and re-appending them
        // shifts the indices of nested draws, causing reused subtrees to graft
        // the wrong deferred draws and panic in the dispatch tree.
        let first_draw = round_start;
        let first_hitbox = self.next_frame.pointer.hitboxes.len();
        let previous_node = self.next_frame.dispatch_tree.active_node_id();
        let mut depth = 0;
        loop {
            let round_end = self.next_frame.deferred_draws.len();
            if round_start == round_end {
                break;
            }
            // Limit maximum nesting depth to prevent infinite loops.
            assert!(depth < 10, "Exceeded maximum (10) deferred depth");
            depth += 1;

            // Sort this round by priority.
            let mut traversal_order = (round_start..round_end).collect::<SmallVec<[usize; 8]>>();
            traversal_order.sort_by_key(|ix| self.next_frame.deferred_draws[*ix].priority);

            for deferred_draw_ix in traversal_order {
                let (element, parent_node, current_view, rem_size, absolute_offset, prepaint_range) = {
                    let deferred_draw = &mut self.next_frame.deferred_draws[deferred_draw_ix];
                    self.element_id_stack
                        .clone_from(&deferred_draw.element_id_stack);
                    self.text_style_stack
                        .clone_from(&deferred_draw.text_style_stack);
                    (
                        deferred_draw.element.take(),
                        deferred_draw.parent_node,
                        deferred_draw.current_view,
                        deferred_draw.rem_size,
                        deferred_draw.absolute_offset,
                        deferred_draw.prepaint_range.clone(),
                    )
                };
                self.next_frame.dispatch_tree.set_active_node(parent_node);

                let prepaint_start = self.prepaint_index();
                if let Some(mut element) = element {
                    let content_mask =
                        self.next_frame.deferred_draws[deferred_draw_ix].content_mask;
                    let scope = self.next_frame.deferred_draws[deferred_draw_ix].present_scope;
                    let record = self.frame_records.allocate();
                    let a11y_start = self.a11y.prepaint_index();
                    let previous = self.frame_records.enter_prepaint(record);
                    let ((), accessed_entities) = cx.detect_accessed_entities(|cx| {
                        self.with_present_scope(scope, |window| {
                            window.with_rendered_view(current_view, |window| {
                                window.with_rem_size(Some(rem_size), |window| {
                                    window.with_absolute_element_offset(
                                        absolute_offset,
                                        |window| {
                                            window.with_content_mask(content_mask, |window| {
                                                window.with_modal_a11y(|window| {
                                                    element.prepaint(window, cx)
                                                });
                                            });
                                        },
                                    );
                                });
                            });
                        });
                    });
                    self.finish_prepaint_record(record, previous, a11y_start);
                    self.next_frame.deferred_draws[deferred_draw_ix].paint_record = Some(record);
                    self.next_frame.deferred_draws[deferred_draw_ix].accessed_entities =
                        accessed_entities;
                    self.next_frame.deferred_draws[deferred_draw_ix].element = Some(element);
                } else {
                    cx.entities.extend_accessed(
                        self.next_frame.deferred_draws[deferred_draw_ix]
                            .accessed_entities
                            .iter()
                            .copied(),
                    );
                    let record = self.next_frame.deferred_draws[deferred_draw_ix]
                        .paint_record
                        .unwrap();
                    let link = PrepaintLink {
                        record,
                        shift: None,
                    };
                    self.reuse_prepaint(prepaint_range, Point::default(), link);
                }
                let prepaint_end = self.prepaint_index();
                self.next_frame.deferred_draws[deferred_draw_ix].prepaint_range =
                    prepaint_start..prepaint_end;
            }

            self.element_id_stack.clear();
            self.text_style_stack.clear();
            round_start = round_end;
        }
        // Later prepaint rounds can introduce draws below earlier ones.
        // Keep slots stable for mirrored hitboxes while visiting them in paint order.
        if depth > 1 {
            let mut order = (first_draw..round_start).collect::<SmallVec<[_; 8]>>();
            let draws = &self.next_frame.deferred_draws;
            order.sort_by_key(|&index| draws[index].priority);
            let hitboxes = &mut self.next_frame.pointer.hitbox_order;
            hitboxes.extend(hitboxes.len()..first_hitbox);
            hitboxes.extend(order.into_iter().flat_map(|index| {
                let range = &draws[index].prepaint_range;
                range.start.hitboxes_index..range.end.hitboxes_index
            }));
        }

        let tree = &mut self.next_frame.dispatch_tree;
        if let Some(node) = previous_node {
            tree.set_active_node(node);
        } else {
            while tree.active_node_id().is_some() {
                tree.pop_node();
            }
        }
    }

    fn paint_deferred_draws(&mut self, range: Range<usize>, cx: &mut App) {
        assert_eq!(self.element_id_stack.len(), 0);

        if range.is_empty() {
            return;
        }

        let mut traversal_order = range.collect::<SmallVec<[_; 8]>>();
        traversal_order.sort_by_key(|ix| self.next_frame.deferred_draws[*ix].priority);
        let mut deferred_draws = mem::take(&mut self.next_frame.deferred_draws);
        for deferred_draw_ix in traversal_order {
            let deferred_draw = &mut deferred_draws[deferred_draw_ix];
            self.element_id_stack
                .clone_from(&deferred_draw.element_id_stack);
            self.next_frame
                .dispatch_tree
                .set_active_node(deferred_draw.parent_node);

            let prepaint = &deferred_draw.prepaint_range;
            let previous_end = (
                mem::replace(&mut self.mirror.hitbox_start, prepaint.start.hitboxes_index),
                mem::replace(&mut self.mirror.hitbox_end, prepaint.end.hitboxes_index),
            );
            let parent_scope = self.mirror.enabled.then(|| {
                self.next_frame
                    .pointer
                    .mirror_input
                    .deferred_parent_scope(deferred_draw.parent_node)
            });
            let previous_scope = mem::replace(&mut self.mirror.scope, parent_scope);
            let paint_start = self.paint_index();
            let content_mask = deferred_draw.content_mask;
            if let Some(element) = deferred_draw.element.as_mut() {
                let record = deferred_draw.paint_record.unwrap();
                let parent = self.frame_records.enter(record);
                let ((), accessed_entities) = cx.detect_accessed_entities(|cx| {
                    self.with_present_scope(deferred_draw.present_scope, |window| {
                        window.with_rendered_view(deferred_draw.current_view, |window| {
                            window.with_content_mask(content_mask, |window| {
                                window.with_rem_size(Some(deferred_draw.rem_size), |window| {
                                    window.with_modal_a11y(|window| element.paint(window, cx));
                                });
                            });
                        });
                    });
                });
                self.frame_records.leave(parent);
                deferred_draw.paint_record = Some(record);
                deferred_draw.accessed_entities.extend(accessed_entities);
            } else {
                let link = PaintLink {
                    record: deferred_draw
                        .paint_record
                        .expect("completed deferred paint"),
                    shift: None,
                    hitbox_shift: None,
                };
                self.reuse_paint(
                    deferred_draw.paint_range.clone(),
                    ReplayOffset::default(),
                    link,
                    cx,
                );
                self.frame_records.replay(link, &mut self.next_frame.scene);
            }
            let paint_end = self.paint_index();
            self.mirror.scope = previous_scope;
            (self.mirror.hitbox_start, self.mirror.hitbox_end) = previous_end;
            deferred_draw.paint_range = paint_start..paint_end;
        }
        self.next_frame.deferred_draws = deferred_draws;
        self.element_id_stack.clear();
    }

    pub(crate) fn prepaint_index(&self) -> PrepaintStateIndex {
        PrepaintStateIndex {
            hitboxes_index: self.next_frame.pointer.hitboxes.len(),
            modal_hosts_index: self.next_frame.modal_hosts.len(),
            tooltips_index: self.next_frame.tooltip_requests.len(),
            deferred_draws_index: self.next_frame.deferred_draws.len(),
            non_translatable_prepaint_count: self.next_frame.non_translatable_prepaint_count,
            replay_barrier_count: self.next_frame.replay_barrier_count,
            dispatch_tree_index: self.next_frame.dispatch_tree.len(),
            dispatch_parent: self.next_frame.dispatch_tree.active_node_id(),
            accessed_element_states_index: self.next_frame.accessed_element_states.len(),
            line_layout_index: self.text_system.layout_index(),
        }
    }

    pub(crate) fn record_non_translatable_prepaint(&mut self) {
        self.invalidator.debug_assert_prepaint();
        self.next_frame.non_translatable_prepaint_count += 1;
    }

    pub(crate) fn deferred_draws_are_dirty(&self, range: &Range<PrepaintStateIndex>) -> bool {
        let pending = self.invalidator.pending_views();
        self.deferred_draws_need_prepaint(range, &pending)
    }

    fn deferred_draws_need_prepaint(
        &self,
        range: &Range<PrepaintStateIndex>,
        pending: &FxHashSet<EntityId>,
    ) -> bool {
        self.rendered_frame.deferred_draws
            [range.start.deferred_draws_index..range.end.deferred_draws_index]
            .iter()
            .any(|draw| {
                // Replay cannot restore transformed input or revalidate a snapshot.
                draw.prepaint_range.start.replay_barrier_count
                    != draw.prepaint_range.end.replay_barrier_count
                    || draw.paint_range.start.replay_barrier_count
                        != draw.paint_range.end.replay_barrier_count
                    || !draw.accessed_entities.is_disjoint(&self.directly_notified)
                    || !draw.accessed_entities.is_disjoint(pending)
                    || self.deferred_draws_need_prepaint(&draw.prepaint_range, pending)
            })
    }

    fn reuse_prepaint(
        &mut self,
        range: Range<PrepaintStateIndex>,
        device_delta: Point<ScaledPixels>,
        link: PrepaintLink,
    ) {
        self.frame_records.attach_prepaint(link);
        // Same-origin replay must carry the marker into enclosing cache ranges.
        self.next_frame.non_translatable_prepaint_count +=
            range.end.non_translatable_prepaint_count - range.start.non_translatable_prepaint_count;
        if let Some(start) = self.a11y.prepaint_index() {
            self.frame_records
                .replay_a11y(link.record, &mut self.a11y, start, device_delta);
            self.note_prepaint_a11y(link.record, start, device_delta);
        }
        let pointer = &mut self.next_frame.pointer;
        self.frame_records
            .replay_hitboxes(link, |hitbox, text_tooltip| {
                if text_tooltip {
                    pointer
                        .text_tooltip_hitboxes
                        .insert(hitbox.id, pointer.hitboxes.len());
                }
                pointer.hitboxes.push(hitbox);
            });
        self.frame_records
            .replay_tooltips(link.record, &mut self.next_frame.tooltip_requests);
        self.frame_records
            .replay_prepaint_states(link.record, &mut self.next_frame.accessed_element_states);
        self.text_system
            .reuse_layouts(range.start.line_layout_index..range.end.line_layout_index);

        let reused_subtree = self.next_frame.dispatch_tree.reuse_subtree(
            range.start.dispatch_tree_index..range.end.dispatch_tree_index,
            &mut self.rendered_frame.dispatch_tree,
            self.focus,
        );

        let parent = self.next_frame.dispatch_tree.active_node_id();
        let rebase_parent = |node| {
            if Some(node) == range.start.dispatch_parent {
                parent.unwrap()
            } else {
                reused_subtree.refresh_node_id(node)
            }
        };
        for deferred in &self.rendered_frame.deferred_draws
            [range.start.deferred_draws_index..range.end.deferred_draws_index]
        {
            if let Some(scope) = self
                .rendered_frame
                .pointer
                .mirror_input
                .node_scopes
                .get(&deferred.parent_node)
            {
                self.next_frame
                    .pointer
                    .mirror_input
                    .deferred_parents
                    .push((rebase_parent(deferred.parent_node), *scope));
            }
        }

        self.next_frame.modal_hosts.extend(
            self.rendered_frame.modal_hosts
                [range.start.modal_hosts_index..range.end.modal_hosts_index]
                .iter()
                .map(|host| host.replayed(rebase_parent(host.node))),
        );

        if reused_subtree.contains_focus() {
            self.next_frame.focus = self.focus;
        }

        self.next_frame.deferred_draws.extend(
            self.rendered_frame.deferred_draws
                [range.start.deferred_draws_index..range.end.deferred_draws_index]
                .iter()
                .map(|deferred_draw| DeferredDraw {
                    current_view: deferred_draw.current_view,
                    parent_node: rebase_parent(deferred_draw.parent_node),
                    element_id_stack: deferred_draw.element_id_stack.clone(),
                    text_style_stack: deferred_draw.text_style_stack.clone(),
                    content_mask: deferred_draw.content_mask,
                    present_scope: deferred_draw.present_scope,
                    rem_size: deferred_draw.rem_size,
                    priority: deferred_draw.priority,
                    element: None,
                    absolute_offset: deferred_draw.absolute_offset,
                    prepaint_range: deferred_draw.prepaint_range.clone(),
                    paint_range: deferred_draw.paint_range.clone(),
                    paint_record: deferred_draw.paint_record,
                    accessed_entities: deferred_draw.accessed_entities.clone(),
                }),
        );
    }

    pub(crate) fn paint_index(&self) -> PaintIndex {
        PaintIndex {
            replay_barrier_count: self.next_frame.replay_barrier_count,
            mouse_listeners_index: self.next_frame.pointer.mouse_listeners.len(),
            input_handlers_index: self.next_frame.input_handlers.len(),
            mirror_units_index: self.next_frame.pointer.mirror_units.len(),
            mirror_quads_index: self.next_frame.pointer.mirror_input.quads.len(),
            mirror_hitbox_end: self.mirror.hitbox_end,
            mirror_hitbox_start: self.mirror.hitbox_start,
            mirror_scope: self.mirror.scope,
            mirror_scopes_index: self.next_frame.pointer.mirror_input.scopes.len(),
            line_layout_index: self.text_system.layout_index(),
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            painted_texts_index: self.next_frame.painted_texts.len(),
        }
    }

    pub(crate) fn can_shift_replay(
        &self,
        prepaint: &Range<PrepaintStateIndex>,
        paint: &Range<PaintIndex>,
        offset: ReplayOffset,
        coverage: Bounds<ScaledPixels>,
    ) -> bool {
        if self.present_scope.is_some()
            || prepaint.start.replay_barrier_count != prepaint.end.replay_barrier_count
            || paint.start.replay_barrier_count != paint.end.replay_barrier_count
        {
            return false;
        }
        let tree = &self.next_frame.dispatch_tree;
        let managed = tree.is_modal_managed(tree.active_node_id());
        let old = &self.rendered_frame;
        let old_tree = &old.dispatch_tree;
        let active_modal_range = old_tree.is_modal_managed(prepaint.start.dispatch_parent)
            || old.modal_hosts.iter().any(|host| {
                host.is_active()
                    && old_tree.has_ancestor_in(
                        host.node,
                        prepaint.start.dispatch_tree_index..prepaint.end.dispatch_tree_index,
                    )
            });
        // Modal interaction and a11y are rebuilt together, including deferred branches.
        if managed || active_modal_range {
            return false;
        }
        if offset.logical.is_zero() {
            return true;
        }
        // Every element in the range must opt in, and its recorded state must be movable.
        if prepaint.start.non_translatable_prepaint_count
            != prepaint.end.non_translatable_prepaint_count
            || prepaint.start.deferred_draws_index != prepaint.end.deferred_draws_index
            || prepaint.start.tooltips_index != prepaint.end.tooltips_index
            || paint.start.input_handlers_index != paint.end.input_handlers_index
            || self.rendered_frame.pointer.mouse_listeners
                [paint.start.mouse_listeners_index..paint.end.mouse_listeners_index]
                .iter()
                .any(|entry| {
                    matches!(
                        entry,
                        AnyMouseListener::Window {
                            replayable: false,
                            ..
                        }
                    )
                })
        {
            return false;
        }
        let mask = self.content_mask().bounds;
        let physical_mask = self.replay_mask().bounds;
        // If the inherited clip had already discarded geometry, rebuilding can reveal
        // it. Also keep nested clip and device mask rounding invariant during replay.
        let contains = |outer: Bounds<ScaledPixels>, inner: Bounds<ScaledPixels>| {
            outer.left() <= inner.left()
                && outer.top() <= inner.top()
                && outer.right() >= inner.right()
                && outer.bottom() >= inner.bottom()
        };
        (coverage.is_empty() || contains(physical_mask, coverage))
            && (prepaint.start.hitboxes_index..prepaint.end.hitboxes_index).all(|index| {
                let frame = &self.rendered_frame.pointer;
                let hitbox = &frame.hitboxes[index];
                let painted = if self.mirror.enabled {
                    frame.mirror_input.bounds(index, hitbox)
                } else {
                    hitbox.bounds.intersect(&hitbox.content_mask.bounds)
                };
                // A new hit under a stationary pointer can change hover styling.
                !painted.contains(&self.pointer.last_position())
                    && !(painted + offset.physical).contains(&self.pointer.last_position())
                    && mask.left() <= hitbox.bounds.left()
                    && mask.top() <= hitbox.bounds.top()
                    && mask.right() >= hitbox.bounds.right()
                    && mask.bottom() >= hitbox.bounds.bottom()
            })
    }

    pub(crate) fn can_cull_glyph_runs(&self) -> bool {
        self.present_scope.is_none() && !self.mirror.enabled && self.text_fade_clip.is_none()
    }

    pub(crate) fn record_clipped_paint_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.next_frame
            .scene
            .record_replay_bounds(self.cover_bounds(self.mirror.bounds(bounds)));
    }

    fn replay_mask(&self) -> ContentMask<ScaledPixels> {
        if self.mirror.enabled {
            self.mirror_mask()
        } else {
            self.snapped_content_mask()
        }
    }

    fn finish_prepaint_record(
        &mut self,
        record: FrameRecordId,
        parent: Option<FrameRecordId>,
        start: Option<PrepaintIndex>,
    ) {
        self.frame_records.leave(parent);
        if let Some(start) = start
            && let Some(end) = self.a11y.prepaint_index()
        {
            self.frame_records
                .capture_prepaint_a11y(record, start..end, &self.a11y);
            self.note_prepaint_a11y(record, start, Point::default());
        }
    }

    fn note_prepaint_a11y(
        &mut self,
        record: FrameRecordId,
        start: PrepaintIndex,
        delta: Point<ScaledPixels>,
    ) {
        if let Some(end) = self.a11y.prepaint_index() {
            self.frame_records.note_prepaint_a11y(
                record,
                PrepaintSpan {
                    range: start..end,
                    delta,
                },
            );
        }
    }

    fn reuse_paint(
        &mut self,
        range: Range<PaintIndex>,
        offset: ReplayOffset,
        link: PaintLink,
        cx: &mut App,
    ) {
        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        let mask = self.content_mask();
        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        self.next_frame.painted_texts.extend(
            self.rendered_frame.painted_texts
                [range.start.painted_texts_index..range.end.painted_texts_index]
                .iter()
                .cloned()
                .map(|mut text| {
                    if !offset.physical.is_zero() {
                        let parent = if self.mirror.enabled {
                            self.mirror.physical_mask()
                        } else {
                            mask.bounds
                        };
                        if text.clip != parent {
                            text.clip = (text.clip + offset.physical).intersect(&parent);
                        }
                        for row in &mut text.rows {
                            *row = *row + offset.physical;
                        }
                    }
                    text
                }),
        );
        self.reuse_mirror_input(&range, offset);

        let mut effects = mem::take(&mut self.replayed_paint_effects);
        self.frame_records
            .paint_effects(link, self.mirror.enabled, cx, &mut effects);
        for effect in effects.drain(..) {
            match effect {
                PaintEffect::Mouse(mut listener) => {
                    match &mut listener {
                        AnyMouseListener::Hover(listener) => {
                            let hovered = listener.hitbox.is_hovered(self);
                            listener.was_hovered = hovered;
                            if HoverMouseListener::paints_hover(hovered, self, cx)
                                != listener.painted_hover
                            {
                                self.hover_repaints.push(listener.view);
                            }
                        }
                        AnyMouseListener::GroupHover(listener) => {
                            let hovered = listener.is_hovered(self);
                            listener.was_hovered = hovered;
                            if hovered != listener.painted_hover {
                                self.hover_repaints.push(listener.view);
                            }
                        }
                        _ => {}
                    }
                    self.next_frame.pointer.mouse_listeners.push(listener);
                }
                PaintEffect::Cursor(request) => self.next_frame.pointer.cursor_styles.push(request),
                PaintEffect::Control(area, hitbox) => {
                    self.next_frame
                        .pointer
                        .window_control_hitboxes
                        .push((area, hitbox));
                }
                PaintEffect::Image(tile) => self.next_frame.painted_images.push(tile),
                PaintEffect::Tab(op) => self.next_frame.tab_stops.apply(&op),
                PaintEffect::A11y(operation) => {
                    if self.a11y.is_active() {
                        self.a11y.apply_paint(operation);
                    }
                }
                #[cfg(any(test, feature = "test-support", feature = "devtools"))]
                PaintEffect::DebugBounds(selector, bounds) => {
                    self.next_frame.record_debug_bounds(selector, bounds);
                }
            }
        }
        self.replayed_paint_effects = effects;
        self.frame_records
            .replay_paint_states(link.record, &mut self.next_frame.accessed_element_states);
        self.text_system
            .reuse_layouts(range.start.line_layout_index..range.end.line_layout_index);
    }

    /// Push a text style onto the stack, and call a function with that style active.
    /// Use [`Window::text_style`] to get the current, combined text style. This method
    /// should only be called as part of element drawing.
    pub fn with_text_style<F, R>(&mut self, style: Option<TextStyleRefinement>, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        self.invalidator.debug_assert_paint_or_prepaint();
        if let Some(style) = style {
            self.text_style_stack.push(style);
            let result = f(self);
            self.text_style_stack.pop();
            result
        } else {
            f(self)
        }
    }

    /// Updates the cursor style at the platform level. This method should only be called
    /// during the paint phase of element drawing.
    pub fn set_cursor_style(&mut self, style: CursorStyle, hitbox: &Hitbox) {
        self.invalidator.debug_assert_paint();
        self.register_cursor(CursorStyleRequest {
            hitbox_id: Some(hitbox.id),
            style,
        });
    }

    /// Updates the cursor style for the entire window at the platform level. A cursor
    /// style using this method will have precedence over any cursor style set using
    /// `set_cursor_style`. This method should only be called during the paint
    /// phase of element drawing.
    pub fn set_window_cursor_style(&mut self, style: CursorStyle) {
        self.invalidator.debug_assert_paint();
        self.register_cursor(CursorStyleRequest {
            hitbox_id: None,
            style,
        });
    }

    fn register_cursor(&mut self, request: CursorStyleRequest) {
        self.frame_records
            .add_effect(PaintEffect::Cursor(request.clone()));
        self.next_frame.pointer.cursor_styles.push(request);
    }

    /// Sets a tooltip to be rendered for the upcoming frame. This method should only be called
    /// during the paint phase of element drawing.
    pub fn set_tooltip(&mut self, tooltip: AnyTooltip) -> TooltipId {
        self.invalidator.debug_assert_prepaint();
        let id = TooltipId(post_inc(&mut self.next_tooltip_id.0));
        if !self.modal_inert() {
            let request = TooltipRequest { id, tooltip };
            self.frame_records.record_tooltip(request.clone());
            self.next_frame.tooltip_requests.push(Some(request));
        }
        id
    }

    /// Invoke the given function with the given content mask after intersecting it
    /// with the current mask. This method should only be called during element drawing.
    // This function is called in a highly recursive manner in editor
    // prepainting, make sure its inlined to reduce the stack burden
    #[inline]
    pub fn with_content_mask<R>(
        &mut self,
        mask: Option<ContentMask<Pixels>>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint_or_prepaint();
        if let Some(mask) = mask {
            let previous_present = self.present_scope;
            if let Some(scope) = &mut self.present_scope {
                scope.clip = scope.visible_bounds(self.mirror.bounds(mask.bounds));
            }
            self.mirror
                .push_mask(mask.bounds, previous_present.map(|scope| scope.map));
            let mask = mask.intersect(&self.content_mask());
            self.content_mask_stack.push(mask);
            let result = f(self);
            self.content_mask_stack.pop();
            self.mirror.pop_mask();
            self.present_scope = previous_present;
            result
        } else {
            f(self)
        }
    }

    /// Updates the global element offset relative to the current offset. This is used to implement
    /// scrolling. This method should only be called during the prepaint phase of element drawing.
    pub fn with_element_offset<R>(
        &mut self,
        offset: Point<Pixels>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_prepaint();

        if offset.is_zero() {
            return f(self);
        };

        let abs_offset = self.element_offset() + offset;
        self.with_absolute_element_offset(abs_offset, f)
    }

    /// Updates the global element offset based on the given offset. This is used to implement
    /// drag handles and other manual painting of elements. This method should only be called during
    /// the prepaint phase of element drawing.
    pub fn with_absolute_element_offset<R>(
        &mut self,
        offset: Point<Pixels>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_prepaint();
        self.element_offset_stack.push(offset);
        let result = f(self);
        self.element_offset_stack.pop();
        result
    }

    pub(crate) fn with_element_opacity<R>(
        &mut self,
        opacity: Option<f32>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint_or_prepaint();

        let Some(opacity) = opacity else {
            return f(self);
        };

        let previous_opacity = self.element_opacity;
        self.element_opacity = previous_opacity * opacity;
        let result = f(self);
        self.element_opacity = previous_opacity;
        result
    }

    /// Perform prepaint on child elements in a "retryable" manner, so that any side effects
    /// of prepaints can be discarded before prepainting again. This is used to support autoscroll
    /// where we need to prepaint children to detect the autoscroll bounds, then adjust the
    /// element offset and prepaint again. See [`crate::List`] for an example. This method should only be
    /// called during the prepaint phase of element drawing.
    pub fn transact<T, U>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, U>) -> Result<T, U> {
        self.invalidator.debug_assert_prepaint();
        let index = self.prepaint_index();
        let a11y_checkpoint = self.a11y.checkpoint();
        let record_checkpoint = self.frame_records.checkpoint();
        let pointer_capture_request = self.next_frame.pointer_capture_request;
        #[cfg(any(test, feature = "test-support", feature = "devtools"))]
        let cache_stats = self.next_frame.cache_stats;
        let result = f(self);
        if result.is_err() {
            #[cfg(any(test, feature = "test-support", feature = "devtools"))]
            {
                self.next_frame.cache_stats = cache_stats;
            }
            self.next_frame.pointer_capture_request = pointer_capture_request;
            let pointer = &mut self.next_frame.pointer;
            for hitbox in pointer.hitboxes.drain(index.hitboxes_index..) {
                pointer.inert_hitboxes.remove(&hitbox.id);
                if let Some(hit) = pointer.presented_hitboxes.remove(&hitbox.id) {
                    pointer.presented_raw_masks.truncate(hit.raw_masks.start);
                }
                pointer.text_tooltip_hitboxes.remove(&hitbox.id);
            }
            self.next_frame
                .modal_hosts
                .truncate(index.modal_hosts_index);
            self.next_frame
                .tooltip_requests
                .truncate(index.tooltips_index);
            self.next_frame
                .deferred_draws
                .truncate(index.deferred_draws_index);
            self.next_frame
                .dispatch_tree
                .truncate(index.dispatch_tree_index);
            self.next_frame
                .accessed_element_states
                .truncate(index.accessed_element_states_index);
            self.text_system.truncate_layouts(index.line_layout_index);
            self.a11y.rollback(a11y_checkpoint);
            self.frame_records.rollback(record_checkpoint);
        }
        result
    }

    /// When you call this method during [`Element::prepaint`], containing elements will attempt to
    /// scroll to cause the specified bounds to become visible. When they decide to autoscroll, they will call
    /// [`Element::prepaint`] again with a new set of bounds. See [`crate::List`] for an example of an element
    /// that supports this method being called on the elements it contains. This method should only be
    /// called during the prepaint phase of element drawing.
    pub fn request_autoscroll(&mut self, bounds: Bounds<Pixels>) {
        self.invalidator.debug_assert_prepaint();
        self.requested_autoscroll = Some(bounds);
    }

    /// This method can be called from a containing element such as [`crate::List`] to support the autoscroll behavior
    /// described in [`Self::request_autoscroll`].
    pub fn take_autoscroll(&mut self) -> Option<Bounds<Pixels>> {
        self.invalidator.debug_assert_prepaint();
        self.requested_autoscroll.take()
    }

    /// Asynchronously load an asset, if the asset hasn't finished loading this will return None.
    /// Your view will be re-drawn once the asset has finished loading.
    ///
    /// Note that the multiple calls to this method will only result in one `Asset::load` call at a
    /// time.
    pub fn use_asset<A: Asset>(&mut self, source: &A::Source, cx: &mut App) -> Option<A::Output> {
        cx.asset_entry::<A>(source).use_by(self.current_view())
    }

    /// Asynchronously load an asset, if the asset hasn't finished loading or doesn't exist this will return None.
    /// Your view will not be re-drawn once the asset has finished loading.
    ///
    /// Note that the multiple calls to this method will only result in one `Asset::load` call at a
    /// time.
    pub fn get_asset<A: Asset>(&mut self, source: &A::Source, cx: &mut App) -> Option<A::Output> {
        cx.fetch_asset::<A>(source)
    }
    /// Obtain the current element offset. This method should only be called during the
    /// prepaint phase of element drawing.
    pub fn element_offset(&self) -> Point<Pixels> {
        self.invalidator.debug_assert_prepaint();
        self.element_offset_stack
            .last()
            .copied()
            .unwrap_or_default()
    }

    /// Obtain the current element opacity. This method should only be called during the
    /// prepaint phase of element drawing.
    #[inline]
    pub(crate) fn element_opacity(&self) -> f32 {
        self.invalidator.debug_assert_paint_or_prepaint();
        self.element_opacity
    }

    /// Obtain the current content mask. This method should only be called during element drawing.
    pub fn content_mask(&self) -> ContentMask<Pixels> {
        self.invalidator.debug_assert_paint_or_prepaint();
        self.content_mask_stack
            .last()
            .cloned()
            .unwrap_or_else(|| ContentMask {
                bounds: Bounds {
                    origin: Point::default(),
                    size: self.viewport_size,
                },
            })
    }

    /// Provide elements in the called function with a new namespace in which their identifiers must be unique.
    /// This can be used within a custom element to distinguish multiple sets of child elements.
    pub fn with_element_namespace<R>(
        &mut self,
        element_id: impl Into<ElementId>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.element_id_stack.push(element_id.into());
        let result = f(self);
        self.element_id_stack.pop();
        result
    }

    /// Use a piece of state that exists as long this element is being rendered in consecutive frames.
    pub fn use_keyed_state<S: 'static>(
        &mut self,
        key: impl Into<ElementId>,
        cx: &mut App,
        init: impl FnOnce(&mut Self, &mut Context<S>) -> S,
    ) -> Entity<S> {
        let current_view = self.current_view();
        self.with_global_id(key.into(), |global_id, window| {
            window.with_element_state(global_id, |state: Option<Entity<S>>, window| {
                if let Some(state) = state {
                    (state.clone(), state)
                } else {
                    let new_state = cx.new(|cx| init(window, cx));
                    Self::observe_keyed_state(&new_state, current_view, cx);
                    (new_state.clone(), new_state)
                }
            })
        })
    }

    /// Use a piece of state that exists as long this element is being rendered in consecutive frames, without needing to specify a key
    ///
    /// NOTE: This method uses the location of the caller to generate an ID for this state.
    ///       If this is not sufficient to identify your state (e.g. you're rendering a list item),
    ///       you can provide a custom ElementID using the `use_keyed_state` method.
    #[track_caller]
    pub fn use_state<S: 'static>(
        &mut self,
        cx: &mut App,
        init: impl FnOnce(&mut Self, &mut Context<S>) -> S,
    ) -> Entity<S> {
        self.use_keyed_state(
            ElementId::CodeLocation(*core::panic::Location::caller()),
            cx,
            init,
        )
    }

    /// Updates or initializes state for an element with the given id that lives across multiple
    /// frames. If an element with this ID existed in the rendered frame, its state will be passed
    /// to the given closure. The state returned by the closure will be stored so it can be referenced
    /// when drawing the next frame. This method should only be called as part of element drawing.
    #[inline(always)]
    pub fn with_element_state<S, R>(
        &mut self,
        global_id: &GlobalElementId,
        f: impl FnOnce(Option<S>, &mut Self) -> (R, S),
    ) -> R
    where
        S: 'static,
    {
        self.with_element_state_mut(global_id, |slot, window| {
            let (result, state) = f(slot.take(), window);
            *slot = Some(state);
            result
        })
    }

    /// Borrows an element's state during drawing without moving it out of storage.
    /// The slot is `None` on first use. Initialize it with [`Option::get_or_insert_with`]
    /// or [`Option::get_or_insert_default`] to reuse the value across frames.
    ///
    /// # Panics
    ///
    /// Panics if the callback leaves the slot empty.
    #[inline(always)]
    pub fn with_element_state_mut<S: 'static, R>(
        &mut self,
        global_id: &GlobalElementId,
        f: impl FnOnce(&mut Option<S>, &mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint_or_prepaint();

        let (key, state) = self.take_element_state(global_id, TypeId::of::<S>());
        let mut state = state.unwrap_or_else(|| ElementStateBox {
            inner: Box::new(None::<S>),
            #[cfg(debug_assertions)]
            type_name: std::any::type_name::<S>(),
        });
        let slot = state.inner.downcast_mut::<Option<S>>().unwrap_or_else(|| {
            #[cfg(debug_assertions)]
            panic!(
                "invalid element state type for id, requested {:?}, actual: {:?}",
                std::any::type_name::<S>(),
                state.type_name
            );
            #[cfg(not(debug_assertions))]
            panic!(
                "invalid element state type for id, requested {:?}",
                std::any::type_name::<S>()
            );
        });
        let result = f(slot, self);
        assert!(
            slot.is_some(),
            "element state must be initialized before returning"
        );
        self.insert_element_state(key, state);
        result
    }

    /// Borrow default-initialized state for an identified element, or pass `None`
    /// for an anonymous element. Keep ownership out of the drawing callback.
    pub(crate) fn with_optional_state_mut<S: Default + 'static, R>(
        &mut self,
        global_id: Option<&GlobalElementId>,
        f: impl FnOnce(Option<&mut S>, &mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint_or_prepaint();
        match global_id {
            Some(id) => self.with_element_state_mut(id, |state, window| {
                f(Some(state.get_or_insert_default()), window)
            }),
            None => f(None, self),
        }
    }

    /// A variant of `with_element_state` that allows the element's id to be optional. This is a convenience
    /// method for elements where the element id may or may not be assigned. Prefer using `with_element_state`
    /// when the element is guaranteed to have an id.
    ///
    /// The first option means 'no ID provided'
    /// The second option means 'not yet initialized'
    pub fn with_optional_element_state<S, R>(
        &mut self,
        global_id: Option<&GlobalElementId>,
        f: impl FnOnce(Option<Option<S>>, &mut Self) -> (R, Option<S>),
    ) -> R
    where
        S: 'static,
    {
        self.invalidator.debug_assert_paint_or_prepaint();

        if let Some(global_id) = global_id {
            self.with_element_state(global_id, |state, cx| {
                let (result, state) = f(Some(state), cx);
                let state =
                    state.expect("you must return some state when you pass some element id");
                (result, state)
            })
        } else {
            let (result, state) = f(None, self);
            debug_assert!(
                state.is_none(),
                "you must not return an element state when passing None for the global id"
            );
            result
        }
    }

    fn record_tab_stop(&mut self, op: TabStopOperation) {
        self.next_frame.tab_stops.apply(&op);
        self.frame_records.add_effect(PaintEffect::Tab(op));
    }

    pub(crate) fn tab_stop_index(&self) -> usize {
        self.next_frame.tab_stops.paint_index()
    }

    pub(crate) fn read_tab_tail_first(&mut self, start: usize, tail: usize) {
        let end = self.tab_stop_index();
        if start < tail && tail < end {
            self.record_tab_stop(TabStopOperation::ReadTailFirst {
                preceding: tail - start,
                tail: end - tail,
            });
        }
    }

    pub(crate) fn with_element_tab_group<R>(
        &mut self,
        index: Option<isize>,
        focus_handle: Option<FocusHandle>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.with_tab_group(index, |window| {
            if let Some(handle) = focus_handle {
                window.record_tab_stop(TabStopOperation::Insert(handle));
            }
            f(window)
        })
    }

    /// Executes the given closure within the context of a tab group.
    #[inline]
    pub fn with_tab_group<R>(&mut self, index: Option<isize>, f: impl FnOnce(&mut Self) -> R) -> R {
        if let Some(index) = index {
            self.record_tab_stop(TabStopOperation::Group(index));
            let result = f(self);
            self.record_tab_stop(TabStopOperation::GroupEnd);
            result
        } else {
            f(self)
        }
    }

    /// Defers the drawing of the given element, scheduling it to be painted on top of the currently-drawn tree
    /// at a later time. The `priority` parameter determines the drawing order relative to other deferred elements,
    /// with higher values being drawn on top.
    ///
    /// When `content_mask` is provided, the deferred element will be clipped to that region during
    /// both prepaint and paint. When `None`, no additional clipping is applied.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn defer_draw(
        &mut self,
        element: AnyElement,
        absolute_offset: Point<Pixels>,
        priority: usize,
        content_mask: Option<ContentMask<Pixels>>,
    ) {
        self.invalidator.debug_assert_prepaint();
        let parent_node = self.next_frame.dispatch_tree.active_node_id().unwrap();
        self.next_frame.deferred_draws.push(DeferredDraw {
            current_view: self.current_view(),
            parent_node,
            element_id_stack: self.element_id_stack.clone(),
            text_style_stack: self.text_style_stack.clone(),
            content_mask,
            present_scope: self.present_scope.map(|scope| PresentScope {
                map: scope.map,
                clip: Bounds::new(Point::default(), self.viewport_size),
            }),
            rem_size: self.rem_size(),
            priority,
            element: Some(element),
            absolute_offset,
            prepaint_range: PrepaintStateIndex::default()..PrepaintStateIndex::default(),
            paint_range: PaintIndex::default()..PaintIndex::default(),
            paint_record: None,
            accessed_entities: FxHashSet::default(),
        });
    }

    /// Creates a new painting layer. A "layer" is a batch of geometry that are
    /// non-overlapping and have the same draw order. This is typically used
    /// for performance reasons.
    ///
    /// Layers painted inside `f` are drawn above this layer, including above
    /// what `f` paints after them.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_layer<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.invalidator.debug_assert_paint();

        self.push_recorded_layer();
        let result = f(self);
        self.pop_recorded_layer();
        result
    }

    /// Paint the drop (non-inset) shadows from `shadows` into the scene at the current
    /// z-index. Inset shadows are skipped; paint those with [`Self::paint_inset_shadows`]
    /// after the element's background so they layer on top of the fill.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_drop_shadows(
        &mut self,
        bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        shadows: &[BoxShadow],
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let content_mask = self.snapped_content_mask();
        let opacity = self.element_opacity();
        for shadow in shadows {
            if shadow.inset {
                continue;
            }
            let shape_bounds =
                self.cover_bounds((bounds + shadow.offset).dilate(shadow.spread_radius));
            if shape_bounds.is_empty() {
                continue;
            }
            let blur_radius = shadow.blur_radius.scale(scale_factor);
            self.insert_primitive(Shadow {
                order: 0,
                blur_radius,
                // Leave room for the tail of the blur.
                bounds: shape_bounds.dilate(blur_radius * 3.),
                content_mask,
                corner_radii: Corners::default(),
                color: shadow.color.opacity(opacity),
                shape_bounds,
                shape_corner_radii: corner_radii
                    .map(|radius| spread_corner_radius(*radius, shadow.spread_radius))
                    .scale(scale_factor),
                inset: false.into(),
                pad: 0,
            });
        }
    }

    /// Blurs what was painted before within `bounds`, like CSS `backdrop-filter: blur()`.
    /// `radius` is the standard deviation of the blur. What is painted afterwards stays sharp.
    ///
    /// Nothing is blurred if the radius isn't positive and finite. Larger ones than
    /// [`BackdropBlur::MAX_RADIUS`] device pixels count as that.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_backdrop_blur(
        &mut self,
        bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        radius: Pixels,
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let radius = radius.scale(scale_factor);
        // An element that fades in fades its blur in with it.
        let opacity = self.element_opacity().min(1.);
        if !radius.0.is_finite() || radius.0 <= 0. || opacity.is_nan() || opacity <= 0. {
            return;
        }
        let radius = radius.min(BackdropBlur::MAX_RADIUS);
        self.insert_primitive(BackdropBlur {
            order: 0,
            radius,
            bounds: self.snap_bounds(bounds),
            corner_radii: corner_radii.scale(scale_factor),
            content_mask: self.snapped_content_mask(),
            opacity,
            pad: 0,
        });
    }

    /// Paint the inset shadows from `shadows` into the scene at the current z-index. Should
    /// be called after the element's background so the shadow layers on top of the fill.
    /// Drop shadows are skipped; paint those with [`Self::paint_drop_shadows`] before the background.
    pub fn paint_inset_shadows(
        &mut self,
        bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        shadows: &[BoxShadow],
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let content_mask = self.snapped_content_mask();
        let opacity = self.element_opacity();
        let element_bounds = self.cover_bounds(bounds);
        let element_corner_radii = corner_radii.scale(scale_factor);
        for shadow in shadows {
            if !shadow.inset {
                continue;
            }
            let hole = (bounds + shadow.offset).dilate(-shadow.spread_radius);
            let hole_corner_radii =
                corner_radii.map(|radius| spread_corner_radius(*radius, -shadow.spread_radius));
            self.insert_primitive(Shadow {
                order: 0,
                blur_radius: shadow.blur_radius.scale(scale_factor),
                bounds: element_bounds,
                content_mask,
                corner_radii: element_corner_radii,
                color: shadow.color.opacity(opacity),
                shape_bounds: self.cover_bounds(hole),
                shape_corner_radii: hole_corner_radii.scale(scale_factor),
                inset: true.into(),
                pad: 0,
            });
        }
    }

    fn largest_border_interior(quad: &Quad) -> Bounds<ScaledPixels> {
        let size = quad.bounds.size;
        let diagonal = (size.width.0 * size.width.0 + size.height.0 * size.height.0).sqrt();
        if diagonal == 0. {
            return Bounds::default();
        }
        // The interior's corners sit on the corner arcs. Taking the angle along
        // the arc whose tangent is the quad's aspect ratio stays within 1% of
        // the largest interior.
        let cos = size.height.0 / diagonal;
        let sin = size.width.0 / diagonal;

        // A corner's inner border edge is a quarter ellipse around the
        // corner's center, with the border widths taken off its radius.
        let corner_inset = |radius: ScaledPixels, width_x: ScaledPixels, width_y: ScaledPixels| {
            point(
                width_x.max(radius - (radius - width_x) * cos),
                width_y.max(radius - (radius - width_y) * sin),
            )
        };

        let radii = &quad.corner_radii;
        let widths = &quad.border_widths;
        let top_left = corner_inset(radii.top_left, widths.left, widths.top);
        let top_right = corner_inset(radii.top_right, widths.right, widths.top);
        let bottom_right = corner_inset(radii.bottom_right, widths.right, widths.bottom);
        let bottom_left = corner_inset(radii.bottom_left, widths.left, widths.bottom);

        let antialias_inset = point(ScaledPixels(1.0), ScaledPixels(1.0));
        Bounds::from_corners(
            quad.bounds.origin
                + point(top_left.x.max(bottom_left.x), top_left.y.max(top_right.y))
                + antialias_inset,
            quad.bounds.bottom_right()
                - point(
                    top_right.x.max(bottom_right.x),
                    bottom_left.y.max(bottom_right.y),
                )
                - antialias_inset,
        )
    }

    fn push_recorded_layer(&mut self) {
        self.frame_records.push(PaintOperation::StartLayer);
        self.next_frame.scene.push_layer();
    }

    fn pop_recorded_layer(&mut self) {
        self.frame_records.push(PaintOperation::EndLayer);
        self.next_frame.scene.pop_layer();
    }

    pub(crate) fn insert_recorded_primitive(&mut self, primitive: impl Into<Primitive>) {
        let primitive = primitive.into();
        if self
            .next_frame
            .scene
            .try_insert_primitive(primitive.clone())
        {
            self.frame_records
                .push(PaintOperation::Primitive(primitive));
        }
    }

    fn insert_recorded_animation(
        &mut self,
        sprite: MonochromeSprite,
        animation: crate::scene::SpriteAnimation,
    ) {
        if self
            .next_frame
            .scene
            .insert_animated_sprite(sprite, animation)
        {
            self.frame_records.push(PaintOperation::AnimatedSprite(
                sprite,
                animation.with_base_color(sprite.color),
            ));
        }
    }

    /// Paint one or more quads into the scene for the next frame at the current stacking context.
    /// Quads are colored rectangular regions with an optional background, border, and corner radius.
    /// see [`fill`], [`outline`], and [`quad`] to construct this type.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    ///
    /// Note that the `quad.corner_radii` are allowed to exceed the bounds, creating sharp corners
    /// where the circular arcs meet. This will not display well when combined with dashed borders.
    /// Use `Corners::clamp_radii_for_quad_size` if the radii should fit within the bounds.
    /// Radii that fit within the bounds also fit within the painted quad after its edges are
    /// rounded to device pixels.
    pub fn paint_quad(&mut self, quad: PaintQuad) {
        self.invalidator.debug_assert_paint();

        let opacity = self.element_opacity();
        let snapped_bounds = self.snap_bounds(quad.bounds);
        let snapped_border_widths = self.snap_border_widths(quad.border_widths);
        let corner_radii =
            self.snap_corner_radii(quad.corner_radii, quad.bounds.size, snapped_bounds.size);
        let mut quad = Quad {
            order: 0,
            bounds: snapped_bounds,
            content_mask: self.snapped_content_mask(),
            background: quad.background.opacity(opacity),
            border_color: quad.border_color.opacity(opacity),
            corner_radii,
            border_widths: snapped_border_widths,
            border_style: quad.border_style,
        };
        // Mirrored before the split, so the strips are cut from the painted quad.
        if self.mirror.enabled {
            self.mirror.quad(&mut quad, self.mirror_mask());
            self.record_mirror_quad(snapped_bounds, quad);
        }
        if self.present_scope.is_some() {
            let mut primitive = Primitive::Quad(quad);
            self.present_primitive(&mut primitive);
            let Primitive::Quad(presented) = primitive else {
                unreachable!()
            };
            quad = presented;
        }
        self.next_frame.scene.record_replay_bounds(quad.bounds);
        self.insert_quad(quad);
    }

    fn insert_quad(&mut self, quad: Quad) {
        #[cfg(any(test, feature = "test-support"))]
        let (start, checkpoint) = (
            self.next_frame.scene.len(),
            self.frame_records.start_logical_quad(quad),
        );
        self.insert_quad_pieces(quad);
        #[cfg(any(test, feature = "test-support"))]
        {
            let inserted = self.next_frame.scene.len() > start;
            if inserted {
                self.next_frame.scene.record_logical_quad(quad, start);
            }
            self.frame_records.end_logical_quad(checkpoint, inserted);
        }
    }

    fn insert_quad_pieces(&mut self, quad: Quad) {
        let has_background = !quad.background.is_transparent();
        let has_border =
            quad.border_widths != Edges::default() && !quad.border_color.is_transparent();
        if !has_background && !has_border {
            return;
        }

        let is_rectangle =
            quad.border_widths == Edges::default() && quad.corner_radii == Corners::default();
        if has_background && is_rectangle {
            self.insert_recorded_primitive(quad);
            return;
        }

        let plain_border = quad.corner_radii == Corners::default()
            && quad.border_style == BorderStyle::Solid
            && (!has_background || quad.border_color.is_opaque());

        // Splitting off the interior leaves only the strips around it for the
        // border and corner shading.
        let outer_bounds = quad.bounds;
        let inner_bounds = if plain_border {
            quad.bounds.extend(quad.border_widths.map(|width| -*width))
        } else {
            Self::largest_border_interior(&quad)
        };

        // A plain border's strips can be plain rectangles of the border color.
        // Otherwise, each strip is the whole quad masked to the strip, so the
        // border, corners and gradients are still shaded relative to the full quad.
        let strip_quad = if plain_border {
            Quad {
                background: quad.border_color.into(),
                border_widths: Edges::default(),
                ..quad
            }
        } else {
            quad
        };

        if inner_bounds.is_empty() {
            self.insert_recorded_primitive(strip_quad);
            return;
        }

        if has_background {
            self.insert_recorded_primitive(Quad {
                content_mask: ContentMask {
                    bounds: quad.content_mask.bounds.intersect(&inner_bounds),
                },
                border_widths: Edges::default(),
                corner_radii: Corners::default(),
                ..quad
            });
        }

        let strips = [
            // Top
            Bounds::from_corners(
                outer_bounds.origin,
                point(outer_bounds.right(), inner_bounds.top()),
            ),
            // Bottom
            Bounds::from_corners(
                point(outer_bounds.left(), inner_bounds.bottom()),
                outer_bounds.bottom_right(),
            ),
            // Left
            Bounds::from_corners(
                point(outer_bounds.left(), inner_bounds.top()),
                inner_bounds.bottom_left(),
            ),
            // Right
            Bounds::from_corners(
                inner_bounds.top_right(),
                point(outer_bounds.right(), inner_bounds.bottom()),
            ),
        ];

        for strip in strips {
            self.insert_recorded_primitive(Quad {
                content_mask: ContentMask {
                    bounds: quad.content_mask.bounds.intersect(&strip),
                },
                ..strip_quad
            });
        }
    }

    /// Paint the given `Path` into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_path(&mut self, path: Path, color: impl Into<Background>) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let content_mask = self.content_mask();
        let opacity = self.element_opacity();
        let color: Background = color.into();
        let mut color = color.opacity(opacity);
        if let Some(scope) = self.present_scope {
            let path = if self.mirror.enabled {
                let Some(logical) = path.logical_bounds() else {
                    return;
                };
                let shift = self.mirror.path_shift(&logical.scale(scale_factor));
                if self.mirror.reflects() {
                    mirror::reflect_background(&mut color);
                }
                let physical = logical.scale(scale_factor) + point(shift, ScaledPixels(0.));
                self.record_mirror_surface(logical.scale(scale_factor), physical);
                path.translated_x(shift.0 / scale_factor)
            } else {
                path
            };
            self.insert_recorded_primitive(PaintedPath::new(
                path.presented(scope.map),
                scale_factor,
                ContentMask { bounds: scope.clip },
                color,
            ));
            return;
        }
        if !self.mirror.enabled {
            self.insert_recorded_primitive(PaintedPath::new(
                path,
                scale_factor,
                content_mask,
                color,
            ));
            return;
        }
        // A path is binned in device tiles, so it moves to its painted place before binning.
        let Some(logical) = path.logical_bounds() else {
            return;
        };
        let shift = self.mirror.path_shift(&logical.scale(scale_factor));
        if self.mirror.reflects() {
            mirror::reflect_background(&mut color);
        }
        let mask = ContentMask {
            bounds: self.mirror.physical_mask(),
        };
        let painted = PaintedPath::new(
            path.translated_x(shift.0 / scale_factor),
            scale_factor,
            mask,
            color,
        );
        let physical = *Primitive::Path(painted.clone()).bounds();
        self.record_mirror_surface(physical - point(shift, ScaledPixels(0.)), physical);
        self.insert_recorded_primitive(painted);
    }

    /// Paint an underline into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_underline(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &UnderlineStyle,
    ) {
        self.invalidator.debug_assert_paint();
        let underline = self.underline(origin, width, style);
        self.insert_primitive(underline);
    }

    /// Paint a strikethrough into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_strikethrough(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &StrikethroughStyle,
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let height = style.thickness;
        let bounds = Bounds {
            origin: origin.map(|c| ScaledPixels(round_to_device_pixel(c.0, scale_factor))),
            size: size(self.snap_stroke(width), self.snap_stroke(height)),
        };
        let opacity = self.element_opacity();

        self.insert_primitive(Underline {
            order: 0,
            wave_thickness: self.wave_thickness(style.thickness),
            bounds,
            content_mask: self.snapped_content_mask(),
            thickness: self.snap_stroke(style.thickness),
            color: style.color.unwrap_or_default().opacity(opacity),
            wavy: false.into(),
        });
    }

    /// Paints a monochrome (non-emoji) glyph into the scene for the next frame at the current z-index.
    ///
    /// The y component of the origin is the baseline of the glyph.
    /// You should generally prefer to use the [`ShapedLine::paint`](crate::ShapedLine::paint) or
    /// [`WrappedLine::paint`](crate::WrappedLine::paint) methods in the [`TextSystem`](crate::TextSystem).
    /// This method is only useful if you need to paint a single glyph that has already been shaped.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_glyph(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        color: Hsla,
    ) -> Result<()> {
        self.paint_glyph_in_mask(
            origin,
            font_id,
            glyph_id,
            font_size,
            color,
            self.snapped_content_mask(),
        )
    }

    pub(crate) fn paint_glyph_in_mask(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        color: Hsla,
        content_mask: ContentMask<ScaledPixels>,
    ) -> Result<()> {
        let paint = self.glyph_paint_style(font_id, font_size, color);
        self.paint_prepared_glyph(origin, glyph_id, content_mask, paint)
    }

    pub(crate) fn glyph_paint_style(
        &self,
        font_id: FontId,
        font_size: Pixels,
        color: Hsla,
    ) -> GlyphPaintStyle {
        GlyphPaintStyle {
            font_id,
            font_size,
            color: color.opacity(self.element_opacity()),
            subpixel: self.should_use_subpixel_rendering(font_id, font_size),
            dilation: self.text_system().glyph_dilation_for_color(color),
        }
    }

    pub(crate) fn paint_prepared_glyph(
        &mut self,
        origin: Point<Pixels>,
        glyph_id: GlyphId,
        content_mask: ContentMask<ScaledPixels>,
        paint: GlyphPaintStyle,
    ) -> Result<()> {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let glyph_origin = origin.scale(scale_factor);

        let quantized_origin = Point::new(
            round_half_toward_zero(glyph_origin.x.0 * SUBPIXEL_VARIANTS_X as f32)
                / SUBPIXEL_VARIANTS_X as f32,
            round_half_toward_zero(glyph_origin.y.0 * SUBPIXEL_VARIANTS_Y as f32)
                / SUBPIXEL_VARIANTS_Y as f32,
        );
        let subpixel_variant = Point::new(
            ((quantized_origin.x - quantized_origin.x.floor()) * SUBPIXEL_VARIANTS_X as f32) as u8,
            ((quantized_origin.y - quantized_origin.y.floor()) * SUBPIXEL_VARIANTS_Y as f32) as u8,
        );
        let integer_origin = quantized_origin.map(|c| ScaledPixels(c.floor()));
        let params = RenderGlyphParams {
            font_id: paint.font_id,
            glyph_id,
            font_size: paint.font_size,
            subpixel_variant,
            scale_factor,
            is_emoji: false,
            subpixel_rendering: paint.subpixel,
            dilation: paint.dilation,
        };

        if let Some((bounds, tile)) =
            self.resolve_painted_glyph(params, integer_origin, content_mask)?
        {
            if paint.subpixel {
                self.insert_primitive(SubpixelSprite {
                    edge_fade: self.text_edge_fade,
                    order: 0,
                    pad: 0,
                    bounds,
                    content_mask,
                    color: paint.color,
                    tile,
                    transformation: TransformationMatrix::unit(),
                });
            } else {
                self.insert_primitive(MonochromeSprite {
                    edge_fade: self.text_edge_fade,
                    order: 0,
                    animation: SpriteAnimationId::NONE,
                    bounds,
                    content_mask,
                    color: paint.color,
                    tile,
                    transformation: TransformationMatrix::unit(),
                });
            }
        }
        Ok(())
    }

    fn should_use_subpixel_rendering(&self, font_id: FontId, font_size: Pixels) -> bool {
        // Checked first because it's cheap, while some platforms lock the window to read its
        // background appearance, and this runs for every glyph.
        if !self.platform_window.is_subpixel_rendering_supported() {
            return false;
        }

        if self.platform_window.background_appearance() != WindowBackgroundAppearance::Opaque {
            return false;
        }

        let mode = match self.text_rendering_mode.get() {
            TextRenderingMode::PlatformDefault => self
                .text_system()
                .recommended_rendering_mode(font_id, font_size),
            mode => mode,
        };

        mode == TextRenderingMode::Subpixel
    }

    /// Paints an emoji glyph into the scene for the next frame at the current z-index.
    ///
    /// The y component of the origin is the baseline of the glyph.
    /// You should generally prefer to use the [`ShapedLine::paint`](crate::ShapedLine::paint) or
    /// [`WrappedLine::paint`](crate::WrappedLine::paint) methods in the [`TextSystem`](crate::TextSystem).
    /// This method is only useful if you need to paint a single emoji that has already been shaped.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_emoji(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
    ) -> Result<()> {
        self.paint_emoji_in_mask(
            origin,
            font_id,
            glyph_id,
            font_size,
            self.snapped_content_mask(),
        )
    }

    pub(crate) fn paint_emoji_in_mask(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        content_mask: ContentMask<ScaledPixels>,
    ) -> Result<()> {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let glyph_origin = origin.scale(scale_factor);
        let integer_origin = glyph_origin.map(|c| ScaledPixels(round_half_toward_zero(c.0)));
        let params = RenderGlyphParams {
            font_id,
            glyph_id,
            font_size,
            subpixel_variant: Default::default(),
            scale_factor,
            is_emoji: true,
            subpixel_rendering: false,
            dilation: 0,
        };

        if let Some((bounds, tile)) =
            self.resolve_painted_glyph(params, integer_origin, content_mask)?
        {
            let opacity = self.element_opacity();

            self.insert_primitive(PolychromeSprite {
                order: 0,
                pad: 0,
                grayscale: false.into(),
                bounds,
                corner_radii: Default::default(),
                content_mask,
                tile,
                opacity,
            });
        }
        Ok(())
    }

    fn resolve_painted_glyph(
        &mut self,
        params: RenderGlyphParams,
        integer_origin: Point<ScaledPixels>,
        content_mask: ContentMask<ScaledPixels>,
    ) -> Result<Option<(Bounds<ScaledPixels>, AtlasTile)>> {
        let scale = params.scale_factor;
        let mirror = &self.mirror;
        let present = self.present_scope;
        let mask = if mirror.enabled && self.text_fade_clip.is_some() {
            self.mirror_mask().bounds
        } else {
            content_mask.bounds
        };
        let raster_at = |raster: Bounds<DevicePixels>| {
            Bounds::new(
                integer_origin + raster.origin.map(Into::into),
                raster.size.map(Into::into),
            )
        };
        let (raster, tile) = self.glyph_cache.resolve_glyph_where(
            params,
            &self.text_system,
            &self.sprite_atlas,
            |raster| {
                let bounds = raster_at(raster);
                if let Some(scope) = present {
                    let logical = bounds.map(|value: ScaledPixels| px(value.0 / scale));
                    !scope.visible_bounds(mirror.bounds(logical)).is_empty()
                } else if mirror.enabled && self.text_fade_clip.is_some() {
                    let logical = bounds.map(|value: ScaledPixels| px(value.0 / scale));
                    mirror.bounds(logical).scale(scale).intersects(&mask)
                } else {
                    bounds.intersects(&mask)
                }
            },
        )?;
        let bounds = raster_at(raster);
        if let Some(tile) = tile {
            Ok(Some((bounds, tile)))
        } else {
            if !raster.is_zero() {
                self.record_clipped_paint_bounds(bounds.map(|value| px(value.0 / scale)));
            }
            Ok(None)
        }
    }

    /// Paints a glyph run with its baseline at `origin.y`: monochrome glyphs in `color` and emoji
    /// in their own colors, the same sprites [`Self::paint_glyph`] and [`Self::paint_emoji`] would
    /// push for each glyph.
    ///  The run keeps the tiles it looked up, so painting it again with an unchanged x, scale
    /// factor, rendering mode, dilation and atlas generation pushes its sprites without a raster
    /// bounds or atlas lookup.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_glyph_run(
        &mut self,
        origin: Point<Pixels>,
        run: &GlyphRun,
        color: Hsla,
    ) -> Result<()> {
        self.invalidator.debug_assert_paint();

        let line = &run.line;
        let scale_factor = self.scale_factor();
        let key = self
            .sprite_atlas
            .generation()
            .map(|atlas_generation| ResolvedKey {
                origin_x: origin.x,
                scale_factor,
                dilation: self.text_system().glyph_dilation_for_color(color),
                atlas_generation,
            });
        let mut resolved = run.resolved.borrow_mut();
        let mut current = key.is_some() && resolved.key == key;
        if current {
            for (shaped, kept) in line.runs.iter().zip(&resolved.subpixel_rendering) {
                if self.should_use_subpixel_rendering(shaped.font_id, line.font_size) != *kept {
                    current = false;
                    break;
                }
            }
        }
        if !current {
            run.resolves.set(run.resolves.get() + 1);
            resolved.key = None;
            self.resolve_glyph_run(origin, line, color, &mut resolved)?;
            resolved.key = key;
        }

        let content_mask = self.snapped_content_mask();
        let opacity = self.element_opacity();
        let color = color.opacity(opacity);
        let run_box = Bounds::new(origin, size(line.width, px(0.)));
        let unit = self.enter_text_unit(run_box, false);
        for sprite in &resolved.sprites {
            let y = round_half_toward_zero((origin.y + sprite.glyph_y).0 * scale_factor);
            let bounds = Bounds {
                origin: point(sprite.x, ScaledPixels(y) + sprite.raster_y),
                size: sprite.size,
            };
            match sprite.kind {
                ResolvedKind::Monochrome => self.insert_primitive(MonochromeSprite {
                    edge_fade: self.text_edge_fade,
                    order: 0,
                    animation: SpriteAnimationId::NONE,
                    bounds,
                    content_mask,
                    color,
                    tile: sprite.tile,
                    transformation: TransformationMatrix::unit(),
                }),
                ResolvedKind::Subpixel => self.insert_primitive(SubpixelSprite {
                    edge_fade: self.text_edge_fade,
                    order: 0,
                    pad: 0,
                    bounds,
                    content_mask,
                    color,
                    tile: sprite.tile,
                    transformation: TransformationMatrix::unit(),
                }),
                ResolvedKind::Polychrome => self.insert_primitive(PolychromeSprite {
                    order: 0,
                    pad: 0,
                    grayscale: false.into(),
                    bounds,
                    corner_radii: Default::default(),
                    content_mask,
                    tile: sprite.tile,
                    opacity,
                }),
            }
        }
        self.exit_text_unit(unit);
        Ok(())
    }

    // Looks up every glyph's raster bounds and tile the way paint_glyph and paint_emoji do, keeping
    // what they push.
    fn resolve_glyph_run(
        &mut self,
        origin: Point<Pixels>,
        line: &LineLayout,
        color: Hsla,
        resolved: &mut ResolvedGlyphs,
    ) -> Result<()> {
        // A tile removed since the frame began leaves the window glyph cache stale.
        if self.sprite_atlas.take_glyphs_invalidated() {
            self.glyph_cache.clear();
            self.on_next_frame(|window, _| window.refresh());
        }
        let scale_factor = self.scale_factor();
        let dilation = self.text_system().glyph_dilation_for_color(color);
        resolved.subpixel_rendering.clear();
        resolved.sprites.clear();
        for shaped in &line.runs {
            let subpixel_rendering =
                self.should_use_subpixel_rendering(shaped.font_id, line.font_size);
            resolved.subpixel_rendering.push(subpixel_rendering);
            for glyph in &shaped.glyphs {
                let glyph_origin = point(origin.x + glyph.position.x, origin.y + glyph.position.y)
                    .scale(scale_factor);
                let (params, x, kind) = if glyph.is_emoji {
                    let params = RenderGlyphParams {
                        font_id: shaped.font_id,
                        glyph_id: glyph.id,
                        font_size: line.font_size,
                        subpixel_variant: Default::default(),
                        scale_factor,
                        is_emoji: true,
                        subpixel_rendering: false,
                        dilation: 0,
                    };
                    let x = ScaledPixels(round_half_toward_zero(glyph_origin.x.0));
                    (params, x, ResolvedKind::Polychrome)
                } else {
                    let quantized_x =
                        round_half_toward_zero(glyph_origin.x.0 * SUBPIXEL_VARIANTS_X as f32)
                            / SUBPIXEL_VARIANTS_X as f32;
                    let params = RenderGlyphParams {
                        font_id: shaped.font_id,
                        glyph_id: glyph.id,
                        font_size: line.font_size,
                        subpixel_variant: Point::new(
                            ((quantized_x - quantized_x.floor()) * SUBPIXEL_VARIANTS_X as f32)
                                as u8,
                            0,
                        ),
                        scale_factor,
                        is_emoji: false,
                        subpixel_rendering,
                        dilation,
                    };
                    let kind = if subpixel_rendering {
                        ResolvedKind::Subpixel
                    } else {
                        ResolvedKind::Monochrome
                    };
                    (params, ScaledPixels(quantized_x.floor()), kind)
                };
                let (raster_bounds, tile) = self.glyph_cache.resolve_glyph(
                    params,
                    &self.text_system,
                    &self.sprite_atlas,
                )?;
                let Some(tile) = tile else {
                    continue;
                };
                resolved.sprites.push(ResolvedSprite {
                    kind,
                    x: x + ScaledPixels::from(raster_bounds.origin.x),
                    glyph_y: glyph.position.y,
                    raster_y: ScaledPixels::from(raster_bounds.origin.y),
                    size: tile.bounds.size.map(Into::into),
                    tile,
                });
            }
        }
        Ok(())
    }

    /// Paint a monochrome SVG into the scene for the next frame at the current stacking context.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_svg(
        &mut self,
        bounds: Bounds<Pixels>,
        path: SharedString,
        data: Option<&[u8]>,
        transformation: TransformationMatrix,
        color: Hsla,
        cx: &App,
    ) -> Result<()> {
        let content = data.map_or(
            crate::svg_renderer::SvgContent::Embedded,
            crate::svg_renderer::SvgContent::Bytes,
        );
        self.paint_animated_svg(bounds, path, content, transformation, None, color, cx)
    }

    /// Like [`Self::paint_svg`], with an `animation` the window applies before every
    /// present, so the view isn't re-rendered to advance it.
    pub(crate) fn paint_animated_svg(
        &mut self,
        bounds: Bounds<Pixels>,
        path: SharedString,
        content: crate::svg_renderer::SvgContent<'_>,
        transformation: TransformationMatrix,
        animation: Option<SpriteAnimation>,
        color: Hsla,
        cx: &App,
    ) -> Result<()> {
        self.invalidator.debug_assert_paint();

        let element_opacity = self.element_opacity();
        let bounds = self.snap_bounds(bounds);

        let params = RenderSvgParams {
            path: path.clone(),
            size: bounds.size.map(|pixels| {
                DevicePixels::from((pixels.0 * SMOOTH_SVG_SCALE_FACTOR).ceil() as i32)
            }),
        };
        let requested_size = params.size;
        let key = match content {
            crate::svg_renderer::SvgContent::Embedded => AtlasKey::Svg(params),
            crate::svg_renderer::SvgContent::Bytes(_) => AtlasKey::SvgBytes(params),
            crate::svg_renderer::SvgContent::Parsed(_) => AtlasKey::SvgExternal(params),
        };
        let limit = self.sprite_atlas.max_texture_dimension();
        let renderer = &cx.svg_renderer;
        let Some((tile, intrinsic)) = self.sprite_atlas.get_or_insert_svg_with(key, &mut || {
            renderer.with_svg(&path, content, |svg| {
                let (size, bytes) = svg.render_alpha_mask(requested_size, limit)?;
                Ok((size, Cow::Owned(bytes), svg.intrinsic_size()))
            })
        })?
        else {
            return Ok(());
        };
        let content_mask = self.snapped_content_mask();
        let tile_size = tile.bounds.size;
        let mut display_size =
            tile_size.map(|side| ScaledPixels(side.0 as f32 / SMOOTH_SVG_SCALE_FACTOR));
        if tile_size.width < requested_size.width {
            // A custom atlas can omit the size metadata. Built-in atlases always cache it.
            let intrinsic = match intrinsic {
                Some(size) => Some(size),
                None => renderer.with_svg(&path, content, |svg| Ok(svg.intrinsic_size()))?,
            };
            if let Some(intrinsic) = intrinsic {
                let width = bounds.size.width;
                let height =
                    f64::from(width.0) * f64::from(intrinsic.height) / f64::from(intrinsic.width);
                display_size = size(width, ScaledPixels(height as f32));
            }
        }
        let svg_bounds = Bounds::centered_at(bounds.center(), display_size);
        let final_bounds = svg_bounds
            .map_origin(|value| ScaledPixels(round_half_toward_zero(value.0)))
            .map_size(|size| size.ceil());

        let sprite = MonochromeSprite {
            edge_fade: [0.; 4],
            order: 0,
            animation: SpriteAnimationId::NONE,
            bounds: final_bounds,
            content_mask,
            color: color.opacity(element_opacity),
            tile,
            transformation,
        };
        match animation {
            Some(mut animation) => {
                let (sprite, shift) = self.mirrored_sprite(sprite);
                animation.shift_center(shift);
                let mut primitive = Primitive::MonochromeSprite(sprite);
                self.present_primitive(&mut primitive);
                let Primitive::MonochromeSprite(sprite) = primitive else {
                    unreachable!()
                };
                if let Some(scope) = self.present_scope {
                    animation.apply_present(scope.map);
                }
                self.insert_recorded_animation(sprite, animation)
            }
            None => self.insert_primitive(sprite),
        }

        Ok(())
    }

    /// Paint an image into the scene for the next frame at the current z-index.
    /// This method will panic if the frame_index is not valid
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    /// Paint an image into `bounds`, positioning and scaling it according to `image_bounds`.
    ///
    /// The visible region rendered is `bounds.intersect(&image_bounds)`, with `corner_radii`
    /// applied to `bounds`.
    pub fn paint_image(
        &mut self,
        bounds: Bounds<Pixels>,
        image_bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        data: Arc<RenderImage>,
        frame_index: usize,
        grayscale: bool,
    ) -> Result<()> {
        self.invalidator.debug_assert_paint();

        let visible_bounds = bounds.intersect(&image_bounds);
        if visible_bounds.size.width <= Pixels::ZERO || visible_bounds.size.height <= Pixels::ZERO {
            return Ok(());
        }
        if image_bounds.size.width <= Pixels::ZERO || image_bounds.size.height <= Pixels::ZERO {
            return Ok(());
        }

        let visible_bounds_snapped = self.snap_bounds(visible_bounds);
        let content_mask = self.snapped_content_mask();
        let mut mirrored_bounds = visible_bounds_snapped;
        if self.mirror.enabled {
            mirrored_bounds.origin.x += self.mirror.path_shift(&mirrored_bounds);
        }
        let (painted_bounds, painted_clip) = if let Some(scope) = self.present_scope {
            (
                scope
                    .map
                    .device_bounds(mirrored_bounds, self.scale_factor()),
                self.cover_bounds(scope.clip),
            )
        } else if self.mirror.enabled {
            (mirrored_bounds, self.mirror_mask().bounds)
        } else {
            (visible_bounds_snapped, content_mask.bounds)
        };
        if painted_bounds.intersect(&painted_clip).is_empty() {
            // Shifted replay needs the coverage of primitives this clip discarded.
            self.next_frame.scene.record_replay_bounds(painted_bounds);
            if self.mirror.enabled {
                self.record_mirror_surface(visible_bounds_snapped, mirrored_bounds);
            }
            return Ok(());
        }

        let image = RenderImageParams {
            image_id: data.id,
            frame_index,
        };
        let svg_limit = data
            .svg_display_size
            .map(|_| self.sprite_atlas.max_texture_dimension());
        let svg_size = data.svg.as_ref().map(|_| {
            let size = self
                .snap_bounds(image_bounds)
                .size
                .map(|side| DevicePixels(side.0 as i32));
            crate::ParsedSvg::paint_raster_size(
                size.map(|side| DevicePixels(side.0.max(1))),
                svg_limit.expect("vector images have a logical size"),
            )
        });
        let svg_tile = data.svg.as_ref().zip(svg_size).and_then(|(svg, size)| {
            let key = AtlasKey::SvgImage(data.id, size);
            self.sprite_atlas
                .get_or_insert_with(key, &mut || {
                    let (size, bytes) = svg.rasterize_for_paint(size)?;
                    Ok(Some((size, Cow::Owned(bytes))))
                })
                .log_err()
                .flatten()
        });
        let (tile, params) = if let Some(tile) = svg_tile {
            (tile, PaintedImageKey { image, svg_size })
        } else {
            let Some(tile) = self
                .sprite_atlas
                .get_or_insert_with(image.into(), &mut || {
                    Ok(Some(data.raster_for_atlas(frame_index, svg_limit)))
                })?
            else {
                return Ok(());
            };
            (
                tile,
                PaintedImageKey {
                    image,
                    svg_size: None,
                },
            )
        };
        if tile.bounds.is_empty() {
            return Ok(());
        }
        let frame_size = tile.bounds.size;
        let tile_bytes = (frame_size.width.0.max(0) as usize)
            .saturating_mul(frame_size.height.0.max(0) as usize)
            .saturating_mul(4);

        let frame_bytes = if frame_size.width.0 > 512 || frame_size.height.0 > 512 {
            self.sprite_atlas
                .texture_bytes(tile.texture_id)
                .max(tile_bytes)
        } else {
            tile_bytes
        };

        let painted =
            self.image_atlas_cache
                .record_painted(&data, params, tile.texture_id, frame_bytes);
        self.record_image_tile(painted);

        let sub_tile = if visible_bounds == image_bounds {
            tile
        } else {
            let x_offset_ratio =
                (visible_bounds.origin.x - image_bounds.origin.x) / image_bounds.size.width;
            let y_offset_ratio =
                (visible_bounds.origin.y - image_bounds.origin.y) / image_bounds.size.height;
            let width_ratio = visible_bounds.size.width / image_bounds.size.width;
            let height_ratio = visible_bounds.size.height / image_bounds.size.height;

            let tile_origin_x = tile.bounds.origin.x.0;
            let tile_origin_y = tile.bounds.origin.y.0;
            let tile_width = tile.bounds.size.width.0;
            let tile_height = tile.bounds.size.height.0;

            let sub_origin_x = tile_origin_x + (x_offset_ratio * tile_width as f32).round() as i32;
            let sub_origin_y = tile_origin_y + (y_offset_ratio * tile_height as f32).round() as i32;
            let sub_width = (width_ratio * tile_width as f32).round() as i32;
            let sub_height = (height_ratio * tile_height as f32).round() as i32;

            let max_x = tile_origin_x + tile_width;
            let max_y = tile_origin_y + tile_height;

            let clamped_origin_x = sub_origin_x.clamp(tile_origin_x, max_x - 1);
            let clamped_origin_y = sub_origin_y.clamp(tile_origin_y, max_y - 1);
            let clamped_width = sub_width.clamp(1, max_x - clamped_origin_x);
            let clamped_height = sub_height.clamp(1, max_y - clamped_origin_y);

            AtlasTile {
                bounds: Bounds {
                    origin: point(
                        DevicePixels(clamped_origin_x),
                        DevicePixels(clamped_origin_y),
                    ),
                    size: size(DevicePixels(clamped_width), DevicePixels(clamped_height)),
                },
                ..tile
            }
        };

        let corner_radii = corner_radii
            .scale(self.scale_factor())
            .clamp_radii_for_quad_size(visible_bounds_snapped.size);
        let opacity = self.element_opacity();

        self.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            grayscale: grayscale.into(),
            bounds: visible_bounds_snapped,
            content_mask,
            corner_radii,
            tile: sub_tile,
            opacity,
        });
        Ok(())
    }

    /// Paint a surface into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn paint_surface(
        &mut self,
        bounds: Bounds<Pixels>,
        image_buffer: CFRetained<CVPixelBuffer>,
    ) {
        use crate::PaintSurface;

        self.invalidator.debug_assert_paint();

        let bounds = self.snap_bounds(bounds);
        let content_mask = self.snapped_content_mask();
        self.insert_primitive(PaintSurface {
            order: 0,
            bounds,
            content_mask,
            image_buffer,
        });
    }

    /// Immediately removes every tile of an image from the sprite atlas.
    pub fn drop_image(&mut self, data: Arc<RenderImage>) -> Result<()> {
        if self
            .image_atlas_cache
            .drop_now(&data, self.sprite_atlas.as_ref())
        {
            self.image_atlas_epoch = self.image_atlas_epoch.wrapping_add(1);
            if self.needs_present.get().is_pending() && self.invalidator.not_drawing() {
                // Let the next frame request validate pending paint before retrying it.
                self.platform_window.schedule_frame();
            }
        }

        Ok(())
    }

    fn record_image_tile(&mut self, tile: PaintedImageTile) {
        self.frame_records.add_effect(PaintEffect::Image(tile));
        self.next_frame.painted_images.push(tile);
    }

    fn rendered_images_evicted(&self) -> bool {
        let frame = &self.rendered_frame;
        if frame.image_atlas_epoch.get() == self.image_atlas_epoch {
            return false;
        }
        if self
            .image_atlas_cache
            .has_evicted_tiles(&frame.painted_images)
        {
            return true;
        }
        frame.image_atlas_epoch.set(self.image_atlas_epoch);
        false
    }

    pub(crate) fn reap_dropped_images(&mut self) {
        self.image_atlas_cache.reap_dropped_images(
            self.sprite_atlas.as_ref(),
            &self.rendered_frame.painted_images,
            &self.next_frame.painted_images,
        );
    }

    #[cfg(test)]
    pub(crate) fn set_max_inactive_image_atlas_bytes(&mut self, max_bytes: usize) {
        self.image_atlas_cache.max_inactive_bytes = max_bytes;
    }

    #[cfg(test)]
    pub(crate) fn has_atlas_key(&self, key: &AtlasKey) -> bool {
        self.sprite_atlas.contains(key)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[expect(missing_docs)]
    pub fn has_image_frame_atlas_entry(
        &self,
        image_id: crate::ImageId,
        frame_index: usize,
    ) -> bool {
        let image = RenderImageParams {
            image_id,
            frame_index,
        };
        self.image_atlas_cache
            .contains_frame(image, self.sprite_atlas.as_ref())
    }

    /// Returns whether every frame of an image is present in the sprite atlas.
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_image_atlas_entry(&self, data: &RenderImage) -> bool {
        data.frame_count() > 0
            && (0..data.frame_count())
                .all(|frame_index| self.has_image_frame_atlas_entry(data.id, frame_index))
    }

    /// Add a node to the layout tree for the current frame. Takes the `Style` of the element for which
    /// layout is being requested, along with the layout ids of any children. This method is called during
    /// calls to the [`Element::request_layout`] trait method and enables any element to participate in layout.
    ///
    /// This method should only be called as part of the request_layout or prepaint phase of element drawing.
    #[must_use]
    pub fn request_layout(
        &mut self,
        style: Style,
        children: impl IntoIterator<Item = LayoutId>,
        cx: &mut App,
    ) -> LayoutId {
        self.invalidator.debug_assert_prepaint();

        cx.layout_id_buffer.clear();
        cx.layout_id_buffer.extend(children);
        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();

        let scope = self.element_id_stack.hash();
        self.layout_engine.as_mut().unwrap().request_layout(
            scope,
            &style,
            rem_size,
            scale_factor,
            &cx.layout_id_buffer,
        )
    }

    /// Add a node to the layout tree for the current frame. Instead of taking a `Style` and children,
    /// this variant takes a function that is invoked during layout so you can use arbitrary logic to
    /// determine the element's size.
    ///
    /// The given closure is invoked at layout time with the known dimensions and available space and
    /// returns a `Size`. It is invoked every frame; see [`Self::request_keyed_measured_layout`] to
    /// keep the measured sizes while what they depend on is unchanged.
    ///
    /// This method should only be called as part of the request_layout or prepaint phase of element drawing.
    pub fn request_measured_layout<F>(&mut self, style: Style, measure: F) -> LayoutId
    where
        F: Fn(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels>
            + 'static,
    {
        self.request_keyed_measure(
            &style,
            (),
            |_, _| false,
            move |_, known_dimensions, available_space, _, window, cx| LeafMeasurement {
                size: measure(known_dimensions, available_space, window, cx),
                first_baseline: None,
            },
        )
    }

    /// Like [`Self::request_measured_layout`], but `key` must describe everything the size depends
    /// on besides the known dimensions and available space: while it equals the key the element's
    /// node was last measured with, the sizes measured then can be used without calling `measure`
    /// again, and the node doesn't need to be laid out again.
    ///
    /// Do not pass a constant key such as `()` unless the measure function's result truly never
    /// changes for a given available space; use [`Self::request_measured_layout`] instead.
    ///
    /// This method should only be called as part of the request_layout or prepaint phase of element drawing.
    pub fn request_keyed_measured_layout<K, F>(
        &mut self,
        style: Style,
        key: K,
        measure: F,
    ) -> LayoutId
    where
        K: PartialEq + 'static,
        F: Fn(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels>
            + 'static,
    {
        self.request_keyed_measure(
            &style,
            key,
            |key, previous| key == previous,
            move |_, known_dimensions, available_space, _, window, cx| LeafMeasurement {
                size: measure(known_dimensions, available_space, window, cx),
                first_baseline: None,
            },
        )
    }

    /// Like [`Self::request_keyed_measured_layout`], but `reuse` decides whether a key measures
    /// the same as the previous one, and `measure` is given the key and whether this is
    /// the node's final measurement rather than a sizing probe, and can report the first
    /// baseline of the content along with its size.
    pub(crate) fn request_keyed_measure<K, F>(
        &mut self,
        style: &Style,
        key: K,
        reuse: fn(&mut K, &mut K) -> bool,
        measure: F,
    ) -> LayoutId
    where
        K: 'static,
        F: FnMut(
                &K,
                Size<Option<Pixels>>,
                Size<AvailableSpace>,
                bool,
                &mut Window,
                &mut App,
            ) -> LeafMeasurement
            + 'static,
    {
        self.invalidator.debug_assert_prepaint();

        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();
        let scope = self.element_id_stack.hash();
        self.layout_engine.as_mut().unwrap().request_keyed_measure(
            scope,
            style,
            rem_size,
            scale_factor,
            key,
            reuse,
            measure,
        )
    }

    /// Drops the layout nodes kept from earlier frames, so the next frame builds its
    /// layout tree from scratch.
    #[cfg(test)]
    pub(crate) fn clear_layout_cache(&mut self) {
        self.layout_engine.as_mut().unwrap().clear_layout_cache();
    }

    #[cfg(test)]
    pub(crate) fn layout_node_count(&self) -> usize {
        self.layout_engine.as_ref().unwrap().node_count()
    }

    /// Compute the layout for the given id within the given available space.
    /// This method is called for its side effect, typically by the framework prior to painting.
    /// After calling it, you can request the bounds of the given layout node id or any descendant.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn compute_layout(
        &mut self,
        layout_id: LayoutId,
        available_space: Size<AvailableSpace>,
        cx: &mut App,
    ) {
        self.invalidator.debug_assert_prepaint();

        let mut layout_engine = self.layout_engine.take().unwrap();
        layout_engine.compute_layout(layout_id, available_space, self, cx);
        self.layout_engine = Some(layout_engine);
    }

    pub(crate) fn constrain_anchored_layout(
        &mut self,
        id: LayoutId,
        children: &[LayoutId],
        maximum: Size<Pixels>,
        cx: &mut App,
    ) {
        #[cfg(test)]
        {
            self.anchored_remeasurements += 1;
        }
        let mut engine = self.layout_engine.take().unwrap();
        engine.constrain_overlay(id, children, maximum, self.scale_factor());
        engine.compute_layout(id, maximum.into(), self, cx);
        self.layout_engine = Some(engine);
    }

    /// Marks `layout_id` as the element being prepainted, so its resolved padding can be read.
    #[inline]
    pub(crate) fn with_prepaint_layout<R>(
        &mut self,
        layout_id: LayoutId,
        prepaint: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let parent = self.prepaint_layout_id.replace(layout_id);
        let result = prepaint(self);
        self.prepaint_layout_id = parent;
        result
    }

    pub(crate) fn element_padding(&mut self) -> Edges<Pixels> {
        let layout_id = self
            .prepaint_layout_id
            .expect("element padding requires prepaint");
        let scale_factor = self.scale_factor();
        self.layout_engine
            .as_mut()
            .unwrap()
            .snapped_padding(layout_id, scale_factor)
    }

    /// Obtain the bounds computed for the given LayoutId relative to the window. This method will usually be invoked by
    /// GPUI itself automatically in order to pass your element its `Bounds` automatically.
    ///
    /// This method should only be called as part of element drawing.
    pub fn layout_bounds(&mut self, layout_id: LayoutId) -> Bounds<Pixels> {
        self.invalidator.debug_assert_prepaint();

        let scale_factor = self.scale_factor();
        let mut bounds = self
            .layout_engine
            .as_mut()
            .unwrap()
            .layout_bounds(layout_id, scale_factor)
            .map(Into::into);
        let snapped_offset = self.pixel_snap_point(self.element_offset());
        bounds.origin += snapped_offset;
        bounds
    }

    /// Read the origin before layout and scroll offsets are individually snapped.
    pub(crate) fn raw_cache_origin(&self) -> Point<ScaledPixels> {
        let layout_id = self.prepaint_layout_id.expect("cached element prepaint");
        self.layout_engine
            .as_ref()
            .unwrap()
            .raw_layout_origin(layout_id)
            + self.element_offset().scale(self.scale_factor())
    }

    /// This method should be called during `prepaint`. You can use
    /// the returned [Hitbox] during `paint` or in an event handler
    /// to determine whether the inserted hitbox was the topmost.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn insert_hitbox(&mut self, bounds: Bounds<Pixels>, behavior: HitboxBehavior) -> Hitbox {
        self.invalidator.debug_assert_prepaint();

        let content_mask = self.content_mask();
        let id = self.next_hitbox_id;
        self.next_hitbox_id = self.next_hitbox_id.next();
        let hitbox = Hitbox {
            id,
            bounds,
            content_mask,
            behavior,
        };
        if self.modal_inert() {
            self.next_frame.pointer.inert_hitboxes.insert(id);
        }
        self.frame_records.record_hitbox(hitbox.clone());
        let pointer = &mut self.next_frame.pointer;
        pointer.hitboxes.push(hitbox.clone());
        if let Some(scope) = self.present_scope {
            let start = pointer.presented_raw_masks.len();
            if self.mirror.enabled {
                pointer.presented_raw_masks.extend(self.mirror.raw_masks());
            }
            let raw_masks = start..pointer.presented_raw_masks.len();
            pointer
                .presented_hitboxes
                .insert(id, PresentedHitbox { scope, raw_masks });
        }
        hitbox
    }

    /// Registers an existing hitbox as a control area of the platform window.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn insert_window_control_hitbox(&mut self, area: WindowControlArea, hitbox: Hitbox) {
        if self.modal_inert() {
            return;
        }
        self.invalidator.debug_assert_paint();
        let controls = &mut self.next_frame.pointer.window_control_hitboxes;
        self.frame_records
            .add_effect(PaintEffect::Control(area, hitbox.clone()));
        controls.push((area, hitbox));
    }

    #[inline]
    pub(crate) fn prepaint_dispatch_node<R>(
        &mut self,
        prepaint: impl FnOnce(&mut Self) -> R,
    ) -> (DispatchNodeId, R) {
        let node_id = self.next_frame.dispatch_tree.push_node();
        let result = prepaint(self);
        self.next_frame.dispatch_tree.pop_node();
        (node_id, result)
    }

    #[inline]
    pub(crate) fn paint_dispatch_node(
        &mut self,
        node_id: DispatchNodeId,
        paint: impl FnOnce(&mut Self),
    ) {
        self.next_frame.dispatch_tree.set_active_node(node_id);
        paint(self);
    }

    #[inline]
    pub(crate) fn prepaint_and_find_focus(
        &mut self,
        cx: &mut App,
        prepaint: impl FnOnce(&mut Self, &mut App),
    ) -> Option<FocusHandle> {
        let focus_assigned = self.next_frame.focus.is_some();
        prepaint(self, cx);
        if focus_assigned {
            return None;
        }
        cx.focus_handle_for_id(self.next_frame.focus?)
    }

    /// Sets the key context for the current element. This context will be used to translate
    /// keybindings into actions.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn set_key_context(&mut self, context: KeyContext) {
        self.invalidator.debug_assert_paint();
        self.next_frame.dispatch_tree.set_key_context(context);
    }

    /// Sets the focus handle for the current element. This handle will be used to manage focus state
    /// and keyboard event dispatch for the element.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn set_focus_handle(&mut self, focus_handle: &FocusHandle, _: &App) {
        self.invalidator.debug_assert_prepaint();
        if focus_handle.is_focused(self) && !self.modal_inert() {
            self.next_frame.focus = Some(focus_handle.id);
        }
        self.next_frame.dispatch_tree.set_focus_id(focus_handle.id);
    }

    /// Sets the view id for the current element, which will be used to manage view caching.
    ///
    /// This method should only be called as part of element prepaint. We plan on removing this
    /// method eventually when we solve some issues that require us to construct editor elements
    /// directly instead of always using editors via views.
    pub fn set_view_id(&mut self, view_id: EntityId) {
        self.invalidator.debug_assert_prepaint();
        self.next_frame.dispatch_tree.set_view_id(view_id);
    }

    /// Get the entity ID for the currently rendering view
    pub fn current_view(&self) -> EntityId {
        self.invalidator.debug_assert_paint_or_prepaint();
        self.rendered_entity_stack.last().copied().unwrap()
    }

    #[inline]
    pub(crate) fn with_rendered_view<R>(
        &mut self,
        id: EntityId,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.rendered_entity_stack.push(id);
        let result = f(self);
        self.rendered_entity_stack.pop();
        result
    }

    pub(crate) fn resolve_image_cache(
        &self,
        explicit: Option<&AnyImageCache>,
    ) -> Option<AnyImageCache> {
        explicit.or_else(|| self.image_cache_stack.last()).cloned()
    }

    /// Executes the provided function with the specified image cache.
    pub fn with_image_cache<F, R>(&mut self, image_cache: Option<AnyImageCache>, f: F) -> R
    where
        F: FnOnce(&mut Self) -> R,
    {
        if let Some(image_cache) = image_cache {
            self.image_cache_stack.push(image_cache);
            let result = f(self);
            self.image_cache_stack.pop();
            result
        } else {
            f(self)
        }
    }

    /// Sets an input handler, such as [`ElementInputHandler`][element_input_handler], which interfaces with the
    /// platform to receive textual input with proper integration with concerns such
    /// as IME interactions. This handler will be active for the upcoming frame until the following frame is
    /// rendered.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    ///
    /// [element_input_handler]: crate::ElementInputHandler
    pub fn handle_input(
        &mut self,
        focus_handle: &FocusHandle,
        input_handler: impl InputHandler,
        cx: &App,
    ) {
        if self.modal_inert() {
            return;
        }
        self.invalidator.debug_assert_paint();

        if focus_handle.is_focused(self) {
            let cx = self.to_async(cx);
            let mut handler =
                PlatformInputHandler::new(cx, Box::new(input_handler)).with_focus(focus_handle.id);
            handler.mirror_scope = self.mirror.scope;
            handler.present_map = self.present_scope.map(|scope| scope.map);
            let registration = self.frame_records.register_input(handler);
            self.next_frame.input_handlers.push(Some(registration));
        }
    }

    /// Notifies native text services that the focused component's text changed.
    ///
    /// Text components should call this after application-driven edits, in addition
    /// to notifying GPUI to redraw. Unfocused or unregistered components are ignored.
    pub fn notify_text_input_changed(&self, focus_handle: &FocusHandle) {
        if self.focused_text_input == Some(focus_handle.id) && focus_handle.is_focused(self) {
            self.platform_window
                .text_input_state_changed(TextInputStateChange::ContentChanged);
        }
    }

    /// Notifies native text services that the focused component's selection changed.
    ///
    /// Text components should call this after application-driven selection changes,
    /// in addition to notifying GPUI to redraw.
    pub fn notify_text_selection_changed(&self, focus_handle: &FocusHandle) {
        if self.focused_text_input == Some(focus_handle.id) && focus_handle.is_focused(self) {
            self.platform_window
                .text_input_state_changed(TextInputStateChange::SelectionChanged);
        }
    }

    /// Forwards the focused input handler's [`TextInputConfiguration`] to the
    /// platform window when it differs from the last forwarded value. With no
    /// input handler the default configuration applies, so a field's
    /// preferences don't outlive its focus.
    fn apply_text_input_configuration(&mut self, cx: &mut App) {
        let configuration = match self.platform_window.take_input_handler() {
            Some(mut input_handler) => {
                let configuration = input_handler.text_input_configuration(self, cx);
                self.platform_window.set_input_handler(input_handler);
                configuration
            }
            None => TextInputConfiguration::default(),
        };
        if self.last_text_input_configuration.as_ref() != Some(&configuration) {
            self.platform_window
                .set_text_input_configuration(configuration.clone());
            self.last_text_input_configuration = Some(configuration);
        }
    }

    pub(crate) fn push_group_hitbox(&mut self, name: SharedString, id: HitboxId, cx: &mut App) {
        let owner = self.frame_records.current();
        GroupHitboxes::push(name, GroupHitbox { id, owner }, cx);
    }

    pub(crate) fn on_hover(
        &mut self,
        hitbox: HitboxId,
        state: Option<Rc<RefCell<ElementHoverState>>>,
        cx: &App,
    ) {
        if self.modal_inert() {
            return;
        }
        let hovered = hitbox.is_hovered(self);
        let listener = HoverMouseListener {
            hitbox,
            view: self.current_view(),
            painted_hover: HoverMouseListener::paints_hover(hovered, self, cx),
            was_hovered: hovered,
            state,
        };
        self.register_pointer_listener(AnyMouseListener::Hover(listener));
    }

    pub(crate) fn on_group_hover(
        &mut self,
        name: SharedString,
        own_hitbox: Option<HitboxId>,
        state: Option<Rc<RefCell<ElementHoverState>>>,
        cx: &mut App,
    ) {
        if self.modal_inert() {
            return;
        }
        let mut listener = GroupHoverListener {
            group: GroupMouseBinding::new(name, cx),
            own_hitbox,
            view: self.current_view(),
            painted_hover: false,
            was_hovered: false,
            state,
        };
        let hovered = listener.is_hovered(self);
        listener.painted_hover = hovered;
        listener.was_hovered = hovered;
        self.register_pointer_listener(AnyMouseListener::GroupHover(listener));
    }

    pub(crate) fn on_active_mouse(
        &mut self,
        element: HitboxId,
        group: Option<SharedString>,
        state: Rc<RefCell<ElementClickedState>>,
        cx: &mut App,
    ) {
        if self.modal_inert() {
            return;
        }
        self.invalidator.debug_assert_paint();
        let listener = ActiveMouseListener {
            group: group.map(|name| GroupMouseBinding::new(name, cx)),
            element,
            view: self.current_view(),
            state,
        };
        self.register_pointer_listener(AnyMouseListener::Active(listener));
    }

    /// Register a mouse event listener on the window for the next frame. The type of event
    /// is determined by the first parameter of the given listener. When the next frame is rendered
    /// the listener will be cleared.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn on_mouse_event<Event: MouseEvent>(
        &mut self,
        listener: impl FnMut(&Event, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        self.register_mouse_event(listener, false);
    }

    // These handlers look up their hitbox by ID or use its live hover status.
    pub(crate) fn on_replayable_mouse_event<Event: MouseEvent>(
        &mut self,
        listener: impl FnMut(&Event, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        self.register_mouse_event(listener, true);
    }

    fn register_mouse_event<Event: MouseEvent>(
        &mut self,
        mut listener: impl FnMut(&Event, DispatchPhase, &mut Window, &mut App) + 'static,
        replayable: bool,
    ) {
        if self.modal_inert() {
            return;
        }
        self.invalidator.debug_assert_paint();
        self.register_pointer_listener(AnyMouseListener::Window {
            replayable,
            callback: Rc::new(RefCell::new(
                move |event: &dyn Any, phase, window: &mut Window, cx: &mut App| {
                    if let Some(event) = event.downcast_ref() {
                        listener(event, phase, window, cx);
                    }
                },
            )),
        });
    }

    pub(crate) fn rendered_hitbox_bounds(&self, id: HitboxId) -> Option<Bounds<Pixels>> {
        self.pointer_for_read()
            .hitboxes
            .iter()
            .find(|hitbox| hitbox.id == id)
            .map(|hitbox| hitbox.bounds)
    }

    pub(crate) fn on_element_mouse_event(
        &mut self,
        hitbox: &Hitbox,
        listener: Rc<ElementMouseListener>,
    ) {
        if self.modal_inert() {
            return;
        }
        self.invalidator.debug_assert_paint();
        self.register_pointer_listener(AnyMouseListener::Element {
            hitbox: hitbox.clone(),
            listener,
        });
    }

    fn register_pointer_listener(&mut self, listener: AnyMouseListener) {
        self.frame_records
            .add_effect(PaintEffect::Mouse(listener.clone()));
        let pointer = &mut self.next_frame.pointer;
        pointer.mirror_input.listeners.push(self.mirror.scope);
        if let Some(scope) = self.present_scope {
            pointer
                .present_listeners
                .insert(pointer.mouse_listeners.len(), scope.map);
        }
        pointer.mouse_listeners.push(listener);
    }

    /// Register a key event listener on this node for the next frame. The type of event
    /// is determined by the first parameter of the given listener. When the next frame is rendered
    /// the listener will be cleared.
    ///
    /// This is a fairly low-level method, so prefer using event handlers on elements unless you have
    /// a specific need to register a listener yourself.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn on_key_event<Event: KeyEvent>(
        &mut self,
        listener: impl Fn(&Event, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        self.invalidator.debug_assert_paint();

        self.next_frame.dispatch_tree.on_key_event(Rc::new(
            move |event: &dyn Any, phase, window: &mut Window, cx: &mut App| {
                if let Some(event) = event.downcast_ref::<Event>() {
                    listener(event, phase, window, cx)
                }
            },
        ));
    }

    /// Register a modifiers changed event listener on the window for the next frame.
    ///
    /// This is a fairly low-level method, so prefer using event handlers on elements unless you have
    /// a specific need to register a global listener.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn on_modifiers_changed(
        &mut self,
        listener: impl Fn(&ModifiersChangedEvent, &mut Window, &mut App) + 'static,
    ) {
        self.invalidator.debug_assert_paint();

        self.next_frame.dispatch_tree.on_modifiers_changed(Rc::new(
            move |event: &ModifiersChangedEvent, window: &mut Window, cx: &mut App| {
                listener(event, window, cx)
            },
        ));
    }

    fn reset_cursor_style(&self, cx: &mut App) {
        // Set the cursor only if we're the active window.
        if self.is_window_hovered() {
            // A drag can start before the next paint records its cursor in the frame.
            let style = cx
                .active_drag_cursor_style()
                .or_else(|| self.pointer_frame().cursor_style(self))
                .unwrap_or(CursorStyle::Arrow);
            cx.platform.set_cursor_style(style);
        }
    }

    /// Dispatch a given keystroke as though the user had typed it.
    /// You can create a keystroke with Keystroke::parse("").
    pub fn dispatch_keystroke(&mut self, keystroke: Keystroke, cx: &mut App) -> bool {
        let keystroke = keystroke.with_simulated_ime();
        let result = self.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
        if !result.propagate {
            return true;
        }

        if let Some(input) = keystroke.key_char
            && let Some(mut input_handler) = self.platform_window.take_input_handler()
        {
            input_handler.dispatch_input(&input, self, cx);
            self.platform_window.set_input_handler(input_handler);
            return true;
        }

        false
    }

    /// Return a key binding string for an action, to display in the UI. Uses the highest precedence
    /// binding for the action (last binding added to the keymap).
    pub fn keystroke_text_for(&self, action: &dyn Action, cx: &App) -> String {
        self.highest_precedence_binding_for_action(action)
            .map(|binding| {
                binding
                    .keystrokes()
                    .iter()
                    .map(|keystroke| keystroke.display(cx.platform_info().os).to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_else(|| action.name().to_string())
    }

    /// Maps logical bounds the platform positions against (an IME caret) to painted ones.
    #[cfg(test)]
    pub(crate) fn mirror_bounds_out(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        self.mirror_bounds_out_for_scope(bounds, None)
    }

    /// Maps a painted point for the receiver under it, or the captured receiver.
    pub(crate) fn mirror_point_in(&self, position: Point<Pixels>) -> Point<Pixels> {
        self.mirror_point_for_scope(position, self.mirror_owner(position))
    }

    /// Dispatch a mouse, keyboard, or touch event on the window.
    pub fn dispatch_event(&mut self, event: PlatformInput, cx: &mut App) -> DispatchEventResult {
        self.dispatch_event_with_timestamp(event, None, cx)
    }

    fn dispatch_event_with_timestamp(
        &mut self,
        event: PlatformInput,
        timestamp_ms: Option<u32>,
        cx: &mut App,
    ) -> DispatchEventResult {
        let timestamp_ms = match event {
            PlatformInput::Scroll(_) => timestamp_ms,
            _ => None,
        };
        let previous = mem::replace(&mut self.scroll_event_timestamp_ms, timestamp_ms);
        let result = self.dispatch_input(event, cx);
        self.scroll_event_timestamp_ms = previous;
        result
    }

    fn clear_pointer_hover(&mut self) -> bool {
        let left = self.pointer.leave();
        if left {
            self.mouse_hit_test = HitTest::default();
        }
        left
    }

    #[profiling::function]
    fn dispatch_input(&mut self, event: PlatformInput, cx: &mut App) -> DispatchEventResult {
        // The pointer leave a platform drag causes in its source window is not the drag leaving (FileDropEvent::Exited is).
        if let PlatformInput::MouseExited(exit) = &event
            && cx.platform_drag_restored_in(self.handle.window_id())
        {
            self.held_drag_exit = Some(exit.clone());
            return DispatchEventResult {
                propagate: true,
                ..Default::default()
            };
        }
        if matches!(event, PlatformInput::FileDrop(FileDropEvent::Exited))
            && let Some(exit) = self.held_drag_exit.take()
        {
            // Suspend a drag that is still restored here, or the leave would be held again.
            cx.hand_restored_drag_to_platform(self.handle.window_id());
            self.refresh();
            self.dispatch_event(
                PlatformInput::MouseExited(crate::MouseExitEvent {
                    modifiers: self.modifiers,
                    ..exit
                }),
                cx,
            );
        }
        #[cfg(feature = "profiler")]
        self.window_profiler.begin_input(event.kind_name());
        let update_count_before = self.invalidator.update_count();
        // Track input modality for focus-visible styling and hover suppression.
        // Hover is suppressed during keyboard modality so that keyboard navigation
        // doesn't show hover highlights on the item under the mouse cursor.
        let old_modality = self.last_input_modality;
        self.last_input_modality = match &event {
            PlatformInput::KeyDown(_) => InputModality::Keyboard,
            PlatformInput::MouseMove(_) | PlatformInput::MouseDown(_) => InputModality::Mouse,
            PlatformInput::Touch(_) => InputModality::Touch,
            _ => self.last_input_modality,
        };
        if self.last_input_modality != old_modality {
            self.refresh();
        }

        cx.propagate();
        // Handlers may set this to true by calling `prevent_default`.
        self.default_prevented = false;

        let window_id = self.handle.window_id();
        let is_file_drop = matches!(event, PlatformInput::FileDrop(_));
        let file_drop_admitted = match &event {
            PlatformInput::FileDrop(file_drop) => cx.admit_file_drop(file_drop, window_id),
            _ => true,
        };

        let mut pointer_left = false;
        let event = match event {
            // Track the mouse position with our own state, since accessing the platform
            // API for the mouse position can only occur on the main thread.
            PlatformInput::MouseMove(mouse_move) => {
                self.pointer.move_to(mouse_move.position);
                self.modifiers = mouse_move.modifiers;
                PlatformInput::MouseMove(mouse_move)
            }
            PlatformInput::MouseDown(mouse_down) => {
                self.pointer.move_to(mouse_down.position);
                self.modifiers = mouse_down.modifiers;
                PlatformInput::MouseDown(mouse_down)
            }
            PlatformInput::MouseUp(mouse_up) => {
                self.pointer.move_to(mouse_up.position);
                self.modifiers = mouse_up.modifiers;
                PlatformInput::MouseUp(mouse_up)
            }
            PlatformInput::MouseExited(mouse_exited) => {
                pointer_left = true;
                self.modifiers = mouse_exited.modifiers;
                PlatformInput::MouseExited(mouse_exited)
            }
            PlatformInput::ModifiersChanged(modifiers_changed) => {
                if self.capslock != modifiers_changed.capslock {
                    self.pending_modifier.reset(modifiers_changed.modifiers);
                }
                self.modifiers = modifiers_changed.modifiers;
                self.capslock = modifiers_changed.capslock;
                PlatformInput::ModifiersChanged(modifiers_changed)
            }
            PlatformInput::Scroll(scroll_wheel) => {
                self.pointer.move_to(scroll_wheel.position);
                self.modifiers = scroll_wheel.modifiers;
                PlatformInput::Scroll(scroll_wheel)
            }
            PlatformInput::Pinch(pinch) => {
                self.pointer.move_to(pinch.position);
                self.modifiers = pinch.modifiers;
                PlatformInput::Pinch(pinch)
            }
            // Mouse events would move, promote or drop the app's own drag in place of the platform's.
            PlatformInput::FileDrop(file_drop) if !file_drop_admitted => {
                PlatformInput::FileDrop(file_drop)
            }
            // Translate dragging and dropping of external files from the operating system
            // to internal drag and drop events.
            PlatformInput::FileDrop(file_drop) => match file_drop {
                FileDropEvent::Entered { position, paths }
                | FileDropEvent::OwnDragEntered { position, paths } => {
                    self.pointer.move_to(position);
                    if !cx.platform_drag_restored_in(window_id) {
                        let drag = AnyDrag {
                            value: Arc::new(paths.clone()),
                            view: cx.new(|_| paths).into(),
                            cursor_offset: self.mirror_point_in(position),
                            cursor_style: None,
                            external_payload_source: None,
                            external_at_start: false,
                        };
                        cx.begin_incoming_drag(drag, window_id);
                    }
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: self.own_drag_modifiers(cx),
                    })
                }
                FileDropEvent::Pending { position } => {
                    self.pointer.move_to(position);
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: self.own_drag_modifiers(cx),
                    })
                }
                FileDropEvent::Submit { position } => {
                    cx.activate(true);
                    self.pointer.move_to(position);
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: self.own_drag_modifiers(cx),
                        click_count: 1,
                    })
                }
                FileDropEvent::Exited => {
                    pointer_left = true;
                    if !cx.hand_restored_drag_to_platform(self.handle.window_id()) {
                        cx.end_incoming_drag(self.handle.window_id());
                    }
                    self.refresh();
                    PlatformInput::FileDrop(FileDropEvent::Exited)
                }
                FileDropEvent::Ended => {
                    self.held_drag_exit = None;
                    cx.end_platform_drag(self.handle.window_id());
                    self.refresh();
                    PlatformInput::FileDrop(FileDropEvent::Ended)
                }
            },
            PlatformInput::LongPress(long_press) => {
                self.pointer
                    .move_to(if long_press.phase == crate::TouchPhase::Started {
                        long_press.start_position
                    } else {
                        long_press.position
                    });
                if long_press.phase == crate::TouchPhase::Started {
                    self.long_press_capture = None;
                }
                PlatformInput::LongPress(long_press)
            }
            PlatformInput::TouchDrag(touch_drag) => {
                self.pointer.move_to(touch_drag.start_position);
                PlatformInput::TouchDrag(touch_drag)
            }
            PlatformInput::BackGesture(back) => {
                self.pointer.move_to(back.start_position);
                PlatformInput::BackGesture(back)
            }
            PlatformInput::MousePressure(_)
            | PlatformInput::Touch(_)
            | PlatformInput::KeyDown(_)
            | PlatformInput::KeyUp(_) => event,
        };

        self.pending_modifier.saw_other_input |= match &event {
            PlatformInput::MouseMove(event) => event.pressed_button.is_some(),
            PlatformInput::MouseDown(_)
            | PlatformInput::MouseUp(_)
            | PlatformInput::MousePressure(_)
            | PlatformInput::Scroll(_)
            | PlatformInput::Pinch(_)
            | PlatformInput::Touch(_)
            | PlatformInput::LongPress(_)
            | PlatformInput::TouchDrag(_)
            | PlatformInput::BackGesture(_)
            | PlatformInput::KeyDown(_) => true,
            PlatformInput::MouseExited(_)
            | PlatformInput::FileDrop(_)
            | PlatformInput::KeyUp(_)
            | PlatformInput::ModifiersChanged(_) => false,
        };

        let platform_drag_id = cx
            .active_drag_id()
            .filter(|_| is_file_drop && file_drop_admitted);
        let outer_platform_drag_id = mem::replace(&mut self.platform_drag_id, platform_drag_id);
        let mut file_drop_accepted = false;
        if let Some(any_mouse_event) = event.mouse_event() {
            file_drop_accepted = self.dispatch_mouse_event(any_mouse_event, cx) && is_file_drop;
        } else if let Some(any_key_event) = event.keyboard_event() {
            self.dispatch_key_event(any_key_event, cx);
        } else if let Some(touch_event) = event.touch_event() {
            self.dispatch_touch_event(touch_event, cx);
        }
        self.platform_drag_id = outer_platform_drag_id;
        // Exit listeners only run on hovered elements, so clear the hover after them.
        if pointer_left && self.clear_pointer_hover() {
            self.refresh();
        }
        if let PlatformInput::LongPress(long_press) = &event {
            match long_press.phase {
                crate::TouchPhase::Started if !self.default_prevented => {
                    self.long_press_capture = None;
                }
                crate::TouchPhase::Ended | crate::TouchPhase::Cancelled => {
                    self.long_press_capture = None;
                }
                crate::TouchPhase::Started | crate::TouchPhase::Moved => {}
            }
        }

        // Must run after the move is dispatched: the platform owns the gesture afterwards, so this
        // is the last chance for drag listeners to see the pointer leave and reset their state.
        // A move of the platform's own drag gives it nothing, also if a listener started a new drag.
        if !is_file_drop {
            self.promote_external_drag_to_platform(&event, cx);
        }

        let caused_invalidation = self.invalidator.update_count() > update_count_before;
        if caused_invalidation {
            self.input_rate_tracker
                .borrow_mut()
                .record_input(cx.background_executor().now());
        }
        #[cfg(feature = "profiler")]
        self.window_profiler.end_input(caused_invalidation);

        DispatchEventResult {
            propagate: cx.is_propagating(),
            default_prevented: self.default_prevented,
            file_drop_accepted,
        }
    }

    /// A synchronous platform refusal leaves the drag in-app; a later compositor cancel ends it as Cancelled.
    pub fn start_keyboard_external_drag(&mut self, cx: &mut App) -> bool {
        let drag_id = cx.active_drag_id();
        let Some(payload_source) = cx
            .active_drag
            .as_mut()
            .and_then(|drag| drag.external_payload_source.take())
        else {
            return false;
        };
        let Some(payload) = payload_source(self, cx) else {
            return false;
        };
        // The resolver had the App, so the drag it served may be gone or replaced; its payload serves no other drag.
        if cx.active_drag_id() != drag_id {
            return false;
        }
        let Some(drag) = cx.active_drag.as_mut() else {
            return false;
        };
        if !self.platform_window.start_keyboard_external_drag(&payload) {
            // Kept resolved, so a retry or a later pointer promotion can still go native.
            drag.external_payload_source = Some(Box::new(move |_, _| Some(payload)));
            return false;
        }
        cx.hand_active_drag_to_platform(self.handle.window_id(), payload.image().is_some());
        self.refresh();
        true
    }

    /// Ends this window's drag, in-app or native, as Escape must; this side does what FileDropEvent::Ended would.
    pub fn cancel_drag(&mut self, cx: &mut App) -> bool {
        self.held_drag_exit = None;
        let native = self.platform_window.cancel_external_drag();
        let owned = cx.end_platform_drag(self.handle.window_id());
        let local = cx.stop_active_drag(self);
        if native || owned {
            self.refresh();
        }
        native || owned || local
    }

    // The source keeps keyboard focus during its own platform drag, so its tracked modifiers stay true.
    fn own_drag_modifiers(&self, cx: &App) -> Modifiers {
        if cx.platform_drag_restored_in(self.handle.window_id()) {
            self.modifiers
        } else {
            Modifiers::default()
        }
    }

    fn promote_external_drag_to_platform(&mut self, event: &PlatformInput, cx: &mut App) {
        let PlatformInput::MouseMove(mouse_move) = event else {
            return;
        };
        if mouse_move.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let inside =
            Bounds::new(Point::default(), self.viewport_size).contains(&mouse_move.position);
        let at_start = cx
            .active_drag
            .as_ref()
            .is_some_and(|drag| drag.external_at_start);
        if inside && !at_start {
            return;
        }
        if !self.platform_window.can_start_external_drag() {
            return;
        }
        let drag_id = cx.active_drag_id();
        let Some(drag) = cx.active_drag.as_mut() else {
            return;
        };
        drag.external_at_start = false;
        let Some(payload_source) = drag.external_payload_source.take() else {
            return;
        };
        let Some(payload) = payload_source(self, cx) else {
            return;
        };
        // The resolver had the App, so the drag it served may be gone or replaced; its payload serves no other drag.
        if cx.active_drag_id() != drag_id {
            return;
        }
        let Some(drag) = cx.active_drag.as_mut() else {
            return;
        };
        let image = payload.image().is_some();
        if inside {
            if !self.platform_window.start_external_drag(&payload) {
                // Kept resolved, so leaving the window can still go native, as without at-start.
                drag.external_payload_source = Some(Box::new(move |_, _| Some(payload)));
                return;
            }
            cx.keep_active_drag_with_platform(self.handle.window_id(), image);
            self.refresh();
            return;
        }
        if self.platform_window.start_external_drag(&payload)
            && cx.hand_active_drag_to_platform(self.handle.window_id(), image)
        {
            self.refresh();
        }
    }

    /// Whether recognized touch pans may use the platform's predicted touch
    /// positions ([`TouchEvent::predicted_position`]) to compensate for input
    /// latency. Defaults to true.
    pub fn touch_prediction_enabled(&self) -> bool {
        self.touch_prediction_enabled
    }

    /// Sets whether recognized touch pans may use the platform's predicted
    /// touch positions. Disabling drops [`TouchEvent::predicted_position`]
    /// before gesture recognition, so pans track only raw touch positions.
    pub fn set_touch_prediction_enabled(&mut self, enabled: bool) {
        self.touch_prediction_enabled = enabled;
    }

    /// Runs the portable gesture recognizer over a raw touch event and
    /// dispatches whatever it resolves (scroll steps, synthesized taps)
    /// through the ordinary mouse-event path.
    fn dispatch_touch_event(&mut self, event: &TouchEvent, cx: &mut App) {
        let mut event = event.clone();
        if !self.touch_prediction_enabled {
            event.predicted_position = None;
        }
        let recognized_gestures = self.touch_gestures.handle_event(&event);
        if event.phase == crate::TouchPhase::Started
            && let Some(touch_drag) = self.touch_gestures.offer_touch_drag(event.id)
        {
            self.dispatch_recognized_touch_gesture(touch_drag, cx);
        }
        if event.phase == crate::TouchPhase::Started
            && self.touch_gestures.pending_long_press().is_some()
        {
            self.long_press_capture = None;
        }
        let mut tapped = false;
        for gesture in recognized_gestures {
            tapped |= matches!(gesture, RecognizedTouchGesture::Tap { .. });
            self.dispatch_recognized_touch_gesture(gesture, cx);
        }
        if event.phase == crate::TouchPhase::Started {
            self.schedule_long_press_timer(cx);
        } else if self.touch_gestures.pending_long_press().is_none() {
            self.long_press_timer.take();
        }
        // The platform's touch-release handler may inspect the input handler
        // as soon as this dispatch returns (the web platform decides virtual
        // keyboard visibility there, inside the user gesture). Input handlers
        // are registered during draw, so draw now to make them reflect any
        // focus change the tap just caused.
        if tapped && self.invalidator.is_dirty() {
            self.draw(cx);
        }
        if self.touch_gestures.has_momentum() {
            self.schedule_touch_momentum_tick();
        }
    }

    fn dispatch_recognized_touch_gesture(&mut self, gesture: RecognizedTouchGesture, cx: &mut App) {
        match gesture {
            RecognizedTouchGesture::Scroll(scroll_wheel) => {
                self.pointer.move_to(scroll_wheel.position);
                cx.propagate();
                self.dispatch_mouse_event(&scroll_wheel, cx);
            }
            RecognizedTouchGesture::Tap { down, up } => {
                self.pointer.move_to(up.position);
                cx.propagate();
                self.dispatch_mouse_event(&down, cx);
                cx.propagate();
                self.dispatch_mouse_event(&up, cx);
            }
            RecognizedTouchGesture::TouchDrag(touch_drag) => {
                self.pointer.move_to(touch_drag.start_position);
                cx.propagate();
                self.default_prevented = false;
                let started = touch_drag.phase == crate::TouchPhase::Started;
                self.dispatch_mouse_event(&touch_drag, cx);
                if started {
                    self.touch_gestures
                        .resolve_touch_drag(self.default_prevented);
                }
            }
            RecognizedTouchGesture::LongPress(long_press) => {
                self.pointer
                    .move_to(if long_press.phase == crate::TouchPhase::Started {
                        long_press.start_position
                    } else {
                        long_press.position
                    });
                cx.propagate();
                self.default_prevented = false;
                let started = long_press.phase == crate::TouchPhase::Started;
                let ended = matches!(
                    long_press.phase,
                    crate::TouchPhase::Ended | crate::TouchPhase::Cancelled
                );
                self.dispatch_mouse_event(&long_press, cx);
                if started {
                    let claimed = self.default_prevented;
                    self.touch_gestures.resolve_long_press(claimed);
                    if !claimed {
                        self.long_press_capture = None;
                    }
                }
                if ended {
                    self.long_press_capture = None;
                }
            }
        }
    }

    fn schedule_long_press_timer(&mut self, cx: &mut App) {
        self.long_press_timer.take();
        let Some((touch_id, duration)) = self.touch_gestures.pending_long_press() else {
            return;
        };
        self.long_press_timer = Some(self.spawn(cx, async move |cx| {
            cx.background_executor.timer(duration).await;
            cx.update(move |window, cx| {
                window.long_press_timer.take();
                if let Some(gesture) = window.touch_gestures.offer_long_press(touch_id) {
                    window.dispatch_recognized_touch_gesture(gesture, cx);
                }
            })
            .with_context(|| {
                format!(
                    "handling long-press timer for window {:?}",
                    cx.window_handle().window_id()
                )
            })
            .log_err();
        }));
    }

    fn schedule_touch_momentum_tick(&mut self) {
        self.on_next_frame(|window, cx| {
            if let Some(gesture) = window.touch_gestures.tick_momentum() {
                window.dispatch_recognized_touch_gesture(gesture, cx);
            }
            if window.touch_gestures.has_momentum() {
                window.schedule_touch_momentum_tick();
            }
        });
    }

    /// Takes the drag that the current mouse up released, unless a listener stopped, replaced or took it.
    pub(crate) fn take_released_drag(&mut self, cx: &mut App) -> Option<AnyDrag> {
        let drag = cx.take_active_drag(self.released_drag_id)?;
        self.released_drag_id = None;
        Some(drag)
    }

    fn pointer_frame(&self) -> &PointerFrame {
        if self.presented_pointer.uses_previous(&self.rendered_frame) {
            &self.presented_pointer.previous
        } else {
            &self.rendered_frame.pointer
        }
    }

    fn pointer_frame_mut(&mut self) -> &mut PointerFrame {
        if self.presented_pointer.uses_previous(&self.rendered_frame) {
            &mut self.presented_pointer.previous
        } else {
            &mut self.rendered_frame.pointer
        }
    }

    fn mouse_dispatch_for_read(&self) -> Option<&MouseDispatch> {
        self.mouse_dispatches
            .last()
            .filter(|_| self.invalidator.not_drawing())
    }

    fn dispatch_pointer<'a>(&'a self, dispatch: &'a MouseDispatch) -> &'a PointerFrame {
        if let Some(retired) = &dispatch.retired {
            retired
        } else if dispatch.frame_id == self.rendered_frame.frame_id {
            &self.rendered_frame.pointer
        } else {
            debug_assert_eq!(dispatch.frame_id, self.presented_pointer.frame_id);
            &self.presented_pointer.previous
        }
    }

    fn pointer_for_read(&self) -> &PointerFrame {
        if self.mirror.scope.is_some() {
            &self.next_frame.pointer
        } else if let Some(dispatch) = self.mouse_dispatch_for_read() {
            self.dispatch_pointer(dispatch)
        } else {
            self.pointer_frame()
        }
    }

    fn pointer_position_for_read(&self) -> Point<Pixels> {
        self.mouse_dispatch_for_read()
            .map_or(self.pointer.last_position(), |dispatch| dispatch.position)
    }

    fn pointer_hits_for_read(&self) -> &HitTest {
        self.mouse_dispatch_for_read()
            .map_or(&self.mouse_hit_test, |dispatch| &dispatch.hits)
    }

    fn active_pointer_capture(&self) -> Option<MirrorCapture> {
        if self.mirror.scope.is_some() {
            self.pointer_frame().capture.get()
        } else {
            self.pointer_for_read().capture.get()
        }
    }

    fn pointer_capture_for_read(&self) -> Option<MirrorCapture> {
        match self.next_frame.pointer_capture_request {
            Some(PointerCaptureRequest::Capture { hitbox, position }) => {
                Some(self.next_frame.pointer.capture_at(hitbox, position))
            }
            Some(PointerCaptureRequest::Release) => None,
            None => self.active_pointer_capture(),
        }
    }

    fn pointer_frame_id(&self) -> u64 {
        if self.presented_pointer.uses_previous(&self.rendered_frame) {
            self.presented_pointer.frame_id
        } else {
            self.rendered_frame.frame_id
        }
    }

    fn update_pointer_hit_test(&mut self) {
        self.mouse_hit_test = self
            .pointer
            .position()
            .map(|position| self.pointer_frame().hit_test(position))
            .unwrap_or_default();
    }

    /// Returns whether the event is a mouse up that released a drag.
    fn dispatch_mouse_event(&mut self, event: &dyn Any, cx: &mut App) -> bool {
        self.update_pointer_hit_test();

        #[cfg(any(feature = "inspector", debug_assertions))]
        if self.is_inspector_picking(cx) {
            self.reset_cursor_style(cx);
            self.handle_inspector_mouse_event(event, cx);
            // When inspector is picking, all other mouse handling is skipped.
            return false;
        }

        let frame_id = self.pointer_frame_id();
        self.mouse_dispatches.push(MouseDispatch {
            frame_id,
            position: self.pointer.last_position(),
            hits: self.mouse_hit_test.clone(),
            keyboard: self.last_input_was_keyboard(),
            scope: None,
            present: None,
            retired: None,
        });
        let mut mouse_listeners = mem::take(&mut self.pointer_frame_mut().mouse_listeners);
        let released_drag_id = cx.active_drag_id().filter(|_| event.is::<MouseUpEvent>());
        let outer_released_drag_id = mem::replace(&mut self.released_drag_id, released_drag_id);

        // Keep this event's geometry and listener scopes even if a callback draws again.
        // Capture runs back to front, then bubble runs front to back.
        let count = mouse_listeners.len();
        for (index, phase) in (0..count)
            .map(|index| (index, DispatchPhase::Capture))
            .chain((0..count).rev().map(|index| (index, DispatchPhase::Bubble)))
        {
            if !cx.is_propagating() {
                break;
            }
            let dispatch = self.mouse_dispatches.last().unwrap();
            let pointer = self.dispatch_pointer(dispatch);
            let scope = pointer.mirror_input.listeners.get(index).copied().flatten();
            let present = pointer.present_listeners.get(&index).copied();
            let dispatch = self.mouse_dispatches.last_mut().unwrap();
            dispatch.scope = scope;
            dispatch.present = present;
            mouse_listeners[index].dispatch(event, phase, self, cx);
        }

        self.mouse_dispatches.pop();
        if self.rendered_frame.frame_id == frame_id {
            self.rendered_frame.pointer.mouse_listeners = mouse_listeners;
        } else if self.presented_pointer.frame_id == frame_id {
            self.presented_pointer.previous.mouse_listeners = mouse_listeners;
        }

        // Redraw the window so that the active drag follows the mouse cursor, or goes away.
        if cx.active_drag_id().is_some()
            && (event.is::<MouseMoveEvent>() || event.is::<MouseUpEvent>())
        {
            self.refresh();
        }
        // Cancel the drag that this mouse up released, even if a draw has it out of its slot and
        // will put it back. A drag that a listener started stays.
        let released_drag = self.take_released_drag(cx).is_some()
            || (released_drag_id.is_some() && self.released_drag_id.is_none());
        self.released_drag_id = outer_released_drag_id;

        // A release here ends any platform drag restored here, even one the platform never took.
        if event.is::<MouseUpEvent>() {
            self.held_drag_exit = None;
            cx.forget_restored_platform_drag(self.handle.window_id());
        }

        if event.is::<MouseUpEvent>() {
            self.release_pointer();
        }

        // Runs after the listeners so that a drag they start takes effect in this event. Resolving
        // the cursor any earlier would briefly select whatever is under the pointer instead.
        self.reset_cursor_style(cx);
        released_drag
    }

    // If modifiers are not excessive (e.g. AltGr), and the input handler is accepting text input,
    // we prefer the text input over bindings.
    fn input_preference(&mut self, event: &dyn Any, cx: &mut App) -> InputPreference {
        let prefer_character_input = event
            .downcast_ref::<KeyDownEvent>()
            .is_some_and(|key_down_event| key_down_event.prefer_character_input);
        if !prefer_character_input {
            return InputPreference::KeyBindings;
        }
        let Some(mut input_handler) = self.platform_window.take_input_handler() else {
            return InputPreference::KeyBindings;
        };
        let accepts_text_input = input_handler.accepts_text_input(self, cx);
        self.platform_window.set_input_handler(input_handler);
        if accepts_text_input {
            InputPreference::CharacterInput
        } else {
            InputPreference::KeyBindings
        }
    }

    fn dispatch_key_event(&mut self, event: &dyn Any, cx: &mut App) {
        self.draw_if_dirty(cx);

        let node_id = self.focus_node_id_in_rendered_frame(self.focus);
        let dispatch_path = self.rendered_frame.dispatch_tree.dispatch_path(node_id);

        let mut keystroke: Option<Keystroke> = None;

        if let Some(event) = event.downcast_ref::<ModifiersChangedEvent>() {
            if !self.active.get() {
                self.pending_modifier.reset(event.modifiers);
            } else {
                if event.modifiers.number_of_modifiers() == 0
                    && self.pending_modifier.modifiers.number_of_modifiers() == 1
                    && !self.pending_modifier.saw_other_input
                {
                    let key = match self.pending_modifier.modifiers {
                        modifiers if modifiers.shift => Some("shift"),
                        modifiers if modifiers.control => Some("control"),
                        modifiers if modifiers.alt => Some("alt"),
                        modifiers if modifiers.platform => Some("platform"),
                        modifiers if modifiers.function => Some("function"),
                        _ => None,
                    };
                    if let Some(key) = key {
                        keystroke = Some(Keystroke {
                            key: key.to_string(),
                            key_char: None,
                            modifiers: Modifiers::default(),
                            is_keypad: false,
                            us_key: None,
                        });
                        if self.last_input_modality != InputModality::Keyboard {
                            self.last_input_modality = InputModality::Keyboard;
                            self.refresh();
                        }
                    }
                }

                if self.pending_modifier.modifiers.number_of_modifiers() == 0
                    && event.modifiers.number_of_modifiers() == 1
                {
                    self.pending_modifier.saw_other_input = false
                } else if event.modifiers.number_of_modifiers() > 1 {
                    self.pending_modifier.saw_other_input = true
                }
                self.pending_modifier.modifiers = event.modifiers;
            }
        } else if let Some(key_down_event) = event.downcast_ref::<KeyDownEvent>() {
            self.pending_modifier.saw_other_input = true;
            keystroke = Some(key_down_event.keystroke.clone());
            if key_down_event.keystroke.key_char.is_some()
                && CursorHideMode::hides_on_typing(cx.cursor_hide_mode)
            {
                cx.platform.hide_cursor_until_mouse_moves();
            }
        }

        let Some(keystroke) = keystroke else {
            self.finish_dispatch_key_event(
                event,
                None,
                InputPreference::KeyBindings,
                dispatch_path,
                self.context_stack(),
                cx,
            );
            return;
        };

        let input_preference = self.input_preference(event, cx);

        cx.propagate();
        cx.dispatch_keystroke_interceptors(
            &keystroke,
            input_preference,
            self.context_stack(),
            self,
        );
        if !cx.is_propagating() {
            self.finish_dispatch_key_event(
                event,
                Some(&keystroke),
                input_preference,
                dispatch_path,
                self.context_stack(),
                cx,
            );
            return;
        }

        let mut currently_pending = self.pending_input.take().unwrap_or_default();
        if currently_pending.focus.is_some() && currently_pending.focus != self.focus {
            currently_pending = PendingInput::default();
        }

        let match_result = self.rendered_frame.dispatch_tree.dispatch_key(
            currently_pending.keystrokes,
            keystroke.clone(),
            &dispatch_path,
        );

        if !match_result.to_replay.is_empty() {
            self.replay_pending_input(match_result.to_replay, cx);
            cx.propagate();
        }

        if !match_result.pending.is_empty() {
            let previous_timeout = currently_pending.timeout.take();
            currently_pending.keystrokes = match_result.pending;
            currently_pending.focus = self.focus;

            let text_input_requires_timeout = event
                .downcast_ref::<KeyDownEvent>()
                .filter(|key_down| key_down.keystroke.key_char.is_some())
                .and_then(|_| self.platform_window.take_input_handler())
                .map_or(false, |mut input_handler| {
                    let accepts = input_handler.accepts_text_input(self, cx);
                    self.platform_window.set_input_handler(input_handler);
                    accepts
                });

            let standalone_modifier = matches!(currently_pending.keystrokes.as_slice(), [keystroke] if keystroke.is_modifier_key());
            let needs_timeout = previous_timeout.is_some()
                || match_result.pending_has_binding
                || text_input_requires_timeout
                || standalone_modifier;
            currently_pending.timeout = if needs_timeout {
                match previous_timeout {
                    Some(mut timeout) if timeout.is_paused() => {
                        timeout.reset_duration(PENDING_INPUT_TIMEOUT);
                        Some(timeout)
                    }
                    previous_timeout => {
                        drop(previous_timeout);
                        Some(self.new_pending_input_timeout(PENDING_INPUT_TIMEOUT, cx))
                    }
                }
            } else {
                None
            };
            self.pending_input = Some(currently_pending);
            self.pending_input_changed(cx);
            cx.stop_propagation();
            return;
        }

        // Interceptors or replayed actions may have changed whether the input handler accepts text.
        let input_preference = self.input_preference(event, cx);
        if input_preference == InputPreference::KeyBindings {
            for binding in match_result.bindings {
                self.dispatch_action_on_node(node_id, binding.action.as_ref(), cx);
                if !cx.is_propagating() {
                    cx.dispatch_keystroke_observers(
                        &keystroke,
                        input_preference,
                        Some(binding.action.as_ref()),
                        match_result.context_stack,
                        self,
                    );
                    self.pending_input_changed(cx);
                    return;
                }
            }
        }

        self.finish_dispatch_key_event(
            event,
            Some(&keystroke),
            input_preference,
            dispatch_path,
            match_result.context_stack,
            cx,
        );
        self.pending_input_changed(cx);
    }

    fn new_pending_input_timeout(&self, duration: Duration, cx: &App) -> PendingInputTimeout {
        let (started_at, task) = self.start_pending_input_timeout(duration, cx);
        PendingInputTimeout {
            duration,
            remaining: duration,
            state: PendingInputTimeoutState::Running { started_at, task },
        }
    }

    fn start_pending_input_timeout(&self, remaining: Duration, cx: &App) -> (Instant, Task<()>) {
        let started_at = cx.background_executor().now();
        let task = self.spawn(cx, async move |cx| {
            cx.background_executor.timer(remaining).await;
            cx.update(move |window, cx| window.flush_pending_input(cx))
                .with_context(|| {
                    format!(
                        "handling pending input timeout for window {:?}",
                        cx.window_handle().window_id()
                    )
                })
                .log_err();
        });
        (started_at, task)
    }

    /// Ends a pending multi-key binding as its timeout does, dispatching what
    /// the keys pressed so far are bound to on their own.
    fn flush_pending_input(&mut self, cx: &mut App) {
        let Some(currently_pending) = self
            .pending_input
            .take()
            .filter(|pending| pending.focus == self.focus)
        else {
            return;
        };

        let node_id = self.focus_node_id_in_rendered_frame(self.focus);
        let dispatch_path = self.rendered_frame.dispatch_tree.dispatch_path(node_id);

        let to_replay = self
            .rendered_frame
            .dispatch_tree
            .flush_dispatch(currently_pending.keystrokes, &dispatch_path);

        self.pending_input_changed(cx);
        self.replay_pending_input(to_replay, cx)
    }

    fn finish_dispatch_key_event(
        &mut self,
        event: &dyn Any,
        recognized_keystroke: Option<&Keystroke>,
        input_preference: InputPreference,
        dispatch_path: SmallVec<[DispatchNodeId; 32]>,
        context_stack: Vec<KeyContext>,
        cx: &mut App,
    ) {
        self.dispatch_key_down_up_event(event, &dispatch_path, cx);
        if !cx.is_propagating() {
            return;
        }

        let modal = self
            .rendered_frame
            .dispatch_tree
            .node(self.focus_node_id_in_rendered_frame(self.focus))
            .modal_root
            .is_some();
        if modal
            && !self.default_prevented()
            && let Some(event) = event.downcast_ref::<KeyDownEvent>()
        {
            let key = &event.keystroke;
            let only_shift = key.modifiers.number_of_modifiers() == u8::from(key.modifiers.shift);
            if key.key == "tab" && only_shift {
                if let Some(handle) = self.tab_target(key.modifiers.shift) {
                    self.focus(&handle, cx);
                }
                self.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        self.dispatch_modifiers_changed_event(event, &dispatch_path, cx);
        if !cx.is_propagating() {
            return;
        }

        if let Some(keystroke) = recognized_keystroke {
            cx.dispatch_keystroke_observers(keystroke, input_preference, None, context_stack, self);
        }
    }

    pub(crate) fn pending_input_changed(&mut self, cx: &mut App) {
        self.pending_input_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    fn defer_pending_input_changed(&self, cx: &mut App) {
        // Avoid re-entrant entity updates by deferring observer notifications to the end of the
        // current effect cycle, and only for this window.
        let window_handle = self.handle;
        cx.defer(move |cx| {
            window_handle
                .update(cx, |_, window, cx| {
                    window.pending_input_changed(cx);
                })
                .ok();
        });
    }

    fn dispatch_key_down_up_event(
        &mut self,
        event: &dyn Any,
        dispatch_path: &SmallVec<[DispatchNodeId; 32]>,
        cx: &mut App,
    ) {
        // Capture phase
        for node_id in dispatch_path {
            let node = self.rendered_frame.dispatch_tree.node(*node_id);

            for key_listener in node.key_listeners.clone() {
                key_listener(event, DispatchPhase::Capture, self, cx);
                if !cx.is_propagating() {
                    return;
                }
            }
        }

        // Bubble phase
        for node_id in dispatch_path.iter().rev() {
            // Handle low level key events
            let node = self.rendered_frame.dispatch_tree.node(*node_id);
            for key_listener in node.key_listeners.clone() {
                key_listener(event, DispatchPhase::Bubble, self, cx);
                if !cx.is_propagating() {
                    return;
                }
            }
        }
    }

    fn dispatch_modifiers_changed_event(
        &mut self,
        event: &dyn Any,
        dispatch_path: &SmallVec<[DispatchNodeId; 32]>,
        cx: &mut App,
    ) {
        let Some(event) = event.downcast_ref::<ModifiersChangedEvent>() else {
            return;
        };
        for node_id in dispatch_path.iter().rev() {
            let node = self.rendered_frame.dispatch_tree.node(*node_id);
            for listener in node.modifiers_changed_listeners.clone() {
                listener(event, self, cx);
                if !cx.is_propagating() {
                    return;
                }
            }
        }
    }

    /// Determine whether a potential multi-stroke key binding is in progress on this window.
    pub fn has_pending_keystrokes(&self) -> bool {
        self.pending_input().is_some()
    }

    #[cfg(test)]
    pub(crate) fn pending_input_is_none(&self) -> bool {
        self.pending_input.is_none()
    }

    pub(crate) fn clear_pending_keystrokes(&mut self, cx: &mut App) {
        if self.pending_input.take().is_some() {
            self.defer_pending_input_changed(cx);
        }
    }

    /// Returns pending input that can still complete a multi-stroke key binding. Input left over
    /// from a previous focus can never complete one.
    pub fn pending_input(&self) -> Option<PendingInputStatus<'_>> {
        self.pending_input
            .as_ref()
            .filter(|pending_input| pending_input.focus == self.focus)
            .map(|pending_input| PendingInputStatus {
                keystrokes: pending_input.keystrokes.as_slice(),
                timeout: pending_input
                    .timeout
                    .as_ref()
                    .map(PendingInputTimeout::status),
            })
    }

    /// Pauses or resumes the current pending input timeout on behalf of `owner`.
    ///
    /// A paused timeout resumes automatically if `owner` is released. Returns whether the timeout
    /// state changed. A timeout paused by one owner cannot be resumed by another.
    pub fn set_pending_input_timeout_paused<T: 'static>(
        &mut self,
        owner: &Entity<T>,
        paused: bool,
        cx: &mut App,
    ) -> bool {
        let owner_id = owner.entity_id();
        if !paused {
            return self.resume_pending_input_timeout(owner_id, cx);
        }

        let timeout = self
            .pending_input
            .as_ref()
            .filter(|pending_input| pending_input.focus == self.focus)
            .and_then(|pending_input| pending_input.timeout.as_ref());
        let Some(timeout) = timeout else {
            return false;
        };
        if timeout.is_paused() {
            return false;
        }

        let release_subscription = self.observe_release(owner, cx, move |_, window, cx| {
            window.resume_pending_input_timeout(owner_id, cx);
        });
        let now = cx.background_executor().now();
        let changed = self
            .pending_input
            .as_mut()
            .filter(|pending_input| pending_input.focus == self.focus)
            .and_then(|pending_input| pending_input.timeout.as_mut())
            .is_some_and(|timeout| {
                timeout.pause(
                    PendingInputTimeoutPause {
                        owner_id,
                        _release_subscription: release_subscription,
                    },
                    now,
                )
            });

        if changed {
            self.defer_pending_input_changed(cx);
        }
        changed
    }

    fn resume_pending_input_timeout(&mut self, owner_id: EntityId, cx: &mut App) -> bool {
        let Some(remaining) = self
            .pending_input
            .as_ref()
            .and_then(|pending_input| pending_input.timeout.as_ref())
            .filter(|timeout| timeout.pause_owner_id() == Some(owner_id))
            .map(|timeout| timeout.remaining)
        else {
            return false;
        };

        let (started_at, task) = self.start_pending_input_timeout(remaining, cx);
        let changed = self
            .pending_input
            .as_mut()
            .and_then(|pending_input| pending_input.timeout.as_mut())
            .is_some_and(|timeout| timeout.resume(owner_id, started_at, task));

        if changed {
            self.defer_pending_input_changed(cx);
        }
        changed
    }

    /// Returns the currently pending input keystrokes that might result in a multi-stroke key binding.
    pub fn pending_input_keystrokes(&self) -> Option<&[Keystroke]> {
        self.pending_input()
            .map(|pending_input| pending_input.keystrokes())
    }

    fn replay_pending_input(&mut self, replays: SmallVec<[Replay; 1]>, cx: &mut App) {
        let node_id = self.focus_node_id_in_rendered_frame(self.focus);
        let dispatch_path = self.rendered_frame.dispatch_tree.dispatch_path(node_id);

        'replay: for replay in replays {
            let event = KeyDownEvent {
                keystroke: replay.keystroke.clone(),
                is_held: false,
                prefer_character_input: true,
            };

            cx.propagate();
            for binding in replay.bindings {
                self.dispatch_action_on_node(node_id, binding.action.as_ref(), cx);
                if !cx.is_propagating() {
                    cx.dispatch_keystroke_observers(
                        &replay.keystroke,
                        InputPreference::KeyBindings,
                        Some(binding.action.as_ref()),
                        Vec::default(),
                        self,
                    );
                    continue 'replay;
                }
            }

            self.dispatch_key_down_up_event(&event, &dispatch_path, cx);
            if !cx.is_propagating() {
                continue 'replay;
            }
            if let Some(input) = replay.keystroke.key_char.as_ref().cloned()
                && let Some(mut input_handler) = self.platform_window.take_input_handler()
            {
                input_handler.dispatch_input(&input, self, cx);
                self.platform_window.set_input_handler(input_handler)
            }
        }
    }

    fn focus_node_id_in_rendered_frame(&self, focus_id: Option<FocusId>) -> DispatchNodeId {
        focus_id
            .and_then(|focus_id| {
                self.rendered_frame
                    .dispatch_tree
                    .focusable_node_id(focus_id)
                    .filter(|id| !self.rendered_frame.dispatch_tree.node(*id).modal_inert)
            })
            .or_else(|| self.modal_key_fallback())
            .unwrap_or_else(|| self.rendered_frame.dispatch_tree.root_node_id())
    }

    /// Register the given handler to be invoked whenever the global of the given type
    /// is updated.
    pub fn observe_global<G: Global>(
        &mut self,
        cx: &mut App,
        f: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        let window_handle = self.handle;
        let (subscription, activate) = cx.global_observers.insert_pending(
            TypeId::of::<G>(),
            Box::new(move |cx| {
                window_handle
                    .update(cx, |_, window, cx| f(window, cx))
                    .is_ok()
            }),
        );
        cx.defer(move |_| activate());
        subscription
    }

    /// Focus the current window and bring it to the foreground at the platform level.
    pub fn activate_window(&self) {
        self.platform_window.activate();
    }

    /// Requests that the operating system draw attention to this window.
    pub fn request_attention(&self) {
        self.platform_window.request_attention();
    }

    /// Minimize the current window at the platform level.
    pub fn minimize_window(&self) {
        self.platform_window.minimize();
    }

    /// Toggle full screen status on the current window at the platform level.
    pub fn toggle_fullscreen(&self) {
        self.platform_window.toggle_fullscreen();
    }

    /// Toggle simple (borderless) fullscreen, where the window covers the entire
    /// screen including the menu bar and, on notched displays, the area around the
    /// notch. Unlike [`Window::toggle_fullscreen`], this does not move the window
    /// into its own Mission Control space. Only has an effect on macOS.
    #[cfg(target_os = "macos")]
    pub fn toggle_simple_fullscreen(&self) {
        self.platform_window.toggle_simple_fullscreen();
    }

    /// Updates the IME panel position suggestions for languages like japanese, chinese.
    pub fn invalidate_character_coordinates(&self) {
        self.on_next_frame(|window, cx| {
            if let Some(mut input_handler) = window.platform_window.take_input_handler() {
                if let Some(bounds) = input_handler.selected_bounds(window, cx) {
                    window.platform_window.update_ime_position(bounds);
                }
                window.platform_window.set_input_handler(input_handler);
            }
        });
    }

    /// Present a platform dialog.
    /// The provided message will be presented, along with buttons for each answer.
    /// When a button is clicked, the returned Receiver will receive the index of the clicked button.
    pub fn prompt<T>(
        &mut self,
        level: PromptLevel,
        message: &str,
        detail: Option<&str>,
        answers: &[T],
        cx: &mut App,
    ) -> oneshot::Receiver<usize>
    where
        T: Clone + Into<PromptButton>,
    {
        let prompt_builder = cx.prompt_builder.take();
        let Some(prompt_builder) = prompt_builder else {
            unreachable!("Re-entrant window prompting is not supported by GPUI");
        };

        let answers = answers
            .iter()
            .map(|answer| answer.clone().into())
            .collect::<Vec<_>>();

        let receiver = match &prompt_builder {
            PromptBuilder::Default => self
                .platform_window
                .prompt(level, message, detail, &answers)
                .unwrap_or_else(|| {
                    self.build_custom_prompt(&prompt_builder, level, message, detail, &answers, cx)
                }),
            PromptBuilder::Custom(_) => {
                self.build_custom_prompt(&prompt_builder, level, message, detail, &answers, cx)
            }
        };

        cx.prompt_builder = Some(prompt_builder);

        receiver
    }

    fn build_custom_prompt(
        &mut self,
        prompt_builder: &PromptBuilder,
        level: PromptLevel,
        message: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
        cx: &mut App,
    ) -> oneshot::Receiver<usize> {
        let (sender, receiver) = oneshot::channel();
        let handle = PromptHandle::new(sender);
        let handle = (prompt_builder)(level, message, detail, answers, handle, self, cx);
        self.prompt = Some(handle);
        receiver
    }

    /// Returns whether a prompt rendered by GPUI is currently active in this window.
    ///
    /// This is only true for prompts rendered in the window (see
    /// [`App::set_prompt_builder`]), not for platform-native prompt dialogs.
    pub fn has_active_prompt(&self) -> bool {
        self.prompt.is_some()
    }

    /// Returns the current context stack.
    pub fn context_stack(&self) -> Vec<KeyContext> {
        let node_id = self.focus_node_id_in_rendered_frame(self.focus);
        let dispatch_tree = &self.rendered_frame.dispatch_tree;
        dispatch_tree
            .dispatch_path(node_id)
            .iter()
            .filter_map(move |&node_id| dispatch_tree.node(node_id).context.clone())
            .collect()
    }

    /// Returns all available actions for the focused element.
    pub fn available_actions(&self, cx: &App) -> Vec<Box<dyn Action>> {
        let node_id = self.focus_node_id_in_rendered_frame(self.focus);
        let mut actions = self.rendered_frame.dispatch_tree.available_actions(node_id);
        cx.include_global_actions(&mut actions);
        actions
    }

    /// Returns key bindings that invoke an action on the currently focused element. Bindings are
    /// returned in the order they were added. For display, the last binding should take precedence.
    pub fn bindings_for_action(&self, action: &dyn Action) -> Vec<KeyBinding> {
        self.rendered_frame
            .dispatch_tree
            .bindings_for_action(action, &self.rendered_frame.dispatch_tree.context_stack)
    }

    /// Returns the highest precedence key binding that invokes an action on the currently focused
    /// element. This is more efficient than getting the last result of `bindings_for_action`.
    pub fn highest_precedence_binding_for_action(&self, action: &dyn Action) -> Option<KeyBinding> {
        self.rendered_frame
            .dispatch_tree
            .highest_precedence_binding_for_action(
                action,
                &self.rendered_frame.dispatch_tree.context_stack,
            )
    }

    /// Returns the key bindings for an action in a context.
    pub fn bindings_for_action_in_context(
        &self,
        action: &dyn Action,
        context: KeyContext,
    ) -> Vec<KeyBinding> {
        let dispatch_tree = &self.rendered_frame.dispatch_tree;
        dispatch_tree.bindings_for_action(action, &[context])
    }

    /// Returns the highest precedence key binding for an action in a context. This is more
    /// efficient than getting the last result of `bindings_for_action_in_context`.
    pub fn highest_precedence_binding_for_action_in_context(
        &self,
        action: &dyn Action,
        context: KeyContext,
    ) -> Option<KeyBinding> {
        let dispatch_tree = &self.rendered_frame.dispatch_tree;
        dispatch_tree.highest_precedence_binding_for_action(action, &[context])
    }

    /// Returns any bindings that would invoke an action on the given focus handle if it were
    /// focused. Bindings are returned in the order they were added. For display, the last binding
    /// should take precedence.
    pub fn bindings_for_action_in(
        &self,
        action: &dyn Action,
        focus_handle: &FocusHandle,
    ) -> Vec<KeyBinding> {
        let dispatch_tree = &self.rendered_frame.dispatch_tree;
        let Some(context_stack) = self.context_stack_for_focus_handle(focus_handle) else {
            return vec![];
        };
        dispatch_tree.bindings_for_action(action, &context_stack)
    }

    /// Returns the highest precedence key binding that would invoke an action on the given focus
    /// handle if it were focused. This is more efficient than getting the last result of
    /// `bindings_for_action_in`.
    pub fn highest_precedence_binding_for_action_in(
        &self,
        action: &dyn Action,
        focus_handle: &FocusHandle,
    ) -> Option<KeyBinding> {
        let dispatch_tree = &self.rendered_frame.dispatch_tree;
        let context_stack = self.context_stack_for_focus_handle(focus_handle)?;
        dispatch_tree.highest_precedence_binding_for_action(action, &context_stack)
    }

    /// Find the bindings that can follow the current input sequence for the current context stack.
    pub fn possible_bindings_for_input(&self, input: &[Keystroke]) -> Vec<KeyBinding> {
        self.rendered_frame
            .dispatch_tree
            .possible_next_bindings_for_input(input, &self.context_stack())
    }

    fn context_stack_for_focus_handle(
        &self,
        focus_handle: &FocusHandle,
    ) -> Option<Vec<KeyContext>> {
        let dispatch_tree = &self.rendered_frame.dispatch_tree;
        let node_id = dispatch_tree.focusable_node_id(focus_handle.id)?;
        let context_stack: Vec<_> = dispatch_tree
            .dispatch_path(node_id)
            .into_iter()
            .filter_map(|node_id| dispatch_tree.node(node_id).context.clone())
            .collect();
        Some(context_stack)
    }

    /// Returns a generic event listener that invokes the given listener with the view and context associated with the given view handle.
    pub fn listener_for<T: 'static, E>(
        &self,
        view: &Entity<T>,
        f: impl Fn(&mut T, &E, &mut Window, &mut Context<T>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let view = view.downgrade();
        move |e: &E, window: &mut Window, cx: &mut App| {
            view.update(cx, |view, cx| f(view, e, window, cx)).ok();
        }
    }

    /// Returns a generic handler that invokes the given handler with the view and context associated with the given view handle.
    pub fn handler_for<E: 'static, Callback: Fn(&mut E, &mut Window, &mut Context<E>) + 'static>(
        &self,
        entity: &Entity<E>,
        f: Callback,
    ) -> impl Fn(&mut Window, &mut App) + 'static {
        let entity = entity.downgrade();
        move |window: &mut Window, cx: &mut App| {
            entity.update(cx, |entity, cx| f(entity, window, cx)).ok();
        }
    }

    /// Register a callback that can interrupt the closing of the current window based the returned boolean.
    /// If the callback returns false, the window won't be closed.
    pub fn on_window_should_close(
        &self,
        cx: &App,
        f: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) {
        let mut cx = self.to_async(cx);
        self.platform_window.on_should_close(Box::new(move || {
            cx.update(|window, cx| f(window, cx)).unwrap_or(true)
        }))
    }

    /// Register an action listener on this node for the next frame. The type of action
    /// is determined by the first parameter of the given listener. When the next frame is rendered
    /// the listener will be cleared.
    ///
    /// This is a fairly low-level method, so prefer using action handlers on elements unless you have
    /// a specific need to register a listener yourself.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn on_action(
        &mut self,
        action_type: TypeId,
        listener: impl Fn(&dyn Any, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        self.invalidator.debug_assert_paint();

        self.next_frame
            .dispatch_tree
            .on_action(action_type, Rc::new(listener));
    }

    /// Register a capturing action listener on this node for the next frame if the condition is true.
    /// The type of action is determined by the first parameter of the given listener. When the next
    /// frame is rendered the listener will be cleared.
    ///
    /// This is a fairly low-level method, so prefer using action handlers on elements unless you have
    /// a specific need to register a listener yourself.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn on_action_when(
        &mut self,
        condition: bool,
        action_type: TypeId,
        listener: impl Fn(&dyn Any, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        self.invalidator.debug_assert_paint();

        if condition {
            self.next_frame
                .dispatch_tree
                .on_action(action_type, Rc::new(listener));
        }
    }

    /// Read information about the GPU backing this window.
    /// Currently returns None on Mac and Windows.
    pub fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.platform_window.gpu_specs()
    }

    /// Performs the platform's titlebar double-click action where supported.
    pub fn titlebar_double_click(&self) {
        self.platform_window
            .titlebar_double_click(self.is_resizable, self.is_minimizable);
    }

    /// Gets the window's title at the platform level.
    pub fn window_title(&self) -> String {
        self.platform_window.get_title()
    }

    /// Returns a list of all tabbed windows and their titles.
    /// This is macOS specific.
    #[cfg(target_os = "macos")]
    pub fn tabbed_windows(&self) -> Option<Vec<SystemWindowTab>> {
        self.platform_window.tabbed_windows()
    }

    /// Returns the tab bar visibility.
    /// This is macOS specific.
    #[cfg(target_os = "macos")]
    pub fn tab_bar_visible(&self) -> bool {
        self.platform_window.tab_bar_visible()
    }

    /// Merges all open windows into a single tabbed window.
    /// This is macOS specific.
    #[cfg(target_os = "macos")]
    pub fn merge_all_windows(&self) {
        self.platform_window.merge_all_windows()
    }

    /// Moves the tab to a new containing window.
    /// This is macOS specific.
    #[cfg(target_os = "macos")]
    pub fn move_tab_to_new_window(&self) {
        self.platform_window.move_tab_to_new_window()
    }

    /// Shows or hides the window tab overview.
    /// This is macOS specific.
    #[cfg(target_os = "macos")]
    pub fn toggle_window_tab_overview(&self) {
        self.platform_window.toggle_window_tab_overview()
    }

    /// Sets the tabbing identifier for the window.
    /// This is macOS specific.
    #[cfg(target_os = "macos")]
    pub fn set_tabbing_identifier(&self, tabbing_identifier: Option<String>) {
        self.platform_window
            .set_tabbing_identifier(tabbing_identifier)
    }

    /// Request the OS to play an alert sound. On some platforms this is associated
    /// with the window, for others it's just a simple global function call.
    pub fn play_system_bell(&self) {
        self.platform_window.play_system_bell()
    }

    /// Returns whether accessibility support is enabled for this window.
    ///
    /// This is false when the app was created with [`crate::Application::new_inaccessible`].
    /// Unlike [`Self::is_a11y_active`], this does not depend on whether assistive
    /// technology is currently connected, so it can be used to gate subscriptions
    /// that are only needed for accessibility.
    pub fn is_a11y_enabled(&self) -> bool {
        self.a11y.is_enabled()
    }

    /// Returns whether accessibility features are active for this frame,
    /// i.e. whether assistive technology (such as a screen reader) is
    /// connected and an accessibility tree is being built.
    ///
    /// Use this to skip computing data during rendering that is only
    /// observable through the accessibility tree. When accessibility is
    /// activated, a redraw is forced, so gated work is recomputed before the
    /// next tree update is sent to the platform.
    ///
    /// See the [accessibility guide](https://gpui.rs/docs/app/accessibility/) for an overview.
    pub fn is_a11y_active(&self) -> bool {
        self.a11y.is_active()
    }

    /// Maps logical element bounds to the window coordinates used to dispatch actions.
    pub(crate) fn painted_bounds(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let bounds = self.mirror.bounds(bounds);
        self.present_scope
            .map_or(bounds, |scope| scope.map.bounds(bounds))
    }

    /// Converts logical element bounds to AccessKit device-pixel bounds, applying the active mirror transform.
    pub(crate) fn a11y_rect(&self, bounds: Bounds<Pixels>) -> accesskit::Rect {
        let mut rect = crate::element::a11y_device_rect(bounds, self.scale_factor());
        if self.mirror.enabled {
            // Mirroring the rounded edges keeps them on the same device pixels as painted quads.
            let span = self
                .mirror
                .scaled_span(ScaledPixels(rect.x0 as f32)..ScaledPixels(rect.x1 as f32));
            rect.x0 = span.start.0 as f64;
            rect.x1 = span.end.0 as f64;
        }
        self.present_a11y_rect(rect)
    }

    /// Updates a previously recorded AccessKit node's bounds during paint if an active
    /// mirror unit (`with_unmirrored`) overrides the default frame reflection.
    pub(crate) fn update_a11y_bounds_for_mirror_unit(
        &mut self,
        id: accesskit::NodeId,
        bounds: Bounds<Pixels>,
    ) {
        if !self.mirror.in_unit() {
            return;
        }
        let rect = self.a11y_rect(bounds);
        self.record_a11y_paint(RecordedPaint::MirrorRect(id, rect));
    }

    /// Debug representation of the last frame's accessibility information.
    pub fn debug_a11y_tree_json(&self) -> Option<String> {
        self.a11y.debug_tree_json()
    }

    /// Register a listener for an accessibility action on a specific node.
    /// The listener will be called when a screen reader requests the given
    /// action on the node identified by `node_id`.
    ///
    /// See the [accessibility guide](https://gpui.rs/docs/app/accessibility/) for an overview.
    pub fn on_a11y_action(
        &mut self,
        node_id: accesskit::NodeId,
        action: accesskit::Action,
        listener: impl FnMut(Option<&accesskit::ActionData>, &mut Window, &mut App) + 'static,
    ) {
        if self.modal_inert() {
            return;
        }
        self.record_a11y_action(node_id, action, Rc::new(RefCell::new(listener)));
    }

    pub(crate) fn record_a11y_action(
        &mut self,
        id: accesskit::NodeId,
        action: accesskit::Action,
        listener: a11y::A11yActionListener,
    ) {
        self.record_a11y_paint(RecordedPaint::Action(id, action, listener));
    }

    pub(crate) fn record_a11y_painted_bounds(
        &mut self,
        id: accesskit::NodeId,
        bounds: Bounds<Pixels>,
    ) {
        self.record_a11y_paint(RecordedPaint::Bounds(id, self.painted_bounds(bounds)));
    }

    fn record_a11y_paint(&mut self, operation: RecordedPaint) {
        if self.a11y.is_active() {
            self.frame_records
                .add_effect(PaintEffect::A11y(operation.clone()));
        }
        self.a11y.apply_paint(operation);
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn handle_a11y_action(&mut self, request: accesskit::ActionRequest, cx: &mut App) {
        // Keep each slot in the frame so a synchronous draw can replay it.
        let listeners = self
            .a11y
            .listeners_for_action(request.target_node, request.action);
        if !listeners.is_empty() {
            for listener in listeners {
                if let Ok(mut listener) = listener.try_borrow_mut() {
                    listener(request.data.as_ref(), self, cx);
                }
            }
            return;
        }

        // Fall back to built-in action handling.
        match request.action {
            accesskit::Action::Click => {
                if let Some(bounds) = self.a11y.node_bounds.get(&request.target_node).copied() {
                    // `node_bounds` stores painted positions, matching what `dispatch_event` expects.
                    let center = bounds.center();
                    let mouse_down = PlatformInput::MouseDown(crate::MouseDownEvent {
                        button: MouseButton::Left,
                        position: center,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    });
                    let mouse_up = PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: center,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    });
                    self.dispatch_event(mouse_down, cx);
                    self.dispatch_event(mouse_up, cx);
                }
            }
            accesskit::Action::Focus => {
                if let Some(focus_id) = self.a11y.focus_ids.get(&request.target_node).copied()
                    && let Some(handle) = cx.focus_handle_for_id(focus_id)
                {
                    self.focus(&handle, cx);
                }
            }
            accesskit::Action::Blur => {
                self.blur(cx);
            }
            _ => {
                log::debug!(
                    "Unhandled a11y action: {:?} on {:?}",
                    request.action,
                    request.target_node
                );
            }
        }
    }

    /// Toggles the inspector mode on this window.
    #[cfg(any(feature = "inspector", debug_assertions))]
    pub fn toggle_inspector(&mut self, cx: &mut App) {
        self.inspector = match self.inspector {
            None => Some(cx.new(|_| Inspector::new())),
            Some(_) => {
                self.rendered_frame.next_inspector_instance_ids = FxHashMap::default();
                self.rendered_frame.inspector_hitboxes = FxHashMap::default();
                self.next_frame.next_inspector_instance_ids = FxHashMap::default();
                self.next_frame.inspector_hitboxes = FxHashMap::default();
                None
            }
        };
        self.refresh();
    }

    /// Returns true if the window is in inspector mode.
    pub fn is_inspector_picking(&self, _cx: &App) -> bool {
        #[cfg(any(feature = "inspector", debug_assertions))]
        {
            if let Some(inspector) = &self.inspector {
                return inspector.read(_cx).is_picking();
            }
        }
        false
    }

    /// Executes the provided function with mutable access to an inspector state.
    #[cfg(any(feature = "inspector", debug_assertions))]
    pub fn with_inspector_state<T: 'static, R>(
        &mut self,
        inspector_id: Option<&crate::InspectorElementId>,
        cx: &mut App,
        f: impl FnOnce(&mut Option<T>, &mut Self) -> R,
    ) -> Option<R> {
        let inspector_id = inspector_id?;
        let inspector = self.inspector.as_ref()?;
        if inspector.read(cx).active_element_id() != Some(inspector_id) {
            return None;
        }
        let inspector = inspector.clone();
        Some(inspector.update(cx, |inspector, _cx| {
            inspector.with_active_element_state(self, f)
        }))
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    pub(crate) fn inspector_enabled(&self) -> bool {
        self.inspector.is_some()
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    pub(crate) fn build_inspector_element_id(
        &mut self,
        path: crate::InspectorElementPath,
    ) -> crate::InspectorElementId {
        self.invalidator.debug_assert_paint_or_prepaint();
        let path = Rc::new(path);
        let next_instance_id = self
            .next_frame
            .next_inspector_instance_ids
            .entry(path.clone())
            .or_insert(0);
        let instance_id = *next_instance_id;
        *next_instance_id += 1;
        crate::InspectorElementId { path, instance_id }
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    fn prepaint_inspector(&mut self, inspector_width: Pixels, cx: &mut App) -> Option<AnyElement> {
        if let Some(inspector) = self.inspector.take() {
            let mut inspector_element = AnyView::from(inspector.clone()).into_any_element();
            inspector_element.prepaint_as_root(
                point(self.viewport_size.width - inspector_width, px(0.0)),
                size(inspector_width, self.viewport_size.height).into(),
                self,
                cx,
            );
            self.inspector = Some(inspector);
            Some(inspector_element)
        } else {
            None
        }
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    fn paint_inspector(&mut self, inspector_element: Option<AnyElement>, cx: &mut App) {
        if let Some(mut inspector_element) = inspector_element {
            inspector_element.paint(self, cx);
        };
    }

    /// Registers a hitbox that can be used for inspector picking mode, allowing users to select and
    /// inspect UI elements by clicking on them.
    #[cfg(any(feature = "inspector", debug_assertions))]
    pub fn insert_inspector_hitbox(
        &mut self,
        hitbox_id: HitboxId,
        inspector_id: Option<&crate::InspectorElementId>,
        cx: &App,
    ) {
        self.invalidator.debug_assert_paint_or_prepaint();
        if !self.is_inspector_picking(cx) {
            return;
        }
        if let Some(inspector_id) = inspector_id {
            self.next_frame
                .inspector_hitboxes
                .insert(hitbox_id, inspector_id.clone());
        }
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    fn paint_inspector_hitbox(&mut self, cx: &App) {
        if let Some(inspector) = self.inspector.as_ref() {
            let inspector = inspector.read(cx);
            if let Some((hitbox_id, _)) = self.hovered_inspector_hitbox(inspector, &self.next_frame)
                && let Some(hitbox) = self
                    .next_frame
                    .pointer
                    .hitboxes
                    .iter()
                    .find(|hitbox| hitbox.id == hitbox_id)
            {
                self.paint_quad(crate::fill(hitbox.bounds, crate::rgba(0x61afef4d)));
            }
        }
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    fn handle_inspector_mouse_event(&mut self, event: &dyn Any, cx: &mut App) {
        let Some(inspector) = self.inspector.clone() else {
            return;
        };
        if event.downcast_ref::<MouseMoveEvent>().is_some() {
            inspector.update(cx, |inspector, _cx| {
                if let Some((_, inspector_id)) =
                    self.hovered_inspector_hitbox(inspector, &self.rendered_frame)
                {
                    inspector.hover(inspector_id, self);
                }
            });
        } else if event.downcast_ref::<crate::MouseDownEvent>().is_some() {
            inspector.update(cx, |inspector, _cx| {
                if let Some((_, inspector_id)) =
                    self.hovered_inspector_hitbox(inspector, &self.rendered_frame)
                {
                    inspector.select(inspector_id, self);
                }
            });
        } else if let Some(event) = event.downcast_ref::<crate::ScrollEvent>() {
            // This should be kept in sync with SCROLL_LINES in x11 platform.
            const SCROLL_LINES: f32 = 3.0;
            const SCROLL_PIXELS_PER_LAYER: f32 = 36.0;
            let delta_y = event
                .delta
                .pixel_delta(
                    px(SCROLL_PIXELS_PER_LAYER / SCROLL_LINES),
                    size(px(SCROLL_PIXELS_PER_LAYER), px(SCROLL_PIXELS_PER_LAYER)),
                )
                .y;
            inspector.update(cx, |inspector, _cx| {
                if let Some(depth) = inspector.pick_depth.as_mut() {
                    *depth += f32::from(delta_y) / SCROLL_PIXELS_PER_LAYER;
                    let max_depth = self.mouse_hit_test.ids.len() as f32 - 0.5;
                    if *depth < 0.0 {
                        *depth = 0.0;
                    } else if *depth > max_depth {
                        *depth = max_depth;
                    }
                    if let Some((_, inspector_id)) =
                        self.hovered_inspector_hitbox(inspector, &self.rendered_frame)
                    {
                        inspector.set_active_element_id(inspector_id, self);
                    }
                }
            });
        }
    }

    #[cfg(any(feature = "inspector", debug_assertions))]
    fn hovered_inspector_hitbox(
        &self,
        inspector: &Inspector,
        frame: &Frame,
    ) -> Option<(HitboxId, crate::InspectorElementId)> {
        if let Some(pick_depth) = inspector.pick_depth {
            let depth = (pick_depth as i64).try_into().unwrap_or(0);
            let max_skipped = self.mouse_hit_test.ids.len().saturating_sub(1);
            let skip_count = (depth as usize).min(max_skipped);
            for hitbox_id in self.mouse_hit_test.ids.iter().skip(skip_count) {
                if let Some(inspector_id) = frame.inspector_hitboxes.get(hitbox_id) {
                    return Some((*hitbox_id, inspector_id.clone()));
                }
            }
        }
        None
    }

    /// For testing: set the current modifier keys state.
    /// This does not generate any events.
    #[cfg(any(test, feature = "test-support"))]
    #[deprecated(
        since = "0.4.0",
        note = "use `VisualTestContext::simulate_modifiers_change` to deliver a modifier event"
    )]
    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
    }

    /// Dispatches a mouse move directly, without changing platform cursor state.
    #[cfg(any(test, feature = "test-support"))]
    #[deprecated(
        since = "0.4.0",
        note = "use `dispatch_mouse_move` for direct dispatch or `VisualTestContext::simulate_mouse_move` for platform input"
    )]
    pub fn simulate_mouse_move(&mut self, position: Point<Pixels>, cx: &mut App) {
        self.dispatch_mouse_move(position, cx);
    }

    /// Dispatches mouse motion inside a window update to exercise hover and tooltip
    /// handlers without changing cursor visibility. For simulated platform input,
    /// use [`crate::VisualTestContext::simulate_mouse_move`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn dispatch_mouse_move(&mut self, position: Point<Pixels>, cx: &mut App) {
        let event = PlatformInput::MouseMove(MouseMoveEvent {
            position,
            modifiers: self.modifiers,
            pressed_button: None,
        });
        let _ = self.dispatch_event(event, cx);
    }

    #[inline(never)]
    fn take_element_state(
        &mut self,
        global_id: &GlobalElementId,
        state_type: TypeId,
    ) -> ((GlobalElementId, TypeId), Option<ElementStateBox>) {
        let key = (global_id.clone(), state_type);
        self.next_frame.accessed_element_states.push(key.clone());
        self.frame_records.touch_element_state(
            key.clone(),
            self.invalidator.inner.borrow().draw_phase == DrawPhase::Paint,
        );
        let state = self
            .next_frame
            .element_states
            .remove(&key)
            .or_else(|| self.rendered_frame.element_states.remove(&key));
        (key, state)
    }

    #[inline(never)]
    fn insert_element_state(
        &mut self,
        key: (GlobalElementId, TypeId),
        state: ElementStateBox,
    ) -> Option<ElementStateBox> {
        self.next_frame.element_states.insert(key, state)
    }

    #[inline(never)]
    fn observe_keyed_state<S: 'static>(state: &Entity<S>, current_view: EntityId, cx: &mut App) {
        cx.observe(state, move |_, cx| {
            cx.notify(current_view);
        })
        .detach();
    }
}

// #[derive(Clone, Copy, Eq, PartialEq, Hash)]
slotmap::new_key_type! {
    /// A unique identifier for a window.
    pub struct WindowId;
}

impl WindowId {
    /// Converts this window ID to a `u64`.
    pub fn as_u64(&self) -> u64 {
        self.0.as_ffi()
    }
}

impl From<u64> for WindowId {
    fn from(value: u64) -> Self {
        WindowId(slotmap::KeyData::from_ffi(value))
    }
}

/// A handle to a window with a specific root view type.
/// Note that this does not keep the window alive on its own.
#[derive(Deref, DerefMut)]
pub struct WindowHandle<V> {
    #[deref]
    #[deref_mut]
    pub(crate) any_handle: AnyWindowHandle,
    state_type: PhantomData<fn(V) -> V>,
}

impl<V> Debug for WindowHandle<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowHandle")
            .field("any_handle", &self.any_handle.id.as_u64())
            .finish()
    }
}

impl<V: 'static + Render> WindowHandle<V> {
    /// Creates a new handle from a window ID.
    /// This does not check if the root type of the window is `V`.
    pub fn new(id: WindowId) -> Self {
        WindowHandle {
            any_handle: AnyWindowHandle {
                id,
                state_type: TypeId::of::<V>(),
                root_entity_type_name: std::any::type_name::<V>(),
            },
            state_type: PhantomData,
        }
    }

    /// Compatibility alias for [`Self::entity`]. Prefer `entity` for new code.
    #[cfg(any(test, feature = "test-support"))]
    pub fn root<C>(&self, cx: &mut C) -> Result<Entity<V>>
    where
        C: AppContext,
    {
        self.entity(cx)
    }

    /// Updates the root view of this window.
    ///
    /// This will fail if the window has been closed or if the root view's type does not match
    #[track_caller]
    pub fn update<C, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> Result<R>
    where
        C: AppContext,
    {
        cx.update_window(self.any_handle, |root_view, window, cx| {
            let view = root_view
                .downcast::<V>()
                .map_err(|_| anyhow!("the type of the window's root view has changed"))?;

            Ok(view.update(cx, |view, cx| update(view, window, cx)))
        })?
    }

    /// Borrows the window's root view without starting an update.
    ///
    /// Returns an error if the window is closed, is already being updated,
    /// or does not have a root view of type `V`.
    pub fn read<'a>(&self, cx: &'a App) -> Result<&'a V> {
        Ok(cx.window_root(self)?.read(cx))
    }

    /// Reads the window's root view with a callback, without starting an update.
    ///
    /// Returns an error if the window is closed, is already being updated,
    /// or does not have a root view of type `V`.
    pub fn read_with<C, R>(&self, cx: &C, read_with: impl FnOnce(&V, &App) -> R) -> Result<R>
    where
        C: AppContext,
    {
        cx.read_window(self, |root_view, cx| read_with(root_view.read(cx), cx))
    }

    /// Gets the window's root entity without starting an update.
    ///
    /// Returns an error if the window is closed, is already being updated,
    /// or does not have a root view of type `V`.
    pub fn entity<C>(&self, cx: &C) -> Result<Entity<V>>
    where
        C: AppContext,
    {
        cx.read_window(self, |root_view, _cx| root_view)
    }

    /// Check if this window is 'active'.
    ///
    /// Will return `None` if the window is closed or currently
    /// borrowed.
    pub fn is_active(&self, cx: &mut App) -> Option<bool> {
        cx.update_window(self.any_handle, |_, window, _| window.is_window_active())
            .ok()
    }
}

impl<V> Copy for WindowHandle<V> {}

impl<V> Clone for WindowHandle<V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> PartialEq for WindowHandle<V> {
    fn eq(&self, other: &Self) -> bool {
        self.any_handle == other.any_handle
    }
}

impl<V> Eq for WindowHandle<V> {}

impl<V> Hash for WindowHandle<V> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.any_handle.hash(state);
    }
}

impl<V: 'static> From<WindowHandle<V>> for AnyWindowHandle {
    fn from(val: WindowHandle<V>) -> Self {
        val.any_handle
    }
}

/// A handle to a window with any root view type, which can be downcast to a window with a specific root view type.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct AnyWindowHandle {
    pub(crate) id: WindowId,
    state_type: TypeId,
    root_entity_type_name: &'static str,
}

impl AnyWindowHandle {
    /// Creates a view in this window. Panics if the window is unavailable.
    #[cfg(any(test, feature = "test-support"))]
    #[track_caller]
    pub fn build_entity<V: Render + 'static>(
        &self,
        cx: &mut impl AppContext,
        build_view: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> Entity<V> {
        self.update(cx, |_, window, cx| cx.new(|cx| build_view(window, cx)))
            .expect("failed to build entity in test window")
    }

    /// Get the ID of this window.
    pub fn window_id(&self) -> WindowId {
        self.id
    }

    /// Returns the name of the window's declared root entity type.
    pub fn root_entity_type_name(&self) -> &'static str {
        self.root_entity_type_name
    }

    /// Attempt to convert this handle to a window handle with a specific root view type.
    /// If the types do not match, this will return `None`.
    pub fn downcast<T: 'static>(&self) -> Option<WindowHandle<T>> {
        if TypeId::of::<T>() == self.state_type {
            Some(WindowHandle {
                any_handle: *self,
                state_type: PhantomData,
            })
        } else {
            None
        }
    }

    /// Updates the state of the root view of this window.
    ///
    /// This will fail if the window has been closed.
    #[track_caller]
    pub fn update<C, R>(
        self,
        cx: &mut C,
        update: impl FnOnce(AnyView, &mut Window, &mut App) -> R,
    ) -> Result<R>
    where
        C: AppContext,
    {
        cx.update_window(self, update)
    }

    /// Read the state of the root view of this window.
    ///
    /// This will fail if the window has been closed.
    pub fn read<T, C, R>(self, cx: &C, read: impl FnOnce(Entity<T>, &App) -> R) -> Result<R>
    where
        C: AppContext,
        T: 'static,
    {
        let view = self
            .downcast::<T>()
            .context("the type of the window's root view has changed")?;

        cx.read_window(&view, read)
    }
}

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, HandleError> {
        self.platform_window.window_handle()
    }
}

impl HasDisplayHandle for Window {
    fn display_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::DisplayHandle<'_>, HandleError> {
        self.platform_window.display_handle()
    }
}

/// An identifier for an [`Element`].
///
/// Can be constructed with a string, a number, or both, as well
/// as other internal representations.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ElementId {
    /// The ID of a View element
    View(EntityId),
    /// An integer ID.
    Integer(u64),
    /// A string based ID.
    Name(SharedString),
    /// A UUID.
    Uuid(Uuid),
    /// An ID that's equated with a focus handle.
    FocusHandle(FocusId),
    /// A combination of a name and an integer.
    NamedInteger(SharedString, u64),
    /// A path.
    Path(Arc<std::path::Path>),
    /// A code location.
    CodeLocation(core::panic::Location<'static>),
    /// A labeled child of an element.
    NamedChild(Arc<ElementId>, SharedString),
    /// A byte array ID (used for text-anchors)
    OpaqueId([u8; 20]),
}

impl ElementId {
    /// Constructs an `ElementId::NamedInteger` from a name and `usize`.
    pub fn named_usize(name: impl Into<SharedString>, integer: usize) -> ElementId {
        Self::NamedInteger(name.into(), integer as u64)
    }
}

impl Display for ElementId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ElementId::View(entity_id) => write!(f, "view-{}", entity_id)?,
            ElementId::Integer(ix) => write!(f, "{}", ix)?,
            ElementId::Name(name) => write!(f, "{}", name)?,
            ElementId::FocusHandle(_) => write!(f, "FocusHandle")?,
            ElementId::NamedInteger(s, i) => write!(f, "{}-{}", s, i)?,
            ElementId::Uuid(uuid) => write!(f, "{}", uuid)?,
            ElementId::Path(path) => write!(f, "{}", path.display())?,
            ElementId::CodeLocation(location) => write!(f, "{}", location)?,
            ElementId::NamedChild(id, name) => write!(f, "{}-{}", id, name)?,
            ElementId::OpaqueId(opaque_id) => write!(f, "{:x?}", opaque_id)?,
        }

        Ok(())
    }
}

impl TryInto<SharedString> for ElementId {
    type Error = anyhow::Error;

    fn try_into(self) -> anyhow::Result<SharedString> {
        if let ElementId::Name(name) = self {
            Ok(name)
        } else {
            anyhow::bail!("element id is not string")
        }
    }
}

impl From<u64> for ElementId {
    fn from(id: u64) -> Self {
        ElementId::Integer(id)
    }
}

impl From<usize> for ElementId {
    fn from(id: usize) -> Self {
        ElementId::Integer(id as u64)
    }
}

impl From<i32> for ElementId {
    fn from(id: i32) -> Self {
        Self::Integer(id as u64)
    }
}

impl From<SharedString> for ElementId {
    fn from(name: SharedString) -> Self {
        ElementId::Name(name)
    }
}

impl From<String> for ElementId {
    fn from(name: String) -> Self {
        ElementId::Name(name.into())
    }
}

impl From<Arc<str>> for ElementId {
    fn from(name: Arc<str>) -> Self {
        ElementId::Name(name.into())
    }
}

impl From<Arc<std::path::Path>> for ElementId {
    fn from(path: Arc<std::path::Path>) -> Self {
        ElementId::Path(path)
    }
}

impl From<&'static str> for ElementId {
    fn from(name: &'static str) -> Self {
        ElementId::Name(SharedString::new_static(name))
    }
}

impl<'a> From<&'a FocusHandle> for ElementId {
    fn from(handle: &'a FocusHandle) -> Self {
        ElementId::FocusHandle(handle.id)
    }
}

impl From<(&'static str, EntityId)> for ElementId {
    fn from((name, id): (&'static str, EntityId)) -> Self {
        ElementId::NamedInteger(SharedString::new_static(name), id.as_u64())
    }
}

impl From<(&'static str, usize)> for ElementId {
    fn from((name, id): (&'static str, usize)) -> Self {
        ElementId::NamedInteger(SharedString::new_static(name), id as u64)
    }
}

impl From<(SharedString, usize)> for ElementId {
    fn from((name, id): (SharedString, usize)) -> Self {
        ElementId::NamedInteger(name, id as u64)
    }
}

impl From<(&'static str, u64)> for ElementId {
    fn from((name, id): (&'static str, u64)) -> Self {
        ElementId::NamedInteger(SharedString::new_static(name), id)
    }
}

impl From<Uuid> for ElementId {
    fn from(value: Uuid) -> Self {
        Self::Uuid(value)
    }
}

impl From<(&'static str, u32)> for ElementId {
    fn from((name, id): (&'static str, u32)) -> Self {
        ElementId::NamedInteger(SharedString::new_static(name), u64::from(id))
    }
}

impl<T: Into<SharedString>> From<(ElementId, T)> for ElementId {
    fn from((id, name): (ElementId, T)) -> Self {
        ElementId::NamedChild(Arc::new(id), name.into())
    }
}

impl From<&'static core::panic::Location<'static>> for ElementId {
    fn from(location: &'static core::panic::Location<'static>) -> Self {
        ElementId::CodeLocation(*location)
    }
}

impl From<[u8; 20]> for ElementId {
    fn from(opaque_id: [u8; 20]) -> Self {
        ElementId::OpaqueId(opaque_id)
    }
}

/// A rectangle to be rendered in the window at the given position and size.
/// Passed as an argument [`Window::paint_quad`].
#[derive(Clone)]
pub struct PaintQuad {
    /// The bounds of the quad within the window.
    pub bounds: Bounds<Pixels>,
    /// The radii of the quad's corners.
    pub corner_radii: Corners<Pixels>,
    /// The background color of the quad.
    pub background: Background,
    /// The widths of the quad's borders.
    pub border_widths: Edges<Pixels>,
    /// The color of the quad's borders.
    pub border_color: Hsla,
    /// The style of the quad's borders.
    pub border_style: BorderStyle,
}

impl PaintQuad {
    /// Sets the corner radii of the quad.
    pub fn corner_radii(self, corner_radii: impl Into<Corners<Pixels>>) -> Self {
        PaintQuad {
            corner_radii: corner_radii.into(),
            ..self
        }
    }

    /// Sets the border widths of the quad.
    pub fn border_widths(self, border_widths: impl Into<Edges<Pixels>>) -> Self {
        PaintQuad {
            border_widths: border_widths.into(),
            ..self
        }
    }

    /// Sets the border color of the quad.
    pub fn border_color(self, border_color: impl Into<Hsla>) -> Self {
        PaintQuad {
            border_color: border_color.into(),
            ..self
        }
    }

    /// Sets the background color of the quad.
    pub fn background(self, background: impl Into<Background>) -> Self {
        PaintQuad {
            background: background.into(),
            ..self
        }
    }
}

/// Creates a quad with the given parameters.
pub fn quad(
    bounds: Bounds<Pixels>,
    corner_radii: impl Into<Corners<Pixels>>,
    background: impl Into<Background>,
    border_widths: impl Into<Edges<Pixels>>,
    border_color: impl Into<Hsla>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds,
        corner_radii: corner_radii.into(),
        background: background.into(),
        border_widths: border_widths.into(),
        border_color: border_color.into(),
        border_style,
    }
}

/// Creates a filled quad with the given bounds and background color.
pub fn fill(bounds: impl Into<Bounds<Pixels>>, background: impl Into<Background>) -> PaintQuad {
    PaintQuad {
        bounds: bounds.into(),
        corner_radii: (0.).into(),
        background: background.into(),
        border_widths: (0.).into(),
        border_color: transparent_black(),
        border_style: BorderStyle::default(),
    }
}

/// Creates a rectangle outline with the given bounds, border color, and a 1px border width
pub fn outline(
    bounds: impl Into<Bounds<Pixels>>,
    border_color: impl Into<Hsla>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds: bounds.into(),
        corner_radii: (0.).into(),
        background: transparent_black().into(),
        border_widths: (1.).into(),
        border_color: border_color.into(),
        border_style,
    }
}

#[inline(never)]
fn with_element_arena_erased(callback: &mut dyn FnMut(&mut Arena)) -> Result<(), AccessError> {
    if let Some(arena_pointer) = CURRENT_ELEMENT_ARENA.try_with(Cell::get)? {
        // SAFETY: The pointer is valid for the duration of the draw operation
        // that set it, and we're being called during that same draw.
        let arena_cell = unsafe { &*arena_pointer };
        callback(&mut arena_cell.borrow_mut());
        Ok(())
    } else {
        ELEMENT_ARENA.try_with(|arena| callback(&mut arena.borrow_mut()))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // Subscription handles can outlive the window and retain the subscriber set. Clear its callbacks so their captured content records cannot outlive it.
        self.frame_feedback_observers
            .remove()
            .into_iter()
            .for_each(drop);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        borrow::Cow,
        cell::{Cell, RefCell},
        path::PathBuf,
        rc::Rc,
        sync::Arc,
        time::Duration,
    };

    use crate::executor::TaskExt as _;
    use crate::{
        AnyWindowHandle, App, AppContext as _, AtlasKey, BackGestureEvent, BackGesturePhase,
        Bounds, Capslock, ContentMask, Context, Corners, CursorStyle, DevicePixels, DispatchPhase,
        DragMoveEvent, Empty, Entity, ExternalDragPayload, ExternalPaths, FileDragPaths,
        FileDropEvent, FocusHandle, FontId, GlyphId, InputEvent as _, InteractiveElement as _,
        IntoElement, KeyDownEvent, Keystroke, LongPressEvent, Modifiers, ModifiersChangedEvent,
        MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
        PlatformAtlas as _, PlatformInput, Point, Render, RenderGlyphParams, RenderImage,
        RenderSvgParams, RequestFrameOptions, ScaledPixels, SharedString,
        StatefulInteractiveElement as _, Styled, TestAppContext, ThermalState, TouchDragEvent,
        TouchEvent, TouchId, TouchPhase, Underline, UnderlineStyle, Window, WindowAppearance,
        WindowBounds, WindowOptions, canvas, div, hsla, point, prelude::FluentBuilder as _, px,
        size,
    };

    struct DeferredOverlayProbe {
        focus: FocusHandle,
        paints: Rc<RefCell<Vec<&'static str>>>,
    }

    impl crate::EventEmitter<crate::PromptResponse> for DeferredOverlayProbe {}

    impl crate::Focusable for DeferredOverlayProbe {
        fn focus_handle(&self, _: &crate::App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for DeferredOverlayProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let count = self.paints.clone();
            let deferred_count = self.paints.clone();
            div()
                .child(canvas(
                    |_, _, _| (),
                    move |_, (), _, _| count.borrow_mut().push("overlay"),
                ))
                .child(crate::deferred(crate::deferred(
                    canvas(
                        |_, _, _| (),
                        move |_, (), _, _| deferred_count.borrow_mut().push("overlay deferred"),
                    )
                    .size(px(20.)),
                )))
        }
    }

    struct DeferredOverlayRoot {
        tooltip: Option<crate::AnyView>,
        paints: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Render for DeferredOverlayRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let tooltip = self.tooltip.clone();
            let paints = self.paints.clone();
            div()
                .child(canvas(
                    move |_, window, _| {
                        if let Some(view) = tooltip {
                            window.set_tooltip(crate::AnyTooltip {
                                view,
                                mouse_position: Point::default(),
                                check_visible_and_update: Rc::new(|_, _, _| true),
                            });
                        }
                    },
                    |_, (), _, _| (),
                ))
                .child(crate::deferred(canvas(
                    |_, _, _| (),
                    move |_, (), _, _| paints.borrow_mut().push("root deferred"),
                )))
        }
    }

    #[gpui::test]
    fn deferred_draws_prepaint_and_paint_inside_each_overlay(cx: &mut TestAppContext) {
        for kind in ["prompt", "drag", "tooltip"] {
            let paints = Rc::new(RefCell::new(Vec::new()));
            let overlay = cx.new(|cx| DeferredOverlayProbe {
                focus: cx.focus_handle(),
                paints: paints.clone(),
            });
            let window = cx.add_window(|_, _| DeferredOverlayRoot {
                tooltip: None,
                paints: paints.clone(),
            });
            window
                .update(cx, |root, window, cx| match kind {
                    "prompt" => {
                        window.prompt = Some(super::RenderablePromptHandle {
                            view: Box::new(overlay),
                        });
                    }
                    "drag" => {
                        cx.start_drag((), overlay, Point::default(), None);
                    }
                    "tooltip" => root.tooltip = Some(overlay.into()),
                    _ => unreachable!(),
                })
                .unwrap();
            cx.update_window(window.into(), |_, window, cx| {
                for _ in 0..2 {
                    paints.borrow_mut().clear();
                    window.draw(cx);
                    assert_eq!(
                        *paints.borrow(),
                        ["root deferred", "overlay", "overlay deferred"],
                        "{kind}",
                    );
                }
                window.prompt = None;
                cx.active_drag = None;
            })
            .unwrap();
        }
    }

    #[gpui::test]
    fn test_dropped_focus_handle_blurs_only_its_windows(cx: &mut TestAppContext) {
        let windows = [
            cx.add_window(|_, _| EmptyView),
            cx.add_window(|_, _| EmptyView),
            cx.add_window(|_, _| EmptyView),
            cx.add_window(|_, _| EmptyView),
            cx.add_window(|_, _| EmptyView),
        ];
        let (handle, other_handle, survivor) =
            cx.update(|cx| (cx.focus_handle(), cx.focus_handle(), cx.focus_handle()));
        for window in &windows[..2] {
            window
                .update(cx, |_, window, cx| window.focus(&handle, cx))
                .expect("window exists");
        }
        windows[2]
            .update(cx, |_, window, cx| window.focus(&other_handle, cx))
            .expect("window exists");
        let survivor_generation = windows[3]
            .update(cx, |_, window, cx| {
                window.focus(&survivor, cx);
                window.focus_generation()
            })
            .expect("window exists");
        let unfocused_generation = windows[4]
            .update(cx, |_, window, _| window.focus_generation())
            .expect("window exists");

        cx.update(|cx| {
            for _ in 0..1_000 {
                drop(cx.focus_handle());
            }
            drop((handle, other_handle));
        });
        for window in &windows[..3] {
            window
                .update(cx, |_, window, _| assert_eq!(window.focus, None))
                .expect("window exists");
        }
        windows[3]
            .update(cx, |_, window, cx| {
                assert_eq!(window.focused(cx).as_ref(), Some(&survivor));
                assert_eq!(window.focus_generation(), survivor_generation);
            })
            .expect("window exists");
        windows[4]
            .update(cx, |_, window, _| {
                assert_eq!(window.focus, None);
                assert_eq!(window.focus_generation(), unfocused_generation);
            })
            .expect("window exists");
    }

    #[gpui::test]
    fn test_native_close_defers_app_access(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let platform_window = cx.platform().expect_window(window.into());
        cx.update(|app| {
            platform_window.simulate_close();
            assert!(app.windows.contains_key(window.window_id()));
        });
        cx.run_until_parked();
        assert!(!cx.windows().contains(&window.into()));
    }

    #[cfg(feature = "profiler")]
    #[gpui::test]
    fn test_frame_requests_and_skips_are_journaled(cx: &mut TestAppContext) {
        use crate::FrameRequestSource;
        use crate::profiler::journal::{
            self, ForegroundJournalEntry, FrameSkipReason, IntervalBoundary,
        };
        use gpui_scheduler::Instant;

        let window = cx.add_window(|_, _| EmptyView);
        let platform_window = cx.platform().expect_window(window.into());
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        let (journal, _guard) = journal::install_test_foreground_journal(64, 4);
        let mut collector = journal.collector();

        for (signal_at, source) in [
            (Some(Instant::now()), FrameRequestSource::NativeCallback),
            (Some(Instant::now()), FrameRequestSource::LocalSchedule),
            (None, FrameRequestSource::NativeCallback),
        ] {
            platform_window.simulate_frame_request(RequestFrameOptions {
                signal_at,
                signal_source: source,
                require_presentation: true,
                ..Default::default()
            });
            let entries = collector.collect_unseen().entries;
            let signal_index = entries
                .iter()
                .position(|entry| {
                    matches!(
                        entry,
                        ForegroundJournalEntry::PlatformSignal(signal)
                            if signal.window_id == window.window_id()
                                && signal.signal_at == signal_at
                                && signal.source == source
                                && signal_at.is_none_or(|at| signal.handled_at >= at)
                    )
                })
                .expect("frame request metadata");
            let skip_index = entries
                .iter()
                .position(|entry| {
                    matches!(
                        entry,
                        ForegroundJournalEntry::Boundary(IntervalBoundary::FrameSkipped(skipped))
                            if skipped.window_id == window.window_id()
                                && skipped.reason == FrameSkipReason::NoRenderNeeded
                    )
                })
                .expect("completed no-render boundary");
            assert!(signal_index < skip_index);
        }
    }

    #[cfg(feature = "profiler")]
    #[gpui::test]
    fn test_deferred_presentation_retries_without_redraw_and_journals_once(
        cx: &mut TestAppContext,
    ) {
        use crate::profiler::journal::{
            self, ForegroundJournalEntry as Entry, FrameSkipReason, IntervalBoundary as Boundary,
        };

        let handle = cx.add_window(|_, _| EmptyView);
        let native = cx.platform().expect_window(handle.into());
        let request = || {
            native.simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
        };
        request();
        let draw_id = |cx: &mut TestAppContext| {
            cx.update_window(handle.into(), |_, window, _| window.rendered_frame.frame_id)
                .unwrap()
        };
        let (journal, _guard) = journal::install_test_foreground_journal(64, 4);
        let mut collector = journal.collector();
        cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx);
        })
        .unwrap();
        let pending_draw = draw_id(cx);
        collector.collect_unseen();
        let no_render = |entry: &Entry| {
            matches!(entry, Entry::Boundary(Boundary::FrameSkipped(skip))
                if skip.reason == FrameSkipReason::NoRenderNeeded)
        };
        native.skip_next_present();
        request();
        let failed = collector.collect_unseen().entries;
        assert_eq!(failed.iter().filter(|entry| matches!(entry,
            Entry::PresentationDeferred { window_id, .. } if *window_id == handle.window_id()
        )).count(), 1);
        assert!(!failed.iter().any(no_render));

        request();
        let recovered = collector.collect_unseen().entries;
        assert_eq!(
            recovered
                .iter()
                .filter(|entry| matches!(entry,
                    Entry::Boundary(Boundary::Presented(presented))
                        if presented.frame.window_id == handle.window_id()
                ))
                .count(),
            1
        );
        assert!(!recovered.iter().any(no_render));
        assert_eq!(draw_id(cx), pending_draw);
    }

    #[cfg(feature = "profiler")]
    #[gpui::test]
    fn test_frame_demand_survives_throttling(cx: &mut TestAppContext) {
        use crate::profiler::journal::{
            self, ForegroundJournalEntry, FrameSkipReason, IntervalBoundary,
        };
        use gpui_scheduler::Instant;

        // Test mode draws during effect flushing, bypassing platform frame throttling.
        let (journal, _guard) = journal::install_test_foreground_journal(256, 4);
        let mut collector = journal.collector();
        for (initially_dirty, schedule_callback) in [(true, false), (false, true)] {
            // Keep the throttle closed without depending on short wall-clock deadlines.
            let window = cx
                .application_handle()
                .open_window(
                    WindowOptions {
                        inactive_frame_interval: Some(Duration::from_secs(3600)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| EmptyView),
                )
                .expect("open inactive test window");
            let platform_window = cx.platform().expect_window(window.into());
            platform_window.simulate_active_status_change(false);
            platform_window.simulate_frame_request(RequestFrameOptions::default());
            let callback_ran = Rc::new(Cell::new(false));
            let draws_before = window
                .update(cx, |_, window, _| {
                    let draws_before = window
                        .frame_duration_snapshot()
                        .draw_duration_histogram
                        .len();
                    if initially_dirty {
                        window.refresh();
                    }
                    if schedule_callback {
                        window.on_next_frame({
                            let callback_ran = callback_ran.clone();
                            move |window, _| {
                                callback_ran.set(true);
                                window.refresh();
                            }
                        });
                    }
                    draws_before
                })
                .expect("schedule throttled frame");
            // Skips only seal retained work, so give the throttled skip some.
            let input_at = Instant::now();
            journal::record_input(journal::InputTiming {
                kind: "test",
                start: input_at,
                end: input_at,
                caused_invalidation: false,
            });
            collector.collect_unseen();
            let wakes_before = platform_window.frame_wake_count();
            platform_window.simulate_frame_request(RequestFrameOptions {
                signal_at: Some(Instant::now()),
                ..Default::default()
            });
            window
                .update(cx, |_, window, _| {
                    assert_eq!(
                        window
                            .frame_duration_snapshot()
                            .draw_duration_histogram
                            .len(),
                        draws_before,
                    );
                })
                .expect("inspect deferred frame");
            assert!(!callback_ran.get());
            assert!(platform_window.frame_scheduled());
            assert!(platform_window.frame_wake_count() > wakes_before);
            assert!(collector.collect_unseen().entries.iter().any(|entry| {
                matches!(
                    entry,
                    ForegroundJournalEntry::Boundary(IntervalBoundary::FrameSkipped(skipped))
                        if skipped.window_id == window.window_id()
                            && skipped.reason == FrameSkipReason::InactiveFrameRateLimit
                )
            }));
            platform_window.simulate_frame_request(RequestFrameOptions {
                signal_at: Some(Instant::now()),
                require_presentation: true,
                ..Default::default()
            });
            window
                .update(cx, |_, window, _| {
                    assert_eq!(
                        window
                            .frame_duration_snapshot()
                            .draw_duration_histogram
                            .len(),
                        draws_before + 1,
                    );
                })
                .expect("inspect presented frame");
            assert_eq!(callback_ran.get(), schedule_callback);
        }
    }

    #[cfg(feature = "profiler")]
    #[gpui::test]
    fn test_throttled_input_records_no_input_latency(cx: &mut TestAppContext) {
        struct NotifiesOnMouseMove;

        impl Render for NotifiesOnMouseMove {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .on_mouse_move(cx.listener(|_, _, _, cx| cx.notify()))
            }
        }

        let window = cx
            .application_handle()
            .open_window(
                WindowOptions {
                    // Keep the throttle closed without depending on short
                    // wall-clock deadlines.
                    inactive_frame_interval: Some(Duration::from_secs(3600)),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| NotifiesOnMouseMove),
            )
            .expect("open test window");
        let platform_window = cx.platform().expect_window(window.into());
        let unthrottled_frame = RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        };
        let move_mouse = |x| {
            platform_window.simulate_input(PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(x), px(10.)),
                pressed_button: None,
                modifiers: Default::default(),
            }));
        };
        // Input latency, dirty-to-present and draw sample counts.
        let samples = |cx: &mut TestAppContext| {
            window
                .update(cx, |_, window, _| {
                    let frames = window.frame_duration_snapshot();
                    (
                        window.input_latency_snapshot().latency_histogram.len(),
                        frames.dirty_to_present_histogram.len(),
                        frames.draw_duration_histogram.len(),
                    )
                })
                .expect("read window profiler")
        };

        platform_window.simulate_active_status_change(false);
        platform_window.simulate_frame_request(unthrottled_frame);
        let (_, dirty_before, draws_before) = samples(cx);

        move_mouse(10.);
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        assert_eq!(
            samples(cx),
            (0, dirty_before, draws_before),
            "the inactive window's frame should be throttled"
        );
        move_mouse(20.);
        platform_window.simulate_frame_request(unthrottled_frame);
        assert_eq!(samples(cx), (0, dirty_before, draws_before + 1));

        platform_window.simulate_active_status_change(true);
        platform_window.simulate_frame_request(unthrottled_frame);
        move_mouse(30.);
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        let (input_samples, dirty_samples, _) = samples(cx);
        assert_eq!(input_samples, 1);
        assert!(dirty_samples > dirty_before);
    }

    /// A stale cache is only visible if the snapshot reports GPUI's cached
    /// value separately from what the platform reports now.
    #[gpui::test]
    fn test_debug_state_reports_cached_and_platform_values(cx: &mut TestAppContext) {
        use crate::WindowVisibility;

        let window = cx.add_window(|_, _| EmptyView);
        let window_id = window.window_id().as_u64();
        let window_state = |cx: &mut TestAppContext| {
            let state = cx.update(|cx| cx.debug_state());
            state["windows"]
                .as_array()
                .and_then(|windows| windows.iter().find(|window| window["id"] == window_id))
                .cloned()
                .expect("the open window is listed")
        };

        let state = window_state(cx);
        assert_eq!(state["visibility"]["cached"], "Visible");
        assert_eq!(state["visibility"]["platform"], "Visible");

        cx.platform()
            .expect_window(window.into())
            .simulate_visibility_change(WindowVisibility::Hidden);
        let state = window_state(cx);
        assert_eq!(state["visibility"]["cached"], "Hidden");
        assert_eq!(state["visibility"]["platform"], "Hidden");
    }

    /// Visibility transitions reach observers exactly once each, with the new
    /// state already stored on the window, and never wake the platform for a
    /// frame: the platform requests one itself when it resumes presenting.
    #[gpui::test]
    fn test_window_visibility(cx: &mut TestAppContext) {
        use crate::WindowVisibility;

        let window = cx.add_window(|_, _| EmptyView);
        let observed = Rc::new(RefCell::new(Vec::new()));
        let _subscription = window
            .update(cx, {
                let observed = observed.clone();
                move |_, window, _| {
                    assert_eq!(window.visibility(), WindowVisibility::Visible);
                    assert!(window.is_visible());
                    window.observe_window_visibility(move |visibility, window, _| {
                        assert_eq!(window.visibility(), visibility);
                        observed.borrow_mut().push(visibility);
                    })
                }
            })
            .unwrap();
        let test_window = cx.platform().expect_window(window.into());
        let frame_wake_count = test_window.frame_wake_count();

        test_window.simulate_visibility_change(WindowVisibility::Hidden);
        assert_eq!(*observed.borrow(), [WindowVisibility::Hidden]);
        window
            .update(cx, |_, window, _| assert!(!window.is_visible()))
            .unwrap();

        // Platforms may report the same state again; observers only see changes.
        test_window.simulate_visibility_change(WindowVisibility::Hidden);
        assert_eq!(observed.borrow().len(), 1);

        test_window.simulate_visibility_change(WindowVisibility::Visible);
        assert_eq!(
            *observed.borrow(),
            [WindowVisibility::Hidden, WindowVisibility::Visible]
        );
        window
            .update(cx, |_, window, _| assert!(window.is_visible()))
            .unwrap();
        assert_eq!(test_window.frame_wake_count(), frame_wake_count);
    }

    /// App learns display state from the platform's display notifications,
    /// and a window from the platform's report of which display it is on.
    #[gpui::test]
    fn test_display_tracking(cx: &mut TestAppContext) {
        use crate::{DisplayChanges, DisplayEvent, DisplayId, Subscription};

        let sixty_hertz = Duration::from_secs(1) / 60;
        let one_hundred_twenty_hertz = Duration::from_secs(1) / 120;
        let one_hundred_forty_four_hertz = Duration::from_secs(1) / 144;

        let display_events = Rc::new(RefCell::new(Vec::new()));
        let _display_subscription = cx.update({
            let display_events = display_events.clone();
            move |cx| cx.observe_displays(move |event, _| display_events.borrow_mut().push(event))
        });

        let window = cx.add_window(|window, cx| DisplayTracker {
            refresh_intervals: Vec::new(),
            _subscription: cx.observe_window_display(
                window,
                |tracker: &mut DisplayTracker, window, cx| {
                    tracker.refresh_intervals.push(window.refresh_interval(cx));
                },
            ),
        });
        let window_notifications = Rc::new(RefCell::new(Vec::new()));
        let _window_subscription = window
            .update(cx, {
                let window_notifications = window_notifications.clone();
                move |_, window, cx| {
                    assert_eq!(window.refresh_interval(cx), Some(sixty_hertz));
                    window.observe_window_display(move |window, cx| {
                        window_notifications
                            .borrow_mut()
                            .push((window.display_id, window.refresh_interval(cx)));
                    })
                }
            })
            .unwrap();
        let test_window = cx.platform().expect_window(window.into());

        // The window may hear that it moved before App hears the display was
        // connected. App learns about the display before the window's
        // observers run, and the platform's later notification changes
        // nothing.
        cx.platform()
            .connect_display(DisplayId(2), Some(one_hundred_twenty_hertz));
        test_window.simulate_move_to_display(DisplayId(2));
        assert_eq!(
            window_notifications.take(),
            [(Some(DisplayId(2)), Some(one_hundred_twenty_hertz))]
        );
        assert_eq!(display_events.take(), [DisplayEvent::Added(DisplayId(2))]);
        cx.platform()
            .simulate_display_refresh_interval_change(DisplayId(2), Some(one_hundred_twenty_hertz));
        assert!(window_notifications.borrow().is_empty());

        // Platforms may report a move that isn't one.
        test_window.simulate_move_to_display(DisplayId(2));
        assert!(window_notifications.borrow().is_empty());

        cx.platform().simulate_display_refresh_interval_change(
            DisplayId(2),
            Some(one_hundred_forty_four_hertz),
        );
        assert_eq!(
            window_notifications.take(),
            [(Some(DisplayId(2)), Some(one_hundred_forty_four_hertz))]
        );

        // Changes to a display the window isn't on don't notify it.
        cx.platform()
            .simulate_display_refresh_interval_change(DisplayId(1), Some(one_hundred_twenty_hertz));
        cx.platform().simulate_display_removed(DisplayId(1));
        assert!(window_notifications.borrow().is_empty());

        assert_eq!(
            display_events.take(),
            [
                DisplayEvent::Changed {
                    id: DisplayId(2),
                    changes: DisplayChanges::REFRESH_INTERVAL,
                },
                DisplayEvent::Changed {
                    id: DisplayId(1),
                    changes: DisplayChanges::REFRESH_INTERVAL,
                },
                DisplayEvent::Removed(DisplayId(1)),
            ]
        );
        window
            .update(cx, |tracker, _, _| {
                assert_eq!(
                    tracker.refresh_intervals,
                    [
                        Some(one_hundred_twenty_hertz),
                        Some(one_hundred_forty_four_hertz)
                    ]
                );
            })
            .unwrap();

        struct DisplayTracker {
            refresh_intervals: Vec<Option<Duration>>,
            _subscription: Subscription,
        }

        impl Render for DisplayTracker {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                Empty
            }
        }
    }

    #[gpui::test]
    fn test_window_set_bounds_and_stable_display_uuid(cx: &mut TestAppContext) {
        use crate::{Bounds, DisplayId, WindowBounds, WindowOptions, point, px, size};

        let second_id = DisplayId::new(2);
        let display_uuid = |cx: &mut TestAppContext, id| {
            cx.update(|cx| {
                cx.displays()
                    .into_iter()
                    .find(|display| display.id() == id)
                    .unwrap()
                    .uuid()
                    .unwrap()
            })
        };

        // Removing and re-adding the same simulated display keeps its UUID.
        cx.platform().simulate_display_added(second_id, None);
        let original_uuid = display_uuid(cx, second_id);
        cx.platform().simulate_display_removed(second_id);
        cx.platform().simulate_display_added(second_id, None);
        assert_eq!(original_uuid, display_uuid(cx, second_id));

        let moved_to = Rc::new(RefCell::new(Vec::new()));
        let observed_bounds = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let observed_bounds = observed_bounds.clone();
            move |window, cx| {
                cx.observe_window_bounds(window, move |_, window, _| {
                    observed_bounds
                        .borrow_mut()
                        .push((window.bounds(), window.viewport_size()));
                })
                .detach();
                Empty
            }
        });
        let _display_sub = window
            .update(cx, {
                let moved_to = moved_to.clone();
                move |_, window, _| {
                    window.observe_window_display(move |window, cx| {
                        moved_to
                            .borrow_mut()
                            .push(window.display(cx).map(|display| display.id()));
                    })
                }
            })
            .unwrap();

        let apply_bounds = |cx: &mut TestAppContext, bounds, display_id| {
            window
                .update(cx, |_, window, _| window.set_bounds(bounds, display_id))
                .unwrap();
            cx.run_until_parked();
            window
                .update(cx, |_, window, cx| {
                    (
                        window.bounds(),
                        window.viewport_size(),
                        window.display(cx).map(|display| display.id()),
                    )
                })
                .unwrap()
        };

        // Cross-display move + resize updates bounds, viewport, and display.
        let target = Bounds::new(point(px(120.), px(80.)), size(px(1604.), px(1318.)));
        assert_eq!(
            apply_bounds(cx, target, Some(second_id)),
            (target, target.size, Some(second_id))
        );
        assert_eq!(*moved_to.borrow(), vec![Some(second_id)]);
        assert_eq!(observed_bounds.take(), vec![(target, target.size)]);

        // Same-display resize updates viewport_size and notifies bounds observers.
        let resized = Bounds::new(point(px(120.), px(80.)), size(px(900.), px(700.)));
        assert_eq!(
            apply_bounds(cx, resized, None),
            (resized, resized.size, Some(second_id))
        );
        assert_eq!(observed_bounds.take(), vec![(resized, resized.size)]);

        // Move-only update notifies bounds observers without changing viewport_size.
        let moved = Bounds::new(point(px(240.), px(160.)), resized.size);
        assert_eq!(
            apply_bounds(cx, moved, None),
            (moved, moved.size, Some(second_id))
        );
        assert_eq!(observed_bounds.take(), vec![(moved, moved.size)]);

        // Explicit disconnected display ID is a no-op.
        let missing = Bounds::new(point(px(15.), px(25.)), size(px(500.), px(400.)));
        assert_eq!(
            apply_bounds(cx, missing, Some(DisplayId::new(999))),
            (moved, moved.size, Some(second_id))
        );
        assert!(observed_bounds.borrow().is_empty());

        // Fullscreen windows ignore set_bounds rather than desyncing restore state.
        window
            .update(cx, |_, window, _| window.toggle_fullscreen())
            .unwrap();
        cx.run_until_parked();
        observed_bounds.borrow_mut().clear();
        let ignored = Bounds::new(point(px(10.), px(10.)), size(px(400.), px(300.)));
        assert_eq!(
            apply_bounds(cx, ignored, None),
            (moved, moved.size, Some(second_id))
        );
        assert!(observed_bounds.borrow().is_empty());

        // Opening a window targeting a specific display binds it to that display.
        let second_window = cx
            .application_handle()
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(target)),
                    display_id: Some(second_id),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Empty),
            )
            .unwrap();
        let opened_display = second_window
            .update(cx, |_, window, cx| window.display(cx).map(|d| d.id()))
            .unwrap();
        assert_eq!(opened_display, Some(second_id));
    }

    #[gpui::test]
    async fn test_window_opened_from_bounds_observer_uses_new_bounds(cx: &mut TestAppContext) {
        use crate::Subscription;

        struct BoundsObserver {
            _subscription: Subscription,
        }

        impl Render for BoundsObserver {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                Empty
            }
        }

        let opened_window = Rc::new(Cell::new(None));
        let window = cx.add_window({
            let opened_window = opened_window.clone();
            move |window, cx| BoundsObserver {
                _subscription: cx.observe_window_bounds(window, move |_, _, cx| {
                    opened_window.set(Some(
                        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)),
                    ));
                }),
            }
        });
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();

        let new_size = size(px(400.), px(300.));
        cx.platform()
            .expect_window(window.into())
            .simulate_resize(new_size);

        let opened_window = opened_window
            .take()
            .expect("bounds observer should have requested a window")
            .await
            .expect("requested window should open");
        let opened_size = opened_window
            .update(cx, |_, window, _| window.bounds().size)
            .unwrap();
        assert_eq!(opened_size, new_size);
    }

    #[gpui::test]
    fn test_fully_visible_bounds_preserve_layout_viewport(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let platform_window = cx.platform().expect_window(window.into());
        platform_window.simulate_resize(size(px(400.), px(800.)));
        window
            .update(cx, |_, window, _| {
                assert_eq!(
                    window.visual_viewport_bounds(),
                    Bounds::new(Point::default(), size(px(400.), px(800.)))
                );
                assert_eq!(
                    window.fully_visible_bounds(),
                    window.visual_viewport_bounds()
                );
            })
            .unwrap();

        platform_window.simulate_scheduled_frame();
        let wakes = platform_window.frame_wake_count();
        let visual_bounds = Bounds::new(point(px(10.), px(40.)), size(px(380.), px(460.)));
        platform_window.simulate_visual_viewport_change(visual_bounds);
        assert!(platform_window.frame_wake_count() > wakes);
        platform_window.simulate_scheduled_frame();
        let wakes = platform_window.frame_wake_count();
        let insets = crate::WindowInsets {
            safe_area: crate::Edges {
                top: px(60.),
                right: px(20.),
                bottom: px(30.),
                left: px(-10.),
            },
            ime: crate::Edges {
                bottom: px(350.),
                ..Default::default()
            },
            ..Default::default()
        };
        platform_window.simulate_insets_change(insets.clone());
        assert!(platform_window.frame_wake_count() > wakes);
        window
            .update(cx, |_, window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                assert_eq!(window.insets(), insets);
                assert_eq!(window.viewport_size(), size(px(400.), px(800.)));
                assert_eq!(window.visual_viewport_bounds(), visual_bounds);
                assert_eq!(
                    window.fully_visible_bounds(),
                    Bounds::new(point(px(10.), px(60.)), size(px(370.), px(390.)))
                );
                window.request_virtual_keyboard();
                window.dismiss_virtual_keyboard();
                assert!(focus.is_focused(window));
                assert_eq!(window.viewport_size(), size(px(400.), px(800.)));
            })
            .unwrap();
        assert_eq!(platform_window.virtual_keyboard_requests(), 1);
        assert_eq!(platform_window.virtual_keyboard_dismissals(), 1);

        platform_window.simulate_insets_change(crate::WindowInsets {
            safe_area: crate::Edges {
                top: px(900.),
                left: px(500.),
                ..Default::default()
            },
            ..Default::default()
        });
        window
            .update(cx, |_, window, _| {
                assert_eq!(
                    window.fully_visible_bounds().size,
                    size(Pixels::ZERO, Pixels::ZERO)
                );
            })
            .unwrap();

        // Some backends update geometry snapshots without delivering inset callbacks.
        use crate::PlatformWindow as _;
        platform_window.on_insets_changed(Box::new(|_| {}));
        platform_window.simulate_insets_change(crate::WindowInsets::default());
        window
            .update(cx, |_, window, _| {
                assert_eq!(window.insets(), crate::WindowInsets::default());
            })
            .unwrap();
    }

    #[test]
    fn frame_throttle_tracks_display_refreshes() {
        let start = super::Instant::now();
        for (elapsed, interval) in [
            (Duration::from_micros(16_666), Duration::from_micros(16_667)),
            (Duration::from_micros(33_332), Duration::from_micros(33_333)),
        ] {
            let mut pacer = super::FramePacer::default();
            assert!(!pacer.should_defer(start, Some(interval)));
            assert!(pacer.should_defer(start + elapsed / 2, Some(interval)));
            assert!(!pacer.should_defer(start + elapsed, Some(interval)));
        }
    }

    #[test]
    fn frame_throttle_preserves_cadence_without_catching_up_after_stalls() {
        let start = super::Instant::now();
        let interval = Duration::from_micros(33_333);
        let mut pacer = super::FramePacer::default();
        assert!(!pacer.should_defer(start, Some(interval)));
        let delayed_frame = start + interval + Duration::from_millis(5);
        assert!(!pacer.should_defer(delayed_frame, Some(interval)));
        assert!(pacer.should_defer(start + interval + interval / 2, Some(interval)));
        assert!(!pacer.should_defer(start + interval * 2, Some(interval)));

        // Even a stall just short of another full interval must not cause a burst.
        let after_stall = start + interval * 4 - Duration::from_millis(1);
        assert!(!pacer.should_defer(after_stall, Some(interval)));
        assert!(pacer.should_defer(after_stall + interval / 2, Some(interval)));
        assert!(!pacer.should_defer(after_stall + interval, Some(interval)));
        // Mandatory presentation bypasses the limit and establishes a fresh cadence.
        let mandatory_frame = after_stall + interval + Duration::from_millis(2);
        assert!(!pacer.should_defer(mandatory_frame, None));
        assert!(pacer.should_defer(mandatory_frame + interval / 2, Some(interval)));
    }

    #[test]
    fn power_modes_preserve_frame_limits() {
        let options = WindowOptions::default();
        for (power_mode, active_interval, thermal_interval) in [
            (
                crate::PowerMode::LowPower,
                Some(Duration::from_micros(33_333)),
                Duration::from_micros(33_333),
            ),
            (
                crate::PowerMode::Unknown,
                None,
                Duration::from_micros(16_667),
            ),
            (
                crate::PowerMode::Balanced,
                None,
                Duration::from_micros(16_667),
            ),
            (
                crate::PowerMode::HighPower,
                None,
                Duration::from_micros(16_667),
            ),
        ] {
            assert_eq!(
                super::minimum_frame_interval(
                    true,
                    false,
                    options.inactive_frame_interval,
                    options.low_power_frame_interval,
                    options.thermal_frame_interval,
                    ThermalState::Nominal,
                    power_mode,
                ),
                active_interval,
            );
            assert_eq!(
                super::minimum_frame_interval(
                    true,
                    false,
                    options.inactive_frame_interval,
                    options.low_power_frame_interval,
                    options.thermal_frame_interval,
                    ThermalState::Serious,
                    power_mode,
                ),
                Some(thermal_interval),
            );
        }
    }

    #[test]
    fn frame_limits_combine_enabled_intervals() {
        let short = Some(Duration::from_millis(10));
        let long = Some(Duration::from_millis(100));
        for (inactive, low_power, thermal, expected) in [
            (long, short, short, long),
            (short, long, short, long),
            (short, short, long, long),
            (long, None, None, long),
            (None, long, None, long),
            (None, None, long, long),
            (None, None, None, None),
        ] {
            assert_eq!(
                super::minimum_frame_interval(
                    true,
                    true,
                    inactive,
                    low_power,
                    thermal,
                    ThermalState::Critical,
                    crate::PowerMode::LowPower,
                ),
                expected,
            );
        }
        assert_eq!(
            super::minimum_frame_interval(
                false,
                true,
                long,
                long,
                long,
                ThermalState::Critical,
                crate::PowerMode::LowPower,
            ),
            None,
        );
    }

    #[test]
    fn glyph_cache_reuses_tiles_until_cleared() {
        use crate::{
            AtlasKey, AtlasTextureId, AtlasTile, DevicePixels, FontId, GlyphId, HeadlessAtlas,
            IsZero as _, PlatformAtlas, RenderGlyphParams, Result, Size, TextSystem,
            WindowTextSystem, text_system::font_resolution_tests::CountingTextSystem,
        };
        use std::{
            borrow::Cow,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
        };

        struct CountingAtlas {
            inner: HeadlessAtlas,
            lookup_calls: AtomicUsize,
        }

        impl CountingAtlas {
            fn clear(&self) {
                self.inner.remove_where(&mut |_| true);
            }
        }

        impl PlatformAtlas for CountingAtlas {
            fn get_or_insert_with<'a>(
                &self,
                key: AtlasKey,
                build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
            ) -> Result<Option<AtlasTile>> {
                self.lookup_calls.fetch_add(1, Ordering::SeqCst);
                self.inner.get_or_insert_with(key, build)
            }

            fn remove(&self, key: &AtlasKey) {
                self.inner.remove(key);
            }

            fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
                self.inner.remove_where(predicate);
            }

            fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
                self.inner.texture_bytes(texture_id)
            }

            fn take_glyphs_invalidated(&self) -> bool {
                self.inner.take_glyphs_invalidated()
            }
        }

        let platform = Arc::new(CountingTextSystem::new(1));
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform.clone())));
        let counting_atlas = Rc::new(CountingAtlas {
            inner: HeadlessAtlas::default(),
            lookup_calls: AtomicUsize::new(0),
        });
        let atlas: Rc<dyn PlatformAtlas> = counting_atlas.clone();
        let mut cache = super::WindowGlyphCache::new();

        let visible_glyph = RenderGlyphParams {
            font_id: FontId(1),
            glyph_id: GlyphId(42),
            font_size: px(14.),
            subpixel_variant: Point::default(),
            scale_factor: 2.0,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        };
        let empty_glyph = RenderGlyphParams {
            glyph_id: GlyphId(0),
            ..visible_glyph
        };

        let (bounds, tile) = cache
            .resolve_glyph(visible_glyph.clone(), &text_system, &atlas)
            .unwrap();
        assert!(tile.is_some());
        for _ in 0..4 {
            assert_eq!(
                cache
                    .resolve_glyph(visible_glyph.clone(), &text_system, &atlas)
                    .unwrap(),
                (bounds, tile)
            );
        }
        assert_eq!(platform.raster_bounds_calls.load(Ordering::SeqCst), 1);
        assert_eq!(platform.rasterize_calls.load(Ordering::SeqCst), 1);
        assert_eq!(counting_atlas.lookup_calls.load(Ordering::SeqCst), 1);
        assert!(!atlas.take_glyphs_invalidated());

        for _ in 0..3 {
            let (empty_bounds, empty_tile) = cache
                .resolve_glyph(empty_glyph.clone(), &text_system, &atlas)
                .unwrap();
            assert!(empty_bounds.is_zero());
            assert!(empty_tile.is_none());
        }
        assert_eq!(platform.raster_bounds_calls.load(Ordering::SeqCst), 2);
        assert_eq!(counting_atlas.lookup_calls.load(Ordering::SeqCst), 1);

        counting_atlas.clear();
        assert!(atlas.take_glyphs_invalidated());
        assert!(!atlas.take_glyphs_invalidated());
        cache.clear();
        let (rechecked_bounds, rechecked_tile) = cache
            .resolve_glyph(visible_glyph.clone(), &text_system, &atlas)
            .unwrap();
        assert_eq!(rechecked_bounds, bounds);
        assert!(rechecked_tile.is_some());
        assert_eq!(platform.raster_bounds_calls.load(Ordering::SeqCst), 2);
        assert_eq!(platform.rasterize_calls.load(Ordering::SeqCst), 2);
        assert_eq!(counting_atlas.lookup_calls.load(Ordering::SeqCst), 2);

        for glyph_index in 1..=(super::MAX_GLYPH_CACHE_ENTRIES as u32 + 16) {
            let params = RenderGlyphParams {
                glyph_id: GlyphId(glyph_index),
                ..visible_glyph
            };
            cache.resolve_glyph(params, &text_system, &atlas).unwrap();
        }
        assert!(cache.entries.len() <= super::MAX_GLYPH_CACHE_ENTRIES);
    }

    struct EmptyView;

    impl Render for EmptyView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct OpensWindowOnPaint {
        opened: Rc<Cell<bool>>,
    }

    impl Render for OpensWindowOnPaint {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let opened = self.opened.clone();
            div()
                .size_full()
                .child(canvas(
                    |_, _, _| {},
                    move |_, _, _window, cx| {
                        if !opened.replace(true) {
                            cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView))
                                .detach_and_log_err(cx);
                        }
                    },
                ))
                .child(div().child("after"))
        }
    }

    #[test]
    fn test_window_requested_during_draw() {
        let mut cx = TestAppContext::single();

        let opened = Rc::new(Cell::new(false));
        // add_window draws once, which requests the second window mid-draw.
        let window = cx.add_window({
            let opened = opened.clone();
            move |_, _| OpensWindowOnPaint { opened }
        });

        assert!(opened.get());
        assert_eq!(cx.windows().len(), 1);
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2);

        cx.update_window(window.into(), |_, window, cx| window.draw(cx))
            .unwrap();
    }

    #[gpui::test]
    async fn test_open_window_cascades_after_active_window_update(cx: &mut TestAppContext) {
        let first = cx.open_window(size(px(300.), px(300.)), |_, _| EmptyView);
        first
            .update(cx, |_, window, _| window.activate_window())
            .expect("first window exists");
        let first_bounds = first
            .update(cx, |_, window, _| window.window_bounds())
            .expect("first window exists");
        let task = first
            .update(cx, |_, _, cx| {
                assert_eq!(cx.active_window(), Some(first.into()));
                let task = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView));
                assert_eq!(cx.windows().len(), 1);
                task
            })
            .expect("first window exists");
        let second = task.await.expect("second window opens");
        assert_eq!(cx.windows().len(), 2);
        let second_bounds = second
            .update(cx, |_, window, _| window.window_bounds())
            .expect("second window exists");

        assert!(matches!(second_bounds, WindowBounds::Windowed(_)));
        assert_eq!(
            second_bounds.get_bounds().size,
            first_bounds.get_bounds().size
        );
        assert_eq!(
            second_bounds.get_bounds().origin,
            first_bounds.get_bounds().origin + point(px(25.), px(25.))
        );
    }

    #[gpui::test]
    fn test_dropped_open_window_task_does_not_create_window(cx: &mut TestAppContext) {
        let task =
            cx.update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)));
        drop(task);
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
    }

    #[gpui::test]
    fn test_dropping_completed_open_window_task_keeps_window(cx: &mut TestAppContext) {
        let task =
            cx.update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        drop(task);
        assert_eq!(cx.windows().len(), 1);
    }

    #[gpui::test]
    async fn test_async_app_open_window(cx: &mut TestAppContext) {
        let async_app = cx.update(|cx| cx.to_async());
        let task = async_app.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView));
        drop(async_app);
        assert!(cx.windows().is_empty());
        let window = task.await.expect("window opens without retaining AsyncApp");
        assert_eq!(cx.windows(), vec![window.into()]);
    }

    #[test]
    fn test_scale_factor_change_preserves_bounds_and_survives_resize() {
        let mut cx = TestAppContext::single();
        let window = cx.add_window(|_, _| EmptyView);
        let handle: AnyWindowHandle = window.into();
        let window_state = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, _| {
                (
                    window.scale_factor(),
                    window.bounds(),
                    window.viewport_size(),
                )
            })
            .unwrap()
        };

        let (scale_factor, mut expected_bounds, _) = window_state(&mut cx);
        assert_eq!(scale_factor, 2.0);

        let platform_window = cx.platform().expect_window(handle);
        for (scale_factor, resized_size) in [
            (1.0, size(px(800.), px(600.))),
            (1.25, size(px(640.), px(480.))),
            (2.0, size(px(1024.), px(768.))),
        ] {
            platform_window.simulate_scale_factor_change(scale_factor);
            assert_eq!(
                window_state(&mut cx),
                (scale_factor, expected_bounds, expected_bounds.size)
            );

            platform_window.simulate_resize(resized_size);
            expected_bounds.size = resized_size;
            assert_eq!(
                window_state(&mut cx),
                (scale_factor, expected_bounds, resized_size)
            );
        }
    }

    #[gpui::test]
    fn test_fullscreen_toggle_reports_current_bounds(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let handle = AnyWindowHandle::from(window);
        let notifications = Rc::new(Cell::new(0));
        window
            .update(cx, {
                let notifications = notifications.clone();
                |_, window, cx| {
                    cx.observe_window_bounds(window, move |_, _, _| {
                        notifications.set(notifications.get() + 1)
                    })
                    .detach();
                }
            })
            .unwrap();
        let window_state = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, _| {
                (
                    window.is_fullscreen(),
                    window.bounds().size,
                    window.viewport_size(),
                )
            })
            .unwrap()
        };
        let initial_size = window_state(cx).1;

        window
            .update(cx, |_, window, _| window.toggle_fullscreen())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(window_state(cx), (true, initial_size, initial_size));
        assert_eq!(notifications.get(), 1);

        let resized_size = size(px(800.), px(600.));
        window
            .update(cx, |_, window, _| window.toggle_fullscreen())
            .unwrap();
        cx.platform()
            .expect_window(handle)
            .simulate_resize(resized_size);
        cx.run_until_parked();
        assert_eq!(window_state(cx), (false, resized_size, resized_size));
    }

    #[gpui::test]
    fn high_rate_input_sustain_presents_option(cx: &mut TestAppContext) {
        use crate::PlatformWindow as _;

        struct NotifyOnMove;
        impl Render for NotifyOnMove {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .on_mouse_move(cx.listener(|_, _, _, cx| cx.notify()))
            }
        }

        let move_burst = |platform_window: &mut crate::TestWindow, count: usize| {
            for i in 0..count {
                platform_window.simulate_input(PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(10. + i as f32), px(10.)),
                    pressed_button: None,
                    modifiers: Default::default(),
                }));
            }
        };

        // With sustain_high_rate_presents disabled, a still window stops presenting once clean.
        let window = cx
            .application_handle()
            .open_window(
                WindowOptions {
                    sustain_high_rate_presents: false,
                    ..Default::default()
                },
                |_, cx| cx.new(|_| NotifyOnMove),
            )
            .expect("open window with sustain disabled");
        let mut platform_window = cx.platform().expect_window(window.into());
        platform_window.enable_frame_feedback();
        platform_window.simulate_active_status_change(true);
        platform_window.simulate_frame_request(RequestFrameOptions::default());

        move_burst(&mut platform_window, 6);
        assert!(platform_window.simulate_scheduled_frame());
        let committed_after_burst = platform_window.presented_frames().unwrap().committed;

        // Clean follow-up frame must not re-present or re-arm the frame loop.
        assert!(platform_window.simulate_scheduled_frame());
        assert_eq!(
            platform_window.presented_frames().unwrap().committed,
            committed_after_burst,
            "sustain_high_rate_presents = false must not re-present a still window"
        );
        assert!(!platform_window.frame_scheduled());

        // Real frame demand (animations and dirty inputs) still draws and presents.
        let ran = Rc::new(Cell::new(false));
        window
            .update(cx, {
                let ran = ran.clone();
                move |_, window, cx| {
                    window.on_next_frame(move |_, _| ran.set(true));
                    cx.notify();
                }
            })
            .unwrap();
        assert!(platform_window.simulate_scheduled_frame());
        assert!(ran.get());
        assert_eq!(
            platform_window.presented_frames().unwrap().committed,
            committed_after_burst + 1
        );
        assert!(platform_window.simulate_scheduled_frame());
        assert_eq!(
            platform_window.presented_frames().unwrap().committed,
            committed_after_burst + 1
        );
        assert!(!platform_window.frame_scheduled());

        // High-rate input on an inactive window still bypasses the inactive throttle for dirty draws.
        let inactive = cx
            .application_handle()
            .open_window(
                WindowOptions {
                    inactive_frame_interval: Some(Duration::from_secs(3600)),
                    sustain_high_rate_presents: false,
                    ..Default::default()
                },
                |_, cx| cx.new(|_| NotifyOnMove),
            )
            .expect("open inactive window");
        let mut inactive_pw = cx.platform().expect_window(inactive.into());
        inactive_pw.enable_frame_feedback();
        inactive_pw.simulate_active_status_change(false);
        inactive_pw.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        let inactive_before = inactive_pw.presented_frames().unwrap().committed;
        move_burst(&mut inactive_pw, 6);
        assert!(inactive_pw.simulate_scheduled_frame());
        assert_eq!(
            inactive_pw.presented_frames().unwrap().committed,
            inactive_before + 1,
            "high-rate dirty draws on an inactive window must stay unthrottled"
        );
        assert!(inactive_pw.simulate_scheduled_frame());
        assert_eq!(
            inactive_pw.presented_frames().unwrap().committed,
            inactive_before + 1
        );
        assert!(!inactive_pw.frame_scheduled());

        // Default (sustain_high_rate_presents: true) keeps presenting until the sustain window elapses.
        let default_win = cx
            .application_handle()
            .open_window(WindowOptions::default(), |_, cx| cx.new(|_| NotifyOnMove))
            .expect("open default window");
        let mut default_pw = cx.platform().expect_window(default_win.into());
        default_pw.enable_frame_feedback();
        default_pw.simulate_active_status_change(true);
        default_pw.simulate_frame_request(RequestFrameOptions::default());

        move_burst(&mut default_pw, 6);
        assert!(default_pw.simulate_scheduled_frame());
        let default_after_burst = default_pw.presented_frames().unwrap().committed;
        assert!(default_pw.simulate_scheduled_frame());
        assert_eq!(
            default_pw.presented_frames().unwrap().committed,
            default_after_burst + 1,
            "default sustain_high_rate_presents = true keeps presenting during the sustain window"
        );
        assert!(default_pw.frame_scheduled());

        cx.advance_clock(Duration::from_secs(1));
        assert!(default_pw.simulate_scheduled_frame());
        assert_eq!(
            default_pw.presented_frames().unwrap().committed,
            default_after_burst + 1,
            "sustain must stop once the simulated sustain window expires"
        );
        assert!(!default_pw.frame_scheduled());
    }

    /// Platforms that stop requesting frames for idle windows (currently web)
    /// rely on the frame waker firing whenever frame demand arises; a demand
    /// source that skips the waker shows up there as a window that silently
    /// stops repainting until unrelated activity wakes it.
    #[gpui::test]
    fn test_frame_waker_fires_on_frame_demand(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let test_window = cx.platform().expect_window(window.into());
        // This test exercises idle wakeups, not the inactive-window frame limit.
        test_window.simulate_active_status_change(true);

        // Windows start dirty, and that can predate waker installation;
        // installing the waker must deliver the pending wake or the first
        // frame would never be requested.
        assert!(
            test_window.frame_wake_count() >= 1,
            "opening a window must wake the frame source for the initial frame"
        );

        // Serve outstanding demand (present the frame drawn by `add_window`).
        test_window.simulate_frame_request(RequestFrameOptions::default());

        // An idle window must not wake on clean frames or plain updates, or
        // the frame source could never stop.
        let baseline = test_window.frame_wake_count();
        test_window.simulate_frame_request(RequestFrameOptions::default());
        window.update(cx, |_, _, _| {}).unwrap();
        assert_eq!(
            test_window.frame_wake_count(),
            baseline,
            "clean frames and non-notifying updates must not wake the frame source"
        );

        // Notifying a view in an idle window is the core demand signal.
        window.update(cx, |_, _, cx| cx.notify()).unwrap();
        assert!(
            test_window.frame_wake_count() > baseline,
            "notifying a view in an idle window must wake the frame source"
        );

        // Serving that demand returns to idle without further wakes.
        test_window.simulate_frame_request(RequestFrameOptions::default());
        let baseline = test_window.frame_wake_count();
        test_window.simulate_frame_request(RequestFrameOptions::default());
        assert_eq!(
            test_window.frame_wake_count(),
            baseline,
            "serving demand must return the window to idle"
        );

        // Next-frame callbacks create demand without dirtying the window.
        window
            .update(cx, |_, window, _| window.on_next_frame(|_, _| {}))
            .unwrap();
        assert!(
            test_window.frame_wake_count() > baseline,
            "scheduling a next-frame callback in an idle window must wake the frame source"
        );
    }

    #[gpui::test]
    async fn scheduled_frames_redraw_inactive_app_windows_without_advancing_time(
        cx: &mut TestAppContext,
    ) {
        let window = cx
            .update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)))
            .await
            .unwrap();
        let platform_window = cx.platform().expect_window(window.into());
        cx.run_frame();
        let start = cx.executor().now();
        let draws = platform_window.draw_count();
        window
            .update(cx, |_, window, _| {
                window.on_next_frame(|window, _| window.refresh());
            })
            .unwrap();
        cx.run_frame();
        assert_eq!(platform_window.draw_count(), draws + 1);
        assert_eq!(cx.executor().now(), start);
        cx.run_frame();
        assert_eq!(platform_window.draw_count(), draws + 1);
    }

    /// Throttling must re-arm the frame source so pending callbacks can run
    /// once the scheduler clock reaches the next frame deadline.
    #[gpui::test]
    fn test_pending_next_frame_callbacks_are_not_stranded(cx: &mut TestAppContext) {
        let interval = Duration::from_secs(60);
        let window = cx
            .application_handle()
            .open_window(
                WindowOptions {
                    inactive_frame_interval: Some(interval),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| EmptyView),
            )
            .unwrap();
        let test_window = cx.platform().expect_window(window.into());
        test_window.simulate_frame_request(Default::default());

        let callback_ran = Rc::new(Cell::new(false));
        window
            .update(cx, {
                let callback_ran = callback_ran.clone();
                move |_, window, _| {
                    window.on_next_frame(move |_, _| callback_ran.set(true));
                }
            })
            .unwrap();

        let baseline = test_window.frame_wake_count();
        test_window.simulate_frame_request(Default::default());
        assert!(!callback_ran.get());
        assert!(test_window.frame_wake_count() > baseline);
        cx.advance_clock(interval);
        test_window.simulate_frame_request(Default::default());
        assert!(callback_ran.get());
    }

    #[gpui::test]
    fn test_window_reports_no_raw_handle_instead_of_panicking(cx: &mut TestAppContext) {
        use raw_window_handle::{HandleError, HasDisplayHandle as _, HasWindowHandle as _};

        let window = cx.add_window(|_, _| EmptyView);
        window
            .update(cx, |_, window, _| {
                assert!(matches!(
                    window.window_handle(),
                    Err(HandleError::NotSupported)
                ));
                assert!(matches!(
                    window.display_handle(),
                    Err(HandleError::NotSupported)
                ));
            })
            .unwrap();
    }

    #[gpui::test]
    fn test_appearance_change_runs_after_app_update(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let observed_appearance = Rc::new(Cell::new(None));
        let _subscription = window
            .update(cx, {
                let observed_appearance = observed_appearance.clone();
                move |_, window, _| {
                    window.observe_window_appearance(move |window, _| {
                        observed_appearance.set(Some(window.appearance()));
                    })
                }
            })
            .unwrap();
        let test_window = cx.platform().expect_window(window.into());

        cx.update(|_| {
            test_window.simulate_appearance_change(WindowAppearance::Dark);
            assert_eq!(observed_appearance.get(), None);
        });
        cx.run_until_parked();

        assert_eq!(observed_appearance.get(), Some(WindowAppearance::Dark));
    }

    #[gpui::test]
    fn test_frame_presented_reports_unsupported_and_notifies_observers(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| EmptyView);
        let notified = Rc::new(Cell::new(0));
        let _subscription = window
            .update(cx, {
                let notified = notified.clone();
                move |_, window, cx| {
                    // The test platform has no presentation feedback, so a caller can refuse.
                    assert_eq!(window.presented_frames(), None);
                    window.observe_frame_presented(cx, move |window, _| {
                        assert_eq!(window.presented_frames(), None);
                        notified.set(notified.get() + 1);
                    })
                }
            })
            .unwrap();
        assert_eq!(notified.get(), 0);

        window
            .update(cx, |_, window, cx| window.frame_presented(cx))
            .unwrap();

        assert_eq!(notified.get(), 1);
    }

    // Paint observations are independent of submission receipts and later model values.
    struct FeedbackView {
        revision: Rc<Cell<u64>>,
        painted: Rc<RefCell<Vec<(u64, u64)>>>,
        panic_paint: Rc<Cell<bool>>,
    }

    impl Render for FeedbackView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let revision = self.revision.get();
            let painted = self.painted.clone();
            let panic_paint = self.panic_paint.clone();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    assert!(!panic_paint.get(), "intentional feedback paint failure");
                    window.paint_quad(crate::fill(
                        bounds,
                        hsla(revision as f32 / 100., 1., 0.5, 1.),
                    ));
                    painted.borrow_mut().push((
                        window.current_draw_id().expect("paint has a draw ID"),
                        revision,
                    ));
                },
            )
            .size_full()
        }
    }

    fn feedback_terminal(id: u64) -> crate::FrameTerminal {
        crate::FrameTerminal {
            frame_id: id,
            outcome: crate::FrameOutcome::Presented(crate::PresentationTime {
                timestamp: Some(Duration::from_millis(id * 16)),
                clock_id: Some(1),
            }),
        }
    }

    #[gpui::test]
    fn frame_feedback_retains_scene_draw_across_submission_retry_and_replacement(
        cx: &mut TestAppContext,
    ) {
        use crate::FrameFeedbackEvent::{Submitted, Terminal};
        let revision = Rc::new(Cell::new(10));
        let painted = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let revision = revision.clone();
            let painted = painted.clone();
            move |_, _| FeedbackView {
                revision,
                painted,
                panic_paint: Rc::new(Cell::new(false)),
            }
        });
        let native = cx.platform().expect_window(window.into());
        // Drain initial window dirtiness before testing a retained, unmodified scene.
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        let visual = crate::VisualTestContext::from_window(window.into(), cx);
        visual.platform_window().enable_frame_feedback();
        let events = Rc::new(RefCell::new(Vec::new()));
        let _subscription = window
            .update(cx, {
                let events = events.clone();
                move |_, window, cx| {
                    assert_eq!(window.current_draw_id(), None);
                    window
                        .observe_frame_feedback(cx, move |event, window, _| {
                            assert_eq!(window.current_draw_id(), None);
                            events.borrow_mut().push(event);
                        })
                        .unwrap()
                }
            })
            .unwrap();
        let first_draw = painted.borrow().last().unwrap().0;
        // A mutable model change without paint cannot relabel the retained scene.
        revision.set(20);
        visual
            .platform_window()
            .simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
        assert_eq!(
            *events.borrow(),
            vec![Submitted {
                draw_id: first_draw,
                frame_id: 1
            }]
        );
        let paint_count = painted.borrow().len();
        visual
            .platform_window()
            .simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
        assert_eq!(
            painted.borrow().len(),
            paint_count,
            "retained scene must not repaint"
        );
        assert_eq!(
            events.borrow()[1],
            Submitted {
                draw_id: first_draw,
                frame_id: 2
            }
        );
        assert_eq!(painted.borrow().last().unwrap().1, 10);

        // Actual draw A is replaced before submission by actual draw B.
        let draw_a = AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx);
                window.rendered_frame.frame_id
            })
            .unwrap();
        revision.set(30);
        let draw_b = AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx);
                window.rendered_frame.frame_id
            })
            .unwrap();
        assert_ne!(draw_a, draw_b);
        let count = events.borrow().len();
        visual.platform_window().skip_next_present();
        visual
            .platform_window()
            .simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
        assert_eq!(
            events.borrow().len(),
            count,
            "failed present/recovery skip has no receipt"
        );
        visual
            .platform_window()
            .simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
        assert_eq!(
            events.borrow()[count],
            Submitted {
                draw_id: draw_b,
                frame_id: 3
            }
        );
        assert!(
            !events
                .borrow()
                .iter()
                .any(|event| matches!(event, Submitted { draw_id, .. } if *draw_id == draw_a))
        );
        assert_eq!(*painted.borrow().last().unwrap(), (draw_b, 30));

        for id in [2, 1, 2, 0, 99, 3] {
            visual
                .platform_window()
                .simulate_frame_terminal(feedback_terminal(id));
        }
        assert_eq!(
            &events.borrow()[count + 1..],
            &[
                Terminal(feedback_terminal(2)),
                Terminal(feedback_terminal(1)),
                Terminal(feedback_terminal(3))
            ]
        );
        assert_eq!(
            window
                .update(cx, |_, window, _| window
                    .presented_frames()
                    .unwrap()
                    .presented)
                .unwrap(),
            3
        );
    }

    #[gpui::test]
    fn frame_feedback_discard_drop_reentrant_observer_and_window_close(cx: &mut TestAppContext) {
        use crate::{FrameFeedbackEvent, FrameOutcome, FrameTerminal};
        let window = cx.add_window(|_, _| EmptyView);
        let native = cx.platform().expect_window(window.into());
        assert!(
            window
                .update(cx, |_, window, cx| window
                    .observe_frame_feedback(cx, |_, _, _| {}))
                .unwrap()
                .is_none()
        );
        native.enable_frame_feedback();
        let events = Rc::new(RefCell::new(Vec::new()));
        let subscription = Rc::new(RefCell::new(None::<crate::Subscription>));
        let replacement = Rc::new(RefCell::new(None));
        let replacement_events = Rc::new(RefCell::new(Vec::new()));
        let lifecycle = Rc::new(());
        let weak_lifecycle = Rc::downgrade(&lifecycle);
        let snapshots = Rc::new(Cell::new(0));
        let _old_observer = window
            .update(cx, {
                let snapshots = snapshots.clone();
                move |_, window, cx| {
                    window
                        .observe_frame_presented(cx, move |_, _| snapshots.set(snapshots.get() + 1))
                }
            })
            .unwrap();
        *subscription.borrow_mut() = window
            .update(cx, {
                let events = events.clone();
                let subscription = subscription.clone();
                let replacement = replacement.clone();
                let replacement_events = replacement_events.clone();
                move |_, window, cx| {
                    window.observe_frame_feedback(cx, move |event, window, cx| {
                        events.borrow_mut().push(event);
                        if matches!(event, FrameFeedbackEvent::Terminal(_)) {
                            subscription.borrow_mut().take();
                            let lifecycle = lifecycle.clone();
                            let replacement_events = replacement_events.clone();
                            *replacement.borrow_mut() =
                                window.observe_frame_feedback(cx, move |event, _, _| {
                                    let _ = &lifecycle;
                                    replacement_events.borrow_mut().push(event);
                                });
                        }
                    })
                }
            })
            .unwrap();
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        let discarded = FrameTerminal {
            frame_id: 1,
            outcome: FrameOutcome::Discarded,
        };
        native.simulate_frame_terminal(discarded);
        assert_eq!(
            events.borrow().last(),
            Some(&FrameFeedbackEvent::Terminal(discarded))
        );
        assert!(subscription.borrow().is_none());
        assert_eq!(snapshots.get(), 0);
        let count = events.borrow().len();
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        native.simulate_frame_terminal(feedback_terminal(2));
        assert_eq!(
            events.borrow().len(),
            count,
            "dropped observer must stay dropped"
        );
        assert_eq!(snapshots.get(), 1, "old snapshot observer must coexist");
        assert!(
            matches!(
                replacement_events.borrow().as_slice(),
                [
                    FrameFeedbackEvent::Submitted { draw_id, frame_id: 2 },
                    FrameFeedbackEvent::Terminal(terminal)
                ] if *draw_id > 0 && *terminal == feedback_terminal(2)
            ),
            "replacement observer must receive subsequent Submitted and Terminal"
        );
        assert!(replacement.borrow().is_some());
        assert!(weak_lifecycle.upgrade().is_some());
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        assert!(matches!(
            replacement_events.borrow().last(),
            Some(FrameFeedbackEvent::Submitted { frame_id: 3, .. })
        ));
        let replacement_count = replacement_events.borrow().len();
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        assert!(
            weak_lifecycle.upgrade().is_none(),
            "window removal releases observer captures"
        );
        // A real unanswered submission arrives through the retained backend after close.
        native.simulate_frame_terminal(feedback_terminal(3));
        // The public context also safely ignores terminal delivery to a removed window.
        assert!(cx.platform().window(window.into()).is_none());
        assert_eq!(events.borrow().len(), count);
        assert_eq!(
            replacement_events.borrow().len(),
            replacement_count,
            "closed window must not deliver terminal feedback to replacement"
        );
    }

    #[gpui::test]
    fn gpu_completion_observers_hook_unhook_and_rehook_the_platform(cx: &mut TestAppContext) {
        use crate::GpuCompletion;
        let window = cx.add_window(|_, _| EmptyView);
        let native = cx.platform().expect_window(window.into());
        assert!(
            window
                .update(cx, |_, window, cx| window
                    .observe_gpu_completion(cx, |_, _, _| {}))
                .unwrap()
                .is_none()
        );
        native.enable_frame_feedback();
        assert!(
            window
                .update(cx, |_, window, cx| window
                    .observe_gpu_completion(cx, |_, _, _| {}))
                .unwrap()
                .is_none(),
            "frame feedback without a fence watcher reports no GPU completion"
        );
        native.enable_gpu_completion();
        let completion = GpuCompletion {
            frame_id: 1,
            submitted_at: std::time::Duration::from_millis(1),
            not_before: None,
            completed_at: Some(std::time::Duration::from_millis(2)),
            clock_id: 1,
        };
        let seen = Rc::new(Cell::new(0));
        let first = window
            .update(cx, {
                let seen = seen.clone();
                move |_, window, cx| {
                    window.observe_gpu_completion(cx, move |_, _, _| seen.set(seen.get() + 1))
                }
            })
            .unwrap();
        assert!(first.is_some() && native.gpu_completion_hooked());
        native.simulate_gpu_completion(completion);
        assert_eq!(seen.get(), 1);
        drop(first);
        native.simulate_gpu_completion(completion);
        assert_eq!(seen.get(), 1, "a dropped observer hears nothing");
        assert!(
            !native.gpu_completion_hooked(),
            "the last observer leaving stops the platform tracking frames"
        );
        let again = window
            .update(cx, {
                let seen = seen.clone();
                move |_, window, cx| {
                    window.observe_gpu_completion(cx, move |_, _, _| seen.set(seen.get() + 10))
                }
            })
            .unwrap();
        assert!(again.is_some() && native.gpu_completion_hooked());
        native.simulate_gpu_completion(completion);
        assert_eq!(seen.get(), 11);
    }

    #[gpui::test]
    fn frame_feedback_ids_are_window_local_and_draw_scope_unwinds(cx: &mut TestAppContext) {
        let a = cx.add_window(|_, _| EmptyView);
        let b = cx.add_window(|_, _| EmptyView);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut subscriptions = Vec::new();
        for (label, handle) in [("a", a), ("b", b)] {
            cx.platform()
                .expect_window(handle.into())
                .enable_frame_feedback();
            subscriptions.push(
                handle
                    .update(cx, {
                        let seen = seen.clone();
                        move |_, window, cx| {
                            window
                                .observe_frame_feedback(cx, move |event, _, _| {
                                    seen.borrow_mut().push((label, event))
                                })
                                .unwrap()
                        }
                    })
                    .unwrap(),
            );
            cx.platform()
                .expect_window(handle.into())
                .simulate_frame_request(RequestFrameOptions {
                    require_presentation: true,
                    ..Default::default()
                });
        }
        assert_eq!(seen.borrow().len(), 2);
        assert_eq!(seen.borrow()[0].0, "a");
        assert_eq!(seen.borrow()[1].0, "b");
        for (_, event) in seen.borrow().iter() {
            assert!(matches!(
                event,
                crate::FrameFeedbackEvent::Submitted { frame_id: 1, .. }
            ));
        }
        // The actual draw scope guard, not an injected notification, must clear on panic.
        let panic_paint = Rc::new(Cell::new(false));
        let c = cx.add_window({
            let panic_paint = panic_paint.clone();
            move |_, _| FeedbackView {
                revision: Rc::new(Cell::new(0)),
                painted: Rc::new(RefCell::new(Vec::new())),
                panic_paint,
            }
        });
        let native = cx.platform().expect_window(c.into());
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        native.enable_frame_feedback();
        let retained = c
            .update(cx, |_, window, _| {
                assert!(
                    !window.rendered_frame.scene.quads.is_empty(),
                    "the fixture must paint real scene content"
                );
                window.rendered_frame.frame_id
            })
            .unwrap();
        let receipts = Rc::new(RefCell::new(Vec::new()));
        let _subscription = c
            .update(cx, {
                let receipts = receipts.clone();
                move |_, window, cx| {
                    window
                        .observe_frame_feedback(cx, move |event, _, _| {
                            receipts.borrow_mut().push(event)
                        })
                        .unwrap()
                }
            })
            .unwrap();
        panic_paint.set(true);
        let result = AnyWindowHandle::from(c)
            .update(cx, |_, window, cx| {
                window.refresh();
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| window.draw(cx)));
                assert_eq!(window.current_draw_id(), None);
                result.is_err()
            })
            .unwrap();
        assert!(result);
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        assert_eq!(
            *receipts.borrow(),
            vec![crate::FrameFeedbackEvent::Submitted {
                draw_id: retained,
                frame_id: 1
            }],
            "an incomplete newer draw cannot relabel the previous retained scene"
        );
    }

    #[gpui::test]
    fn queued_frame_callback_wakes_a_parked_render_loop(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Empty);
        let test_window = cx.platform().expect_window(window.into());

        assert!(test_window.simulate_scheduled_frame());
        assert!(test_window.simulate_scheduled_frame());
        assert!(!test_window.frame_scheduled());

        cx.update_window(window.into(), |_, window, _| {
            window.active.set(true);
            window.on_next_frame(|_, _| {});
        })
        .unwrap();
        assert!(
            test_window.frame_scheduled(),
            "queuing work on a parked window must wake the render loop"
        );

        assert!(test_window.simulate_scheduled_frame());
        assert!(
            test_window.frame_scheduled(),
            "presenting the frame must await one compositor callback"
        );
        assert!(test_window.simulate_scheduled_frame());
        assert!(!test_window.frame_scheduled());
    }

    #[gpui::test]
    fn pending_presentation_wakes_a_parked_render_loop(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Empty);
        let test_window = cx.platform().expect_window(window.into());

        assert!(test_window.simulate_scheduled_frame());
        assert!(test_window.simulate_scheduled_frame());
        assert!(!test_window.frame_scheduled());

        cx.update_window(window.into(), |_, window, cx| window.draw(cx))
            .unwrap();

        assert!(
            test_window.frame_scheduled(),
            "a rendered scene awaiting presentation must wake the render loop"
        );
    }

    #[gpui::test]
    fn callback_queued_during_a_frame_requests_a_follow_up(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Empty);
        let test_window = cx.platform().expect_window(window.into());

        let callback_ran = Rc::new(Cell::new(false));
        cx.update_window(window.into(), |_, window, _| {
            let callback_ran = callback_ran.clone();
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, _| callback_ran.set(true));
            });
        })
        .unwrap();

        cx.run_frame();
        assert!(!callback_ran.get());
        assert!(
            test_window.frame_scheduled(),
            "a callback queued mid-frame must schedule a follow-up before the loop parks"
        );

        cx.run_frame();
        assert!(callback_ran.get());
    }

    struct RootView {
        explicit_size: bool,
        child_bounds: Rc<Cell<Bounds<Pixels>>>,
    }

    impl Render for RootView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let child_bounds = self.child_bounds.clone();
            let root = div().flex().flex_col().child(
                canvas(
                    move |bounds, _, _| child_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .size_full(),
            );
            if self.explicit_size {
                root.w(px(300.)).h(px(200.))
            } else {
                root
            }
        }
    }

    #[test]
    fn auto_sized_window_root_fills_the_window() {
        let mut cx = TestAppContext::single();
        let child_bounds = Rc::new(Cell::new(Bounds::default()));
        let window = cx.add_window({
            let child_bounds = child_bounds.clone();
            move |_, _| RootView {
                explicit_size: false,
                child_bounds,
            }
        });

        let viewport_size = cx
            .update_window(window.into(), |_, window, cx| {
                window.draw(cx);
                window.viewport_size()
            })
            .unwrap();

        assert_eq!(child_bounds.get().size, viewport_size);
    }

    #[test]
    fn explicitly_sized_window_root_keeps_its_size() {
        let mut cx = TestAppContext::single();
        let child_bounds = Rc::new(Cell::new(Bounds::default()));
        let window = cx.add_window({
            let child_bounds = child_bounds.clone();
            move |_, _| RootView {
                explicit_size: true,
                child_bounds,
            }
        });

        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx);
        })
        .unwrap();

        assert_eq!(child_bounds.get().size, size(px(300.), px(200.)));
    }

    // Keeps the regression executable on the accepted payload-only base; production methods win when present.
    #[allow(dead_code)]
    trait PayloadOnlyImageProbe: Sized {
        fn with_image(
            self,
            _: std::sync::Arc<[u8]>,
            _: u32,
            _: u32,
            _: u32,
            _: (i32, i32),
        ) -> Result<Self, &'static str> {
            Ok(self)
        }
        fn image(&self) -> Option<&PayloadOnlyImage> {
            None
        }
    }
    impl PayloadOnlyImageProbe for ExternalDragPayload {}

    #[allow(dead_code)]
    struct PayloadOnlyImage;
    #[allow(dead_code)]
    impl PayloadOnlyImage {
        fn rgba(&self) -> &std::sync::Arc<[u8]> {
            unreachable!("base has no image")
        }
        fn width(&self) -> u32 {
            unreachable!("base has no image")
        }
        fn height(&self) -> u32 {
            unreachable!("base has no image")
        }
        fn scale(&self) -> u32 {
            unreachable!("base has no image")
        }
        fn hotspot(&self) -> (i32, i32) {
            unreachable!("base has no image")
        }
    }

    fn drag_image_pixels() -> std::sync::Arc<[u8]> {
        [255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 64, 0, 0, 0, 0].into()
    }

    #[test]
    fn external_drag_image_limits_and_payload_only_compatibility() {
        let payload =
            || ExternalDragPayload::Files(FileDragPaths::new([(PathBuf::from("/file"), false)]));
        assert!(
            payload().image().is_none(),
            "payload-only callers remain valid"
        );
        let pixels = drag_image_pixels();
        for (width, height, scale, hotspot) in [
            (0, 2, 1, (0, 0)),
            (2, 0, 1, (0, 0)),
            (1025, 2, 1, (0, 0)),
            (2, 1025, 1, (0, 0)),
            (2, 2, 0, (0, 0)),
            (2, 2, 9, (0, 0)),
            (2, 2, 1, (-1, 0)),
            (2, 2, 1, (0, -1)),
            (2, 2, 1, (2, 0)),
            (2, 2, 1, (0, 2)),
            (2, 2, 2, (1, 0)),
            (u32::MAX, u32::MAX, 1, (0, 0)),
        ] {
            assert!(
                payload()
                    .with_image(pixels.clone(), width, height, scale, hotspot)
                    .is_err(),
                "invalid drag image accepted: {width}x{height} scale={scale} hotspot={hotspot:?}"
            );
        }
        assert!(
            payload()
                .with_image(vec![0; 15].into(), 2, 2, 1, (0, 0))
                .is_err()
        );
        assert!(
            payload()
                .with_image(vec![0; 17].into(), 2, 2, 1, (0, 0))
                .is_err()
        );
        let image_payload = payload()
            .with_image(pixels.clone(), 2, 2, 2, (0, 0))
            .unwrap();
        let image = image_payload
            .image()
            .expect("image must survive payload construction");
        assert!(std::sync::Arc::ptr_eq(image.rgba(), &pixels));
        assert_eq!(
            (
                image.width(),
                image.height(),
                image.scale(),
                image.hotspot()
            ),
            (2, 2, 2, (0, 0))
        );
        let mime = ExternalDragPayload::Mime(crate::NativeDragPayload {
            data: crate::MimePayload::new(
                [crate::MimeRepresentation::new(
                    "text/plain",
                    b"file".as_slice(),
                )],
                crate::SelectionIntent::Copy,
            ),
            actions: Default::default(),
            source_id: 7,
        });
        assert!(mime.image().is_none());
        let mime = mime.with_image(pixels.clone(), 2, 2, 1, (1, 1)).unwrap();
        assert_eq!(mime.image().unwrap().rgba().as_ref(), pixels.as_ref());
    }

    #[gpui::test]
    fn a11y_root_node_covers_the_window(cx: &mut TestAppContext) {
        let (_, mut cx) = cx.add_window_view(|_, _| crate::EmptyView);
        cx.simulate_accessibility_activation();

        for window_size in [size(px(400.), px(300.)), size(px(250.), px(500.))] {
            cx.simulate_resize(window_size);
            cx.update(|window, cx| {
                window.draw(cx);
                let update = window.a11y.last_tree_update().unwrap();
                let (_, root) = update
                    .nodes
                    .iter()
                    .find(|(id, _)| *id == super::a11y::ROOT_NODE_ID)
                    .unwrap();
                let scale_factor = window.scale_factor();
                assert_eq!(
                    root.bounds(),
                    Some(accesskit::Rect {
                        x0: 0.,
                        y0: 0.,
                        x1: f64::from(window_size.width.0 * scale_factor),
                        y1: f64::from(window_size.height.0 * scale_factor),
                    })
                );
            });
        }
    }

    struct FileDragView {
        path: PathBuf,
        with_image: bool,
        observed_drag_moves: Rc<RefCell<Vec<Point<Pixels>>>>,
        observed_drops: Rc<RefCell<Vec<PathBuf>>>,
    }

    struct FileDropExitView(Rc<Cell<usize>>);

    impl Render for FileDropExitView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().on_file_drop_exit({
                let observed_file_drop_exit = self.0.clone();
                move |_, _, _| observed_file_drop_exit.set(observed_file_drop_exit.get() + 1)
            })
        }
    }

    impl Render for FileDragView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let with_image = self.with_image;
            div()
                .id("file-drag")
                .size_full()
                .on_drag(self.path.clone(), |_, _, _, cx| cx.new(|_| Empty))
                .external_drag_payload(move |path: &PathBuf, _, _| {
                    let payload =
                        ExternalDragPayload::Files(FileDragPaths::new([(path.clone(), true)]));
                    Some(if with_image {
                        payload
                            .with_image(
                                drag_image_pixels().as_ref().repeat(4).into(),
                                4,
                                4,
                                2,
                                (1, 1),
                            )
                            .unwrap()
                    } else {
                        payload
                    })
                })
                .on_drag_move({
                    let observed_drag_moves = self.observed_drag_moves.clone();
                    move |event: &DragMoveEvent<PathBuf>, _, _| {
                        observed_drag_moves.borrow_mut().push(event.event.position);
                    }
                })
                .on_drop({
                    let observed_drops = self.observed_drops.clone();
                    move |path: &PathBuf, _, _| observed_drops.borrow_mut().push(path.clone())
                })
        }
    }

    // A drag whose picture counts its renders, so a test can tell whether the window drew it.
    struct AtStartDragView {
        path: PathBuf,
        with_image: bool,
        pictures: Rc<Cell<usize>>,
        moves: Rc<RefCell<Vec<(Point<Pixels>, bool)>>>,
        drops: Rc<RefCell<Vec<(PathBuf, bool)>>>,
        files: Rc<RefCell<Vec<PathBuf>>>,
        exits: Rc<Cell<usize>>,
    }

    struct CountedPicture(Rc<Cell<usize>>);

    impl Render for CountedPicture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0.set(self.0.get() + 1);
            div().size(px(4.))
        }
    }

    impl Render for AtStartDragView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let with_image = self.with_image;
            let pictures = self.pictures.clone();
            div()
                .id("at-start-drag")
                .size_full()
                .on_drag(self.path.clone(), move |_, _, _, cx| {
                    let pictures = pictures.clone();
                    cx.new(|_| CountedPicture(pictures))
                })
                .external_drag_payload(move |path: &PathBuf, _, _| {
                    let payload =
                        ExternalDragPayload::Files(FileDragPaths::new([(path.clone(), true)]));
                    Some(if with_image {
                        payload
                            .with_image(
                                drag_image_pixels().as_ref().repeat(4).into(),
                                4,
                                4,
                                2,
                                (1, 1),
                            )
                            .unwrap()
                    } else {
                        payload
                    })
                })
                .external_drag_at_start()
                .on_drag_move({
                    let moves = self.moves.clone();
                    move |event: &DragMoveEvent<PathBuf>, _, _| {
                        moves
                            .borrow_mut()
                            .push((event.event.position, event.event.modifiers.shift));
                    }
                })
                .on_mouse_exit({
                    let exits = self.exits.clone();
                    move |_, _, _| exits.set(exits.get() + 1)
                })
                .on_drop({
                    let drops = self.drops.clone();
                    move |path: &PathBuf, window, _| {
                        drops
                            .borrow_mut()
                            .push((path.clone(), window.modifiers().shift))
                    }
                })
                .on_drop({
                    let files = self.files.clone();
                    move |dropped: &ExternalPaths, _, _| {
                        files.borrow_mut().extend_from_slice(dropped.paths())
                    }
                })
        }
    }

    struct AtStart {
        window: AnyWindowHandle,
        pictures: Rc<Cell<usize>>,
        moves: Rc<RefCell<Vec<(Point<Pixels>, bool)>>>,
        drops: Rc<RefCell<Vec<(PathBuf, bool)>>>,
        files: Rc<RefCell<Vec<PathBuf>>>,
        exits: Rc<Cell<usize>>,
    }

    // Presses at (10, 10) and moves to (20, 20), past the threshold and still inside the window.
    fn lift_at_start(cx: &mut TestAppContext, platform: bool, with_image: bool) -> AtStart {
        let pictures = Rc::new(Cell::new(0));
        let moves = Rc::new(RefCell::new(Vec::new()));
        let drops = Rc::new(RefCell::new(Vec::new()));
        let files = Rc::new(RefCell::new(Vec::new()));
        let exits = Rc::new(Cell::new(0));
        let window: AnyWindowHandle = cx
            .add_window({
                let (pictures, moves, drops, files, exits) = (
                    pictures.clone(),
                    moves.clone(),
                    drops.clone(),
                    files.clone(),
                    exits.clone(),
                );
                move |_, _| AtStartDragView {
                    path: PathBuf::from("/tmp/at-start"),
                    with_image,
                    pictures,
                    moves,
                    drops,
                    files,
                    exits,
                }
            })
            .into();
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(platform);
        cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            window.dispatch_event(
                MouseDownEvent {
                    position: point(px(10.), px(10.)),
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseMoveEvent {
                    position: point(px(20.), px(20.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag.is_some(),
                "the threshold move starts the drag"
            );
        })
        .unwrap();
        AtStart {
            window,
            pictures,
            moves,
            drops,
            files,
            exits,
        }
    }

    fn input(cx: &mut TestAppContext, window: AnyWindowHandle, event: PlatformInput) {
        cx.update_window(window, |_, window, cx| {
            window.dispatch_event(event, cx);
        })
        .unwrap();
    }

    fn draw(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.update_window(window, |_, window, cx| {
            window.draw(cx);
        })
        .unwrap();
    }

    #[gpui::test]
    fn drag_at_start_goes_native_at_the_threshold_and_lands_in_its_own_window(
        cx: &mut TestAppContext,
    ) {
        let drag = lift_at_start(cx, true, true);
        let window = drag.window;
        let captured = cx.platform().expect_window(window).external_drag_payloads();
        assert_eq!(
            captured.len(),
            1,
            "the threshold move starts one native drag"
        );
        assert!(
            captured[0].image().is_some(),
            "the native drag keeps its image"
        );
        cx.update_window(window, |_, window, cx| {
            let id = window.handle.window_id();
            assert!(
                cx.active_drag.is_some() && cx.platform_drag_restored_in(id),
                "the drag stays live in its source window while the platform owns it"
            );
            assert!(cx.platform_draws_drag_in(id));
        })
        .unwrap();

        let before = drag.pictures.get();
        draw(cx, window);
        assert_eq!(
            drag.pictures.get(),
            before,
            "the platform draws the image, so the window does not draw the drag view over it"
        );

        // The platform takes the pointer at the start of its drag; that leave is not the drag's.
        input(
            cx,
            window,
            PlatformInput::MouseExited(crate::MouseExitEvent {
                position: point(px(20.), px(20.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
        );
        assert_eq!(drag.exits.get(), 0);

        // The platform enters the source window with the drag's own offer; the live drag answers it.
        input(
            cx,
            window,
            FileDropEvent::OwnDragEntered {
                position: point(px(25.), px(25.)),
                paths: ExternalPaths([PathBuf::from("/tmp/at-start")].into_iter().collect()),
            }
            .to_platform_input(),
        );
        cx.update_window(window, |_, _, cx| {
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<PathBuf>().is_some()),
                "the source window keeps its own drag, not an external paths drag"
            );
        })
        .unwrap();

        // The source keeps keyboard focus, so a key held mid-drag reaches its drag moves and drop.
        input(
            cx,
            window,
            PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers: Modifiers::shift(),
                capslock: Capslock::default(),
            }),
        );
        draw(cx, window);
        input(
            cx,
            window,
            FileDropEvent::Pending {
                position: point(px(30.), px(30.)),
            }
            .to_platform_input(),
        );
        assert_eq!(
            drag.moves.borrow().last(),
            Some(&(point(px(30.), px(30.)), true))
        );
        draw(cx, window);
        input(
            cx,
            window,
            FileDropEvent::Submit {
                position: point(px(30.), px(30.)),
            }
            .to_platform_input(),
        );
        assert_eq!(
            drag.drops.borrow().as_slice(),
            [(PathBuf::from("/tmp/at-start"), true)]
        );
        input(cx, window, FileDropEvent::Ended.to_platform_input());
        cx.update_window(window, |_, window, cx| {
            assert!(cx.active_drag.is_none());
            assert!(!cx.restore_platform_drag(window.handle.window_id()));
        })
        .unwrap();
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .external_drag_payloads()
                .len(),
            1,
            "one gesture, one native drag"
        );
    }

    #[gpui::test]
    fn drag_at_start_leaves_comes_back_and_cancels(cx: &mut TestAppContext) {
        let drag = lift_at_start(cx, true, true);
        let window = drag.window;
        input(cx, window, FileDropEvent::Exited.to_platform_input());
        assert_eq!(
            drag.exits.get(),
            0,
            "no pointer leave was held, so none is delivered"
        );
        cx.update_window(window, |_, window, cx| {
            assert!(
                cx.active_drag.is_none(),
                "leaving suspends the drag with the platform"
            );
            assert!(!cx.platform_draws_drag_in(window.handle.window_id()));
        })
        .unwrap();
        input(
            cx,
            window,
            FileDropEvent::OwnDragEntered {
                position: point(px(30.), px(30.)),
                paths: ExternalPaths([PathBuf::from("/tmp/at-start")].into_iter().collect()),
            }
            .to_platform_input(),
        );
        cx.update_window(window, |_, window, cx| {
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<PathBuf>().is_some()),
                "coming back restores the source's own drag"
            );
            assert!(cx.platform_draws_drag_in(window.handle.window_id()));
            assert!(window.cancel_drag(cx), "Escape ends the native drag");
            assert!(cx.active_drag.is_none());
            assert!(!cx.restore_platform_drag(window.handle.window_id()));
        })
        .unwrap();
        assert!(
            drag.drops.borrow().is_empty(),
            "a cancelled drag drops nothing"
        );
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .external_drag_payloads()
                .len(),
            1
        );
    }

    #[gpui::test]
    fn drag_at_start_refused_stays_in_app_and_goes_native_at_the_edge(cx: &mut TestAppContext) {
        let drag = lift_at_start(cx, false, true);
        let window = drag.window;
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .external_drag_payloads()
                .len(),
            1
        );
        cx.update_window(window, |_, window, cx| {
            assert!(cx.active_drag.is_some());
            assert!(!cx.platform_drag_restored_in(window.handle.window_id()));
        })
        .unwrap();
        let before = drag.pictures.get();
        draw(cx, window);
        assert!(
            drag.pictures.get() > before,
            "an in-app drag draws its own picture"
        );

        // Moves inside the window do not retry; the edge does, with the payload already resolved.
        input(
            cx,
            window,
            MouseMoveEvent {
                position: point(px(40.), px(40.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }
            .to_platform_input(),
        );
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .external_drag_payloads()
                .len(),
            1
        );
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(true);
        input(
            cx,
            window,
            MouseMoveEvent {
                position: point(px(-1.), px(40.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }
            .to_platform_input(),
        );
        let captured = cx.platform().expect_window(window).external_drag_payloads();
        assert_eq!(captured.len(), 2);
        assert_eq!(
            captured[1].image().map(|image| image.rgba().clone()),
            captured[0].image().map(|image| image.rgba().clone())
        );
        cx.update_window(window, |_, _, cx| {
            assert!(
                cx.active_drag.is_none(),
                "past the edge the platform owns the drag"
            );
        })
        .unwrap();
    }

    #[gpui::test]
    fn drag_at_start_without_an_image_still_draws_its_view(cx: &mut TestAppContext) {
        let drag = lift_at_start(cx, true, false);
        cx.update_window(drag.window, |_, window, cx| {
            assert!(cx.platform_drag_restored_in(window.handle.window_id()));
            assert!(!cx.platform_draws_drag_in(window.handle.window_id()));
        })
        .unwrap();
        let before = drag.pictures.get();
        draw(cx, drag.window);
        assert!(drag.pictures.get() > before);
    }

    #[gpui::test]
    fn drag_at_start_released_before_the_platform_takes_it_leaves_no_platform_state(
        cx: &mut TestAppContext,
    ) {
        let drag = lift_at_start(cx, true, true);
        let window = drag.window;
        draw(cx, window);
        // The compositor never took the drag, so the release reaches the window and no Ended follows.
        input(
            cx,
            window,
            crate::MouseUpEvent {
                position: point(px(20.), px(20.)),
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }
            .to_platform_input(),
        );
        assert_eq!(
            drag.drops.borrow().len(),
            1,
            "the release drops in the window"
        );
        cx.update_window(window, |_, window, cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag(
                PathBuf::from("/tmp/next"),
                view,
                point(px(0.), px(0.)),
                None,
            );
            let id = window.handle.window_id();
            assert!(
                !cx.platform_drag_restored_in(id),
                "the next drag is not taken for a platform drag"
            );
            assert!(!cx.platform_draws_drag_in(id));
        })
        .unwrap();
    }

    #[gpui::test]
    fn drag_at_start_delivers_the_pointer_leave_when_the_drag_leaves(cx: &mut TestAppContext) {
        let drag = lift_at_start(cx, true, true);
        let window = drag.window;
        input(
            cx,
            window,
            PlatformInput::MouseExited(crate::MouseExitEvent {
                position: point(px(20.), px(20.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }),
        );
        assert_eq!(
            drag.exits.get(),
            0,
            "the leave at drag start is held while the drag is over its window"
        );
        input(cx, window, FileDropEvent::Exited.to_platform_input());
        assert_eq!(
            drag.exits.get(),
            1,
            "the held leave is delivered once the drag leaves"
        );
        cx.update_window(window, |_, _, cx| {
            assert!(cx.active_drag.is_none(), "the drag left with the platform");
        })
        .unwrap();
        input(
            cx,
            window,
            FileDropEvent::OwnDragEntered {
                position: point(px(30.), px(30.)),
                paths: ExternalPaths([PathBuf::from("/tmp/at-start")].into_iter().collect()),
            }
            .to_platform_input(),
        );
        cx.update_window(window, |_, _, cx| {
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<PathBuf>().is_some()),
                "coming back after the delivered leave restores the source's own drag"
            );
        })
        .unwrap();
        draw(cx, window);
        input(
            cx,
            window,
            FileDropEvent::Submit {
                position: point(px(30.), px(30.)),
            }
            .to_platform_input(),
        );
        assert_eq!(drag.drops.borrow().len(), 1);
        input(cx, window, FileDropEvent::Ended.to_platform_input());
        assert_eq!(drag.exits.get(), 1);
    }

    #[gpui::test]
    fn drag_at_start_escape_over_its_window_owes_no_leave(cx: &mut TestAppContext) {
        let drag = lift_at_start(cx, true, true);
        let window = drag.window;
        let leave = PlatformInput::MouseExited(crate::MouseExitEvent {
            position: point(px(20.), px(20.)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Default::default(),
        });
        input(cx, window, leave.clone());
        cx.update_window(window, |_, window, cx| {
            assert!(window.held_drag_exit.is_some());
            assert!(
                window.cancel_drag(cx),
                "Escape while the drag is over its window"
            );
            assert!(
                window.held_drag_exit.is_none(),
                "the pointer is still over the window, so the held leave is dropped"
            );
        })
        .unwrap();
        assert_eq!(drag.exits.get(), 0);
        // The pointer's later real leave is an ordinary one, since no platform drag is restored.
        input(cx, window, leave);
        assert_eq!(drag.exits.get(), 1);
    }

    #[gpui::test]
    fn a_resolver_that_ends_the_drag_starts_no_platform_drag(cx: &mut TestAppContext) {
        let window: AnyWindowHandle = cx.add_window(|_, _| Empty).into();
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(true);
        cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            let view = cx.new(|_| Empty);
            cx.start_drag(
                PathBuf::from("/tmp/ended"),
                view,
                point(px(0.), px(0.)),
                Some(Box::new(|window, cx| {
                    cx.stop_active_drag(window);
                    Some(ExternalDragPayload::Files(FileDragPaths::new([(
                        PathBuf::from("/tmp/ended"),
                        false,
                    )])))
                })),
            );
            window.dispatch_event(
                MouseMoveEvent {
                    position: point(px(-1.), px(10.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        assert!(
            cx.platform()
                .expect_window(window)
                .external_drag_payloads()
                .is_empty(),
            "a drag the resolver ended is never offered to the platform"
        );
    }

    #[gpui::test]
    fn keyboard_drag_starts_without_a_pointer_gesture(cx: &mut TestAppContext) {
        fn payload(path: PathBuf) -> crate::ExternalDragPayloadSource {
            Box::new(move |_, _| {
                Some(ExternalDragPayload::Files(FileDragPaths::new([(
                    path, false,
                )])))
            })
        }
        let observed_drops = Rc::new(RefCell::new(Vec::new()));
        let path = PathBuf::from("/tmp/keyboard-drag");
        let window: AnyWindowHandle = cx
            .add_window({
                let observed_drops = observed_drops.clone();
                let path = path.clone();
                move |_, _| FileDragView {
                    path,
                    with_image: false,
                    observed_drag_moves: Rc::new(RefCell::new(Vec::new())),
                    observed_drops,
                }
            })
            .into();
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(false);
        let at = point(px(10.), px(10.));
        let refused = cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            window.dispatch_event(
                MouseMoveEvent {
                    position: at,
                    pressed_button: None,
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
            let view = cx.new(|_| Empty);
            cx.start_drag(
                path.clone(),
                view,
                point(px(0.), px(0.)),
                Some(payload(path.clone())),
            );
            assert!(cx.has_active_drag());
            assert!(!window.start_keyboard_external_drag(cx));
            assert!(
                cx.has_active_drag(),
                "a refused platform drag stays in the app"
            );
            window.dispatch_event(
                crate::MouseUpEvent {
                    position: at,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
            assert!(!cx.has_active_drag(), "a click ends the in-app drag");
        });
        assert!(refused.is_ok(), "{refused:?}");
        assert_eq!(*observed_drops.borrow(), vec![path.clone()]);
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .keyboard_drag_payloads()
                .len(),
            1
        );
        assert!(
            cx.platform()
                .expect_window(window)
                .external_drag_payloads()
                .is_empty(),
            "the pointer route is untouched"
        );

        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(true);
        let accepted = cx.update_window(window, |_, window, cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag(
                path.clone(),
                view,
                point(px(0.), px(0.)),
                Some(payload(path.clone())),
            );
            assert!(window.start_keyboard_external_drag(cx));
            assert!(!cx.has_active_drag(), "the platform owns the drag");
            assert!(
                !window.start_keyboard_external_drag(cx),
                "one hand-off per drag"
            );
        });
        assert!(accepted.is_ok(), "{accepted:?}");
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .keyboard_drag_payloads()
                .len(),
            2
        );
    }

    #[gpui::test]
    fn keyboard_drag_retries_after_a_refusal_and_cancels_on_the_platform(cx: &mut TestAppContext) {
        let path = PathBuf::from("/tmp/keyboard-cancel");
        let window: AnyWindowHandle = cx
            .add_window({
                let path = path.clone();
                move |_, _| FileDragView {
                    path,
                    with_image: false,
                    observed_drag_moves: Rc::new(RefCell::new(Vec::new())),
                    observed_drops: Rc::new(RefCell::new(Vec::new())),
                }
            })
            .into();
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(false);
        let resolved = Rc::new(Cell::new(0));
        let refused = cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            let view = cx.new(|_| Empty);
            let payload_path = path.clone();
            let counter = resolved.clone();
            cx.start_drag(
                path.clone(),
                view,
                point(px(0.), px(0.)),
                Some(Box::new(move |_, _| {
                    counter.set(counter.get() + 1);
                    Some(ExternalDragPayload::Files(FileDragPaths::new([(
                        payload_path,
                        false,
                    )])))
                })),
            );
            assert!(!window.start_keyboard_external_drag(cx));
        });
        assert!(refused.is_ok(), "{refused:?}");
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(true);
        let retried = cx.update_window(window, |_, window, cx| {
            assert!(
                window.start_keyboard_external_drag(cx),
                "a refused drag keeps its payload for a retry"
            );
            assert!(!cx.has_active_drag());
            assert!(
                window.cancel_drag(cx),
                "Escape reaches the platform-owned drag"
            );
            assert!(!cx.has_active_drag());
            assert!(
                !cx.restore_platform_drag(window.handle.window_id()),
                "the App's platform-owned record is gone"
            );
            assert!(
                !window.cancel_drag(cx),
                "a second Escape finds no drag anywhere"
            );
            assert!(
                !window.start_keyboard_external_drag(cx),
                "nothing is left to hand off"
            );
        });
        assert!(retried.is_ok(), "{retried:?}");
        assert_eq!(
            resolved.get(),
            1,
            "the resolver ran once across the refusal and the retry"
        );
        assert_eq!(
            cx.platform()
                .expect_window(window)
                .keyboard_drag_payloads()
                .len(),
            2
        );
        assert_eq!(cx.platform().expect_window(window).cancelled_drags(), 2);
    }

    #[gpui::test]
    fn keyboard_drag_never_starts_when_the_resolver_drops_the_drag(cx: &mut TestAppContext) {
        let path = PathBuf::from("/tmp/keyboard-dropped");
        let window: AnyWindowHandle = cx
            .add_window({
                let path = path.clone();
                move |_, _| FileDragView {
                    path,
                    with_image: false,
                    observed_drag_moves: Rc::new(RefCell::new(Vec::new())),
                    observed_drops: Rc::new(RefCell::new(Vec::new())),
                }
            })
            .into();
        cx.platform()
            .expect_window(window)
            .set_start_external_drag_result(true);
        let result = cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            let view = cx.new(|_| Empty);
            let payload_path = path.clone();
            cx.start_drag(
                path.clone(),
                view,
                point(px(0.), px(0.)),
                Some(Box::new(move |window, cx| {
                    cx.stop_active_drag(window);
                    Some(ExternalDragPayload::Files(FileDragPaths::new([(
                        payload_path,
                        false,
                    )])))
                })),
            );
            assert!(!window.start_keyboard_external_drag(cx));
            assert!(!cx.has_active_drag());
            assert!(!window.cancel_drag(cx), "no native drag was started");
        });
        assert!(result.is_ok(), "{result:?}");
        assert!(
            cx.platform()
                .expect_window(window)
                .keyboard_drag_payloads()
                .is_empty(),
            "the platform was never asked"
        );
    }

    #[gpui::test]
    fn file_drag_is_promoted_once_and_restored_in_source_window(cx: &mut TestAppContext) {
        struct Drag {
            window: AnyWindowHandle,
            observed_drag_moves: Rc<RefCell<Vec<Point<Pixels>>>>,
            observed_drops: Rc<RefCell<Vec<PathBuf>>>,
        }

        fn start_drag(
            cx: &mut TestAppContext,
            path: PathBuf,
            platform_result: bool,
            with_image: bool,
        ) -> Drag {
            let observed_drag_moves = Rc::new(RefCell::new(Vec::new()));
            let observed_drops = Rc::new(RefCell::new(Vec::new()));
            let window: AnyWindowHandle = cx
                .add_window({
                    let observed_drag_moves = observed_drag_moves.clone();
                    let observed_drops = observed_drops.clone();
                    move |_, _| FileDragView {
                        path,
                        with_image,
                        observed_drag_moves,
                        observed_drops,
                    }
                })
                .into();
            cx.platform()
                .expect_window(window)
                .set_start_external_drag_result(platform_result);

            let update_result = cx.update_window(window, |_, window, cx| {
                window.draw(cx);
                window.dispatch_event(
                    MouseDownEvent {
                        position: point(px(10.), px(10.)),
                        button: MouseButton::Left,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.dispatch_event(
                    MouseMoveEvent {
                        position: point(px(20.), px(20.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Default::default(),
                    }
                    .to_platform_input(),
                    cx,
                );
                assert!(cx.active_drag.is_some());
            });
            assert!(
                update_result.is_ok(),
                "failed to start drag: {update_result:?}"
            );

            assert!(
                cx.platform()
                    .expect_window(window)
                    .external_drag_files()
                    .is_empty()
            );
            Drag {
                window,
                observed_drag_moves,
                observed_drops,
            }
        }

        let successful_path = PathBuf::from("/tmp/successful-drag");
        let successful = start_drag(cx, successful_path.clone(), true, true);
        let outside_position = point(px(-1.), px(20.));
        let update_result = cx.update_window(successful.window, |_, window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position: outside_position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(cx.active_drag.is_none());
        });
        assert!(
            update_result.is_ok(),
            "failed to promote drag: {update_result:?}"
        );
        assert_eq!(
            cx.platform()
                .expect_window(successful.window)
                .external_drag_files(),
            [(successful_path.clone(), true)]
        );
        let captured = cx
            .platform()
            .expect_window(successful.window)
            .external_drag_payloads();
        assert_eq!(
            captured.len(),
            1,
            "promotion must produce one native request"
        );
        let image = captured[0]
            .image()
            .expect("native promotion dropped the drag image");
        assert_eq!(
            image.rgba().as_ref(),
            drag_image_pixels().as_ref().repeat(4)
        );
        assert_eq!(
            (
                image.width(),
                image.height(),
                image.scale(),
                image.hotspot()
            ),
            (4, 4, 2, (1, 1))
        );
        // Views must still see the move that leaves the window, otherwise they never learn to tear
        // down the drag state they built up while the pointer was inside.
        assert_eq!(
            successful.observed_drag_moves.borrow().last(),
            Some(&outside_position)
        );

        let first_destination_exit_count = Rc::new(Cell::new(0));
        let first_destination: AnyWindowHandle = cx
            .add_window({
                let first_destination_exit_count = first_destination_exit_count.clone();
                move |_, _| FileDropExitView(first_destination_exit_count)
            })
            .into();
        let second_destination_exit_count = Rc::new(Cell::new(0));
        let second_destination: AnyWindowHandle = cx
            .add_window({
                let second_destination_exit_count = second_destination_exit_count.clone();
                move |_, _| FileDropExitView(second_destination_exit_count)
            })
            .into();
        let reentry_position = point(px(30.), px(30.));
        let external_paths = || ExternalPaths([successful_path.clone()].into_iter().collect());
        let update_result = cx.update_window(first_destination, |_, window, cx| {
            window.draw(cx);
            window.dispatch_event(
                FileDropEvent::OwnDragEntered {
                    position: reentry_position,
                    paths: external_paths(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<ExternalPaths>().is_some())
            );
            window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
            assert!(cx.active_drag.is_none());
            assert_eq!(first_destination_exit_count.get(), 1);
            assert_eq!(second_destination_exit_count.get(), 0);
        });
        assert!(
            update_result.is_ok(),
            "failed to handle drag in first destination window: {update_result:?}"
        );

        let update_result = cx.update_window(second_destination, |_, window, cx| {
            window.draw(cx);
            window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse("down").expect("valid keystroke"),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            window.dispatch_event(
                FileDropEvent::OwnDragEntered {
                    position: reentry_position,
                    paths: external_paths(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<ExternalPaths>().is_some())
            );
            assert_eq!(first_destination_exit_count.get(), 1);
            assert_eq!(second_destination_exit_count.get(), 0);

            window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
            assert!(cx.active_drag.is_none());
            assert_eq!(first_destination_exit_count.get(), 1);
            assert_eq!(second_destination_exit_count.get(), 1);
        });
        assert!(
            update_result.is_ok(),
            "failed to handle drag in second destination window: {update_result:?}"
        );

        let update_result = cx.update_window(successful.window, |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::OwnDragEntered {
                    position: reentry_position,
                    paths: external_paths(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<PathBuf>().is_some())
            );
            assert_eq!(
                successful.observed_drag_moves.borrow().last(),
                Some(&reentry_position)
            );

            window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
            assert!(cx.active_drag.is_none());

            window.dispatch_event(
                FileDropEvent::OwnDragEntered {
                    position: reentry_position,
                    paths: external_paths(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<PathBuf>().is_some())
            );

            window.dispatch_event(
                FileDropEvent::Submit {
                    position: reentry_position,
                }
                .to_platform_input(),
                cx,
            );
            assert_eq!(
                successful.observed_drops.borrow().as_slice(),
                std::slice::from_ref(&successful_path)
            );
            assert!(cx.active_drag.is_none());

            window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
            assert!(cx.active_drag.is_none());
            window.dispatch_event(FileDropEvent::Ended.to_platform_input(), cx);
            assert!(cx.active_drag.is_none());

            window.dispatch_event(
                FileDropEvent::Entered {
                    position: reentry_position,
                    paths: external_paths(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<ExternalPaths>().is_some())
            );
            window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
        });
        assert!(
            update_result.is_ok(),
            "failed to restore drag in source window: {update_result:?}"
        );

        let cancelled_path = PathBuf::from("/tmp/cancelled-drag");
        let cancelled = start_drag(cx, cancelled_path.clone(), true, true);
        let update_result = cx.update_window(cancelled.window, |_, window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position: outside_position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(cx.active_drag.is_none());

            window.dispatch_event(
                FileDropEvent::OwnDragEntered {
                    position: reentry_position,
                    paths: ExternalPaths([cancelled_path].into_iter().collect()),
                }
                .to_platform_input(),
                cx,
            );
            assert!(
                cx.active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.value.downcast_ref::<PathBuf>().is_some())
            );
            assert!(cx.stop_active_drag(window));
            assert!(cx.active_drag.is_none());
        });
        assert!(
            update_result.is_ok(),
            "failed to cancel restored drag: {update_result:?}"
        );
        assert!(!cx.update(|cx| cx.end_platform_drag(cancelled.window.window_id())));

        let removed_path = PathBuf::from("/tmp/removed-window-drag");
        let removed = start_drag(cx, removed_path, true, true);
        let removed_window_id = removed.window.window_id();
        let update_result = cx.update_window(removed.window, |_, window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position: outside_position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(cx.active_drag.is_none());
            window.remove_window();
        });
        assert!(
            update_result.is_ok(),
            "failed to remove drag source window: {update_result:?}"
        );
        assert!(!cx.update(|cx| cx.end_platform_drag(removed_window_id)));

        let failed_path = PathBuf::from("/tmp/failed-drag");
        let failed = start_drag(cx, failed_path.clone(), false, true);
        let update_result = cx.update_window(failed.window, |_, window, cx| {
            for x_position in [-1., -2.] {
                window.dispatch_event(
                    MouseMoveEvent {
                        position: point(px(x_position), px(20.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Default::default(),
                    }
                    .to_platform_input(),
                    cx,
                );
            }
            assert!(cx.active_drag.is_some());
        });
        assert!(
            update_result.is_ok(),
            "failed to retain drag after platform failure: {update_result:?}"
        );
        assert_eq!(
            cx.platform()
                .expect_window(failed.window)
                .external_drag_files(),
            [(failed_path, true)]
        );
        assert_eq!(
            cx.platform()
                .expect_window(successful.window)
                .external_drag_payloads()
                .len(),
            1
        );
        assert_eq!(
            cx.platform()
                .expect_window(failed.window)
                .external_drag_payloads()
                .len(),
            1
        );
        cx.update_window(failed.window, |_, window, cx| {
            assert!(cx.stop_active_drag(window));
        })
        .unwrap();
        let legacy_path = PathBuf::from("/tmp/payload-only-drag");
        let legacy = start_drag(cx, legacy_path.clone(), true, false);
        cx.update_window(legacy.window, |_, window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position: outside_position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }
                .to_platform_input(),
                cx,
            );
            assert!(cx.active_drag.is_none());
            window.dispatch_event(FileDropEvent::Ended.to_platform_input(), cx);
        })
        .unwrap();
        assert_eq!(
            cx.platform()
                .expect_window(legacy.window)
                .external_drag_files(),
            [(legacy_path, true)]
        );
        let legacy_capture = cx
            .platform()
            .expect_window(legacy.window)
            .external_drag_payloads();
        assert_eq!(legacy_capture.len(), 1);
        assert!(legacy_capture[0].image().is_none());
    }

    /// Records the files dropped on it.
    struct FileDropView(Rc<RefCell<Vec<PathBuf>>>);

    impl Render for FileDropView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let drops = self.0.clone();
            div()
                .size_full()
                .on_drop(move |files: &ExternalPaths, _, _| {
                    drops.borrow_mut().extend_from_slice(files.paths())
                })
        }
    }

    fn file_drop_window(
        cx: &mut TestAppContext,
        drops: &Rc<RefCell<Vec<PathBuf>>>,
    ) -> AnyWindowHandle {
        let drops = drops.clone();
        cx.add_window(move |_, _| FileDropView(drops)).into()
    }

    fn file_drop_event(cx: &mut TestAppContext, window: AnyWindowHandle, event: FileDropEvent) {
        cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            window.dispatch_event(event.to_platform_input(), cx);
        })
        .unwrap();
    }

    fn file_enters(path: &str) -> FileDropEvent {
        FileDropEvent::Entered {
            position: point(px(30.), px(30.)),
            paths: ExternalPaths([PathBuf::from(path)].into_iter().collect()),
        }
    }

    /// The platform found that the offer is the drag that this app gave to it.
    fn own_file_enters(path: &str) -> FileDropEvent {
        FileDropEvent::OwnDragEntered {
            position: point(px(30.), px(30.)),
            paths: ExternalPaths([PathBuf::from(path)].into_iter().collect()),
        }
    }

    fn drag_file_in(cx: &mut TestAppContext, window: AnyWindowHandle, path: &str) {
        file_drop_event(cx, window, file_enters(path));
    }

    fn drop_file(cx: &mut TestAppContext, window: AnyWindowHandle) {
        let position = point(px(30.), px(30.));
        file_drop_event(cx, window, FileDropEvent::Submit { position });
    }

    fn close_window(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[gpui::test]
    fn the_last_window_takes_the_files_over_it_along(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let drags_at_close = Rc::new(RefCell::new(Vec::new()));
        let _observer = cx.update(|cx| {
            cx.set_quit_mode(crate::QuitMode::Explicit);
            let drags_at_close = drags_at_close.clone();
            cx.on_window_closed(move |cx, _| drags_at_close.borrow_mut().push(cx.has_active_drag()))
        });
        let first = file_drop_window(cx, &drops);
        drag_file_in(cx, first, "/tmp/a");
        assert!(cx.update(|cx| cx.has_active_drag()));

        close_window(cx, first);
        assert_eq!(*drags_at_close.borrow(), [false]);
        assert!(!cx.update(|cx| cx.has_active_drag()));

        let second = file_drop_window(cx, &drops);
        drag_file_in(cx, second, "/tmp/b");
        drop_file(cx, second);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/b")]);
    }

    #[gpui::test]
    fn a_drag_that_follows_a_closed_window_keeps_its_files(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let first = file_drop_window(cx, &drops);
        let second = file_drop_window(cx, &drops);
        drag_file_in(cx, first, "/tmp/a");
        close_window(cx, first);
        drag_file_in(cx, second, "/tmp/b");
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.has_active_drag()));
        drop_file(cx, second);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/b")]);
    }

    #[gpui::test]
    fn closing_another_window_keeps_the_drag(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let target = file_drop_window(cx, &drops);
        let left = file_drop_window(cx, &drops);
        let unrelated = file_drop_window(cx, &drops);
        // The files left this window before they entered the target.
        drag_file_in(cx, left, "/tmp/a");
        file_drop_event(cx, left, FileDropEvent::Exited);
        drag_file_in(cx, target, "/tmp/a");
        close_window(cx, left);
        close_window(cx, unrelated);
        assert!(cx.update(|cx| cx.has_active_drag()));
        drop_file(cx, target);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/a")]);

        // A drag that began in the app belongs to no window.
        let last = file_drop_window(cx, &drops);
        cx.update(|cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag((), view, Point::default(), None);
        });
        close_window(cx, last);
        assert!(cx.update(|cx| cx.has_active_drag()));
        cx.update_window(target, |_, window, cx| assert!(cx.stop_active_drag(window)))
            .unwrap();
    }

    /// Runs its hook once, from the `can_drop` predicate that a draw calls.
    struct PredicateView(Rc<RefCell<Option<Box<dyn FnOnce(&mut App)>>>>);

    impl Render for PredicateView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let hook = self.0.clone();
            // Without a drop listener the element has no hitbox, and the predicate is not called.
            div()
                .size_full()
                .on_drop(|_: &ExternalPaths, _, _| {})
                .can_drop(move |_, _, cx| {
                    let hook = hook.borrow_mut().take();
                    if let Some(hook) = hook {
                        hook(cx);
                    }
                    true
                })
        }
    }

    /// Draws a new window whose `can_drop` predicate calls `hook`.
    fn draw_with_predicate(cx: &mut TestAppContext, hook: impl FnOnce(&mut App) + 'static) {
        let slot = Rc::new(RefCell::new(None));
        let view = PredicateView(slot.clone());
        let window = cx.add_window(move |_, _| view);
        *slot.borrow_mut() = Some(Box::new(hook) as Box<dyn FnOnce(&mut App)>);
        cx.update_window(window.into(), |_, window, cx| window.draw(cx))
            .unwrap();
        assert!(slot.borrow().is_none(), "the predicate did not run");
    }

    fn remove_window(cx: &mut App, window: AnyWindowHandle) {
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[gpui::test]
    fn a_predicate_that_closes_the_receiving_window_ends_its_drag(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let drags_at_close = Rc::new(RefCell::new(Vec::new()));
        let _observer = cx.update(|cx| {
            cx.set_quit_mode(crate::QuitMode::Explicit);
            let drags_at_close = drags_at_close.clone();
            cx.on_window_closed(move |cx, _| drags_at_close.borrow_mut().push(cx.has_active_drag()))
        });
        let first = file_drop_window(cx, &drops);
        drag_file_in(cx, first, "/tmp/a");
        assert!(cx.update(|cx| cx.has_active_drag()));

        draw_with_predicate(cx, move |cx| remove_window(cx, first));
        assert_eq!(*drags_at_close.borrow(), [false]);
        assert!(!cx.update(|cx| cx.has_active_drag()));

        let second = file_drop_window(cx, &drops);
        drag_file_in(cx, second, "/tmp/b");
        drop_file(cx, second);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/b")]);
    }

    #[gpui::test]
    fn a_predicate_that_closes_no_or_another_window_keeps_the_drag(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let target = file_drop_window(cx, &drops);
        let unrelated = file_drop_window(cx, &drops);
        drag_file_in(cx, target, "/tmp/a");
        draw_with_predicate(cx, |_| {});
        assert!(cx.update(|cx| cx.has_active_drag()));
        draw_with_predicate(cx, move |cx| remove_window(cx, unrelated));
        assert!(cx.update(|cx| cx.has_active_drag()));
        drop_file(cx, target);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/a")]);
    }

    #[gpui::test]
    fn a_predicate_that_closes_the_source_window_ends_its_platform_drag(cx: &mut TestAppContext) {
        let source = file_drop_window(cx, &Rc::default());
        cx.update(|cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag((), view, Point::default(), None);
            assert!(cx.keep_active_drag_with_platform(source.window_id(), false));
        });
        draw_with_predicate(cx, |_| {});
        assert!(cx.update(|cx| cx.has_active_drag()));
        draw_with_predicate(cx, move |cx| remove_window(cx, source));
        assert!(!cx.update(|cx| cx.has_active_drag()));
    }

    /// Starts a drag of the number 2 when it is drawn as the drag of the number 1.
    struct ReplacingDragView;

    impl Render for ReplacingDragView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let view = cx.new(|_| Empty);
            cx.start_drag(2, view, Point::default(), None);
            Empty
        }
    }

    #[gpui::test]
    fn a_drag_that_starts_during_a_draw_replaces_the_old_one(cx: &mut TestAppContext) {
        fn dragged(cx: &mut TestAppContext) -> Option<i32> {
            cx.update(|cx| cx.active_drag.as_ref()?.value.downcast_ref().copied())
        }
        cx.update(|cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag(1, view, Point::default(), None);
        });
        draw_with_predicate(cx, |cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag(2, view, Point::default(), None);
        });
        assert_eq!(dragged(cx), Some(2));

        let window = file_drop_window(cx, &Rc::default());
        cx.update(|cx| {
            let view = cx.new(|_| ReplacingDragView);
            cx.start_drag(1, view, Point::default(), None);
        });
        cx.update_window(window, |_, window, cx| window.draw(cx))
            .unwrap();
        assert_eq!(dragged(cx), Some(2));
        cx.update_window(window, |_, window, cx| assert!(cx.stop_active_drag(window)))
            .unwrap();
    }

    fn file_payload(path: &str) -> ExternalDragPayload {
        ExternalDragPayload::Files(FileDragPaths::new([(PathBuf::from(path), false)]))
    }

    /// Starts an in-app drag of `path`, which can also go to the platform.
    fn start_path_drag(cx: &mut App, path: &'static str) {
        let view = cx.new(|_| Empty);
        let payload: crate::ExternalDragPayloadSource =
            Box::new(move |_, _| Some(file_payload(path)));
        cx.start_drag(PathBuf::from(path), view, Point::default(), Some(payload));
    }

    fn dragged_path(cx: &mut TestAppContext) -> Option<PathBuf> {
        cx.update(|cx| cx.active_drag.as_ref()?.value.downcast_ref().cloned())
    }

    fn stop_drag(cx: &mut App, window: AnyWindowHandle) {
        window
            .update(cx, |_, window, cx| cx.stop_active_drag(window))
            .unwrap();
    }

    /// Runs its hook once, when it is drawn as the view of a drag.
    struct HookDragView(Option<Box<dyn FnOnce(&mut Window, &mut App)>>);

    impl Render for HookDragView {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if let Some(hook) = self.0.take() {
                hook(window, cx);
            }
            Empty
        }
    }

    /// Draws `window` with a drag of `path` whose view calls `hook`.
    fn draw_drag_view(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        path: &str,
        hook: impl FnOnce(&mut Window, &mut App) + 'static,
    ) {
        cx.update(|cx| {
            let view = cx.new(|_| HookDragView(Some(Box::new(hook))));
            cx.start_drag(PathBuf::from(path), view, Point::default(), None);
        });
        draw(cx, window);
    }

    /// Lifts `/tmp/at-start` with the platform, then starts `/tmp/b` while another window is drawn.
    fn replace_platform_drag(cx: &mut TestAppContext) -> AtStart {
        let drag = lift_at_start(cx, true, true);
        draw_with_predicate(cx, |cx| start_path_drag(cx, "/tmp/b"));
        draw(cx, drag.window);
        drag
    }

    fn end_drag(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.update(|cx| stop_drag(cx, window));
        assert_eq!(dragged_path(cx), None);
    }

    #[gpui::test]
    fn a_replaced_platform_drag_does_not_drop_the_new_one(cx: &mut TestAppContext) {
        let drag = replace_platform_drag(cx);
        let position = point(px(30.), px(30.));
        let submit = FileDropEvent::Submit { position };
        input(cx, drag.window, submit.to_platform_input());
        assert!(drag.drops.borrow().is_empty(), "the platform offered no b");
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));

        // A release of its own still drops the new drag.
        draw(cx, drag.window);
        let release = MouseUpEvent {
            position,
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 1,
        };
        input(cx, drag.window, release.to_platform_input());
        assert_eq!(*drag.drops.borrow(), [(PathBuf::from("/tmp/b"), false)]);
        assert_eq!(dragged_path(cx), None);
    }

    #[gpui::test]
    fn a_replaced_platform_drag_does_not_end_the_new_one(cx: &mut TestAppContext) {
        let source = replace_platform_drag(cx).window;
        let returned = own_file_enters("/tmp/at-start");
        for event in [FileDropEvent::Ended, FileDropEvent::Exited, returned] {
            input(cx, source, event.clone().to_platform_input());
            let b = Some(PathBuf::from("/tmp/b"));
            assert_eq!(dragged_path(cx), b, "after {event:?}");
        }
        end_drag(cx, source);
    }

    #[gpui::test]
    fn closing_the_source_of_a_replaced_drag_keeps_the_new_one(cx: &mut TestAppContext) {
        let source = replace_platform_drag(cx).window;
        close_window(cx, source);
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));
        let last = file_drop_window(cx, &Rc::default());
        end_drag(cx, last);
    }

    #[gpui::test]
    fn a_predicate_that_replaces_a_drag_and_closes_its_source_keeps_the_new_one(
        cx: &mut TestAppContext,
    ) {
        let source = lift_at_start(cx, true, true).window;
        draw_with_predicate(cx, move |cx| {
            start_path_drag(cx, "/tmp/b");
            remove_window(cx, source);
        });
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));
        let last = file_drop_window(cx, &Rc::default());
        end_drag(cx, last);
    }

    #[gpui::test]
    fn a_replaced_platform_drag_that_comes_back_leaves_the_new_one(cx: &mut TestAppContext) {
        let source = file_drop_window(cx, &Rc::default());
        cx.update(|cx| {
            start_path_drag(cx, "/tmp/a");
            assert!(cx.hand_active_drag_to_platform(source.window_id(), false));
            start_path_drag(cx, "/tmp/b");
        });
        file_drop_event(cx, source, own_file_enters("/tmp/a"));
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));
        end_drag(cx, source);
    }

    #[gpui::test]
    fn the_end_of_a_platform_drag_keeps_files_over_another_window(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let source = file_drop_window(cx, &drops);
        let target = file_drop_window(cx, &drops);
        cx.update(|cx| {
            start_path_drag(cx, "/tmp/a");
            assert!(cx.hand_active_drag_to_platform(source.window_id(), false));
        });
        // The first drag was dropped in another app, which reports the end late.
        drag_file_in(cx, target, "/tmp/next");
        file_drop_event(cx, source, FileDropEvent::Ended);
        drop_file(cx, target);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/next")]);
    }

    #[gpui::test]
    fn a_platform_drag_that_skips_its_exit_drops_files_in_the_next_window(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let source = file_drop_window(cx, &drops);
        let target = file_drop_window(cx, &drops);
        cx.update(|cx| {
            start_path_drag(cx, "/tmp/a");
            assert!(cx.keep_active_drag_with_platform(source.window_id(), false));
        });
        file_drop_event(cx, target, own_file_enters("/tmp/a"));
        file_drop_event(cx, source, FileDropEvent::Exited);
        drop_file(cx, target);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/a")]);
        file_drop_event(cx, source, FileDropEvent::Ended);
        assert!(!cx.update(|cx| cx.has_active_drag()));
    }

    /// Lifts `/tmp/at-start`, which is then dropped in another app that does not finish yet.
    /// The source window may not have heard that the drag left it.
    fn drop_at_start_elsewhere(cx: &mut TestAppContext, exited: bool) -> AtStart {
        let drag = lift_at_start(cx, true, true);
        if exited {
            file_drop_event(cx, drag.window, FileDropEvent::Exited);
        }
        drag
    }

    #[gpui::test]
    fn a_new_offer_in_the_old_source_window_drops_only_its_own_files(cx: &mut TestAppContext) {
        // The path of the old drag does not make a new offer the old drag.
        for (exited, path) in [
            (true, "/tmp/next"),
            (false, "/tmp/next"),
            (true, "/tmp/at-start"),
        ] {
            let drag = drop_at_start_elsewhere(cx, exited);
            drag_file_in(cx, drag.window, path);
            assert_eq!(dragged_path(cx), None, "the old drag came back");
            drop_file(cx, drag.window);
            file_drop_event(cx, drag.window, FileDropEvent::Ended);
            assert!(drag.drops.borrow().is_empty(), "the old drag was dropped");
            assert_eq!(*drag.files.borrow(), [PathBuf::from(path)]);
            assert!(!cx.update(|cx| cx.has_active_drag()));
        }
    }

    #[gpui::test]
    fn the_late_end_of_a_platform_drag_keeps_a_new_offer_in_its_source_window(
        cx: &mut TestAppContext,
    ) {
        for exited in [true, false] {
            let drag = drop_at_start_elsewhere(cx, exited);
            drag_file_in(cx, drag.window, "/tmp/next");
            file_drop_event(cx, drag.window, FileDropEvent::Ended);
            drop_file(cx, drag.window);
            assert!(drag.drops.borrow().is_empty(), "the old drag was dropped");
            assert_eq!(*drag.files.borrow(), [PathBuf::from("/tmp/next")]);
        }
    }

    #[gpui::test]
    fn a_new_offer_that_leaves_delivers_the_held_pointer_leave(cx: &mut TestAppContext) {
        let drag = lift_at_start(cx, true, true);
        let leave = crate::MouseExitEvent {
            position: point(px(20.), px(20.)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Default::default(),
        };
        input(cx, drag.window, PlatformInput::MouseExited(leave));
        drag_file_in(cx, drag.window, "/tmp/next");
        assert_eq!(drag.exits.get(), 0);
        file_drop_event(cx, drag.window, FileDropEvent::Exited);
        assert_eq!(drag.exits.get(), 1);
        file_drop_event(cx, drag.window, FileDropEvent::Ended);
        assert!(!cx.update(|cx| cx.has_active_drag()));
    }

    fn release() -> PlatformInput {
        PlatformInput::MouseUp(MouseUpEvent {
            position: point(px(30.), px(30.)),
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 1,
        })
    }

    /// Sends `event` to `window` while the draw of another window has the active drag out of its slot.
    fn input_during_a_draw(cx: &mut TestAppContext, window: AnyWindowHandle, event: PlatformInput) {
        draw_with_predicate(cx, move |cx| {
            window
                .update(cx, |_, window, cx| {
                    window.dispatch_event(event, cx);
                })
                .unwrap()
        });
    }

    #[gpui::test]
    fn a_new_offer_during_a_draw_drops_only_its_own_files(cx: &mut TestAppContext) {
        let position = point(px(30.), px(30.));
        for ends_before_the_drop in [true, false] {
            let drag = drop_at_start_elsewhere(cx, false);
            input_during_a_draw(
                cx,
                drag.window,
                file_enters("/tmp/next").to_platform_input(),
            );
            assert_eq!(dragged_path(cx), None, "the draw put the old drag back");
            if ends_before_the_drop {
                file_drop_event(cx, drag.window, FileDropEvent::Ended);
            }
            file_drop_event(cx, drag.window, FileDropEvent::Pending { position });
            drop_file(cx, drag.window);
            if !ends_before_the_drop {
                file_drop_event(cx, drag.window, FileDropEvent::Ended);
            }
            assert!(drag.drops.borrow().is_empty(), "the old drag was dropped");
            assert_eq!(*drag.files.borrow(), [PathBuf::from("/tmp/next")]);
            assert!(!cx.update(|cx| cx.has_active_drag()));
        }
    }

    #[gpui::test]
    fn a_platform_drag_that_enters_another_window_during_a_draw_drops_its_files(
        cx: &mut TestAppContext,
    ) {
        let source = drop_at_start_elsewhere(cx, false).window;
        let drops = Rc::default();
        let target = file_drop_window(cx, &drops);
        draw(cx, target);
        input_during_a_draw(
            cx,
            target,
            own_file_enters("/tmp/at-start").to_platform_input(),
        );
        file_drop_event(cx, source, FileDropEvent::Exited);
        drop_file(cx, target);
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/at-start")]);
        file_drop_event(cx, source, FileDropEvent::Ended);
        assert!(!cx.update(|cx| cx.has_active_drag()));
    }

    /// Drags a file into a window, then sends `event` to it while a draw has the file out of its slot.
    fn release_during_a_draw(cx: &mut TestAppContext, event: PlatformInput) {
        let drops = Rc::default();
        let receiver = file_drop_window(cx, &drops);
        drag_file_in(cx, receiver, "/tmp/a");
        draw(cx, receiver);
        input_during_a_draw(cx, receiver, event);
        assert!(!cx.update(|cx| cx.has_active_drag()), "the file came back");
        draw(cx, receiver);
        input(cx, receiver, release());
        assert!(drops.borrow().is_empty(), "a later release dropped it");
    }

    #[gpui::test]
    fn a_platform_drop_during_a_draw_ends_the_drag(cx: &mut TestAppContext) {
        let position = point(px(30.), px(30.));
        release_during_a_draw(cx, FileDropEvent::Submit { position }.to_platform_input());
    }

    #[gpui::test]
    fn a_mouse_up_during_a_draw_ends_the_drag(cx: &mut TestAppContext) {
        release_during_a_draw(cx, release());
    }

    /// Sends `event` of a replaced platform drag, which must not reach the new drag or give it to the platform.
    fn assert_new_drag_ignores(cx: &mut TestAppContext, event: FileDropEvent) {
        let drag = replace_platform_drag(cx);
        let offers = |cx: &mut TestAppContext| {
            cx.platform()
                .expect_window(drag.window)
                .external_drag_payloads()
        };
        drag.moves.borrow_mut().clear();
        input(cx, drag.window, event.clone().to_platform_input());
        assert!(drag.moves.borrow().is_empty(), "{event:?} moved the drag");
        assert_eq!(offers(cx).len(), 1, "{event:?} gave the drag away");
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));

        // Its own move past the edge still gives it to the platform.
        let leave = MouseMoveEvent {
            position: point(px(-1.), px(30.)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Default::default(),
        };
        input(cx, drag.window, leave.to_platform_input());
        assert_eq!(drag.moves.borrow().len(), 1);
        assert_eq!(offers(cx).len(), 2);
        file_drop_event(cx, drag.window, FileDropEvent::Ended);
    }

    /// A position over the window and one past its edge.
    fn inside_and_outside() -> [Point<Pixels>; 2] {
        [point(px(30.), px(30.)), point(px(-1.), px(30.))]
    }

    #[gpui::test]
    fn a_replaced_platform_drag_that_enters_does_not_move_the_new_one(cx: &mut TestAppContext) {
        for position in inside_and_outside() {
            let paths = ExternalPaths([PathBuf::from("/tmp/at-start")].into_iter().collect());
            let entered = FileDropEvent::Entered {
                position,
                paths: paths.clone(),
            };
            assert_new_drag_ignores(cx, entered);
            assert_new_drag_ignores(cx, FileDropEvent::OwnDragEntered { position, paths });
        }
    }

    #[gpui::test]
    fn a_replaced_platform_drag_that_moves_does_not_move_the_new_one(cx: &mut TestAppContext) {
        for position in inside_and_outside() {
            assert_new_drag_ignores(cx, FileDropEvent::Pending { position });
        }
    }

    #[gpui::test]
    fn a_view_is_made_only_for_files_that_become_the_active_drag(cx: &mut TestAppContext) {
        let views = Rc::new(Cell::new(0));
        let _observer = cx.update(|cx| {
            let views = views.clone();
            cx.observe_new::<ExternalPaths>(move |_, _, _| views.set(views.get() + 1))
        });
        let source = replace_platform_drag(cx).window;
        drag_file_in(cx, source, "/tmp/next");
        assert_eq!(views.get(), 0, "the app's own drag stayed active");
        end_drag(cx, source);
        drag_file_in(cx, source, "/tmp/next");
        assert_eq!(views.get(), 1);
        file_drop_event(cx, source, FileDropEvent::Exited);
    }

    /// Drops the platform's files in `window` and returns whether the app accepted them.
    fn submit(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
        let position = point(px(30.), px(30.));
        cx.update_window(window, |_, window, cx| {
            window.draw(cx);
            let submit = FileDropEvent::Submit { position }.to_platform_input();
            window.dispatch_event(submit, cx).file_drop_accepted
        })
        .unwrap()
    }

    #[gpui::test]
    fn a_platform_drop_is_accepted_only_if_it_releases_the_platforms_drag(cx: &mut TestAppContext) {
        let drops = Rc::default();
        let target = file_drop_window(cx, &drops);
        drag_file_in(cx, target, "/tmp/a");
        assert!(submit(cx, target));
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/a")]);

        // No listener has to take the files.
        let plain: AnyWindowHandle = cx.add_window(|_, _| Empty).into();
        drag_file_in(cx, plain, "/tmp/a");
        assert!(submit(cx, plain));

        // A drag that starts in the app replaces the files, and may end before the platform drops them.
        for stopped in [false, true] {
            drag_file_in(cx, target, "/tmp/a");
            cx.update(|cx| start_path_drag(cx, "/tmp/b"));
            if stopped {
                end_drag(cx, target);
            }
            assert!(!submit(cx, target));
            let left = (!stopped).then(|| PathBuf::from("/tmp/b"));
            assert_eq!(dragged_path(cx), left);
            cx.update(|cx| stop_drag(cx, target));
        }
        assert_eq!(*drops.borrow(), [PathBuf::from("/tmp/a")]);

        // Nor are they released if a listener replaces them during the mouse up.
        let replacing: AnyWindowHandle = cx.add_window(|_, _| ReplacingListeners::default()).into();
        drag_file_in(cx, replacing, "/tmp/a");
        draw(cx, replacing);
        assert!(!submit(cx, replacing));
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));
        end_drag(cx, replacing);
    }

    #[gpui::test]
    fn a_refused_offer_makes_no_input_after_the_drag_that_refused_it(cx: &mut TestAppContext) {
        for during_a_draw in [false, true] {
            let mouse_moves = Rc::new(Cell::new(0));
            let view = ReplacingListeners {
                mouse_moves: mouse_moves.clone(),
                ..Default::default()
            };
            let window: AnyWindowHandle = cx.add_window(|_, _| view).into();
            cx.update(|cx| start_path_drag(cx, "/tmp/local"));
            draw(cx, window);
            let refused = file_enters("/tmp/refused").to_platform_input();
            if during_a_draw {
                input_during_a_draw(cx, window, refused);
            } else {
                input(cx, window, refused);
            }
            assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/local")));
            end_drag(cx, window);

            let position = point(px(30.), px(30.));
            file_drop_event(cx, window, FileDropEvent::Pending { position });
            assert_eq!(mouse_moves.get(), 0);
            assert!(!submit(cx, window));
            assert_eq!(dragged_path(cx), None, "a mouse up listener ran");

            // The next offer is a new one, which the app can take.
            drag_file_in(cx, window, "/tmp/next");
            file_drop_event(cx, window, FileDropEvent::Pending { position });
            assert_eq!(mouse_moves.get(), 2);
            file_drop_event(cx, window, FileDropEvent::Exited);
        }
    }

    /// Starts a drag of `/tmp/b` on a mouse up, and on a move of dragged files if `on_move` says so.
    #[derive(Default)]
    struct ReplacingListeners {
        on_move: bool,
        moves: Rc<Cell<usize>>,
        mouse_moves: Rc<Cell<usize>>,
    }

    impl Render for ReplacingListeners {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (on_move, moves) = (self.on_move, self.moves.clone());
            let mouse_moves = self.mouse_moves.clone();
            div()
                .size_full()
                .on_mouse_move(move |_, _, _| mouse_moves.set(mouse_moves.get() + 1))
                .capture_any_mouse_up(|_, _, cx| start_path_drag(cx, "/tmp/b"))
                .on_drag_move(move |_: &DragMoveEvent<ExternalPaths>, _, cx| {
                    if on_move {
                        start_path_drag(cx, "/tmp/b");
                    }
                })
                .on_drag_move(move |_: &DragMoveEvent<PathBuf>, _, _| moves.set(moves.get() + 1))
        }
    }

    #[gpui::test]
    fn a_platform_move_does_not_move_a_drag_that_starts_during_it(cx: &mut TestAppContext) {
        for position in inside_and_outside() {
            let moves = Rc::new(Cell::new(0));
            let view = ReplacingListeners {
                on_move: true,
                moves: moves.clone(),
                ..Default::default()
            };
            let window: AnyWindowHandle = cx.add_window(|_, _| view).into();
            cx.platform()
                .expect_window(window)
                .set_start_external_drag_result(true);
            let paths = ExternalPaths([PathBuf::from("/tmp/a")].into_iter().collect());
            file_drop_event(cx, window, FileDropEvent::Entered { position, paths });
            assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));
            assert_eq!(moves.get(), 0);
            assert!(
                cx.platform()
                    .expect_window(window)
                    .external_drag_payloads()
                    .is_empty()
            );
            end_drag(cx, window);
        }
    }

    /// Replaces the active drag with `/tmp/2` and gives that one to the platform.
    fn hand_over_new_drag(window: &mut Window, cx: &mut App) {
        start_path_drag(cx, "/tmp/2");
        assert!(window.start_keyboard_external_drag(cx));
    }

    fn assert_new_drag_is_with_platform(cx: &mut TestAppContext, source: AnyWindowHandle) {
        assert!(!cx.update(|cx| cx.has_active_drag()), "drag 1 came back");
        file_drop_event(cx, source, own_file_enters("/tmp/2"));
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/2")));
        file_drop_event(cx, source, FileDropEvent::Ended);
        assert_eq!(dragged_path(cx), None);
    }

    #[gpui::test]
    fn a_predicate_that_gives_the_platform_a_new_drag_ends_the_old_one(cx: &mut TestAppContext) {
        let source = file_drop_window(cx, &Rc::default());
        cx.platform()
            .expect_window(source)
            .set_start_external_drag_result(true);
        cx.update(|cx| start_path_drag(cx, "/tmp/1"));
        draw_with_predicate(cx, move |cx| {
            source
                .update(cx, |_, window, cx| hand_over_new_drag(window, cx))
                .unwrap()
        });
        assert_new_drag_is_with_platform(cx, source);
    }

    #[gpui::test]
    fn a_drag_view_that_gives_the_platform_a_new_drag_ends_the_old_one(cx: &mut TestAppContext) {
        let source = file_drop_window(cx, &Rc::default());
        cx.platform()
            .expect_window(source)
            .set_start_external_drag_result(true);
        draw_drag_view(cx, source, "/tmp/1", hand_over_new_drag);
        assert_new_drag_is_with_platform(cx, source);
    }

    #[gpui::test]
    fn a_predicate_that_stops_the_drag_ends_it(cx: &mut TestAppContext) {
        let window = file_drop_window(cx, &Rc::default());
        cx.update(|cx| start_path_drag(cx, "/tmp/1"));
        draw_with_predicate(cx, move |cx| stop_drag(cx, window));
        assert_eq!(dragged_path(cx), None);
    }

    #[gpui::test]
    fn a_predicate_that_stops_dragged_files_ends_them(cx: &mut TestAppContext) {
        let window = file_drop_window(cx, &Rc::default());
        drag_file_in(cx, window, "/tmp/files");
        draw_with_predicate(cx, move |cx| stop_drag(cx, window));
        assert!(!cx.update(|cx| cx.has_active_drag()));
    }

    #[gpui::test]
    fn a_predicate_that_starts_and_stops_a_new_drag_ends_both(cx: &mut TestAppContext) {
        let window = file_drop_window(cx, &Rc::default());
        cx.update(|cx| start_path_drag(cx, "/tmp/1"));
        draw_with_predicate(cx, move |cx| {
            start_path_drag(cx, "/tmp/2");
            stop_drag(cx, window);
        });
        assert_eq!(dragged_path(cx), None);
    }

    #[gpui::test]
    fn a_drag_view_that_stops_the_drag_ends_it(cx: &mut TestAppContext) {
        let window = file_drop_window(cx, &Rc::default());
        draw_drag_view(cx, window, "/tmp/1", |window, cx| {
            cx.stop_active_drag(window);
        });
        assert_eq!(dragged_path(cx), None);
    }

    /// Starts a drag of `/tmp/1` whose payload callback replaces it with a drag of `/tmp/2`.
    fn start_drag_replaced_by_its_payload(cx: &mut App) {
        let view = cx.new(|_| Empty);
        let payload: crate::ExternalDragPayloadSource = Box::new(|_, cx| {
            start_path_drag(cx, "/tmp/2");
            Some(file_payload("/tmp/1"))
        });
        let path = PathBuf::from("/tmp/1");
        cx.start_drag(path, view, Point::default(), Some(payload));
    }

    fn assert_offered_only_the_new_drag(payloads: &[ExternalDragPayload]) {
        let [ExternalDragPayload::Files(files)] = payloads else {
            panic!("expected one file payload, got {}", payloads.len());
        };
        assert_eq!(files.entries(), [(PathBuf::from("/tmp/2"), false)]);
    }

    #[gpui::test]
    fn a_keyboard_payload_never_goes_out_with_a_newer_drag(cx: &mut TestAppContext) {
        for accepted in [false, true] {
            let window = file_drop_window(cx, &Rc::default());
            cx.platform()
                .expect_window(window)
                .set_start_external_drag_result(accepted);
            cx.update_window(window, |_, window, cx| {
                start_drag_replaced_by_its_payload(cx);
                assert!(!window.start_keyboard_external_drag(cx));
                assert_eq!(window.start_keyboard_external_drag(cx), accepted);
                assert!(window.cancel_drag(cx));
            })
            .unwrap();
            assert_offered_only_the_new_drag(
                &cx.platform().expect_window(window).keyboard_drag_payloads(),
            );
        }
    }

    #[gpui::test]
    fn a_pointer_payload_never_goes_out_with_a_newer_drag(cx: &mut TestAppContext) {
        for accepted in [false, true] {
            let window = file_drop_window(cx, &Rc::default());
            cx.platform()
                .expect_window(window)
                .set_start_external_drag_result(accepted);
            cx.update(start_drag_replaced_by_its_payload);
            for new_drag_is_here in [true, !accepted] {
                let leave = MouseMoveEvent {
                    position: point(px(-1.), px(10.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                };
                input(cx, window, leave.to_platform_input());
                let here = dragged_path(cx) == Some(PathBuf::from("/tmp/2"));
                assert_eq!(here, new_drag_is_here);
            }
            assert_offered_only_the_new_drag(
                &cx.platform().expect_window(window).external_drag_payloads(),
            );
            cx.update_window(window, |_, window, cx| assert!(window.cancel_drag(cx)))
                .unwrap();
        }
    }

    /// Its inner target refuses every drop. The refusal of a release also starts a drag of `/tmp/b`.
    struct ReplacingDropView {
        releasing: Rc<Cell<bool>>,
        drops: Rc<RefCell<Vec<PathBuf>>>,
    }

    impl Render for ReplacingDropView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (releasing, drops) = (self.releasing.clone(), self.drops.clone());
            let inner =
                div()
                    .size_full()
                    .on_drop(|_: &PathBuf, _, _| {})
                    .can_drop(move |_, _, cx| {
                        if releasing.take() {
                            start_path_drag(cx, "/tmp/b");
                        }
                        false
                    });
            div()
                .size_full()
                .on_drop(move |path: &PathBuf, _, _| drops.borrow_mut().push(path.clone()))
                .child(inner)
        }
    }

    #[gpui::test]
    fn a_drop_neither_delivers_nor_ends_a_drag_that_starts_during_it(cx: &mut TestAppContext) {
        let (releasing, drops) = (Rc::new(Cell::new(false)), Rc::default());
        let view = ReplacingDropView {
            releasing: releasing.clone(),
            drops: Rc::clone(&drops),
        };
        let window: AnyWindowHandle = cx.add_window(move |_, _| view).into();
        cx.update(|cx| {
            start_path_drag(cx, "/tmp/a");
            assert!(cx.keep_active_drag_with_platform(window.window_id(), false));
        });
        draw(cx, window);
        releasing.set(true);
        let position = point(px(30.), px(30.));
        let submit = FileDropEvent::Submit { position };
        input(cx, window, submit.to_platform_input());
        assert!(!releasing.get(), "the predicate did not run");
        assert!(drops.borrow().is_empty(), "the platform offered no b");
        assert_eq!(dragged_path(cx), Some(PathBuf::from("/tmp/b")));
        end_drag(cx, window);
    }

    struct FocusForwarder {
        a: FocusHandle,
        b: FocusHandle,
    }

    impl Render for FocusForwarder {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(div().w(px(50.)).h(px(50.)).track_focus(&self.a))
                .child(div().w(px(50.)).h(px(50.)).track_focus(&self.b))
        }
    }

    /// When a focus listener moves focus again (e.g. a dock forwarding focus to its
    /// active panel), the resulting focus events must be dispatched without waiting
    /// for an unrelated redraw of the window.
    #[gpui::test]
    fn test_focus_moved_by_focus_listener_is_dispatched(cx: &mut TestAppContext) {
        let b_focus_count = Rc::new(Cell::new(0));
        let window = cx.add_window({
            let b_focus_count = b_focus_count.clone();
            move |window, cx| {
                let a = cx.focus_handle();
                let b = cx.focus_handle();
                cx.on_focus(&a, window, |this: &mut FocusForwarder, window, cx| {
                    let b = this.b.clone();
                    window.focus(&b, cx);
                })
                .detach();
                cx.on_focus(&b, window, move |_, _, _| {
                    b_focus_count.set(b_focus_count.get() + 1);
                })
                .detach();
                FocusForwarder { a, b }
            }
        });

        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();

        window
            .update(cx, |this, window, cx| {
                let a = this.a.clone();
                window.focus(&a, cx);
            })
            .unwrap();
        cx.run_frame();

        window
            .update(cx, |this, window, _| {
                assert!(this.b.is_focused(window));
            })
            .unwrap();
        cx.run_frame();
        assert_eq!(b_focus_count.get(), 1);
    }

    #[gpui::test]
    fn claimed_touch_drag_receives_movement_and_release(cx: &mut TestAppContext) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let events = events.clone();
            move |_, _| TouchDragListener { events }
        });
        let touch = TouchId(1);

        dispatch_touch(window, cx, touch, TouchPhase::Started, 10.);
        dispatch_touch(window, cx, touch, TouchPhase::Moved, 30.);
        dispatch_touch(window, cx, touch, TouchPhase::Ended, 40.);

        assert_eq!(
            events.borrow().as_slice(),
            [
                (TouchPhase::Started, px(10.)),
                (TouchPhase::Moved, px(30.)),
                (TouchPhase::Ended, px(40.)),
            ]
        );
    }

    #[gpui::test]
    fn back_gesture_is_claimed_by_the_innermost_listener(cx: &mut TestAppContext) {
        let claims = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let claims = claims.clone();
            move |_, _| BackListeners { claims }
        });
        let dispatch_back = |cx: &mut TestAppContext, x: f32| {
            window
                .update(cx, |_, window, cx| {
                    window
                        .dispatch_event(
                            BackGestureEvent {
                                phase: BackGesturePhase::Started,
                                start_position: point(px(x), px(10.)),
                                progress: 0.,
                            }
                            .to_platform_input(),
                            cx,
                        )
                        .default_prevented
                })
                .unwrap()
        };
        assert!(dispatch_back(cx, 10.));
        assert!(dispatch_back(cx, 80.));
        assert!(!dispatch_back(cx, 150.));
        assert_eq!(claims.borrow().as_slice(), ["inner", "outer"]);
    }

    struct BackListeners {
        claims: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Render for BackListeners {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let claim = |name: &'static str| {
                let claims = self.claims.clone();
                move |_: &BackGestureEvent, _: &mut Window, _: &mut crate::App| {
                    claims.borrow_mut().push(name)
                }
            };
            div().size_full().child(
                div()
                    .w(px(100.))
                    .h_full()
                    .on_back_gesture(claim("outer"))
                    .child(div().w(px(50.)).h_full().on_back_gesture(claim("inner"))),
            )
        }
    }

    struct TouchDragListener {
        events: Rc<RefCell<Vec<(TouchPhase, Pixels)>>>,
    }

    impl Render for TouchDragListener {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let events = self.events.clone();
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &TouchDragEvent, phase, window, _cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        events.borrow_mut().push((event.phase, event.position.x));
                        if event.phase == TouchPhase::Started {
                            window.prevent_default();
                        }
                    });
                },
            )
        }
    }

    #[gpui::test]
    fn long_press_is_claimed_only_when_started_prevents_default(cx: &mut TestAppContext) {
        for response in [
            LongPressResponse::PreventDefault,
            LongPressResponse::StopPropagation,
            LongPressResponse::None,
        ] {
            let phases = Rc::new(RefCell::new(Vec::new()));
            let window = cx.add_window({
                let phases = phases.clone();
                move |_, _| LongPressListener { phases, response }
            });
            dispatch_touch(window, cx, TouchId(1), TouchPhase::Started, 0.);
            cx.advance_clock(Duration::from_millis(501));
            cx.run_until_parked();
            window
                .update(cx, |_, window, _| {
                    assert_eq!(
                        window.long_press_capture.is_some(),
                        response == LongPressResponse::PreventDefault
                    );
                })
                .unwrap();
            dispatch_touch(window, cx, TouchId(1), TouchPhase::Moved, 2.);
            dispatch_touch(window, cx, TouchId(1), TouchPhase::Ended, 2.);
            window
                .update(cx, |_, window, _| {
                    assert!(window.long_press_capture.is_none());
                })
                .unwrap();

            let phases = phases.borrow();
            if response == LongPressResponse::PreventDefault {
                assert_eq!(
                    phases.as_slice(),
                    [TouchPhase::Started, TouchPhase::Moved, TouchPhase::Ended]
                );
            } else {
                assert_eq!(phases.as_slice(), [TouchPhase::Started]);
            }
        }
    }

    #[gpui::test]
    fn stale_default_prevention_does_not_claim_long_press(cx: &mut TestAppContext) {
        let phases = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let phases = phases.clone();
            move |_, _| LongPressListener {
                phases,
                response: LongPressResponse::None,
            }
        });
        window
            .update(cx, |_, window, _| {
                window.prevent_default();
            })
            .unwrap();

        dispatch_touch(window, cx, TouchId(1), TouchPhase::Started, 0.);
        cx.advance_clock(Duration::from_millis(501));
        cx.run_until_parked();
        dispatch_touch(window, cx, TouchId(1), TouchPhase::Moved, 2.);

        assert_eq!(phases.borrow().as_slice(), [TouchPhase::Started]);
    }

    #[gpui::test]
    fn resolved_touch_cancels_scheduled_long_press(cx: &mut TestAppContext) {
        for (phase, position) in [
            (TouchPhase::Ended, 0.),
            (TouchPhase::Cancelled, 0.),
            (TouchPhase::Moved, 20.),
        ] {
            let phases = Rc::new(RefCell::new(Vec::new()));
            let window = cx.add_window({
                let phases = phases.clone();
                move |_, _| LongPressListener {
                    phases,
                    response: LongPressResponse::PreventDefault,
                }
            });
            dispatch_touch(window, cx, TouchId(1), TouchPhase::Started, 0.);
            dispatch_touch(window, cx, TouchId(1), phase, position);
            cx.advance_clock(Duration::from_millis(501));
            cx.run_until_parked();

            assert!(phases.borrow().is_empty(), "{phase:?} allowed long press");
        }
    }

    #[gpui::test]
    fn stale_long_press_timer_cannot_affect_replacement_touch(cx: &mut TestAppContext) {
        let phases = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let phases = phases.clone();
            move |_, _| LongPressListener {
                phases,
                response: LongPressResponse::PreventDefault,
            }
        });
        let first_touch = TouchId(1);
        dispatch_touch(window, cx, first_touch, TouchPhase::Started, 0.);
        cx.advance_clock(Duration::from_millis(250));
        dispatch_touch(window, cx, first_touch, TouchPhase::Cancelled, 0.);
        dispatch_touch(window, cx, TouchId(2), TouchPhase::Started, 10.);

        cx.advance_clock(Duration::from_millis(251));
        cx.run_until_parked();
        assert!(phases.borrow().is_empty());

        cx.advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        assert_eq!(phases.borrow().as_slice(), [TouchPhase::Started]);
    }

    #[gpui::test]
    fn test_underline_exclusions_preserve_device_geometry(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let (numerator, denominator) = match window.scale_factor() {
                1.0 => (1, 1),
                1.25 => (5, 4),
                1.5 => (3, 2),
                2.0 => (2, 1),
                3.0 => (3, 1),
                scale => panic!("unexpected scale {scale}"),
            };
            let snap = |quarters: i32| {
                let scaled = quarters * numerator;
                let divisor = 4 * denominator;
                let rounded =
                    scaled.abs() / divisor + i32::from(2 * (scaled.abs() % divisor) > divisor);
                ScaledPixels((scaled.signum() * rounded) as f32)
            };
            let stroke = |quarters| {
                if quarters == 0 {
                    ScaledPixels(0.)
                } else {
                    snap(quarters).max(ScaledPixels(1.))
                }
            };

            for origin in [-101, -3, -2, -1, 0, 1, 2, 3, 101] {
                for width in [0, 1, 3, 84] {
                    for thickness in [0, 1, 4, 7] {
                        for wavy in [false, true] {
                            let style = UnderlineStyle {
                                thickness: px(thickness as f32 / 4.),
                                color: Some(hsla(0.25, 0.5, 0.75, 0.5)),
                                wavy,
                            };
                            let bounds = Bounds::new(
                                point(snap(origin), snap(-origin)),
                                size(
                                    stroke(width),
                                    if wavy {
                                        ScaledPixels(thickness as f32 / 4. * window.scale_factor())
                                            * 3.
                                    } else {
                                        stroke(thickness)
                                    },
                                ),
                            );
                            let origin = point(px(origin as f32 / 4.), px(-origin as f32 / 4.));
                            let width = px(width as f32 / 4.);
                            assert_eq!(window.underline_bounds(origin, width, &style), bounds);
                            let original = paint_test_underlines(window, |window| {
                                window.paint_underline(origin, width, &style);
                            })
                            .to_vec();
                            assert_eq!(original.len(), usize::from(!bounds.is_empty()));
                            if let Some(underline) = original.first() {
                                assert_eq!(underline.bounds, bounds);
                                assert_eq!(underline.thickness, stroke(thickness));
                                assert_eq!(underline.wavy, wavy.into());
                                assert_eq!(underline.color, hsla(0.25, 0.5, 0.75, 0.5));
                            }

                            let underlines = paint_test_underlines(window, |window| {
                                window.paint_underline_with_exclusions(origin, width, &style, &[]);
                            });
                            assert_eq!(underlines.len(), original.len());
                            for (actual, original) in underlines.iter().zip(&original) {
                                assert_same_underline_geometry(actual, original);
                                assert_eq!(actual.content_mask, original.content_mask);
                            }

                            let left = bounds.left().0 as i32;
                            let right = bounds.right().0 as i32;
                            let exclusions = [
                                (15, 25),
                                (3, 7),
                                (5, 10),
                                (10, 12),
                                (0, 0),
                                (4, 2),
                                (-50, -1),
                                (70, 100),
                            ]
                            .map(|(start, end)| {
                                ScaledPixels((left + start) as f32)
                                    ..ScaledPixels((left + end) as f32)
                            });
                            let underlines = paint_test_underlines(window, |window| {
                                window.paint_underline_with_exclusions(
                                    origin,
                                    width,
                                    &style,
                                    &exclusions,
                                );
                            });
                            let expected = (left..right)
                                .filter(|column| {
                                    !bounds.is_empty()
                                        && !exclusions.iter().any(|span| {
                                            span.contains(&ScaledPixels(*column as f32))
                                        })
                                })
                                .collect::<Vec<_>>();
                            assert_eq!(underline_device_columns(underlines), expected);
                            for underline in underlines {
                                assert_same_underline_geometry(underline, &original[0]);
                            }
                        }
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn test_wavy_underline_wave_does_not_depend_on_scale_factor(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let scale_factor = window.scale_factor();
            for thickness in [1., 1.5, 2., 3.] {
                let style = UnderlineStyle {
                    thickness: px(thickness),
                    color: None,
                    wavy: true,
                };
                let underlines = paint_test_underlines(window, |window| {
                    window.paint_underline(point(px(10.), px(20.)), px(100.), &style);
                });
                let [underline] = underlines else {
                    panic!("expected one underline, got {underlines:?}");
                };
                let WavyUnderlineWave { period, amplitude } = wavy_underline_wave(underline);
                let period = period / scale_factor;
                let amplitude = amplitude / scale_factor;
                assert!(
                    (period - 9. * thickness).abs() < 1e-3,
                    "period {period} for thickness {thickness} at scale {scale_factor}",
                );
                assert!(
                    (amplitude - 0.8 * thickness).abs() < 1e-3,
                    "amplitude {amplitude} for thickness {thickness} at scale {scale_factor}",
                );
            }
        });
    }

    #[gpui::test]
    fn test_underline_exclusions_preserve_helvetica_warning_edge(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            if window.scale_factor() != 2.0 {
                return;
            }
            let style = UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: true,
            };
            let origin = point(px(2.888_183_8), px(15.357_917));
            let width = px(23.848_145) - origin.x;
            let original = paint_test_underlines(window, |window| {
                window.paint_underline(origin, width, &style);
            })[0];
            assert_eq!(original.bounds.left(), ScaledPixels(6.));
            assert_eq!(original.bounds.right(), ScaledPixels(48.));
            let point_bounds = window.underline_bounds(origin, px(10.829_102), &style);
            assert_eq!(point_bounds.left(), ScaledPixels(6.));
            assert_eq!(point_bounds.right(), ScaledPixels(28.));

            let underlines = paint_test_underlines(window, |window| {
                window.paint_underline_with_exclusions(
                    origin,
                    width,
                    &style,
                    &[point_bounds.left()..point_bounds.right()],
                );
            });
            assert_eq!(underlines.len(), 1);
            assert_same_underline_geometry(&underlines[0], &original);
            assert_eq!(
                underline_device_columns(underlines),
                (28..48).collect::<Vec<_>>()
            );
        });
    }

    #[gpui::test]
    fn test_underline_exclusions_preserve_content_mask_and_opacity(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let scale = window.scale_factor();
            let original_mask = window.content_mask();
            let original_opacity = window.element_opacity();
            let mask = ContentMask {
                bounds: Bounds::from_corners(point(px(4.), px(10.)), point(px(16.), px(12.))),
            };
            let style = UnderlineStyle {
                thickness: px(2.),
                color: Some(hsla(0.25, 0.5, 0.75, 0.5)),
                wavy: true,
            };
            let origin = point(px(-1.25), px(9.25));
            let width = px(24.);
            window.with_content_mask(Some(mask), |window| {
                window.with_element_opacity(Some(0.5), |window| {
                    window.with_element_opacity(Some(0.5), |window| {
                        let original = paint_test_underlines(window, |window| {
                            window.paint_underline(origin, width, &style);
                        })[0];
                        assert_eq!(original.color, hsla(0.25, 0.5, 0.75, 0.125));
                        let underlines = paint_test_underlines(window, |window| {
                            window.paint_underline_with_exclusions(
                                origin,
                                width,
                                &style,
                                &[ScaledPixels(6. * scale)..ScaledPixels(8. * scale)],
                            );
                        });
                        assert_eq!(underlines.len(), 2);
                        let expected = [(4. * scale, 6. * scale), (8. * scale, 16. * scale)].map(
                            |(left, right)| {
                                Bounds::from_corners(
                                    point(ScaledPixels(left), ScaledPixels((10. * scale).floor())),
                                    point(ScaledPixels(right), ScaledPixels((12. * scale).ceil())),
                                )
                            },
                        );
                        assert_eq!(
                            underlines
                                .iter()
                                .map(|underline| underline.content_mask.bounds)
                                .collect::<Vec<_>>(),
                            expected
                        );
                        for underline in underlines {
                            assert_same_underline_geometry(underline, &original);
                        }
                    });
                });
            });
            assert_eq!(window.content_mask(), original_mask);
            assert_eq!(window.element_opacity(), original_opacity);
        });
    }

    #[gpui::test]
    fn test_underline_exclusions_adversarial_permutations(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: true,
            };
            let origin = point(px(-4.), px(-1.));
            let width = px(8.);
            let left = (-4. * window.scale_factor()) as i32;
            let right = (4. * window.scale_factor()) as i32;
            let endpoints = [-16, -8, -1, 0, 1, 8, 16];
            for first_start in endpoints {
                for first_end in endpoints {
                    for second_start in endpoints {
                        for second_end in endpoints {
                            let exclusions = [first_start..first_end, second_start..second_end];
                            let expected = (left..right)
                                .filter(|column| {
                                    !exclusions.iter().any(|span| span.contains(column))
                                })
                                .collect::<Vec<_>>();
                            let exclusions = exclusions.map(|span| {
                                ScaledPixels(span.start as f32)..ScaledPixels(span.end as f32)
                            });
                            let underlines = paint_test_underlines(window, |window| {
                                window.paint_underline_with_exclusions(
                                    origin,
                                    width,
                                    &style,
                                    &exclusions,
                                );
                            });
                            assert_eq!(
                                underline_device_columns(underlines),
                                expected,
                                "{exclusions:?}"
                            );
                        }
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn test_empty_content_masks_remain_empty_when_snapped(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let viewport = ContentMask {
                bounds: Bounds::from_corners(point(px(20.), px(20.)), point(px(100.), px(100.))),
            };
            for fraction in [0., 0.25, 0.5, 0.75] {
                for bounds in [
                    Bounds::new(point(px(30.), px(120. + fraction)), size(px(40.), px(20.))),
                    Bounds::new(point(px(120. + fraction), px(30.)), size(px(20.), px(40.))),
                    Bounds::new(
                        point(px(120. + fraction), px(120. + fraction)),
                        size(px(20.), px(20.)),
                    ),
                    Bounds::new(
                        point(px(30. + fraction), px(40. + fraction)),
                        size(px(0.), px(20.)),
                    ),
                    Bounds::new(
                        point(px(30. + fraction), px(40. + fraction)),
                        size(px(20.), px(0.)),
                    ),
                ] {
                    window.with_content_mask(Some(viewport), |window| {
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            assert!(window.content_mask().bounds.is_empty());
                            assert!(
                                window.snapped_content_mask().bounds.is_empty(),
                                "scale={}, bounds={bounds:?}",
                                window.scale_factor(),
                            );
                            let count = window.next_frame.scene.len();
                            window.paint_quad(crate::fill(bounds, crate::red()));
                            window.paint_quad(crate::outline(
                                bounds,
                                crate::red(),
                                Default::default(),
                            ));
                            assert_eq!(window.next_frame.scene.len(), count);
                        });
                    });
                }
            }
        });
    }

    #[gpui::test]
    fn test_nonempty_content_masks_keep_covering_fractional_edges(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let bounds = Bounds::new(point(px(30.25), px(40.25)), size(px(0.125), px(0.125)));
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let snapped = window.snapped_content_mask().bounds;
                let scale = window.scale_factor();
                assert_eq!(snapped, window.cover_bounds(bounds));
                assert!(!snapped.is_empty());
                assert_eq!(snapped.left().0, (30.25 * scale).floor());
                assert_eq!(snapped.top().0, (40.25 * scale).floor());
                assert_eq!(snapped.right().0, (30.375 * scale).ceil());
                assert_eq!(snapped.bottom().0, (40.375 * scale).ceil());
            });
        });
    }

    #[gpui::test]
    fn test_empty_shadow_bounds_are_not_painted(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let shadow = crate::BoxShadow::new(px(0.25), px(0.5), crate::red()).blur_radius(px(4.));
            for origin in [point(px(30.25), px(40.25)), point(px(-30.25), px(-40.25))] {
                for size in [
                    size(px(20.), px(0.)),
                    size(px(0.), px(20.)),
                    size(px(0.), px(0.)),
                ] {
                    let bounds = Bounds::new(origin, size);
                    let count = window.next_frame.scene.len();
                    window.paint_drop_shadows(
                        bounds,
                        Default::default(),
                        std::slice::from_ref(&shadow),
                    );
                    assert_eq!(
                        window.next_frame.scene.len(),
                        count,
                        "scale={}, bounds={bounds:?}",
                        window.scale_factor()
                    );
                    assert!(window.cover_bounds(bounds).is_empty());
                }
            }
            let bounds = Bounds::new(point(px(30.25), px(40.25)), size(px(20.), px(20.)));
            let collapsed_shadow = shadow.clone().spread_radius(px(-10.));
            let shape_bounds =
                (bounds + collapsed_shadow.offset).dilate(collapsed_shadow.spread_radius);
            let count = window.next_frame.scene.len();
            window.paint_drop_shadows(bounds, Default::default(), &[collapsed_shadow]);
            assert_eq!(window.next_frame.scene.len(), count);
            assert!(window.cover_bounds(shape_bounds).is_empty());

            window.paint_drop_shadows(bounds, Default::default(), &[shadow]);
            assert_eq!(window.next_frame.scene.len(), count + 1);
        });
    }

    #[gpui::test]
    fn test_shadow_spread_keeps_the_shape_of_corners(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            let bounds = Bounds::new(point(px(30.), px(40.)), size(px(80.), px(80.)));
            for (radius, outward, expected) in [
                (12., 0., 12.),
                (12., 8., 20.),
                (12., -8., 4.),
                (12., -16., 0.),
                (4., 8., 11.),
                (0., 8., 0.),
                (0., -8., 0.),
            ] {
                let radii = Corners::all(px(radius));
                let shadow = crate::BoxShadow::new(px(0.), px(0.), crate::red());
                window.next_frame.scene.clear();
                window.paint_drop_shadows(
                    bounds,
                    radii,
                    &[shadow.clone().spread_radius(px(outward))],
                );
                window.paint_inset_shadows(
                    bounds,
                    radii,
                    &[shadow.spread_radius(px(-outward)).inset()],
                );
                let shadows = &window.next_frame.scene.shadows;
                assert_eq!(shadows.len(), 2);
                for shadow in shadows {
                    assert_eq!(
                        shadow.shape_corner_radii,
                        Corners::all(px(expected).scale(window.scale_factor())),
                        "scale={}, radius={radius}, outward={outward}, inset={}",
                        window.scale_factor(),
                        shadow.inset.as_bool()
                    );
                }
            }
        });
    }

    #[gpui::test]
    fn test_scene_animation_samples_the_frame_clock_on_present(cx: &mut TestAppContext) {
        use crate::{SpriteAnimation, TimedTransformation, Transformation, TransformationMatrix};

        struct AnimatedSvg;
        impl Render for AnimatedSvg {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                canvas(
                    |_, _, _| {},
                    |bounds, _, window, cx| {
                        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>"#;
                        let animation = SpriteAnimation::new(
                            TimedTransformation::new(Duration::from_secs(1))
                                .to(Transformation::default().with_alpha(0.)),
                            bounds.center(),
                            window.scale_factor(),
                        );
                        window
                            .paint_animated_svg(
                                bounds,
                                "frame-clock-test.svg".into(),
                                crate::svg_renderer::SvgContent::Bytes(svg),
                                TransformationMatrix::unit(),
                                Some(animation),
                                crate::white(),
                                cx,
                            )
                            .unwrap();
                    },
                )
                .size_full()
            }
        }

        let window = cx.add_window(|_, _| AnimatedSvg);
        cx.run_until_parked();
        let platform = cx.platform().expect_window(window.into());
        let now = cx.executor().now();
        let request = RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        };
        let drawn_frame_id = window
            .update(cx, |_, window, _| window.rendered_frame.frame_id)
            .unwrap();
        let sample = |cx: &mut TestAppContext| {
            platform.simulate_frame_request(request);
            window
                .update(cx, |_, window, _| {
                    assert_eq!(window.rendered_frame.frame_id, drawn_frame_id);
                    window.rendered_frame.scene.monochrome_sprites[0].color.a
                })
                .unwrap()
        };
        platform.set_frame_time(Some(now + Duration::from_millis(250)));
        assert_eq!(sample(cx), 0.75);
        platform.set_frame_time(now.checked_sub(Duration::from_millis(50)));
        assert_eq!(sample(cx), 1.0);
        platform.set_frame_time(None);
        cx.advance_clock(Duration::from_millis(500));
        assert_eq!(sample(cx), 0.5);
    }

    #[gpui::test]
    fn test_collapsed_inset_shadow_hole_is_an_empty_point_on_the_pixel_grid(
        cx: &mut TestAppContext,
    ) {
        test_paint_at_scales(cx, |window| {
            let bounds = Bounds::new(point(px(30.25), px(40.25)), size(px(20.), px(20.)));
            for blur_radius in [px(0.), px(4.)] {
                for spread_radius in [px(10.), px(12.3), px(15.), px(30.)] {
                    let shadow = crate::BoxShadow::new(px(0.), px(0.), crate::red())
                        .blur_radius(blur_radius)
                        .spread_radius(spread_radius)
                        .inset();
                    window.next_frame.scene.clear();
                    window.paint_inset_shadows(bounds, Default::default(), &[shadow]);
                    let shadows = &window.next_frame.scene.shadows;
                    assert_eq!(shadows.len(), 1);
                    let hole = shadows[0].shape_bounds;
                    let message = format!(
                        "scale={}, blur={blur_radius:?}, spread={spread_radius:?}, hole={hole:?}",
                        window.scale_factor()
                    );
                    assert_eq!(hole.size, crate::Size::default(), "{message}");
                    assert_eq!(hole.origin.x.0.fract(), 0., "{message}");
                    assert_eq!(hole.origin.y.0.fract(), 0., "{message}");
                }
            }
        });
    }

    #[gpui::test]
    fn test_clamped_quad_radii_fit_snapped_bounds(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            window.next_frame.scene.clear();
            for (offset, size) in [
                (px(0.), size(px(17.), px(17.))),
                (px(0.3), size(px(17.), px(17.))),
                (px(0.1), size(px(9.3), px(9.3))),
                (px(0.6), size(px(13.), px(13.))),
                (px(0.2), size(px(17.3), px(40.))),
                (px(0.45), size(px(40.), px(11.1))),
            ] {
                let bounds = Bounds::new(point(offset, offset), size);
                let corner_radii = Corners::all(px(100.)).clamp_radii_for_quad_size(bounds.size);
                window.paint_quad(crate::fill(bounds, crate::red()).corner_radii(corner_radii));
                window.paint_quad(
                    crate::outline(bounds, crate::blue(), Default::default())
                        .corner_radii(corner_radii),
                );
            }
            let quads = &window.next_frame.scene.quads;
            assert!(!quads.is_empty());
            for quad in quads {
                assert_eq!(
                    quad.corner_radii,
                    quad.corner_radii
                        .clamp_radii_for_quad_size(quad.bounds.size),
                    "scale={}, bounds={:?}",
                    window.scale_factor(),
                    quad.bounds,
                );
            }
        });
    }

    #[gpui::test]
    fn test_unclamped_quad_radii_are_kept(cx: &mut TestAppContext) {
        test_paint_at_scales(cx, |window| {
            window.next_frame.scene.clear();
            let bounds = Bounds::new(point(px(0.3), px(0.3)), size(px(17.), px(17.)));
            window.paint_quad(crate::fill(bounds, crate::red()).corner_radii(px(12.)));
            let expected = Corners::all(px(12.)).scale(window.scale_factor());
            let rounded = window
                .next_frame
                .scene
                .quads
                .iter()
                .filter(|quad| quad.corner_radii != Corners::default())
                .collect::<Vec<_>>();
            assert!(!rounded.is_empty());
            for quad in rounded {
                assert_eq!(quad.corner_radii, expected);
            }
        });
    }

    struct PaintTestView(Rc<dyn Fn(&mut Window)>);

    impl Render for PaintTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let paint = self.0.clone();
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    window.content_mask_stack.push(ContentMask {
                        bounds: Bounds::from_corners(
                            point(px(-1000.), px(-1000.)),
                            point(px(1000.), px(1000.)),
                        ),
                    });
                    paint(window);
                    window.content_mask_stack.pop();
                },
            )
            .size_full()
        }
    }

    fn test_paint_at_scales(cx: &mut TestAppContext, paint: impl Fn(&mut Window) + 'static) {
        let window = cx.add_window(move |_, _| PaintTestView(Rc::new(paint)));
        for scale in [1., 1.25, 1.5, 2., 3.] {
            cx.platform()
                .expect_window(window.into())
                .simulate_scale_factor_change(scale);
            cx.update_window(window.into(), |_, window, cx| window.draw(cx))
                .unwrap();
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum LongPressResponse {
        PreventDefault,
        StopPropagation,
        None,
    }

    struct LongPressListener {
        phases: Rc<RefCell<Vec<TouchPhase>>>,
        response: LongPressResponse,
    }

    impl Render for LongPressListener {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity();
            let phases = self.phases.clone();
            let response = self.response;
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        phases.borrow_mut().push(event.phase);
                        match response {
                            LongPressResponse::PreventDefault => {
                                window.capture_long_press(&entity);
                                window.prevent_default();
                            }
                            LongPressResponse::StopPropagation => cx.stop_propagation(),
                            LongPressResponse::None => {}
                        }
                    });
                },
            )
        }
    }

    fn paint_test_underlines(window: &mut Window, paint: impl FnOnce(&mut Window)) -> &[Underline] {
        window.next_frame.scene.clear();
        paint(window);
        &window.next_frame.scene.underlines
    }

    fn assert_same_underline_geometry(actual: &Underline, expected: &Underline) {
        assert_eq!(actual.bounds, expected.bounds);
        assert_eq!(actual.thickness, expected.thickness);
        assert_eq!(actual.wavy, expected.wavy);
        assert_eq!(actual.color, expected.color);
        assert_eq!(actual.wave_thickness, expected.wave_thickness);
    }

    struct WavyUnderlineWave {
        period: f32,
        amplitude: f32,
    }

    /// The device-pixel period and amplitude of the sine that `underline_fragment` draws.
    fn wavy_underline_wave(underline: &Underline) -> WavyUnderlineWave {
        const WAVE_FREQUENCY: f32 = 2.;
        const WAVE_HEIGHT_RATIO: f32 = 0.8;
        let height = underline.bounds.size.height.0;
        let thickness = underline.wave_thickness.0;
        let frequency = std::f32::consts::PI * WAVE_FREQUENCY * thickness / height;
        let amplitude = thickness * WAVE_HEIGHT_RATIO / height;
        WavyUnderlineWave {
            period: std::f32::consts::TAU / frequency * height,
            amplitude: amplitude * height,
        }
    }

    fn underline_device_columns(underlines: &[Underline]) -> Vec<i32> {
        underlines
            .iter()
            .flat_map(|underline| {
                let bounds = underline.bounds.intersect(&underline.content_mask.bounds);
                bounds.left().0 as i32..bounds.right().0 as i32
            })
            .collect()
    }

    actions!(window_test, [StandaloneModifierAction]);

    struct StandaloneModifierView {
        focus_handle: FocusHandle,
        action_count: usize,
    }

    impl Render for StandaloneModifierView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context("StandaloneModifier")
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(|this, _: &StandaloneModifierAction, _, _| {
                    this.action_count += 1;
                }))
        }
    }

    #[gpui::test]
    fn simulated_action_uses_the_current_focus_path(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, cx| StandaloneModifierView {
            focus_handle: cx.focus_handle(),
            action_count: 0,
        });
        window
            .update(cx, |view, window, cx| {
                view.focus_handle = cx.focus_handle();
                view.focus_handle.focus(window, cx);
                cx.notify();
            })
            .unwrap();

        cx.dispatch_action(window.into(), StandaloneModifierAction);
        window
            .read_with(cx, |view, _| assert_eq!(view.action_count, 1))
            .unwrap();
    }

    #[gpui::test]
    fn global_action_propagation(cx: &mut TestAppContext) {
        actions!(window_test, [TraceGlobalAction]);

        let calls = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let first = calls.clone();
            cx.on_action(move |_: &TraceGlobalAction, _| first.borrow_mut().push(1));
            let second = calls.clone();
            cx.on_action(move |_: &TraceGlobalAction, cx| {
                second.borrow_mut().push(2);
                let third = second.clone();
                cx.on_action(move |_: &TraceGlobalAction, cx| {
                    third.borrow_mut().push(3);
                    cx.propagate();
                });
            });
            cx.dispatch_action(&TraceGlobalAction);
        });
        assert_eq!(calls.take(), [2, 1]);

        let window = cx.add_window(|_, _| EmptyView);
        cx.dispatch_action(window.into(), TraceGlobalAction);
        assert_eq!(calls.take(), [3, 2]);
    }

    #[gpui::test]
    fn test_action_availability_includes_global_listeners(cx: &mut TestAppContext) {
        actions!(window_test, [GlobalListenerAction]);

        let window = cx.add_window(|_, cx| StandaloneModifierView {
            focus_handle: cx.focus_handle(),
            action_count: 0,
        });
        window
            .update(cx, |view, window, cx| window.focus(&view.focus_handle, cx))
            .expect("window exists");
        cx.run_until_parked();

        let assert_available = |expected: bool, cx: &mut TestAppContext| {
            window
                .update(cx, |view, window, cx| {
                    assert_eq!(
                        window.is_action_available(&GlobalListenerAction, cx),
                        expected
                    );
                    assert_eq!(
                        window.is_action_available_in(
                            &GlobalListenerAction,
                            &view.focus_handle,
                            cx
                        ),
                        expected
                    );
                })
                .expect("window exists");
        };
        assert_available(false, cx);

        let handled = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let handled = handled.clone();
            cx.on_action(move |_: &GlobalListenerAction, _| handled.set(handled.get() + 1));
        });
        assert_available(true, cx);

        let unrendered_handle = cx.update(|cx| cx.focus_handle());
        window
            .update(cx, |_, window, cx| {
                assert!(!window.is_action_available_in(
                    &GlobalListenerAction,
                    &unrendered_handle,
                    cx
                ));
            })
            .expect("window exists");

        window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(GlobalListenerAction), cx)
            })
            .expect("window exists");
        cx.run_until_parked();
        assert_eq!(handled.get(), 1);
    }

    #[gpui::test]
    fn test_standalone_modifier_sequence_timeout_and_recovery(cx: &mut TestAppContext) {
        use crate::{KeyBinding, Modifiers};

        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new(
                "shift shift",
                StandaloneModifierAction,
                Some("StandaloneModifier"),
            )]);
        });
        let (view, mut cx) = cx.add_window_view(|window, cx| {
            let focus_handle = cx.focus_handle();
            window.focus(&focus_handle, cx);
            window.activate_window();
            StandaloneModifierView {
                focus_handle,
                action_count: 0,
            }
        });
        cx.run_until_parked();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        cx.simulate_modifiers_change(shift);
        cx.simulate_modifiers_change(Modifiers::default());
        cx.update(|window, _| {
            assert_eq!(
                window.pending_input_keystrokes(),
                Some([Keystroke::parse("shift").expect("valid keystroke")].as_slice())
            );
        });
        cx.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(!window.has_pending_keystrokes());
            assert_eq!(view.read(cx).action_count, 0);
        });

        cx.simulate_modifiers_change(shift);
        cx.simulate_modifiers_change(Modifiers::default());
        cx.update(|window, cx| {
            assert!(window.has_pending_keystrokes());
            assert_eq!(view.read(cx).action_count, 0);
        });

        cx.simulate_modifiers_change(shift);
        cx.simulate_modifiers_change(Modifiers::default());
        cx.update(|window, cx| {
            assert!(!window.has_pending_keystrokes());
            assert_eq!(view.read(cx).action_count, 1);
        });
    }

    #[gpui::test]
    fn test_standalone_modifier_sequence_dispatches_before_timeout(cx: &mut TestAppContext) {
        use crate::{KeyBinding, Modifiers};

        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new(
                "shift shift",
                StandaloneModifierAction,
                Some("StandaloneModifier"),
            )]);
        });
        let (view, mut cx) = cx.add_window_view(|window, cx| {
            let focus_handle = cx.focus_handle();
            window.focus(&focus_handle, cx);
            window.activate_window();
            StandaloneModifierView {
                focus_handle,
                action_count: 0,
            }
        });
        cx.run_until_parked();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        cx.simulate_modifiers_change(shift);
        cx.simulate_modifiers_change(Modifiers::default());
        cx.advance_clock(Duration::from_millis(500));
        cx.update(|window, cx| {
            assert!(window.has_pending_keystrokes());
            assert_eq!(view.read(cx).action_count, 0);
        });
        cx.simulate_modifiers_change(shift);
        cx.simulate_modifiers_change(Modifiers::default());
        cx.update(|window, cx| {
            assert!(!window.has_pending_keystrokes());
            assert_eq!(view.read(cx).action_count, 1);
        });
        cx.advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(!window.has_pending_keystrokes());
            assert_eq!(view.read(cx).action_count, 1);
        });
    }

    fn dispatch_touch<T: 'static>(
        window: crate::WindowHandle<T>,
        cx: &mut TestAppContext,
        id: TouchId,
        phase: TouchPhase,
        x: f32,
    ) {
        window
            .update(cx, |_, window, cx| {
                window.dispatch_event(
                    TouchEvent {
                        id,
                        phase,
                        position: point(px(x), px(0.)),
                        predicted_position: None,
                        force: None,
                        timestamp: None,
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();
    }

    #[gpui::test]
    fn cached_view_follows_inherited_opacity(cx: &mut TestAppContext) {
        struct Child {
            renders: usize,
        }

        impl Render for Child {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                div().size_full().bg(crate::rgb(0xff0000))
            }
        }

        struct Root {
            opacity: f32,
            width: Pixels,
            child: crate::Entity<Child>,
        }

        impl Render for Root {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(self.width)
                    .h(px(200.))
                    .opacity(self.opacity)
                    .hover(|style| style.opacity(1.))
                    .child(
                        self.child
                            .clone()
                            .cached(crate::StyleRefinement::default().size(px(100.))),
                    )
            }
        }

        /// Updates the root, draws until no more frames are requested, and returns the
        /// child's painted alpha and how many times it has rendered.
        fn update_and_draw(
            window: crate::WindowHandle<Root>,
            child: &crate::Entity<Child>,
            cx: &mut TestAppContext,
            update: impl FnOnce(&mut Root, &mut Window, &mut Context<Root>),
        ) -> (f32, usize) {
            window
                .update(cx, |root, window, cx| {
                    update(root, window, cx);
                    cx.notify();
                })
                .expect("update root");
            for _ in 0..3 {
                let (alpha, renders, requested_frames) = cx
                    .update_window(window.into(), |_, window, cx| {
                        window.draw(cx);
                        let quads = &window.rendered_frame.scene.quads;
                        assert_eq!(quads.len(), 1);
                        let alpha = quads.first().expect("child quad").background.solid.a;
                        (
                            alpha,
                            child.read(cx).renders,
                            window.run_next_frame_callbacks(cx),
                        )
                    })
                    .expect("draw window");
                if requested_frames == 0 {
                    return (alpha, renders);
                }
            }
            panic!("cached child kept requesting frames");
        }

        let child = cx.new(|_| Child { renders: 0 });
        let window = cx.add_window(|_, _| Root {
            opacity: 1.,
            width: px(200.),
            child: child.clone(),
        });
        let outside = point(px(500.), px(500.));
        let inside = point(px(50.), px(50.));
        let beside = point(px(250.), px(50.));

        // Changing the wrapper's opacity redraws the child; unchanged opacity reuses it.
        let move_outside = |_: &mut Root, window: &mut Window, cx: &mut Context<Root>| {
            window.dispatch_mouse_move(outside, cx)
        };
        assert_eq!(update_and_draw(window, &child, cx, move_outside), (1., 1));
        assert_eq!(update_and_draw(window, &child, cx, |_, _, _| {}), (1., 1));
        let fade = |root: &mut Root, _: &mut Window, _: &mut Context<Root>| root.opacity = 0.5;
        assert_eq!(update_and_draw(window, &child, cx, fade), (0.5, 2));
        assert_eq!(update_and_draw(window, &child, cx, |_, _, _| {}), (0.5, 2));

        // Hover opacity applies when the mouse enters and leaves.
        let move_inside = |_: &mut Root, window: &mut Window, cx: &mut Context<Root>| {
            window.dispatch_mouse_move(inside, cx)
        };
        assert_eq!(update_and_draw(window, &child, cx, move_inside).0, 1.);
        let move_beside = |_: &mut Root, window: &mut Window, cx: &mut Context<Root>| {
            window.dispatch_mouse_move(beside, cx)
        };
        assert_eq!(update_and_draw(window, &child, cx, move_beside).0, 0.5);

        // Widening the wrapper puts it under a still mouse, so only paint's hit test sees
        // the hover.
        let widen = |root: &mut Root, _: &mut Window, _: &mut Context<Root>| root.width = px(300.);
        assert_eq!(update_and_draw(window, &child, cx, widen).0, 1.);
    }

    #[gpui::test]
    fn cached_view_preserves_window_control_hitboxes(cx: &mut TestAppContext) {
        use crate::{StyleRefinement, WindowControlArea};

        #[derive(Default)]
        struct CloseButton {
            renders: usize,
        }

        impl Render for CloseButton {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                div()
                    .size_full()
                    .window_control_area(WindowControlArea::Close)
            }
        }

        struct Root {
            button: Entity<CloseButton>,
        }

        impl Render for Root {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    self.button
                        .clone()
                        .cached(StyleRefinement::default().size(px(32.))),
                )
            }
        }

        let button = cx.new(|_| CloseButton::default());
        let window = cx.add_window(|_, _| Root {
            button: button.clone(),
        });
        let platform_window = cx.platform().expect_window(window.into());
        platform_window.simulate_input(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(16.), px(16.)),
            pressed_button: None,
            modifiers: Default::default(),
        }));
        assert_eq!(
            platform_window.simulate_window_control_hit_test(),
            Some(WindowControlArea::Close),
            "the initial paint registers the close button"
        );
        // Entering the window redraws it without the cache.
        cx.run_frame();
        let initial_renders = button.read_with(cx, |button, _| button.renders);

        // Redraw the root without invalidating the cached button. Repeat to
        // check that the hitbox is available to the following frame too.
        for _ in 0..2 {
            window
                .update(cx, |_, _, cx| cx.notify())
                .expect("invalidate the root");
            cx.update_window(window.into(), |_, window, cx| {
                window.draw(cx);
                assert_eq!(
                    button.read(cx).renders,
                    initial_renders,
                    "the close button is reused"
                );
            })
            .expect("redraw the window");
            assert_eq!(
                platform_window.simulate_window_control_hit_test(),
                Some(WindowControlArea::Close),
                "reusing the paint preserves the close button"
            );
        }
    }

    #[gpui::test]
    fn cached_view_follows_rem_size(cx: &mut TestAppContext) {
        struct Child;

        impl Render for Child {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(crate::rems(2.)).h(px(10.)).bg(crate::rgb(0xff0000))
            }
        }

        struct Root {
            child: crate::Entity<Child>,
        }

        impl Render for Root {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size(px(200.)).child(
                    self.child
                        .clone()
                        .cached(crate::StyleRefinement::default().size(px(100.))),
                )
            }
        }

        fn child_width(
            window: crate::WindowHandle<Root>,
            cx: &mut TestAppContext,
            update: impl FnOnce(&mut Window),
        ) -> Pixels {
            window
                .update(cx, |_, window, cx| {
                    update(window);
                    cx.notify();
                })
                .expect("update root");
            cx.update_window(window.into(), |_, window, cx| {
                window.draw(cx);
                let quads = &window.rendered_frame.scene.quads;
                assert_eq!(quads.len(), 1);
                px(quads.first().expect("child quad").bounds.size.width.0 / window.scale_factor())
            })
            .expect("draw window")
        }

        let child = cx.new(|_| Child);
        let window = cx.add_window(|_, _| Root { child });

        assert_eq!(
            child_width(window, cx, |window| window.set_rem_size(px(16.))),
            px(32.)
        );
        // Only the root is notified, so the cached child is redrawn only if the rem
        // size is part of its reuse key.
        assert_eq!(
            child_width(window, cx, |window| window.set_rem_size(px(20.))),
            px(40.)
        );
    }

    #[gpui::test]
    fn test_drag_cursor_applies_before_next_paint(cx: &mut TestAppContext) {
        struct ResizeHandle;

        impl Render for ResizeHandle {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().cursor_text().child(
                    div()
                        .id("resize-handle")
                        .w(px(4.))
                        .h_full()
                        .cursor_col_resize()
                        .on_drag((), |_, _, _, cx| cx.new(|_| Empty)),
                )
            }
        }

        let window = cx.add_window(|_, _| ResizeHandle);
        let handle_position = point(px(1.), px(10.));
        let drag_position = point(px(20.), px(10.));
        let cursor_observer = cx.clone();

        let update_result = cx.update_window(window.into(), |_, window, cx| {
            window.hovered.set(true);
            window.active.set(true);
            window.draw(cx);
            window.dispatch_event(
                MouseMoveEvent {
                    position: handle_position,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseDownEvent {
                    position: handle_position,
                    button: MouseButton::Left,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseMoveEvent {
                    position: drag_position,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            assert!(cx.has_active_drag());
            // Asserted here because leaving this update flushes effects, which paints a frame.
            assert_eq!(
                cursor_observer.platform().cursor_style(),
                CursorStyle::ResizeColumn
            );

            window.draw(cx);
            window.dispatch_event(
                MouseUpEvent {
                    position: drag_position,
                    button: MouseButton::Left,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx);
        });
        assert!(
            update_result.is_ok(),
            "failed to run drag: {update_result:?}"
        );
        assert_eq!(
            cursor_observer.platform().cursor_style(),
            CursorStyle::IBeam
        );
    }

    #[gpui::test]
    fn test_large_animated_image_evicts_inactive_frames(cx: &mut TestAppContext) {
        let animation = make_test_render_image(3, 16, 16);
        let animation_id = animation.id;
        let active_frame = Rc::new(Cell::new(0usize));

        let (view, mut cx) = cx.add_window_view(|window, _| {
            window.set_max_inactive_image_atlas_bytes(2048);
            AtlasTestView {
                image: Some(animation.clone()),
                frame_index: active_frame.clone(),
                cached_child: None,
            }
        });

        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 0)));
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 1)));

        active_frame.set(1);
        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 0)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 1)));

        active_frame.set(2);
        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 0)));
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 1)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 2)));
    }

    #[gpui::test]
    fn test_small_animated_image_retains_frames_within_budget(cx: &mut TestAppContext) {
        let animation = make_test_render_image(3, 4, 4);
        let animation_id = animation.id;
        let active_frame = Rc::new(Cell::new(0usize));

        let (view, mut cx) = cx.add_window_view(|window, _| {
            window.set_max_inactive_image_atlas_bytes(4096);
            AtlasTestView {
                image: Some(animation.clone()),
                frame_index: active_frame.clone(),
                cached_child: None,
            }
        });

        for frame_index in 0..3 {
            active_frame.set(frame_index);
            view.update(&mut cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx));
        }

        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 0)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 1)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation_id, 2)));
    }

    #[gpui::test]
    fn test_inactive_static_images_evict_lru_above_budget(cx: &mut TestAppContext) {
        let image_a = make_test_render_image(1, 16, 16);
        let image_b = make_test_render_image(1, 16, 16);
        let image_c = make_test_render_image(1, 16, 16);
        let frame_index = Rc::new(Cell::new(0usize));

        let (view, mut cx) = cx.add_window_view(|window, _| {
            window.set_max_inactive_image_atlas_bytes(1024);
            AtlasTestView {
                image: Some(image_a.clone()),
                frame_index: frame_index.clone(),
                cached_child: None,
            }
        });

        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_a.id, 0)));

        view.update(&mut cx, |view, cx| {
            view.image = Some(image_b.clone());
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_a.id, 0)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_b.id, 0)));

        view.update(&mut cx, |view, cx| {
            view.image = Some(image_c.clone());
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx));
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(image_a.id, 0)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_b.id, 0)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_c.id, 0)));
    }

    #[gpui::test]
    fn test_dropping_last_render_image_arc_reaps_atlas_entry(cx: &mut TestAppContext) {
        let image = make_test_render_image(1, 8, 8);
        let image_id = image.id;
        let frame_index = Rc::new(Cell::new(0usize));

        let (view, mut cx) = cx.add_window_view(|_, _| AtlasTestView {
            image: Some(image.clone()),
            frame_index: frame_index.clone(),
            cached_child: None,
        });

        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));

        view.update(&mut cx, |view, cx| {
            view.image = None;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));

        drop(image);
        cx.update(|_, _| {});
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));
    }

    #[gpui::test]
    fn test_fully_clipped_images_skip_atlas_and_paint_recording(cx: &mut TestAppContext) {
        let (_, mut cx) = cx.add_window_view(|_, _| {
            PaintTestView(Rc::new(|window| {
                let mask = ContentMask {
                    bounds: Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.))),
                };
                window.with_content_mask(Some(mask), |window| {
                    for (left, scale, visible) in [
                        (12., 1., true),
                        (16., 1., false),
                        (20., 1., false),
                        (20., 0.5, true),
                        (12., 2., false),
                    ] {
                        let image = make_test_render_image(1, 8, 8);
                        let image_id = image.id;
                        let bounds = Bounds::new(point(px(left), px(0.)), size(px(8.), px(8.)));
                        let painted_images = window.next_frame.painted_images.len();
                        let sprites = window.next_frame.scene.polychrome_sprites.len();

                        let outer = window.next_frame.scene.begin_replay_bounds();
                        let transform = crate::PresentTransform {
                            scale,
                            origin: Point::default(),
                        };
                        window.with_present_transform(transform, |window| {
                            window
                                .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                                .unwrap();
                        });
                        let coverage = window.next_frame.scene.end_replay_bounds(outer);
                        assert!(
                            !coverage.is_empty(),
                            "replay coverage at x={left}, scale={scale}"
                        );

                        assert_eq!(
                            window.has_image_frame_atlas_entry(image_id, 0),
                            visible,
                            "atlas entry at x={left}, scale={scale}"
                        );
                        assert_eq!(
                            window.next_frame.painted_images.len() - painted_images,
                            usize::from(visible),
                            "paint record at x={left}, scale={scale}"
                        );
                        assert_eq!(
                            window.next_frame.scene.polychrome_sprites.len() - sprites,
                            usize::from(visible),
                            "sprite at x={left}, scale={scale}"
                        );
                    }
                });
            }))
        });

        cx.update(|window, cx| window.draw(cx));
    }

    #[gpui::test]
    fn test_paint_image_skips_missing_atlas_tile(cx: &mut TestAppContext) {
        let image = make_test_render_image(1, 8, 8);
        let params = crate::RenderImageParams {
            image_id: image.id,
            frame_index: 0,
        };
        let atlas = Rc::new(FixedTextureBytesAtlas::new(0));
        let mut window = cx.add_empty_window();
        window.update(|window, cx| {
            window.sprite_atlas = atlas.clone();
            window.replace_root(cx, |_, _| AtlasTestView {
                image: Some(image),
                frame_index: Rc::new(Cell::new(0)),
                cached_child: None,
            });

            window.draw(cx);
            assert!(window.rendered_frame.scene.polychrome_sprites.is_empty());
            assert!(window.rendered_frame.painted_images.is_empty());

            atlas.insert_image_on_texture(params, 0).unwrap();
            window.draw(cx);
            assert_eq!(window.rendered_frame.scene.polychrome_sprites.len(), 1);
        });
    }

    #[gpui::test]
    fn image_crop_skips_empty_source_tile(cx: &mut TestAppContext) {
        let image = make_test_render_image(1, 4, 4);
        let (_, mut cx) = cx.add_window_view(|window, _| {
            let params = crate::RenderImageParams {
                image_id: image.id,
                frame_index: 0,
            };
            let tile = window
                .sprite_atlas
                .get_or_insert_with(AtlasKey::from(params), &mut || {
                    Ok(Some((
                        size(DevicePixels(0), DevicePixels(4)),
                        Cow::Borrowed(&[]),
                    )))
                })
                .unwrap()
                .expect("headless atlas should return a tile");
            assert!(tile.bounds.is_empty());
            AtlasTestView {
                image: Some(image),
                frame_index: Rc::new(Cell::new(0)),
                cached_child: None,
            }
        });

        cx.update(|window, cx| {
            window.draw(cx);
            assert!(window.rendered_frame.scene.polychrome_sprites.is_empty());
        });
    }

    #[gpui::test]
    fn test_drop_image_evicts_a_painted_image_at_once(cx: &mut TestAppContext) {
        let image = make_test_render_image(2, 8, 8);
        let frame_index = Rc::new(Cell::new(0usize));

        let (view, mut cx) = cx.add_window_view(|_, _| AtlasTestView {
            image: Some(image.clone()),
            frame_index: frame_index.clone(),
            cached_child: None,
        });

        frame_index.set(1);
        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        frame_index.set(0);
        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&image)));

        cx.update(|window, _| {
            window.drop_image(image.clone()).unwrap();
            assert!(!window.has_image_atlas_entry(&image));
            assert!(!window.has_image_frame_atlas_entry(image.id, 0));
            assert!(!window.has_image_frame_atlas_entry(image.id, 1));
        });

        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image.id, 0)));
    }

    #[gpui::test]
    fn test_drop_image_with_duplicate_id_keeps_other_frames_tracked(cx: &mut TestAppContext) {
        let image = make_test_render_image(2, 8, 8);
        let mut duplicate = RenderImage::for_test(1, 8, 8);
        duplicate.id = image.id;
        let (view, mut cx) = cx.add_window_view(|_, _| AtlasTestView {
            image: Some(image.clone()),
            frame_index: Rc::new(Cell::new(1)),
            cached_child: None,
        });

        cx.update(|window, cx| {
            window.draw(cx);
            assert!(window.has_image_frame_atlas_entry(image.id, 1));
            window.drop_image(Arc::new(duplicate)).unwrap();
        });
        view.update(&mut cx, |view, cx| {
            view.image = None;
            cx.notify();
        });
        cx.update(|window, cx| {
            window.draw(cx);
            assert!(window.has_image_frame_atlas_entry(image.id, 1));
            window.drop_image(image.clone()).unwrap();
            assert!(!window.has_image_atlas_entry(&image));
        });
    }

    #[gpui::test]
    fn test_app_drop_image_with_none_reaches_current_window_and_evicts_cached_paint(
        cx: &mut TestAppContext,
    ) {
        let image = make_test_render_image(1, 8, 8);
        let image_id = image.id;
        let frame_index = Rc::new(Cell::new(0usize));
        let child_render_count = Rc::new(Cell::new(0usize));

        let (view, mut cx) = cx.add_window_view(|_, cx| {
            let cached_child = cx.new(|_| CachedImageChild {
                image: Some(image.clone()),
                render_count: child_render_count.clone(),
            });
            AtlasTestView {
                image: None,
                frame_index: frame_index.clone(),
                cached_child: Some(cached_child),
            }
        });

        cx.update(|window, cx| {
            window.draw(cx);
            window.present(cx);
        });
        assert_eq!(child_render_count.get(), 1);
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));

        cx.update(|_, cx| cx.drop_image(image.clone(), None));
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));

        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        assert_eq!(child_render_count.get(), 2);
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));

        view.update(&mut cx, |view, cx| {
            view.cached_child = None;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));
        drop(image);
        cx.update(|_, _| {});
        assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));
    }

    #[gpui::test]
    fn test_bulk_drop_evicts_painted_images_in_linear_work(cx: &mut TestAppContext) {
        const N: usize = 1_024;
        struct BulkImages(Rc<std::cell::RefCell<Vec<Arc<RenderImage>>>>);
        impl Render for BulkImages {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let images = self.0.clone();
                crate::canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        for image in images.borrow().iter() {
                            window
                                .paint_image(
                                    bounds,
                                    bounds,
                                    Corners::default(),
                                    Arc::clone(image),
                                    0,
                                    false,
                                )
                                .unwrap();
                        }
                    },
                )
                .size(px(8.))
            }
        }
        let images = Rc::new(std::cell::RefCell::new(Vec::new()));
        let window = cx.add_window(|_, _| BulkImages(images.clone()));
        for count in [N, N / 2] {
            images
                .borrow_mut()
                .extend((0..count).map(|_| make_test_render_image(1, 8, 8)));
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx);
                assert_eq!(window.rendered_frame.painted_images.len(), count);
                let (live, drops, prunes) = window.image_atlas_cache.drop_stats();
                assert_eq!(live, count);
                let mut remaining = 0;
                for image in images.take() {
                    let key = crate::RenderImageParams { image_id: image.id, frame_index: 0 };
                    assert!(window.has_atlas_key(&key.into()));
                    window.drop_image(image).unwrap();
                    remaining += usize::from(window.has_atlas_key(&key.into()));
                }
                let (live, drop_work, prune_work) = window.image_atlas_cache.drop_stats();
                assert_eq!(
                    (remaining, live, drop_work - drops, prune_work - prunes),
                    (0, 0, 2 * count, 0),
                    "bulk clear must evict each tile and retire its weak entry with two direct probes",
                );
            }).unwrap();
        }
    }

    #[gpui::test]
    fn test_scale_factor_change_evicts_stale_glyphs_and_svgs(cx: &mut TestAppContext) {
        let image = make_test_render_image(1, 8, 8);
        let image_id = image.id;
        let frame_index = Rc::new(Cell::new(0usize));

        let (_view, mut cx) = cx.add_window_view(|_, _| AtlasTestView {
            image: Some(image.clone()),
            frame_index: frame_index.clone(),
            cached_child: None,
        });

        let initial_scale = cx.update(|window, _| window.scale_factor());
        let stale_glyph = AtlasKey::Glyph(RenderGlyphParams {
            font_id: FontId(0),
            glyph_id: GlyphId(1),
            font_size: px(14.),
            subpixel_variant: Point::default(),
            scale_factor: initial_scale,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        });
        let stale_svg = AtlasKey::Svg(RenderSvgParams {
            path: SharedString::from("icons/test.svg"),
            size: size(DevicePixels(32), DevicePixels(32)),
        });

        cx.update(|window, cx| {
            window
                .sprite_atlas
                .get_or_insert_with(stale_glyph.clone(), &mut || {
                    Ok(Some((
                        size(DevicePixels(8), DevicePixels(8)),
                        Cow::Owned(vec![255; 64]),
                    )))
                })
                .unwrap();
            window
                .sprite_atlas
                .get_or_insert_with(stale_svg.clone(), &mut || {
                    Ok(Some((
                        size(DevicePixels(32), DevicePixels(32)),
                        Cow::Owned(vec![255; 32 * 32]),
                    )))
                })
                .unwrap();
            window.draw(cx);
        });

        assert!(cx.update(|window, _| window.has_atlas_key(&stale_glyph)));
        assert!(cx.update(|window, _| window.has_atlas_key(&stale_svg)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));

        cx.update(|window, cx| {
            window.set_scale_factor(initial_scale + 1.0);
            window.draw(cx);
        });

        assert!(!cx.update(|window, _| window.has_atlas_key(&stale_glyph)));
        assert!(!cx.update(|window, _| window.has_atlas_key(&stale_svg)));
        assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(image_id, 0)));
    }

    #[gpui::test]
    fn escaped_element_is_invalidated_when_draw_returns(cx: &mut TestAppContext) {
        struct StashView(Rc<RefCell<Option<crate::AnyElement>>>);

        impl Render for StashView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                *self.0.borrow_mut() = Some(div().into_any_element());
                crate::Empty
            }
        }

        let stashed = Rc::new(RefCell::new(None));
        let window = cx.add_window(|_, _| StashView(Rc::clone(&stashed)));
        cx.update_window(window.into(), |_, window, cx| window.draw(cx))
            .unwrap();
        assert!(
            !stashed
                .borrow()
                .as_ref()
                .unwrap()
                .arena_allocation_is_valid()
        );
    }

    #[gpui::test]
    fn escaped_element_is_invalidated_when_drawing_unwinds(cx: &mut App) {
        let mut escaped = None;
        let draw = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _scope = super::ElementArenaScope::enter(&cx.element_arena);
            escaped = Some(div().into_any_element());
            panic!("drawing aborted");
        }));
        assert!(draw.is_err());
        assert!(!escaped.unwrap().arena_allocation_is_valid());
    }

    #[test]
    fn test_inactive_budget_accounts_for_retained_texture_bytes() {
        const TEXTURE_BYTES: usize = 4 * 1024 * 1024;
        let atlas = FixedTextureBytesAtlas::new(TEXTURE_BYTES);
        let mut cache = super::WindowImageAtlasCache::new(TEXTURE_BYTES);

        let image_a = make_test_render_image(1, 8, 8);
        let image_b = make_test_render_image(1, 8, 8);
        let params_a = crate::RenderImageParams {
            image_id: image_a.id,
            frame_index: 0,
        };
        let params_b = crate::RenderImageParams {
            image_id: image_b.id,
            frame_index: 0,
        };

        let tile_a = atlas
            .insert_image_on_texture(params_a, 0)
            .expect("tile a inserted");
        let painted_a = cache.record_painted(
            &image_a,
            super::PaintedImageKey {
                image: params_a,
                svg_size: None,
            },
            tile_a.texture_id,
            8 * 8 * 4,
        );
        cache.finish_frame(&atlas, &[painted_a]);

        let tile_b = atlas
            .insert_image_on_texture(params_b, 1)
            .expect("tile b inserted");
        let painted_b = cache.record_painted(
            &image_b,
            super::PaintedImageKey {
                image: params_b,
                svg_size: None,
            },
            tile_b.texture_id,
            8 * 8 * 4,
        );
        cache.finish_frame(&atlas, &[painted_b]);

        assert!(atlas.contains(&AtlasKey::from(params_a)));
        assert!(atlas.contains(&AtlasKey::from(params_b)));

        cache.finish_frame(&atlas, &[]);

        assert!(!atlas.contains(&AtlasKey::from(params_a)));
        assert!(atlas.contains(&AtlasKey::from(params_b)));
    }

    struct FixedTextureBytesAtlas {
        texture_bytes: usize,
        keys: parking_lot::Mutex<super::FxHashMap<AtlasKey, crate::AtlasTile>>,
    }

    impl FixedTextureBytesAtlas {
        fn new(texture_bytes: usize) -> Self {
            Self {
                texture_bytes,
                keys: parking_lot::Mutex::new(super::FxHashMap::default()),
            }
        }

        fn insert_image_on_texture(
            &self,
            params: crate::RenderImageParams,
            texture_index: u32,
        ) -> Option<crate::AtlasTile> {
            let tile = crate::AtlasTile {
                texture_id: crate::AtlasTextureId {
                    index: texture_index,
                    kind: crate::AtlasTextureKind::Polychrome,
                },
                tile_id: crate::TileId(texture_index + 1),
                padding: 0,
                bounds: Bounds {
                    origin: Point::default(),
                    size: size(DevicePixels(8), DevicePixels(8)),
                },
            };
            self.keys.lock().insert(AtlasKey::from(params), tile);
            Some(tile)
        }
    }

    impl crate::PlatformAtlas for FixedTextureBytesAtlas {
        fn get_or_insert_with<'a>(
            &self,
            key: AtlasKey,
            _build: &mut dyn FnMut() -> anyhow::Result<
                Option<(crate::Size<DevicePixels>, Cow<'a, [u8]>)>,
            >,
        ) -> anyhow::Result<Option<crate::AtlasTile>> {
            Ok(self.keys.lock().get(&key).copied())
        }

        fn remove(&self, key: &AtlasKey) {
            self.keys.lock().remove(key);
        }

        fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
            self.keys.lock().retain(|key, _| !predicate(key));
        }

        fn texture_bytes(&self, texture_id: crate::AtlasTextureId) -> usize {
            let has_tile = self
                .keys
                .lock()
                .values()
                .any(|tile| tile.texture_id == texture_id);
            if has_tile { self.texture_bytes } else { 0 }
        }

        fn take_glyphs_invalidated(&self) -> bool {
            false
        }

        fn contains(&self, key: &AtlasKey) -> bool {
            self.keys.lock().contains_key(key)
        }
    }

    struct AtlasTestView {
        image: Option<Arc<RenderImage>>,
        frame_index: Rc<Cell<usize>>,
        cached_child: Option<Entity<CachedImageChild>>,
    }

    impl Render for AtlasTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let image = self.image.clone();
            let frame_index = self.frame_index.get();
            div()
                .size(px(64.))
                .when_some(image, |element, image| {
                    element.child(
                        crate::canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                window
                                    .paint_image(
                                        bounds,
                                        bounds,
                                        Corners::default(),
                                        image,
                                        frame_index,
                                        false,
                                    )
                                    .unwrap();
                            },
                        )
                        .size(px(64.)),
                    )
                })
                .when_some(self.cached_child.clone(), |element, child| {
                    element.child(child.cached(crate::StyleRefinement::default().size(px(32.))))
                })
        }
    }

    struct CachedImageChild {
        image: Option<Arc<RenderImage>>,
        render_count: Rc<Cell<usize>>,
    }

    impl Render for CachedImageChild {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.render_count.set(self.render_count.get() + 1);
            let image = self.image.clone();
            div().size(px(32.)).when_some(image, |element, image| {
                element.child(
                    crate::canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            window
                                .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                                .unwrap();
                        },
                    )
                    .size(px(32.)),
                )
            })
        }
    }

    #[gpui::test]
    fn test_painted_quads_are_the_quads_painted_before_the_border_split(cx: &mut TestAppContext) {
        let child_renders = Rc::new(Cell::new(0usize));
        let (view, mut cx) = cx.add_window_view(|_, cx| {
            let child = cx.new(|_| FramedChild {
                renders: child_renders.clone(),
            });
            FramedQuadsView { child }
        });

        cx.update(|window, cx| window.draw(cx));
        let check = |window: &Window| {
            let painted = window.painted_quads();
            assert_eq!(
                painted.len(),
                3,
                "one quad per paint_quad call: {painted:?}"
            );
            let framed = painted
                .iter()
                .filter(|quad| quad.border_widths.top > ScaledPixels(0.))
                .count();
            assert_eq!(framed, 2, "both bordered quads keep their borders");
            assert!(
                painted
                    .windows(2)
                    .all(|pair| pair[0].order <= pair[1].order),
                "quads come in drawing order"
            );
            assert!(
                window.rendered_frame.scene.quads.len() > painted.len(),
                "the scene still draws the split pieces"
            );
        };
        cx.update(|window, _| check(window));

        view.update(&mut cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx));
        assert_eq!(child_renders.get(), 1, "the child paint was replayed");
        cx.update(|window, _| check(window));
    }

    struct FramedQuadsView {
        child: Entity<FramedChild>,
    }

    impl Render for FramedQuadsView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size(px(100.))
                .child(
                    crate::canvas(
                        |_, _, _| {},
                        |bounds, _, window, _| {
                            let origin = bounds.origin;
                            window.paint_quad(crate::fill(
                                Bounds::new(origin, size(px(10.), px(10.))),
                                hsla(0., 1., 0.5, 1.),
                            ));
                            window.paint_quad(crate::quad(
                                Bounds::new(
                                    origin + point(px(20.), px(0.)),
                                    size(px(20.), px(20.)),
                                ),
                                Corners::default(),
                                hsla(0.3, 1., 0.5, 1.),
                                2.,
                                hsla(0.6, 1., 0.5, 1.),
                                crate::BorderStyle::Solid,
                            ));
                        },
                    )
                    .size(px(50.)),
                )
                .child(
                    self.child
                        .clone()
                        .cached(crate::StyleRefinement::default().size(px(40.))),
                )
        }
    }

    struct FramedChild {
        renders: Rc<Cell<usize>>,
    }

    impl Render for FramedChild {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div().size(px(40.)).child(
                crate::canvas(
                    |_, _, _| {},
                    |bounds, _, window, _| {
                        window.paint_quad(crate::outline(
                            Bounds::new(bounds.origin, size(px(30.), px(30.))),
                            hsla(0.1, 1., 0.5, 1.),
                            crate::BorderStyle::Solid,
                        ));
                    },
                )
                .size(px(40.)),
            )
        }
    }

    fn make_test_render_image(frame_count: usize, width: u32, height: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::for_test(frame_count, width, height))
    }

    #[gpui::test]
    fn tooltip_that_fits_on_neither_side_of_the_pointer_stays_against_the_far_edge(
        cx: &mut TestAppContext,
    ) {
        for (tooltip_size, expected_origin) in [
            // Fits after the pointer.
            (size(px(100.), px(100.)), point(px(251.), px(151.))),
            // Fits in the window, but on neither side of the pointer.
            (size(px(400.), px(300.)), point(px(200.), px(100.))),
            // Larger than the window.
            (size(px(700.), px(500.)), point(px(0.), px(0.))),
        ] {
            struct Tooltip(Bounds<Pixels>);
            impl Render for Tooltip {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div().w(self.0.size.width).h(self.0.size.height)
                }
            }
            struct Target(crate::Size<Pixels>);
            impl Render for Target {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    let size = self.0;
                    div().id("hover-target").size_full().tooltip(move |_, cx| {
                        cx.new(|_| Tooltip(Bounds::new(Point::default(), size)))
                            .into()
                    })
                }
            }
            let (_, mut cx) = cx.add_window_view(|_, _| Target(tooltip_size));
            cx.update(|window, cx| {
                window.viewport_size = size(px(600.), px(400.));
                window.refresh();
                window.draw(cx);
            });
            cx.simulate_mouse_move(point(px(250.), px(150.)), None, crate::Modifiers::default());
            cx.advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx));
            assert_eq!(
                cx.update(|window, _| window.tooltip_bounds.as_ref().unwrap().bounds),
                Bounds::new(expected_origin, tooltip_size)
            );
        }
    }
}

#[cfg(all(test, any(feature = "inspector", debug_assertions)))]
mod inspector_tests {
    use super::*;
    use crate::{
        DivInspectorState, InspectorElementId, MouseDownEvent, StyleRefinement, TestAppContext, div,
    };

    #[gpui::test]
    fn inspector_only_tracks_its_open_window(cx: &mut TestAppContext) {
        let windows = [
            cx.add_window(|_, cx| InspectorTestRoot {
                child: cx.new(|_| InspectorTestView::default()),
            }),
            cx.add_window(|_, cx| InspectorTestRoot {
                child: cx.new(|_| InspectorTestView::default()),
            }),
        ];
        for window in windows {
            assert_closed_inspector(window.into(), cx);
        }
        for _ in 0..2 {
            cx.update_window(windows[0].into(), |root, window, cx| {
                let root = root.downcast::<InspectorTestRoot>().expect("test root");
                let child_widths = root.read(cx).child.read(cx).child_widths.clone();
                window.toggle_inspector(cx);
                window.draw(cx);
                assert_eq!(child_widths.borrow().as_slice(), &[px(10.); 3]);
                let path = window
                    .rendered_frame
                    .next_inspector_instance_ids
                    .iter()
                    .find_map(|(path, count)| (*count == 3).then(|| path.clone()))
                    .expect("anonymous siblings share an inspector path");
                let selected_id = InspectorElementId {
                    path,
                    instance_id: 1,
                };
                let position = window
                    .rendered_frame
                    .pointer
                    .hitboxes
                    .iter()
                    .find(|hitbox| {
                        window.rendered_frame.inspector_hitboxes.get(&hitbox.id)
                            == Some(&selected_id)
                    })
                    .expect("middle sibling is pickable")
                    .bounds
                    .center();
                window.dispatch_mouse_move(position, cx);
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                assert!(!window.is_inspector_picking(cx));
                assert_eq!(
                    window
                        .inspector
                        .as_ref()
                        .expect("open inspector")
                        .read(cx)
                        .active_element_id(),
                    Some(&selected_id)
                );
                window.draw(cx);
                window.with_inspector_state::<DivInspectorState, _>(
                    Some(&selected_id),
                    cx,
                    |state, _| {
                        let state = state.as_mut().expect("selected div has style state");
                        assert_eq!(
                            state.base_style.size.width,
                            Some(crate::Length::from(px(10.)))
                        );
                        state.base_style.size.width = Some(crate::Length::from(px(25.)));
                    },
                );
                window.refresh();
                window.draw(cx);
                assert_eq!(
                    child_widths.borrow().as_slice(),
                    &[px(10.), px(25.), px(10.)]
                );
            })
            .expect("pick and edit a cached child");
            assert_closed_inspector(windows[1].into(), cx);
            windows[0]
                .update(cx, |_, window, cx| window.toggle_inspector(cx))
                .expect("close inspector");
            assert_closed_inspector(windows[0].into(), cx);
        }
    }

    #[gpui::test]
    fn page_scroll_picks_one_layer_per_page(cx: &mut TestAppContext) {
        struct NestedLayers;

        impl Render for NestedLayers {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                (0..6).fold(div().size(px(50.)), |child, _| {
                    div().size(px(50.)).child(child)
                })
            }
        }

        let window = cx.add_window(|_, _| NestedLayers);
        cx.update_window(window.into(), |_, window, cx| {
            window.toggle_inspector(cx);
            window.draw(cx);
            let position = point(px(25.), px(25.));
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
            for (pages, expected_depth) in [(1., 1.), (1., 2.), (-1., 1.)] {
                window.dispatch_event(
                    PlatformInput::Scroll(crate::ScrollEvent {
                        position,
                        delta: crate::ScrollDelta::Pages(point(0., pages)),
                        ..Default::default()
                    }),
                    cx,
                );
                let inspector = window.inspector.as_ref().expect("open inspector");
                assert_eq!(inspector.read(cx).pick_depth, Some(expected_depth));
            }
        })
        .expect("scroll through the layers under the cursor");
    }

    struct InspectorTestRoot {
        child: Entity<InspectorTestView>,
    }

    impl Render for InspectorTestRoot {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.child
                .clone()
                .cached(StyleRefinement::default().size(px(100.)))
        }
    }

    #[derive(Default)]
    struct InspectorTestView {
        child_widths: Rc<RefCell<Vec<Pixels>>>,
    }

    impl Render for InspectorTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let child_widths = self.child_widths.clone();
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    *child_widths.borrow_mut() =
                        bounds.iter().map(|bounds| bounds.size.width).collect();
                })
                .with_dynamic_prepaint_order(|_, _| SmallVec::from_iter([2, 0, 1]))
                .id("inspector-root")
                .flex()
                .children((0..3).map(|_| div().size(px(10.)).flex_shrink_0()))
        }
    }

    fn assert_closed_inspector(window: AnyWindowHandle, cx: &mut TestAppContext) {
        cx.update_window(window, |root, window, cx| {
            window.draw(cx);
            window.draw(cx);
            let root = root.downcast::<InspectorTestRoot>().expect("test root");
            assert_eq!(
                root.read(cx)
                    .child
                    .read(cx)
                    .child_widths
                    .borrow()
                    .as_slice(),
                &[px(10.); 3]
            );
            for frame in [&window.rendered_frame, &window.next_frame] {
                assert_eq!(frame.next_inspector_instance_ids.capacity(), 0);
                assert_eq!(frame.inspector_hitboxes.capacity(), 0);
            }
        })
        .expect("closed inspector has no bookkeeping and no style overrides");
    }
}

#[cfg(test)]
mod window_handle_root_tests {
    use crate::{
        App, AppAccessError, AppContext as _, Context, Empty, Render, TestAppContext, Window,
        WindowHandle,
    };

    struct Root(u32);

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl crate::IntoElement {
            Empty
        }
    }

    fn assert_root_lookup_fails<V: Render + 'static>(handle: WindowHandle<V>, cx: &mut App) {
        assert!(handle.read(cx).is_err());
        assert!(handle.entity(cx).is_err());
        assert!(
            handle
                .read_with(cx, |_, _| panic!("unexpected root read"))
                .is_err()
        );
        assert!(handle.root(cx).is_err());
    }

    #[gpui::test]
    fn root_reads_without_updating(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| Root(42));
        let mut async_cx = cx.to_async();
        cx.read(|cx| {
            let entity = handle.entity(&async_cx).unwrap();
            assert_eq!(handle.root(&mut async_cx).unwrap(), entity);
            assert!(std::ptr::eq(handle.read(cx).unwrap(), entity.read(cx)));
            assert_eq!(handle.read_with(&async_cx, |root, _| root.0).unwrap(), 42);
        });
        cx.update(|_| {
            let error = handle.root(&mut async_cx).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<AppAccessError>(),
                Some(AppAccessError::Borrowed { .. })
            ));
        });
    }

    #[gpui::test]
    fn root_reads_fail_while_window_is_on_stack(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| Root(42));
        cx.update_window(handle.into(), |_, _, cx| {
            assert_root_lookup_fails(handle, cx)
        })
        .unwrap();
        assert_eq!(handle.read_with(cx, |root, _| root.0).unwrap(), 42);
    }

    #[gpui::test]
    fn root_reads_fail_after_window_closes(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| Root(42));
        let _other = cx.add_window(|_, _| Empty);
        cx.update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap();
        cx.update(|cx| assert_root_lookup_fails(handle, cx));
    }

    #[gpui::test]
    fn root_reads_use_the_current_root_type(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| Empty);
        let root = cx
            .update_window(handle.into(), |_, window, cx| {
                window.replace_root(cx, |_, _| Root(42))
            })
            .unwrap();
        cx.update(|cx| {
            assert_root_lookup_fails(handle, cx);
            let handle = WindowHandle::<Root>::new(handle.window_id());
            assert_eq!(handle.entity(cx).unwrap(), root);
            assert_eq!(handle.read(cx).unwrap().0, 42);
        });
    }
}
