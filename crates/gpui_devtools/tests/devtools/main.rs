//! Everything the crate does, on real windows without a display.

mod common;

// These need a renderer without a display, or a Unix socket.
#[cfg(target_os = "linux")]
mod cli;
#[cfg(target_os = "linux")]
mod contrast;
#[cfg(target_os = "linux")]
mod inspect;
mod lint_rules;
#[cfg(target_os = "linux")]
mod memory;
mod tape;
mod text_system;

use gpui_devtools::CountingAlloc;

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc::system();
