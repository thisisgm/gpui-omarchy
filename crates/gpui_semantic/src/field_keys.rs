//! Ownership decisions for shortcuts received while an editable field has focus.

use crate::commands::{Key, Modifiers, Shortcut};

/// The focused field's state before processing the keystroke.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FieldState {
    pub is_empty: bool,
    pub has_selection: bool,
    pub read_only: bool,
    pub multiline: bool,
}

/// Parent handoffs allowed by the field's enclosing widget.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FieldOverrides {
    pub forward_escape: bool,
    pub forward_enter: bool,
    pub forward_up_down: bool,
    pub forward_page_nav: bool,
    pub forward_tab: bool,
    pub forward_empty_copy_cut: bool,
}

impl FieldOverrides {
    /// Owns field keys while leaving unrelated application shortcuts available.
    pub const fn plain_text() -> Self {
        Self {
            forward_escape: false,
            forward_enter: false,
            forward_up_down: false,
            forward_page_nav: false,
            forward_tab: false,
            forward_empty_copy_cut: false,
        }
    }

    /// Gives a picker's list navigation, dismissal, and confirmation to its parent.
    pub const fn picker() -> Self {
        Self {
            forward_escape: true,
            forward_enter: true,
            forward_up_down: true,
            forward_page_nav: true,
            ..Self::plain_text()
        }
    }

    /// Keeps multiline text navigation in the field and permits Ctrl+Enter to submit.
    ///
    /// Set [`FieldState::multiline`] on the field to distinguish Enter from Ctrl+Enter.
    pub const fn multiline() -> Self {
        Self {
            forward_enter: true,
            ..Self::plain_text()
        }
    }
}

/// Where a focused field routes a shortcut.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FieldKeyDecision {
    /// The field owns the key. The parent must suppress application shortcuts.
    Consume,
    /// The enclosing widget or application may handle the key.
    ForwardToParent,
}

impl FieldKeyDecision {
    /// Reports whether the focused field owns the key, even if editing would do nothing.
    pub const fn is_field_owned(self) -> bool {
        matches!(self, Self::Consume)
    }
}

/// Routes a key without changing field state.
///
/// Empty and read-only fields still own editing keys. A read-only field never
/// hands off cut. Copy and writable cut can hand off only when there is no
/// selection and the caller opts in.
pub fn route_field_key(
    key: &Shortcut,
    state: FieldState,
    overrides: FieldOverrides,
) -> FieldKeyDecision {
    use FieldKeyDecision::{Consume, ForwardToParent};
    use Modifiers as Mods;

    const CTRL_SHIFT: Modifiers = Mods::CTRL.with_shift();

    let forward = match (key.key, key.modifiers) {
        (
            Key::Backspace | Key::Delete | Key::Home | Key::End | Key::Left | Key::Right,
            Mods::NONE | Mods::SHIFT | Mods::CTRL | CTRL_SHIFT,
        ) => false,
        (Key::Char('a' | 'A' | 'v' | 'V' | 'y' | 'Y' | 'z' | 'Z'), Mods::CTRL)
        | (Key::Char('z' | 'Z'), CTRL_SHIFT) => false,
        (Key::Char(character), Mods::NONE | Mods::SHIFT) if !character.is_control() => false,
        (Key::Space, Mods::NONE | Mods::SHIFT) => false,
        (Key::Char('c' | 'C'), Mods::CTRL) => {
            !state.has_selection && overrides.forward_empty_copy_cut
        }
        (Key::Char('x' | 'X'), Mods::CTRL) => {
            !state.read_only && !state.has_selection && overrides.forward_empty_copy_cut
        }
        (Key::Escape, Mods::NONE) => overrides.forward_escape,
        (Key::Enter, Mods::NONE | Mods::SHIFT) => !state.multiline && overrides.forward_enter,
        (Key::Enter, Mods::CTRL) if state.multiline => overrides.forward_enter,
        (Key::Up | Key::Down, Mods::NONE | Mods::SHIFT) => {
            !state.multiline && overrides.forward_up_down
        }
        (Key::PageUp | Key::PageDown, Mods::NONE | Mods::SHIFT) => {
            !state.multiline && overrides.forward_page_nav
        }
        (Key::Tab, Mods::NONE | Mods::SHIFT) => overrides.forward_tab,
        _ => true,
    };

    if forward { ForwardToParent } else { Consume }
}
