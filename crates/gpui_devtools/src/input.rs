use anyhow::{Context as _, Result, ensure};
use gpui::{
    App, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, Window, point, px,
};
use serde::{Deserialize, Serialize};

/// Input as the user would give it. Positions are in logical pixels of the window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[allow(missing_docs, reason = "named after what they hold")]
pub enum InputEvent {
    /// Presses and releases a key, such as `enter`, `ctrl-c` or `shift-tab`.
    Key(String),
    /// Types text, one character at a time.
    Text(String),
    /// Moves the pointer.
    MouseMove { x: f32, y: f32 },
    /// Presses a button and holds it.
    MouseDown {
        x: f32,
        y: f32,
        #[serde(default)]
        button: PointerButton,
    },
    /// Releases a button.
    MouseUp {
        x: f32,
        y: f32,
        #[serde(default)]
        button: PointerButton,
    },
    /// Moves the pointer, then presses and releases a button.
    Click {
        x: f32,
        y: f32,
        #[serde(default)]
        button: PointerButton,
    },
    /// Scrolls by a distance in pixels, as a trackpad would. A negative `dy` scrolls down.
    Scroll {
        x: f32,
        y: f32,
        #[serde(default)]
        dx: f32,
        #[serde(default)]
        dy: f32,
    },
}

/// A button of the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs, reason = "named after the buttons")]
pub enum PointerButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl From<PointerButton> for MouseButton {
    fn from(button: PointerButton) -> Self {
        match button {
            PointerButton::Left => Self::Left,
            PointerButton::Right => Self::Right,
            PointerButton::Middle => Self::Middle,
        }
    }
}

/// One thing to dispatch. The window draws between two of them, as it does between real events.
pub(crate) enum Step {
    Press(Keystroke),
    Release(Keystroke),
    Pointer(PlatformInput),
}

impl Step {
    pub fn dispatch(self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Press(keystroke) => {
                window.dispatch_keystroke(keystroke, cx);
            }
            Self::Release(keystroke) => {
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
            }
            Self::Pointer(input) => {
                window.dispatch_event(input, cx);
            }
        }
    }
}

impl InputEvent {
    /// Splits the event into steps. Fails if it can't be given to a window.
    pub(crate) fn steps(&self, cx: &App) -> Result<Vec<Step>> {
        Ok(match self {
            Self::Key(key) => {
                let keystroke = Keystroke::parse_with_os(key, cx.platform_info().os)
                    .with_context(|| format!("{key:?} is not a key"))?;
                vec![Step::Press(keystroke.clone()), Step::Release(keystroke)]
            }
            Self::Text(text) => text
                .chars()
                .map(type_character)
                .flat_map(|keystroke| [Step::Press(keystroke.clone()), Step::Release(keystroke)])
                .collect(),
            Self::MouseMove { x, y } => vec![move_to(position(*x, *y)?)],
            Self::MouseDown { x, y, button } => vec![press(position(*x, *y)?, *button)],
            Self::MouseUp { x, y, button } => vec![release(position(*x, *y)?, *button)],
            Self::Click { x, y, button } => {
                let position = position(*x, *y)?;
                vec![
                    move_to(position),
                    press(position, *button),
                    release(position, *button),
                ]
            }
            Self::Scroll { x, y, dx, dy } => {
                vec![Step::Pointer(PlatformInput::Scroll(ScrollEvent {
                    position: position(*x, *y)?,
                    delta: ScrollDelta::Pixels(position_like(*dx, *dy, "distance")?),
                    ..ScrollEvent::default()
                }))]
            }
        })
    }
}

fn position(x: f32, y: f32) -> Result<Point<Pixels>> {
    position_like(x, y, "position")
}

fn position_like(x: f32, y: f32, what: &str) -> Result<Point<Pixels>> {
    ensure!(
        x.is_finite() && y.is_finite(),
        "the {what} {x}, {y} isn't finite"
    );
    Ok(point(px(x), px(y)))
}

fn type_character(character: char) -> Keystroke {
    let key = match character {
        '\n' => "enter".into(),
        '\t' => "tab".into(),
        ' ' => "space".into(),
        _ => character.to_lowercase().to_string(),
    };
    Keystroke {
        modifiers: Modifiers {
            shift: character.is_uppercase(),
            ..Modifiers::default()
        },
        key_char: (!matches!(character, '\n' | '\t')).then(|| character.to_string()),
        key,
        ..Keystroke::default()
    }
}

pub(crate) fn move_to(position: Point<Pixels>) -> Step {
    Step::Pointer(PlatformInput::MouseMove(MouseMoveEvent {
        position,
        pressed_button: None,
        modifiers: Modifiers::default(),
    }))
}

fn press(position: Point<Pixels>, button: PointerButton) -> Step {
    Step::Pointer(PlatformInput::MouseDown(MouseDownEvent {
        button: button.into(),
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    }))
}

fn release(position: Point<Pixels>, button: PointerButton) -> Step {
    Step::Pointer(PlatformInput::MouseUp(MouseUpEvent {
        button: button.into(),
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
    }))
}
