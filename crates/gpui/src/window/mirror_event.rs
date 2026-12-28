use super::*;
use crate::{
    LongPressEvent, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MousePressureEvent,
    MouseUpEvent, PinchEvent, ScrollEvent, TouchDragEvent,
};

impl Window {
    pub(crate) fn mirror_event(&self, event: &dyn Any) -> Option<PlatformInput> {
        if !self.pointer_for_read().mirror_input.enabled
            && self
                .mouse_dispatch_for_read()
                .is_none_or(|dispatch| dispatch.present.is_none())
        {
            return None;
        }
        let input = if let Some(event) = event.downcast_ref::<MouseMoveEvent>() {
            PlatformInput::MouseMove(event.clone())
        } else if let Some(event) = event.downcast_ref::<MouseDownEvent>() {
            PlatformInput::MouseDown(event.clone())
        } else if let Some(event) = event.downcast_ref::<MouseUpEvent>() {
            PlatformInput::MouseUp(event.clone())
        } else if let Some(event) = event.downcast_ref::<MouseExitEvent>() {
            PlatformInput::MouseExited(event.clone())
        } else if let Some(event) = event.downcast_ref::<MousePressureEvent>() {
            PlatformInput::MousePressure(event.clone())
        } else if let Some(event) = event.downcast_ref::<ScrollEvent>() {
            PlatformInput::Scroll(event.clone())
        } else if let Some(event) = event.downcast_ref::<PinchEvent>() {
            PlatformInput::Pinch(event.clone())
        } else if let Some(event) = event.downcast_ref::<LongPressEvent>() {
            PlatformInput::LongPress(event.clone())
        } else if let Some(event) = event.downcast_ref::<TouchDragEvent>() {
            PlatformInput::TouchDrag(event.clone())
        } else {
            return None;
        };
        let scroll = matches!(input, PlatformInput::Scroll(_));
        let scope = self
            .mouse_dispatch_for_read()
            .and_then(|dispatch| dispatch.scope);
        let logical = |position| self.mirror_coordinates(position, scope, scroll);
        let map = |position| logical(position).0;
        Some(match input {
            PlatformInput::MouseMove(mut event) => {
                event.position = map(event.position);
                PlatformInput::MouseMove(event)
            }
            PlatformInput::MouseDown(mut event) => {
                event.position = map(event.position);
                PlatformInput::MouseDown(event)
            }
            PlatformInput::MouseUp(mut event) => {
                event.position = map(event.position);
                PlatformInput::MouseUp(event)
            }
            PlatformInput::MouseExited(mut event) => {
                event.position = map(event.position);
                PlatformInput::MouseExited(event)
            }
            PlatformInput::MousePressure(mut event) => {
                event.position = map(event.position);
                PlatformInput::MousePressure(event)
            }
            PlatformInput::Scroll(mut event) => {
                let (position, in_region) = logical(event.position);
                event.position = position;
                if !in_region {
                    event.delta = Mirror::scroll_delta(event.delta);
                }
                event.delta = self.present_scroll_delta(event.delta);
                PlatformInput::Scroll(event)
            }
            PlatformInput::Pinch(mut event) => {
                event.position = map(event.position);
                PlatformInput::Pinch(event)
            }
            PlatformInput::LongPress(mut event) => {
                event.start_position = map(event.start_position);
                event.position = map(event.position);
                PlatformInput::LongPress(event)
            }
            PlatformInput::TouchDrag(mut event) => {
                event.start_position = map(event.start_position);
                event.position = map(event.position);
                PlatformInput::TouchDrag(event)
            }
            input => input,
        })
    }
}
