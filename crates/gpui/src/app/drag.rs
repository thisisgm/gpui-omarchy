use crate::{
    AnyView, App, CursorStyle, Entity, ExternalDragPayload, FileDropEvent, Pixels, Point, Render,
    Window, WindowId,
};
use std::{any::Any, sync::Arc};

/// Names the active drag, also while a draw has it out of `App::active_drag`.
pub(super) struct ActiveDragSession {
    id: u64,
    /// The window that the platform dragged files into; `None` for a drag that began in the app.
    receiving_window: Option<WindowId>,
}

pub(super) struct PlatformOwnedDrag {
    /// The drag that the platform took. Another active drag is not the platform's to drop or end.
    id: u64,
    source_window: WindowId,
    state: PlatformOwnedDragState,
    // The platform draws the payload's image under the pointer, so the window does not draw the drag view too.
    image: bool,
}

enum PlatformOwnedDragState {
    Suspended(AnyDrag),
    // A source-window drop consumes `active_drag` before AppKit ends the dragging session, so this
    // marker can outlive the active drag and is cleaned up by `FileDropEvent::Ended`.
    RestoredInSourceWindow,
}

/// Contains state associated with an active drag operation, started by dragging an element
/// within the window or by dragging into the app from the underlying platform.
pub struct AnyDrag {
    /// The view used to render this drag
    pub view: AnyView,

    /// The value of the dragged item, to be dropped
    pub value: Arc<dyn Any>,

    /// This is used to render the dragged item in the same place
    /// on the original element that the drag was initiated
    pub cursor_offset: Point<Pixels>,

    /// The cursor style to use while dragging
    pub cursor_style: Option<CursorStyle>,

    /// Resolves the payload offered at promotion (viewport exit, or the first move with `external_at_start`); once per gesture.
    pub external_payload_source: Option<ExternalDragPayloadSource>,

    /// Offers the payload to the platform at the first drag move, not at viewport exit; one attempt.
    pub(crate) external_at_start: bool,
}

/// Lazily resolves the payload handed to the platform when an internal drag is
/// promoted to a native drag session.
pub type ExternalDragPayloadSource =
    Box<dyn FnOnce(&mut Window, &mut App) -> Option<ExternalDragPayload> + 'static>;

impl App {
    /// Is there currently something being dragged?
    pub fn has_active_drag(&self) -> bool {
        self.active_drag.is_some()
    }

    /// Gets the cursor style of the currently active drag operation.
    pub fn active_drag_cursor_style(&self) -> Option<CursorStyle> {
        self.active_drag.as_ref().and_then(|drag| drag.cursor_style)
    }

    /// Starts an in-app drag without a pointer gesture; it drops through `on_drop::<T>` like a pointer drag.
    /// It replaces the active drag. If the platform still drags the old one, that can neither drop nor end the new one.
    pub fn start_drag<T: 'static, W: Render>(
        &mut self,
        value: T,
        view: Entity<W>,
        cursor_offset: Point<Pixels>,
        external_payload: Option<ExternalDragPayloadSource>,
    ) {
        self.begin_drag(AnyDrag {
            view: view.into(),
            value: Arc::new(value),
            cursor_offset,
            cursor_style: None,
            external_payload_source: external_payload,
            external_at_start: false,
        });
    }

    /// Makes `drag`, which began in the app, the active drag. The platform's drag loses its claim to the slot.
    pub(crate) fn begin_drag(&mut self, drag: AnyDrag) {
        self.platform_owned_drag = None;
        self.activate_drag(drag, None);
    }

    /// Whether the platform's drag, not another one, is what `event` moves, drops or ends in `window`.
    /// An entering drag is first given its place: the app's own drag is restored, or the active drag makes way for files.
    pub(crate) fn admit_file_drop(&mut self, event: &FileDropEvent, window: WindowId) -> bool {
        match event {
            FileDropEvent::OwnDragEntered { .. } => {
                self.platform_drag_restored_in(window)
                    || self.restore_platform_drag(window)
                    || self.make_way_for_files()
            }
            FileDropEvent::Entered { .. } => self.make_way_for_files(),
            FileDropEvent::Pending { .. } | FileDropEvent::Submit { .. } => {
                self.platform_may_drop_in(window)
            }
            FileDropEvent::Exited | FileDropEvent::Ended => true,
        }
    }

    /// Whether files from the platform may become the active drag. They never replace a drag that began in the app.
    fn make_way_for_files(&mut self) -> bool {
        // The platform's own drag left its source window, maybe before that window heard of it.
        if let Some(source) = self.platform_owned_drag.as_ref().map(|d| d.source_window)
            && self.platform_drag_restored_in(source)
            && !self.hand_restored_drag_to_platform(source)
        {
            // A draw has the payload out of its slot, so the drag cannot wait for its return and ends here.
            self.platform_owned_drag = None;
            self.active_drag_session = None;
        }
        self.active_drag_session
            .as_ref()
            .is_none_or(|session| session.receiving_window.is_some())
    }

    /// Makes admitted files that the platform dragged into `window` the active drag.
    /// They may be this app's own platform drag over another window, so a suspended drag stays with the platform.
    pub(crate) fn begin_incoming_drag(&mut self, drag: AnyDrag, window: WindowId) {
        self.activate_drag(drag, Some(window));
    }

    fn activate_drag(&mut self, drag: AnyDrag, receiving_window: Option<WindowId>) {
        self.last_drag_id += 1;
        self.active_drag_session = Some(ActiveDragSession {
            id: self.last_drag_id,
            receiving_window,
        });
        self.active_drag = Some(drag);
    }

    /// The ID of the active drag, also while a draw has it out of its slot. No two drags share an ID.
    pub(crate) fn active_drag_id(&self) -> Option<u64> {
        self.active_drag_session.as_ref().map(|session| session.id)
    }

    /// Takes the active drag if it is still the one that `id` names.
    pub(crate) fn take_active_drag(&mut self, id: Option<u64>) -> Option<AnyDrag> {
        if self.active_drag_id() != id {
            return None;
        }
        self.active_drag_session = None;
        self.active_drag.take()
    }

    /// Stops active drag and clears any related effects.
    pub fn stop_active_drag(&mut self, window: &mut Window) -> bool {
        let Some(session) = self.active_drag_session.take() else {
            return false;
        };
        self.active_drag = None;
        self.platform_owned_drag
            .take_if(|drag| drag.id == session.id);
        window.refresh();
        true
    }

    pub(crate) fn hand_active_drag_to_platform(
        &mut self,
        source_window: WindowId,
        image: bool,
    ) -> bool {
        let Some(id) = self.active_drag_id() else {
            return false;
        };
        let Some(drag) = self.active_drag.take() else {
            return false;
        };
        self.active_drag_session = None;
        self.platform_owned_drag = Some(PlatformOwnedDrag {
            id,
            source_window,
            state: PlatformOwnedDragState::Suspended(drag),
            image,
        });
        true
    }

    /// Keeps a platform drag started over its source window restored there, so its drop targets answer at once.
    pub(crate) fn keep_active_drag_with_platform(
        &mut self,
        source_window: WindowId,
        image: bool,
    ) -> bool {
        let Some(id) = self.active_drag_id() else {
            return false;
        };
        self.platform_owned_drag = Some(PlatformOwnedDrag {
            id,
            source_window,
            state: PlatformOwnedDragState::RestoredInSourceWindow,
            image,
        });
        true
    }

    pub(crate) fn forget_restored_platform_drag(&mut self, source_window: WindowId) {
        if self.platform_owned_drag.as_ref().is_some_and(|drag| {
            drag.source_window == source_window
                && matches!(&drag.state, PlatformOwnedDragState::RestoredInSourceWindow)
        }) {
            self.platform_owned_drag = None;
        }
    }

    /// Whether this window's active drag is a platform drag restored in its source window.
    pub(crate) fn platform_drag_restored_in(&self, window: WindowId) -> bool {
        self.platform_owned_drag.as_ref().is_some_and(|drag| {
            drag.source_window == window
                && self.active_drag_id() == Some(drag.id)
                && matches!(&drag.state, PlatformOwnedDragState::RestoredInSourceWindow)
        })
    }

    /// Whether the platform may move or drop the active drag in `window`: that drag is the platform's own.
    /// Without an active drag it may not, because the app declined the platform's files or already ended them.
    fn platform_may_drop_in(&self, window: WindowId) -> bool {
        self.platform_drag_restored_in(window)
            || self
                .active_drag_session
                .as_ref()
                .is_some_and(|session| session.receiving_window == Some(window))
    }

    /// Whether the platform already draws this window's active drag image.
    pub(crate) fn platform_draws_drag_in(&self, window: WindowId) -> bool {
        self.platform_drag_restored_in(window)
            && self
                .platform_owned_drag
                .as_ref()
                .is_some_and(|drag| drag.image)
    }

    pub(crate) fn restore_platform_drag(&mut self, source_window: WindowId) -> bool {
        let Some(platform_drag) = self
            .platform_owned_drag
            .as_mut()
            .filter(|drag| drag.source_window == source_window)
        else {
            return false;
        };
        let state = std::mem::replace(
            &mut platform_drag.state,
            PlatformOwnedDragState::RestoredInSourceWindow,
        );
        let PlatformOwnedDragState::Suspended(drag) = state else {
            return false;
        };
        self.active_drag_session = Some(ActiveDragSession {
            id: platform_drag.id,
            receiving_window: None,
        });
        self.active_drag = Some(drag);
        true
    }

    pub(crate) fn hand_restored_drag_to_platform(&mut self, source_window: WindowId) -> bool {
        if !self.platform_drag_restored_in(source_window) {
            return false;
        }
        let image = self.platform_draws_drag_in(source_window);
        self.hand_active_drag_to_platform(source_window, image)
    }

    pub(crate) fn end_platform_drag(&mut self, source_window: WindowId) -> bool {
        let Some(ended) = self
            .platform_owned_drag
            .take_if(|drag| drag.source_window == source_window)
        else {
            return false;
        };
        self.take_active_drag(Some(ended.id));
        true
    }

    /// Forgets the files that the platform dragged into `window`, because they left it or it closes.
    pub(crate) fn end_incoming_drag(&mut self, window: WindowId) {
        if self
            .active_drag_session
            .take_if(|session| session.receiving_window == Some(window))
            .is_some()
        {
            self.active_drag = None;
        }
    }

    /// Calls `f` with the active drag out of its slot, so that `f` can use the app, then puts it back.
    /// Only the drag that is still active goes back, not one that `f` ended, replaced, or handed to the platform.
    pub(crate) fn with_active_drag<R>(
        &mut self,
        f: impl FnOnce(&AnyDrag, &mut Self) -> R,
    ) -> Option<R> {
        let id = self.active_drag_id();
        let drag = self.active_drag.take()?;
        let result = f(&drag, self);
        if self.active_drag_id() == id && self.active_drag.is_none() {
            self.active_drag = Some(drag);
        }
        Some(result)
    }

    /// Sets the cursor style for the currently active drag operation.
    pub fn set_active_drag_cursor_style(
        &mut self,
        cursor_style: CursorStyle,
        window: &mut Window,
    ) -> bool {
        if let Some(ref mut drag) = self.active_drag {
            drag.cursor_style = Some(cursor_style);
            window.refresh();
            true
        } else {
            false
        }
    }
}
