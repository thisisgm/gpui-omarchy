//! Renderer-independent tokens, commands, and widget state for GUI and TUI applications.
//!
//! Route a shortcut through the focused field before dispatching parent commands.
//!
//! ```
//! use gpui_semantic::commands::Shortcut;
//! use gpui_semantic::field_keys::{FieldOverrides, FieldState, route_field_key};
//!
//! let field = FieldState { is_empty: true, ..FieldState::default() };
//! let keys = FieldOverrides::picker();
//! assert!(route_field_key(&Shortcut::parse("Backspace")?, field, keys).is_field_owned());
//! assert!(!route_field_key(&Shortcut::parse("Down")?, field, keys).is_field_owned());
//! # Ok::<(), gpui_semantic::commands::ShortcutParseError>(())
//! ```

mod caseless;
pub mod commands;
pub mod field_keys;
pub mod tokens;
pub mod widgets;

#[cfg(test)]
mod tests;
