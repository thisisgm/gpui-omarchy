use crate::commands::{
    CommandDescriptor, CommandRegistry, Key, Modifiers, Shortcut, ShortcutParseError,
};

#[test]
fn shortcut_round_trip_uses_canonical_modifiers_and_key_names() {
    for (input, canonical) in [
        ("shift+ctrl+p", "Ctrl+Shift+P"),
        ("  aLt + lEfT ", "Alt+Left"),
        ("sUpEr+SHIFT+ALT+CTRL+F12", "Ctrl+Alt+Shift+Super+F12"),
        ("Ctrl+plus", "Ctrl+Plus"),
        ("shift+space", "Shift+Space"),
        ("F255", "F255"),
        ("f", "F"),
        ("Ctrl+\u{e9}", "Ctrl+\u{e9}"),
    ] {
        let shortcut = Shortcut::parse(input).unwrap();
        assert_eq!(shortcut.to_string(), canonical);
        assert_eq!(shortcut.to_string().parse(), Ok(shortcut));
    }

    for key in [
        Key::Enter,
        Key::Escape,
        Key::Tab,
        Key::Backspace,
        Key::Delete,
        Key::Space,
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
    ] {
        let shortcut = Shortcut::new(Modifiers::CTRL.with_shift(), key);
        assert_eq!(Shortcut::parse(&shortcut.to_string()), Ok(shortcut));
    }
    assert_eq!(
        Shortcut::new(Modifiers::NONE, Key::Char(' ')).key,
        Key::Space
    );
}

#[test]
fn malformed_tokens_are_rejected() {
    for input in ["", " ", "+P", "Ctrl+", "Ctrl++P", "Ctrl+Shift+ +P"] {
        assert_eq!(
            Shortcut::parse(input),
            Err(ShortcutParseError::EmptyToken),
            "{input:?}"
        );
    }
    assert_eq!(
        Shortcut::parse("Ctrl+cTrL+P"),
        Err(ShortcutParseError::DuplicateModifier("cTrL".into())),
    );
    assert_eq!(
        Shortcut::parse("Ctrl+Meta+P"),
        Err(ShortcutParseError::UnknownModifier("Meta".into())),
    );
    for input in [
        "Ctrl",
        "Unknown",
        "ab",
        "F0",
        "F01",
        "F256",
        "F-1",
        "Ctrl+\u{7f}",
    ] {
        assert_eq!(
            Shortcut::parse(input),
            Err(ShortcutParseError::UnknownKey(
                input.rsplit('+').next().unwrap().into()
            ))
        );
    }
    assert!(Shortcut::parse("P+Ctrl").is_err());
    assert!(Shortcut::parse("Ctrl+P+Q").is_err());
}

fn descriptor(
    id: &str,
    label: &str,
    category: &str,
    shortcut: Option<Shortcut>,
) -> CommandDescriptor {
    CommandDescriptor {
        id: id.into(),
        label: label.into(),
        category: category.into(),
        shortcut,
        enabled: true,
        checked: None,
    }
}

#[test]
fn registry_updates_lookup_search_and_conflicts_in_insertion_order() {
    let mut registry = CommandRegistry::new();
    let shortcut = Shortcut::parse("Ctrl+P").unwrap();
    let lower_case_key = Shortcut {
        modifiers: Modifiers::CTRL,
        key: Key::Char('p'),
    };
    assert!(
        registry
            .insert(descriptor("jump", "Open Path", "File", Some(shortcut)))
            .is_none()
    );
    registry.insert(descriptor(
        "toggle",
        "File Tree",
        "View",
        Some(lower_case_key),
    ));
    registry.insert(descriptor("file.recent", "R\u{e9}cent", "Navigation", None));

    let mut updated = descriptor("jump", "Search Path", "File", Some(shortcut));
    updated.enabled = false;
    updated.checked = Some(true);
    assert_eq!(registry.insert(updated.clone()).unwrap().label, "Open Path");
    assert_eq!(registry.get("jump"), Some(&updated));
    assert_eq!(registry.get("Jump"), None);

    let ids = |matches: Vec<&CommandDescriptor>| {
        matches
            .into_iter()
            .map(|command| command.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(registry.search("").collect()),
        ["jump", "toggle", "file.recent"]
    );
    assert_eq!(
        ids(registry.search("FiLe").collect()),
        ["jump", "toggle", "file.recent"]
    );
    assert_eq!(ids(registry.search("R\u{c9}C").collect()), ["file.recent"]);
    assert_eq!(ids(registry.search("search").collect()), ["jump"]);
    assert_eq!(registry.search("missing").count(), 0);
    assert_eq!(
        ids(registry.shortcut_conflicts(shortcut, None).collect()),
        ["jump", "toggle"]
    );
    assert_eq!(
        ids(registry
            .shortcut_conflicts(lower_case_key, Some("toggle"))
            .collect()),
        ["jump"]
    );
    assert_eq!(
        registry
            .shortcut_conflicts(Shortcut::parse("Shift+P").unwrap(), None)
            .count(),
        0
    );
}

#[test]
fn command_search_matches_both_greek_sigmas() {
    let mut registry = CommandRegistry::new();
    registry.insert(descriptor("alpha", "\u{039f}\u{03a3}\u{0391}", "", None));
    registry.insert(descriptor("beta", "\u{03bf}\u{03c2}", "", None));

    for query in ["\u{039f}\u{03a3}", "\u{03bf}\u{03c2}", "\u{03bf}\u{03c3}"] {
        let mut matches = registry.search(query);
        assert_eq!(
            matches.next().map(|command| command.id.as_str()),
            Some("alpha")
        );
        assert_eq!(
            matches.next().map(|command| command.id.as_str()),
            Some("beta")
        );
        assert!(matches.next().is_none());
    }

    let first = {
        let query = "\u{039f}\u{03a3}".to_owned();
        registry.search(&query).next().unwrap()
    };
    assert_eq!(first.id, "alpha");
}
