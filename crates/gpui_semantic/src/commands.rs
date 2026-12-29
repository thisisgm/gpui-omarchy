//! Shared keyboard shortcuts and insertion-ordered command descriptors.

use std::{fmt, str::FromStr};

use crate::caseless::CaselessQuery;

/// Modifier keys held with a shortcut's main key.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        super_key: false,
    };
    pub const CTRL: Self = Self::NONE.with_ctrl();
    pub const ALT: Self = Self::NONE.with_alt();
    pub const SHIFT: Self = Self::NONE.with_shift();
    pub const SUPER: Self = Self::NONE.with_super();

    pub const fn with_ctrl(self) -> Self {
        Self { ctrl: true, ..self }
    }

    pub const fn with_alt(self) -> Self {
        Self { alt: true, ..self }
    }

    pub const fn with_shift(self) -> Self {
        Self {
            shift: true,
            ..self
        }
    }

    pub const fn with_super(self) -> Self {
        Self {
            super_key: true,
            ..self
        }
    }
}

/// A named key or a printable character.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Key {
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
    Char(char),
}

const NAMED_KEYS: &[(&str, Key)] = &[
    ("Enter", Key::Enter),
    ("Escape", Key::Escape),
    ("Tab", Key::Tab),
    ("Backspace", Key::Backspace),
    ("Delete", Key::Delete),
    ("Space", Key::Space),
    ("Up", Key::Up),
    ("Down", Key::Down),
    ("Left", Key::Left),
    ("Right", Key::Right),
    ("Home", Key::Home),
    ("End", Key::End),
    ("PageUp", Key::PageUp),
    ("PageDown", Key::PageDown),
    ("Plus", Key::Char('+')),
];

impl Key {
    const fn canonical(self) -> Self {
        match self {
            Self::Char(' ') => Self::Space,
            Self::Char(character) => Self::Char(character.to_ascii_uppercase()),
            _ => self,
        }
    }

    fn parse(token: &str) -> Result<Self, ShortcutParseError> {
        if let Some((_, key)) = NAMED_KEYS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(token))
        {
            return Ok(*key);
        }

        let mut chars = token.chars();
        let first = chars.next().ok_or(ShortcutParseError::EmptyToken)?;
        let rest = chars.as_str();
        if rest.is_empty() && !first.is_control() && !first.is_whitespace() {
            return Ok(Self::Char(first));
        }
        if matches!(first, 'f' | 'F')
            && !rest.starts_with('0')
            && rest.bytes().all(|byte| byte.is_ascii_digit())
            && let Ok(number) = rest.parse::<u8>()
        {
            return Ok(Self::F(number));
        }
        Err(ShortcutParseError::UnknownKey(token.into()))
    }
}

/// A key and its modifiers. ASCII character keys use uppercase in canonical text.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Shortcut {
    pub modifiers: Modifiers,
    pub key: Key,
}

impl Shortcut {
    /// Normalizes ASCII letter keys and maps an ASCII space to [`Key::Space`].
    pub const fn new(modifiers: Modifiers, key: Key) -> Self {
        Self {
            modifiers,
            key: key.canonical(),
        }
    }

    /// Parses a plus-delimited shortcut with case-insensitive modifier and key names.
    ///
    /// The key comes last. Use `Plus` for the plus key and `Space` for the space key.
    /// Function keys range from `F1` to `F255`.
    pub fn parse(input: &str) -> Result<Self, ShortcutParseError> {
        let mut tokens = input.split('+').map(str::trim);
        let key = tokens.next_back().expect("split always returns one token");
        let mut modifiers = Modifiers::NONE;

        for token in tokens {
            let flag = match token {
                name if name.eq_ignore_ascii_case("ctrl") => &mut modifiers.ctrl,
                name if name.eq_ignore_ascii_case("alt") => &mut modifiers.alt,
                name if name.eq_ignore_ascii_case("shift") => &mut modifiers.shift,
                name if name.eq_ignore_ascii_case("super") => &mut modifiers.super_key,
                "" => return Err(ShortcutParseError::EmptyToken),
                _ => return Err(ShortcutParseError::UnknownModifier(token.into())),
            };
            if *flag {
                return Err(ShortcutParseError::DuplicateModifier(token.into()));
            }
            *flag = true;
        }
        Ok(Self::new(modifiers, Key::parse(key)?))
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.modifiers.ctrl, "Ctrl"),
            (self.modifiers.alt, "Alt"),
            (self.modifiers.shift, "Shift"),
            (self.modifiers.super_key, "Super"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }

        let key = self.key.canonical();
        if let Some((name, _)) = NAMED_KEYS.iter().find(|(_, named)| *named == key) {
            return f.write_str(name);
        }
        match key {
            Key::F(number) => write!(f, "F{number}"),
            Key::Char(character) => write!(f, "{character}"),
            _ => Err(fmt::Error),
        }
    }
}

impl FromStr for Shortcut {
    type Err = ShortcutParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

/// The token that prevented a shortcut from parsing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShortcutParseError {
    EmptyToken,
    UnknownModifier(String),
    DuplicateModifier(String),
    UnknownKey(String),
}

impl fmt::Display for ShortcutParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyToken => f.write_str("empty shortcut token"),
            Self::UnknownModifier(token) => write!(f, "unknown shortcut modifier {token:?}"),
            Self::DuplicateModifier(token) => write!(f, "duplicate shortcut modifier {token:?}"),
            Self::UnknownKey(token) => write!(f, "unknown shortcut key {token:?}"),
        }
    }
}

impl std::error::Error for ShortcutParseError {}

/// Information needed to show a command in either a GUI or TUI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandDescriptor {
    pub id: String,
    pub label: String,
    pub category: String,
    pub shortcut: Option<Shortcut>,
    pub enabled: bool,
    pub checked: Option<bool>,
}

/// Commands in insertion order, with one descriptor per ID.
#[derive(Clone, Debug, Default)]
pub struct CommandRegistry {
    commands: Vec<CommandDescriptor>,
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a command or replaces the descriptor in its existing slot.
    pub fn insert(&mut self, command: CommandDescriptor) -> Option<CommandDescriptor> {
        if let Some(existing) = self.commands.iter_mut().find(|item| item.id == command.id) {
            return Some(std::mem::replace(existing, command));
        }
        self.commands.push(command);
        None
    }

    /// Looks up an exact command ID.
    pub fn get(&self, id: &str) -> Option<&CommandDescriptor> {
        self.commands.iter().find(|item| item.id == id)
    }

    /// Visits commands in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &CommandDescriptor> {
        self.commands.iter()
    }

    /// Finds a case-insensitive substring in the ID, label, or category.
    ///
    /// An empty query matches every command. Disabled commands remain searchable.
    /// The query is prepared once for the search.
    pub fn search(&self, query: &str) -> impl Iterator<Item = &CommandDescriptor> {
        let query = CaselessQuery::new(query);
        self.iter().filter(move |command| {
            [&command.id, &command.label, &command.category]
                .iter()
                .any(|value| query.contains_caseless(value))
        })
    }

    /// Finds existing assignments for a candidate shortcut, including disabled commands.
    ///
    /// Pass the ID being edited to exclude its current assignment.
    pub fn shortcut_conflicts<'a>(
        &'a self,
        shortcut: Shortcut,
        except_id: Option<&'a str>,
    ) -> impl Iterator<Item = &'a CommandDescriptor> {
        let key = shortcut.key.canonical();
        self.iter().filter(move |command| {
            Some(command.id.as_str()) != except_id
                && command.shortcut.is_some_and(|assigned| {
                    assigned.modifiers == shortcut.modifiers && assigned.key.canonical() == key
                })
        })
    }
}
