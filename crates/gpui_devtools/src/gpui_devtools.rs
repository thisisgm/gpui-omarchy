//! Tools for checking a GPUI app without a display: a linter for the frames it draws, tapes that
//! record what each frame cost, command line flags that render its windows to files, story
//! matrices, and a JSON-RPC socket that drives a running app.
//!
//! See the crate's README for how to add it to an app. An app should depend on it only through a
//! feature of its own, since the `test-support` feature brings GPUI's test platform with it.

#![warn(missing_docs)]

mod alloc;
mod tape;

pub use alloc::{AllocCount, AllocScope, CountingAlloc, count_allocs};
pub use tape::{FrameStep, FrameTape, StepBudget, TapeFull};

#[cfg(feature = "test-support")]
mod cli;
#[cfg(feature = "test-support")]
mod harness;
#[cfg(feature = "test-support")]
mod host;
#[cfg(feature = "test-support")]
mod input;
#[cfg(feature = "test-support")]
pub mod inspect;
#[cfg(feature = "test-support")]
pub mod lint;
#[cfg(feature = "test-support")]
mod output;
#[cfg(feature = "test-support")]
mod semantics;
#[cfg(feature = "test-support")]
mod story;
#[cfg(feature = "test-support")]
mod text_system;
#[cfg(feature = "test-support")]
mod tree;

#[cfg(feature = "test-support")]
pub use {
    cli::{Appearance, CliOptions, Endpoint, USAGE},
    gpui_renderer_wgpu::HeadlessBackend,
    harness::{Harness, Outcome},
    host::{Host, HostOptions, LintScope},
    input::{InputEvent, PointerButton},
    story::{
        Story, StoryCell, StoryContext, StoryLocale, StoryMatrix, StoryState, StoryTheme,
        run_stories,
    },
    text_system::FractionalTextSystem,
    tree::{Change, NodeSnapshot, Rect, Selector, TreeDiff, TreeSnapshot},
};
