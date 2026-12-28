//! Counts what tests allocate, on their own thread only.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

thread_local! {
    static ALLOCATED: Cell<Allocated> = const { Cell::new(Allocated { count: 0, bytes: 0 }) };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Allocated {
    pub(crate) count: usize,
    pub(crate) bytes: usize,
}

fn count(bytes: usize) {
    // Fails only while the thread ends, which no test measures.
    _ = ALLOCATED.try_with(|allocated| {
        let Allocated { count, bytes: sum } = allocated.get();
        allocated.set(Allocated {
            count: count + 1,
            bytes: sum + bytes,
        });
    });
}

// SAFETY: every call is passed on to the system allocator unchanged.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { System.realloc(pointer, layout, size) }
    }
}

/// What this thread allocates while `run` runs, whether or not it is freed again.
pub(crate) fn allocated_by(run: impl FnOnce()) -> Allocated {
    let before = ALLOCATED.get();
    run();
    let after = ALLOCATED.get();
    Allocated {
        count: after.count - before.count,
        bytes: after.bytes - before.bytes,
    }
}
