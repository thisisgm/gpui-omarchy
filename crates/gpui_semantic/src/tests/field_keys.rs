use crate::{
    commands::{Key, Modifiers, Shortcut},
    field_keys::{FieldKeyDecision, FieldOverrides, FieldState, route_field_key},
};

use FieldKeyDecision::{Consume, ForwardToParent};

fn decide(key: &str, state: FieldState, overrides: FieldOverrides) -> FieldKeyDecision {
    route_field_key(&Shortcut::parse(key).unwrap(), state, overrides)
}

#[test]
fn editing_keys_never_escape_a_focused_field() {
    let keys = [
        "Backspace",
        "Delete",
        "Ctrl+Backspace",
        "Ctrl+Delete",
        "Home",
        "End",
        "Left",
        "Right",
        "Shift+Left",
        "Shift+Right",
        "Shift+Home",
        "Shift+End",
        "Ctrl+A",
        "Ctrl+Z",
        "Ctrl+Y",
        "Ctrl+Shift+Z",
        "Ctrl+V",
        "Space",
        "Shift+Space",
        "Plus",
    ];
    for overrides in [
        FieldOverrides::plain_text(),
        FieldOverrides::picker(),
        FieldOverrides::multiline(),
        FieldOverrides {
            forward_escape: true,
            forward_enter: true,
            forward_up_down: true,
            forward_page_nav: true,
            forward_tab: true,
            forward_empty_copy_cut: true,
        },
    ] {
        for is_empty in [true, false] {
            for multiline in [true, false] {
                for read_only in [true, false] {
                    for has_selection in [true, false] {
                        let state = FieldState {
                            is_empty,
                            multiline,
                            read_only,
                            has_selection,
                        };
                        for key in keys {
                            assert_eq!(
                                decide(key, state, overrides),
                                Consume,
                                "{key}, {state:?}, {overrides:?}"
                            );
                        }
                        for character in (' '..='~').chain(['\u{e9}', '\u{4e2d}']) {
                            for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
                                let key = Shortcut {
                                    key: Key::Char(character),
                                    modifiers,
                                };
                                assert_eq!(
                                    route_field_key(&key, state, overrides),
                                    Consume,
                                    "{key}, {state:?}, {overrides:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn picker_and_plain_text_route_parent_controls_by_override() {
    let state = FieldState {
        is_empty: true,
        ..FieldState::default()
    };
    for key in [
        "Up",
        "Down",
        "Enter",
        "Escape",
        "PageUp",
        "PageDown",
        "Shift+Up",
        "Shift+Down",
        "Shift+Enter",
        "Shift+PageUp",
        "Shift+PageDown",
    ] {
        assert_eq!(
            decide(key, state, FieldOverrides::picker()),
            ForwardToParent,
            "{key}"
        );
        assert_eq!(
            decide(key, state, FieldOverrides::plain_text()),
            Consume,
            "{key}"
        );
    }
    for key in ["Tab", "Shift+Tab"] {
        assert_eq!(decide(key, state, FieldOverrides::picker()), Consume);
        assert_eq!(
            decide(
                key,
                state,
                FieldOverrides {
                    forward_tab: true,
                    ..FieldOverrides::picker()
                }
            ),
            ForwardToParent
        );
    }
}

#[test]
fn multiline_navigation_stays_local_and_ctrl_enter_can_submit() {
    let state = FieldState {
        multiline: true,
        ..FieldState::default()
    };
    for preset in [FieldOverrides::multiline(), FieldOverrides::picker()] {
        for key in ["Enter", "Up", "Down", "PageUp", "PageDown"] {
            assert_eq!(decide(key, state, preset), Consume, "{key}");
        }
        assert_eq!(decide("Ctrl+Enter", state, preset), ForwardToParent);
    }
    assert_eq!(
        decide("Ctrl+Enter", state, FieldOverrides::plain_text()),
        Consume
    );
}

#[test]
fn multiline_selection_and_shift_enter_stay_in_the_field() {
    let keys = [
        "Shift+Up",
        "Shift+Down",
        "Shift+PageUp",
        "Shift+PageDown",
        "Shift+Enter",
    ];
    for overrides in [
        FieldOverrides::plain_text(),
        FieldOverrides::picker(),
        FieldOverrides::multiline(),
    ] {
        for is_empty in [false, true] {
            for has_selection in [false, true] {
                for read_only in [false, true] {
                    let state = FieldState {
                        is_empty,
                        has_selection,
                        read_only,
                        multiline: true,
                    };
                    for key in keys {
                        assert_eq!(
                            decide(key, state, overrides),
                            Consume,
                            "{key}, {state:?}, {overrides:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn copy_cut_handoff_requires_no_selection_and_cut_requires_writable_field() {
    for forward in [false, true] {
        let overrides = FieldOverrides {
            forward_empty_copy_cut: forward,
            ..FieldOverrides::picker()
        };
        for is_empty in [false, true] {
            for has_selection in [false, true] {
                for read_only in [false, true] {
                    let state = FieldState {
                        is_empty,
                        has_selection,
                        read_only,
                        multiline: false,
                    };
                    let copy = forward && !has_selection;
                    let cut = copy && !read_only;
                    assert_eq!(
                        decide("Ctrl+C", state, overrides),
                        if copy { ForwardToParent } else { Consume }
                    );
                    assert_eq!(
                        decide("Ctrl+X", state, overrides),
                        if cut { ForwardToParent } else { Consume }
                    );
                }
            }
        }
    }
}

#[test]
fn unrelated_app_chords_forward_even_in_multiline_fields() {
    let state = FieldState {
        multiline: true,
        is_empty: true,
        ..FieldState::default()
    };
    for key in [
        "Ctrl+N",
        "Ctrl+Q",
        "F1",
        "F12",
        "Alt+Left",
        "Alt+Right",
        "Ctrl+Tab",
        "Super+P",
    ] {
        assert_eq!(
            decide(key, state, FieldOverrides::multiline()),
            ForwardToParent,
            "{key}"
        );
    }
}
