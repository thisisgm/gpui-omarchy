use crate::widgets::{
    ButtonRole, DialogButton, DialogState, MenuItem, MenuState, SortDir, TableState,
};

fn menu_item(id: &str, label: &str, enabled: bool, separator: bool) -> MenuItem {
    MenuItem {
        id: id.into(),
        label: label.into(),
        enabled,
        separator,
    }
}

#[test]
fn menus_without_selectable_items_never_acquire_selection() {
    for items in [
        vec![],
        vec![menu_item("disabled", "Disabled", false, false)],
        vec![menu_item("separator", "", true, true)],
        vec![
            menu_item("disabled", "Disabled", false, false),
            menu_item("separator", "", true, true),
        ],
    ] {
        let mut menu = MenuState::new(items);
        menu.move_next();
        menu.move_prev();
        menu.move_first();
        menu.move_last();
        menu.select_by_prefix("");
        assert_eq!(menu.selected(), None);
        assert_eq!(menu.active_item(), None);
    }
}

#[test]
fn menu_navigation_wraps_and_prefix_search_cycles_only_matching_entries() {
    let mut menu = MenuState::new(vec![
        menu_item("disabled", "Alpine", false, false),
        menu_item("first", "Alpha", true, false),
        menu_item("separator", "Alp", true, true),
        menu_item("second", "Alphabet", true, false),
        menu_item("third", "Beta", true, false),
    ]);
    assert_eq!(menu.selected(), Some(1));
    menu.move_prev();
    assert_eq!(menu.selected(), Some(4));
    menu.move_next();
    assert_eq!(menu.selected(), Some(1));
    menu.select_by_prefix("aLP");
    assert_eq!(menu.selected(), Some(3));
    menu.select_by_prefix("ALP");
    assert_eq!(menu.selected(), Some(1));
    menu.select_by_prefix("absent");
    assert_eq!(menu.selected(), Some(1));
    menu.move_last();
    assert_eq!(menu.active_item().unwrap().id, "third");
    menu.move_first();
    assert_eq!(menu.active_item().unwrap().id, "first");
}

#[test]
fn menu_prefix_matches_both_greek_sigmas() {
    let mut menu = MenuState::new(vec![
        menu_item("first", "First", true, false),
        menu_item("alpha", "\u{039f}\u{03a3}\u{0391}", true, false),
        menu_item("beta", "\u{03bf}\u{03c2}", true, false),
    ]);

    for prefix in ["\u{039f}\u{03a3}", "\u{03bf}\u{03c2}", "\u{03bf}\u{03c3}"] {
        menu.move_first();
        menu.select_by_prefix(prefix);
        assert_eq!(menu.active_item().unwrap().id, "alpha");
        menu.select_by_prefix(prefix);
        assert_eq!(menu.active_item().unwrap().id, "beta");
    }
}

#[test]
fn replacing_menu_entries_keeps_only_valid_selection() {
    let first = menu_item("first", "First", true, false);
    let second = menu_item("second", "\u{c9}dit", true, false);
    let mut menu = MenuState::new(vec![first.clone(), second.clone()]);
    menu.select_by_prefix("\u{e9}");
    assert_eq!(menu.selected(), Some(1));
    menu.set_items(vec![second.clone(), first.clone()]);
    assert_eq!(menu.selected(), Some(0));
    menu.set_items(vec![
        MenuItem {
            enabled: false,
            ..second.clone()
        },
        first,
    ]);
    assert_eq!(menu.selected(), Some(1));
    menu.set_items(vec![MenuItem {
        separator: true,
        ..second
    }]);
    assert!(menu.active_item().is_none());
    menu.set_items(vec![]);
    assert_eq!(menu.selected(), None);
}

#[test]
fn table_shrinking_clamps_navigation_scroll_and_selection() {
    let mut table = TableState::new(12, 3);
    table.select_only(10);
    table.select_range(6);
    table.move_cursor(isize::MAX);
    assert_eq!(table.cursor(), Some(11));
    assert_eq!(table.scroll_top(), 9);
    table.set_row_count(8);
    assert_eq!(table.cursor(), Some(7));
    assert_eq!(table.anchor(), Some(7));
    assert_eq!(table.scroll_top(), 5);
    assert_eq!(table.selected(), &[6, 7].into_iter().collect());

    table.set_row_count(2);
    assert_eq!(table.cursor(), Some(1));
    assert_eq!(table.anchor(), Some(1));
    assert_eq!(table.scroll_top(), 0);
    assert!(table.selected().is_empty());

    table.set_row_count(0);
    table.move_cursor(isize::MIN);
    table.select_only(0);
    table.toggle(0);
    table.select_range(0);
    table.select_all();
    assert_eq!(table.cursor(), None);
    assert_eq!(table.anchor(), None);
    assert_eq!(table.scroll_top(), 0);
    assert!(table.selected().is_empty());

    table.set_row_count(5);
    assert_eq!(table.cursor(), Some(0));
    assert!(table.selected().is_empty());
}

#[test]
fn table_range_reuses_anchor_and_scroll_tracks_viewport() {
    let mut table = TableState::new(12, 3);
    table.move_cursor(4);
    assert_eq!(table.scroll_top(), 2);
    assert!(table.selected().is_empty());
    table.select_range(7);
    assert_eq!(table.anchor(), Some(4));
    assert_eq!(table.selected(), &(4..=7).collect());
    table.select_range(5);
    assert_eq!(table.selected(), &(4..=5).collect());
    table.select_range(2);
    assert_eq!(table.selected(), &(2..=4).collect());

    table.toggle(4);
    assert_eq!(table.selected(), &(2..=3).collect());
    assert_eq!(table.anchor(), Some(4));
    table.select_only(usize::MAX);
    table.toggle(usize::MAX);
    table.select_range(usize::MAX);
    assert_eq!(table.selected(), &(2..=3).collect());

    table.select_all();
    assert_eq!(table.selected().len(), table.row_count());
    table.clear_selection();
    assert_eq!(table.cursor(), Some(4));
    assert_eq!(table.anchor(), None);
    assert!(table.selected().is_empty());

    table.set_viewport_rows(0);
    assert_eq!(table.scroll_top(), 4);
    table.set_viewport_rows(20);
    assert_eq!(table.scroll_top(), 0);
    table.move_cursor(isize::MIN);
    assert_eq!(table.cursor(), Some(0));
}

#[test]
fn table_sort_flips_direction_and_restarts_on_another_column() {
    let mut table = TableState::default();
    assert_eq!(table.sort(), None);
    table.toggle_sort(2);
    assert_eq!(table.sort(), Some((2, SortDir::Ascending)));
    table.toggle_sort(2);
    assert_eq!(table.sort(), Some((2, SortDir::Descending)));
    table.toggle_sort(3);
    assert_eq!(table.sort(), Some((3, SortDir::Ascending)));
}

fn button(id: &str, role: ButtonRole) -> DialogButton {
    DialogButton {
        id: id.into(),
        label: id.into(),
        role,
    }
}

#[test]
fn destructive_dialog_prefers_cancel_and_accepts_explicit_override() {
    let buttons = vec![
        button("delete", ButtonRole::Destructive),
        button("keep", ButtonRole::Primary),
        button("cancel", ButtonRole::Cancel),
    ];
    let mut dialog = DialogState::new(buttons.clone());
    assert_eq!(dialog.focused(), Some(2));
    assert_eq!(dialog.activate_focused(), Some("cancel"));
    assert_eq!(dialog.cancel(), Some("cancel"));
    dialog.focus_next();
    assert_eq!(dialog.activate_focused(), Some("delete"));
    dialog.focus_prev();
    assert_eq!(dialog.activate_focused(), Some("cancel"));

    let explicit = DialogState::with_initial_focus(buttons.clone(), 0);
    assert_eq!(explicit.activate_focused(), Some("delete"));
    let invalid_override = DialogState::with_initial_focus(buttons, usize::MAX);
    assert_eq!(invalid_override.activate_focused(), Some("cancel"));
}

#[test]
fn dialog_fallback_never_implicitly_focuses_a_destructive_action() {
    let delete = button("delete", ButtonRole::Destructive);
    let details = button("details", ButtonRole::Secondary);
    let keep = button("keep", ButtonRole::Primary);
    let dialog = DialogState::new(vec![delete.clone(), details.clone(), keep.clone()]);
    assert_eq!(dialog.activate_focused(), Some("keep"));
    let dialog = DialogState::new(vec![delete.clone(), details.clone()]);
    assert_eq!(dialog.activate_focused(), Some("details"));
    assert_eq!(dialog.cancel(), None);

    let dialog = DialogState::new(vec![details, keep]);
    assert_eq!(dialog.activate_focused(), Some("keep"));

    let mut only_destructive = DialogState::new(vec![delete]);
    assert_eq!(only_destructive.activate_focused(), None);
    only_destructive.focus_prev();
    assert_eq!(only_destructive.activate_focused(), Some("delete"));

    let mut empty = DialogState::default();
    empty.focus_next();
    empty.focus_prev();
    assert_eq!(empty.activate_focused(), None);
    assert_eq!(empty.cancel(), None);
}
