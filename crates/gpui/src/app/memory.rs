//! Carries out the trims of every window from one timer, and those of the memory they share.

use std::time::Duration;

use gpui_scheduler::Instant;

use super::App;
use crate::{Task, rest};

/// The least time between two passes over the windows. Windows that rest one after another, such as
/// those of a workspace that is left, then share a pass instead of ending an app update each.
const PASS_INTERVAL: Duration = Duration::from_millis(100);

/// How long the timer waits if the app is in use just when it runs.
const RETRY_DELAY: Duration = Duration::from_secs(1);

/// The one timer behind the trims of all windows.
#[derive(Default)]
pub(super) struct TrimTimer {
    /// When it next runs, or `None` while no window has anything to trim.
    wake: Option<Instant>,
    /// When it last passed over the windows.
    last_pass: Option<Instant>,
    task: Option<Task<()>>,
}

impl TrimTimer {
    /// Returns `at`, or the end of [`PASS_INTERVAL`] if that is later.
    fn after_interval(&self, at: Instant) -> Instant {
        self.last_pass
            .map_or(at, |last| at.max(last + PASS_INTERVAL))
    }
}

impl App {
    /// Makes sure that the timer runs by `deadline`, when a window next has something to trim, or as
    /// soon after it as [`PASS_INTERVAL`] allows. If it runs too early it goes back to sleep, so a
    /// window that draws all the time never replaces it.
    pub(crate) fn schedule_trim(&mut self, deadline: Option<Instant>) {
        let Some(deadline) = deadline.filter(|_| self.reclaims_memory) else {
            return;
        };
        // A window that is shown again can be due at a time that has passed already.
        let deadline = self.trim_timer.after_interval(deadline);
        if self.trim_timer.wake.is_some_and(|wake| wake <= deadline) {
            return;
        }
        self.trim_timer.wake = Some(deadline);
        self.trim_timer.task = Some(self.spawn(async move |cx| {
            let executor = cx.background_executor().clone();
            let mut wake = Some(deadline);
            while let Some(at) = wake {
                let wait = at.saturating_duration_since(executor.now());
                if !wait.is_zero() {
                    executor.timer(wait).await;
                }
                wake = match cx.try_update(App::trim_due_windows) {
                    Ok(next) => next,
                    Err(crate::AppAccessError::Released | crate::AppAccessError::Quitting) => {
                        return;
                    }
                    // A task can run while the application is borrowed. The shared timer
                    // keeps its reservation and retries instead of losing the pending trim.
                    Err(crate::AppAccessError::Borrowed { .. }) => {
                        Some(executor.now() + RETRY_DELAY)
                    }
                };
            }
        }));
    }

    /// Trims every window that is due, then once what they share. Returns when to look again.
    fn trim_due_windows(&mut self) -> Option<Instant> {
        let now = self.background_executor().now();
        let deepest = self
            .windows
            .values_mut()
            .flatten()
            .filter_map(|window| window.trim_if_due(now))
            .max();
        if let Some(level) = deepest {
            self.element_arena.borrow_mut().trim(level);
            self.event_arena.trim(level);
            self.schedule_heap_trim();
        }
        self.trim_timer.last_pass = Some(now);
        self.trim_timer.wake = self
            .next_trim()
            .map(|at| self.trim_timer.after_interval(at));
        self.trim_timer.wake
    }

    fn next_trim(&self) -> Option<Instant> {
        self.windows
            .values()
            .flatten()
            .filter_map(|window| window.next_trim())
            .min()
    }

    /// Tells every window that the system is low on memory.
    pub(crate) fn reclaim_under_pressure(&mut self) {
        if !self.reclaims_memory {
            return;
        }
        // The same time for all, so that one pass trims them together.
        let now = self.background_executor().now();
        for window in self.windows.values_mut().flatten() {
            window.memory_pressure(now);
        }
        self.schedule_trim(self.next_trim());
        // The observers may have freed something too.
        self.schedule_heap_trim();
    }

    /// Returns freed memory to the system soon, from a background thread.
    fn schedule_heap_trim(&mut self) {
        let executor = self.background_executor().clone();
        if let Some(job) = self.heap_trim.request(executor, rest::trim_heap) {
            self.background_executor().spawn(job).detach();
        }
    }
}
