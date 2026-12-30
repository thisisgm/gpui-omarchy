use crate::{Pixels, Point};

/// Where the pointer is, as far as the window knows.
///
/// The OS stops reporting positions once the pointer leaves, so the last one
/// must not be hit-tested until the pointer returns.
#[derive(Clone, Copy, Debug)]
pub(super) enum Pointer {
    Inside(Point<Pixels>),
    Outside { last_position: Point<Pixels> },
}

impl Pointer {
    /// The position to hit-test, if the pointer is in the window.
    pub(super) fn position(self) -> Option<Point<Pixels>> {
        match self {
            Self::Inside(position) => Some(position),
            Self::Outside { last_position: _ } => None,
        }
    }

    /// The current position, or the last known one if the pointer left.
    pub(super) fn last_position(self) -> Point<Pixels> {
        match self {
            Self::Inside(position) => position,
            Self::Outside { last_position } => last_position,
        }
    }

    pub(super) fn move_to(&mut self, position: Point<Pixels>) {
        *self = Self::Inside(position);
    }

    /// Returns whether the pointer was in the window.
    pub(super) fn leave(&mut self) -> bool {
        match *self {
            Self::Inside(last_position) => {
                *self = Self::Outside { last_position };
                true
            }
            Self::Outside { last_position: _ } => false,
        }
    }

    /// Updates the position after the window moved under the pointer. That
    /// alone doesn't bring the pointer into the window.
    pub(super) fn sync_position(&mut self, current: Point<Pixels>) {
        match self {
            Self::Inside(position)
            | Self::Outside {
                last_position: position,
            } => *position = current,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        App, Context, MouseExitEvent, PlatformInput, Render, TestAppContext, div, point, px,
    };
    use std::{cell::Cell, rc::Rc};

    struct HoverPad {
        hovered: Rc<Cell<bool>>,
        exits: Rc<Cell<usize>>,
    }

    impl Render for HoverPad {
        fn render(
            &mut self,
            _: &mut super::super::Window,
            _: &mut Context<Self>,
        ) -> impl crate::IntoElement {
            use crate::prelude::*;

            let hovered = self.hovered.clone();
            let exits = self.exits.clone();
            div()
                .id("pad")
                .size(px(100.))
                .on_hover(move |value, _, _| hovered.set(*value))
                .on_mouse_exit(move |_, _, _| exits.update(|count| count + 1))
        }
    }

    #[gpui::test]
    fn pointer_exit_stays_clear_on_repaint(cx: &mut TestAppContext) {
        let hovered = Rc::new(Cell::new(false));
        let exits = Rc::new(Cell::new(0));
        let (_, mut window) = cx.add_window_view(|_, _| HoverPad {
            hovered: hovered.clone(),
            exits: exits.clone(),
        });
        let repaint = |window: &mut super::super::Window, cx: &mut App| {
            window.refresh();
            window.draw(cx);
        };
        let position = point(px(25.), px(25.));
        window.update(repaint);
        assert!(!hovered.get());
        window.simulate_mouse_move(position, None, Default::default());
        window.update(repaint);
        assert!(hovered.get());
        window.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseExited(MouseExitEvent {
                    position,
                    pressed_button: None,
                    modifiers: Default::default(),
                }),
                cx,
            );
            assert_eq!(window.mouse_position(), position);
        });
        assert_eq!(exits.get(), 1);
        window.update(repaint);
        window.update(repaint);
        assert!(!hovered.get());
    }
}
