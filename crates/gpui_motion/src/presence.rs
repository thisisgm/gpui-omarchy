//! Visual-only exit animation for an optional GPUI element.

use gpui::{
    AnyElement, App, Bounds, Display, Element, ElementId, GlobalElementId, InspectorElementId,
    Instant, IntoElement, LayoutId, Pixels, Point, PresentTransform, SceneSnapshot, Style, Window,
};
use std::{cell::Cell, panic::Location, rc::Rc, time::Duration};

/// Frame-to-frame state owned by a mounted [`Presence`].
#[derive(Default)]
pub struct PresenceState {
    snapshot: Option<SceneSnapshot>,
    exit: Option<Exit>,
    frame_request: Option<Rc<FrameRequest>>,
}

struct Exit {
    started: Instant,
    duration: Duration,
    scale: f32,
    offset: Point<Pixels>,
}

#[derive(Default)]
struct FrameRequest {
    pending: Cell<bool>,
    active: Cell<bool>,
}

impl FrameRequest {
    fn request_frame(self: &Rc<Self>, window: &Window) {
        self.active.set(true);
        if self.pending.replace(true) {
            return;
        }
        let request = Rc::downgrade(self);
        let view = window.current_view();
        window.on_next_frame(move |_, cx| {
            if let Some(request) = request.upgrade() {
                request.pending.set(false);
                if request.active.get() {
                    cx.notify(view);
                }
            }
        });
    }
}

/// Retains the last painted child as a visual ghost when the child is removed.
///
/// Keep this element mounted with a stable ID. A returning child replaces its
/// ghost immediately. Use one wrapper per key to animate exits in a list.
pub struct Presence {
    id: ElementId,
    child: Option<AnyElement>,
    duration: Duration,
    scale: f32,
    offset: Point<Pixels>,
    location: &'static Location<'static>,
}

impl Presence {
    /// Creates an empty presence wrapper with a 180 ms fade.
    #[track_caller]
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            child: None,
            duration: Duration::from_millis(180),
            scale: 1.,
            offset: Point::default(),
            location: Location::caller(),
        }
    }

    /// Sets the live child for this frame. Omit this call to start its exit.
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.child = Some(child.into_any_element());
        self
    }

    /// Sets the exit duration, capped at ten seconds. Zero disables the exit.
    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration.min(Duration::from_secs(10));
        self
    }

    /// Sets the final scale about the captured bounds' center and offset in window pixels.
    /// A non-positive or non-finite scale uses one. A non-finite offset uses zero.
    pub fn exit_transform(mut self, scale: f32, offset: Point<Pixels>) -> Self {
        if scale.is_finite() && scale > 0. {
            self.scale = scale;
        }
        if offset.x.as_f32().is_finite() && offset.y.as_f32().is_finite() {
            self.offset = offset;
        }
        self
    }
}

impl Element for Presence {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        Some(self.location)
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let layout = match &mut self.child {
            Some(child) => child.request_layout(window, cx),
            None => window.request_layout(
                Style {
                    display: Display::None,
                    ..Style::default()
                },
                [],
                cx,
            ),
        };
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = &mut self.child {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(id) = id else {
            return;
        };
        window.with_element_state(id, |state: Option<PresenceState>, window| {
            let mut state = state.unwrap_or_default();
            if let Some(child) = &mut self.child {
                state.exit = None;
                if self.duration.is_zero() {
                    child.paint(window, cx);
                    state.snapshot = None;
                } else {
                    state.snapshot = window.capture_scene_snapshot(bounds, cx, |window, cx| {
                        child.paint(window, cx);
                    });
                }
            } else if let Some(snapshot) = &state.snapshot {
                let now = window.frame_time();
                let exit = state.exit.get_or_insert_with(|| Exit {
                    started: now,
                    duration: self.duration,
                    scale: self.scale,
                    offset: self.offset,
                });
                let elapsed = now.saturating_duration_since(exit.started);
                let active = elapsed < exit.duration && {
                    let progress = elapsed.as_secs_f32() / exit.duration.as_secs_f32();
                    let transform = PresentTransform {
                        scale: (1. - progress) + exit.scale * progress,
                        origin: snapshot.bounds().center(),
                    };
                    window.replay_scene_snapshot(
                        snapshot,
                        1. - progress,
                        Some(transform),
                        exit.offset * progress,
                        cx,
                    )
                };
                if !active {
                    state.snapshot = None;
                    state.exit = None;
                }
            }
            if state.exit.is_some() {
                state
                    .frame_request
                    .get_or_insert_with(Rc::default)
                    .request_frame(window);
            } else if let Some(request) = &state.frame_request {
                request.active.set(false);
            }
            ((), state)
        });
    }
}
