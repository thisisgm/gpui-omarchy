/// The action a dialog button represents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonRole {
    Primary,
    Cancel,
    Destructive,
    Secondary,
}

/// A labeled dialog action with a stable ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DialogButton {
    pub id: String,
    pub label: String,
    pub role: ButtonRole,
}

/// Ordered dialog buttons and keyboard focus.
#[derive(Clone, Debug, Default)]
pub struct DialogState {
    buttons: Vec<DialogButton>,
    focused: usize,
}

impl DialogState {
    /// Prefers Cancel when a destructive action is present.
    ///
    /// With only destructive actions, no button starts focused. Otherwise a
    /// primary or another safe action is used when no preferred Cancel exists.
    pub fn new(buttons: Vec<DialogButton>) -> Self {
        let primary = buttons
            .iter()
            .position(|button| button.role == ButtonRole::Primary);
        let focused = if buttons
            .iter()
            .any(|button| button.role == ButtonRole::Destructive)
        {
            buttons
                .iter()
                .position(|button| button.role == ButtonRole::Cancel)
                .or(primary)
                .or_else(|| {
                    buttons
                        .iter()
                        .position(|button| button.role != ButtonRole::Destructive)
                })
                .unwrap_or(buttons.len())
        } else {
            primary.unwrap_or(0)
        };
        Self { buttons, focused }
    }

    /// Explicitly focuses a valid button index. An invalid index uses the safe default.
    pub fn with_initial_focus(buttons: Vec<DialogButton>, focused: usize) -> Self {
        if focused < buttons.len() {
            Self { buttons, focused }
        } else {
            Self::new(buttons)
        }
    }

    pub fn buttons(&self) -> &[DialogButton] {
        &self.buttons
    }

    /// Returns the focused index, if any.
    pub fn focused(&self) -> Option<usize> {
        (self.focused < self.buttons.len()).then_some(self.focused)
    }

    pub fn focus_next(&mut self) {
        self.focused = self
            .focused()
            .map_or(0, |index| (index + 1) % self.buttons.len());
    }

    pub fn focus_prev(&mut self) {
        self.focused = match self.focused() {
            Some(index) if index > 0 => index - 1,
            _ => self.buttons.len().saturating_sub(1),
        };
    }

    /// Returns the action ID for the focused button.
    pub fn activate_focused(&self) -> Option<&str> {
        self.buttons
            .get(self.focused)
            .map(|button| button.id.as_str())
    }

    /// Returns the first Cancel action's ID, if the dialog provides one.
    pub fn cancel(&self) -> Option<&str> {
        self.buttons
            .iter()
            .find(|button| button.role == ButtonRole::Cancel)
            .map(|button| button.id.as_str())
    }
}
