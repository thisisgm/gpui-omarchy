use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use crate::{
    commands::{CommandDescriptor, CommandRegistry, Shortcut},
    widgets::{MenuItem, MenuState},
};

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn count_allocation() {
    _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: Every request is forwarded to the system allocator unchanged.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_allocation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count_allocation();
        unsafe { System.realloc(pointer, layout, size) }
    }
}

fn without_allocations<T>(run: impl FnOnce() -> T) -> T {
    let before = ALLOCATIONS.get();
    let result = run();
    assert_eq!(ALLOCATIONS.get(), before);
    result
}

#[test]
fn input_operations_do_not_allocate_for_short_queries() {
    assert!(without_allocations(|| Shortcut::parse("sHiFt+Ctrl+F12")).is_ok());

    let ascii = "A".repeat(64);
    let unicode = "\u{0130}".repeat(32);
    let mut registry = CommandRegistry::new();
    for (id, label) in [("ascii", &ascii), ("unicode", &unicode)] {
        registry.insert(CommandDescriptor {
            id: id.into(),
            label: label.clone(),
            category: "Commands".into(),
            shortcut: None,
            enabled: true,
            checked: None,
        });
    }
    let mut menu = MenuState::new(
        registry
            .iter()
            .map(|command| MenuItem {
                id: command.id.clone(),
                label: command.label.clone(),
                enabled: true,
                separator: false,
            })
            .collect(),
    );

    assert_eq!(without_allocations(|| registry.search("").count()), 2);
    for (query, id) in [
        ("a".repeat(64), "ascii"),
        ("i\u{0307}".repeat(32), "unicode"),
    ] {
        let command = without_allocations(|| {
            let mut matches = registry.search(&query);
            let command = matches.next().unwrap();
            assert!(matches.next().is_none());
            command
        });
        assert_eq!(command.id, id);
        without_allocations(|| menu.select_by_prefix(&query));
        assert_eq!(menu.active_item().unwrap().id, id);
    }

    let long_query = "a".repeat(65);
    let matches = registry.search(&long_query);
    assert_eq!(without_allocations(|| matches.count()), 0);
}
