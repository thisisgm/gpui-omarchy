//! Counts the heap allocations of one thread.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    hint::black_box,
    marker::PhantomData,
    ops::Sub,
};

use serde::Serialize;

thread_local! {
    // Constant and without a destructor, so that reading it never allocates.
    static COUNTED: Cell<AllocCount> = const { Cell::new(AllocCount { allocs: 0, bytes: 0 }) };
}

/// A global allocator that counts what each thread allocates and leaves the work to `A`.
///
/// ```ignore
/// #[global_allocator]
/// static ALLOCATOR: gpui_devtools::CountingAlloc = gpui_devtools::CountingAlloc::system();
/// ```
pub struct CountingAlloc<A = System> {
    inner: A,
}

impl CountingAlloc {
    /// Counts the allocations of the system allocator.
    pub const fn system() -> Self {
        Self::new(System)
    }

    /// Whether this process allocates through a [`CountingAlloc`]. Without one, every count is
    /// zero and proves nothing.
    pub fn is_installed() -> bool {
        let scope = AllocScope::start();
        drop(black_box(Box::new(0_u8)));
        scope.finish().allocs > 0
    }
}

impl<A> CountingAlloc<A> {
    /// Counts the allocations of `inner`.
    pub const fn new(inner: A) -> Self {
        Self { inner }
    }
}

/// Allocations made by one thread. A reallocation counts as a new allocation of the new size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AllocCount {
    /// How many allocations were made.
    pub allocs: u64,
    /// How many bytes they asked for.
    pub bytes: u64,
}

impl Sub for AllocCount {
    type Output = Self;

    fn sub(self, earlier: Self) -> Self {
        Self {
            allocs: self.allocs.wrapping_sub(earlier.allocs),
            bytes: self.bytes.wrapping_sub(earlier.bytes),
        }
    }
}

fn count(size: usize) {
    // Fails only while the thread is torn down, when nothing is measured any more.
    let _ = COUNTED.try_with(|counted| {
        let AllocCount { allocs, bytes } = counted.get();
        counted.set(AllocCount {
            allocs: allocs.wrapping_add(1),
            bytes: bytes.wrapping_add(size as u64),
        });
    });
}

// SAFETY: every method passes the caller's arguments to `inner` and returns its result. Counting
// only touches a thread-local integer cell.
unsafe impl<A: GlobalAlloc> GlobalAlloc for CountingAlloc<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds the contract of `alloc`.
        unsafe { self.inner.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds the contract of `alloc_zeroed`.
        unsafe { self.inner.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds the contract of `dealloc`.
        unsafe { self.inner.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the caller upholds the contract of `realloc`.
        unsafe { self.inner.realloc(pointer, layout, new_size) }
    }
}

/// Counts what the current thread allocates from [`Self::start`] to [`Self::finish`].
///
/// Scopes may nest: an outer scope includes what an inner one counted. A scope stays on the
/// thread that started it.
#[must_use = "a scope counts until it is finished"]
pub struct AllocScope {
    start: AllocCount,
    not_send: PhantomData<*const ()>,
}

impl AllocScope {
    /// Starts counting.
    pub fn start() -> Self {
        Self {
            start: COUNTED.get(),
            not_send: PhantomData,
        }
    }

    /// What was allocated since the start.
    pub fn finish(self) -> AllocCount {
        COUNTED.get() - self.start
    }
}

/// Runs `work` and returns its result with what the current thread allocated meanwhile.
///
/// The count is zero if [`CountingAlloc::is_installed`] is false.
pub fn count_allocs<R>(work: impl FnOnce() -> R) -> (R, AllocCount) {
    let scope = AllocScope::start();
    let result = work();
    let counted = scope.finish();
    (result, counted)
}
