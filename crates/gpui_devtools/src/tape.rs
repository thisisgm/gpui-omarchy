//! Records what each step of a replay cost.

use std::{error::Error, fmt};

use serde::Serialize;

/// What one step of a replay drew and allocated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FrameStep {
    /// Whether the window drew a frame.
    pub drew: bool,
    /// Cached views whose last output the frame reused.
    pub cached_hits: usize,
    /// Cached views that rendered again.
    pub cached_misses: usize,
    /// Heap allocations of the thread that drew.
    pub allocs: u64,
    /// Bytes those allocations asked for.
    pub alloc_bytes: u64,
    /// Nodes of the accessibility tree, or zero if none was built.
    pub a11y_nodes: usize,
    /// Quads in the scene.
    pub quads: usize,
    /// Glyphs, icons and images in the scene.
    pub sprites: usize,
}

/// The most a step may cost, see [`FrameTape::check_steady`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepBudget {
    /// Heap allocations.
    pub allocs: u64,
    /// Bytes allocated.
    pub alloc_bytes: u64,
}

impl StepBudget {
    /// Allows no allocation at all.
    pub const ZERO: Self = Self {
        allocs: 0,
        alloc_bytes: 0,
    };
}

/// The tape has no room for another step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapeFull;

impl fmt::Display for TapeFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the tape is full")
    }
}

impl Error for TapeFull {}

/// A list of steps with room for a fixed number, so that recording allocates nothing.
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct FrameTape {
    steps: Vec<FrameStep>,
}

impl FrameTape {
    /// Makes a tape with room for `steps` steps.
    pub fn with_capacity(steps: usize) -> Self {
        Self {
            steps: Vec::with_capacity(steps),
        }
    }

    /// Adds a step. Never allocates: a full tape is an error.
    pub fn record(&mut self, step: FrameStep) -> Result<(), TapeFull> {
        if self.is_full() {
            return Err(TapeFull);
        }
        self.steps.push(step);
        Ok(())
    }

    /// Whether [`Self::record`] would fail.
    pub fn is_full(&self) -> bool {
        self.steps.len() == self.steps.capacity()
    }

    /// The recorded steps, first to last.
    pub fn steps(&self) -> &[FrameStep] {
        &self.steps
    }

    /// Forgets the steps and keeps their room.
    pub fn rewind(&mut self) {
        self.steps.clear();
    }

    /// Checks that every step after the first `warmup` stays within `budget`.
    ///
    /// Fails if no step is left to check, or if nothing counts allocations in this process,
    /// because every step would then look free.
    pub fn check_steady(&self, warmup: usize, budget: StepBudget) -> Result<(), String> {
        if !crate::CountingAlloc::is_installed() {
            return Err("CountingAlloc is not the global allocator of this process".into());
        }
        let steady = self.steps.get(warmup..).unwrap_or_default();
        if steady.is_empty() {
            return Err(format!(
                "no steady step: the tape has {} and the first {warmup} are warmup",
                self.steps.len()
            ));
        }
        let over: Vec<String> = steady
            .iter()
            .enumerate()
            .filter(|(_, step)| {
                step.allocs > budget.allocs || step.alloc_bytes > budget.alloc_bytes
            })
            .map(|(index, step)| {
                format!(
                    "step {} made {} allocations of {} bytes",
                    warmup + index,
                    step.allocs,
                    step.alloc_bytes
                )
            })
            .collect();
        if over.is_empty() {
            return Ok(());
        }
        Err(format!(
            "{} of {} steady steps exceed {} allocations of {} bytes: {}",
            over.len(),
            steady.len(),
            budget.allocs,
            budget.alloc_bytes,
            over.join("; ")
        ))
    }

    /// Panics unless [`Self::check_steady`] passes.
    #[track_caller]
    pub fn assert_steady(&self, warmup: usize, budget: StepBudget) {
        if let Err(message) = self.check_steady(warmup, budget) {
            panic!("{message}");
        }
    }

    /// Panics if a step after the first `warmup` allocates.
    #[track_caller]
    pub fn assert_zero_alloc(&self, warmup: usize) {
        self.assert_steady(warmup, StepBudget::ZERO);
    }
}
