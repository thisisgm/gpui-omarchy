//! Carries out the trims that [`Rest`] decides on for a window.

use std::time::Duration;

use gpui_scheduler::Instant;

use super::{Window, WindowGlyphCache};
use crate::{
    App, Task, WindowVisibility,
    rest::{Rest, TrimLevel},
};

/// A window stamps the atlas tiles it shows once in this many draws, and before each trim.
const TILE_STAMP_INTERVAL: u64 = 64;

/// An idle trim keeps the tiles that were shown within this many draws.
const RECENT_TILE_DRAWS: u64 = 256;

/// What a window remembers about its use of memory.
pub(super) struct WindowMemory {
    rest: Rest,
    /// When the timer next runs, or `None` while there is nothing to wait for.
    wake: Option<Instant>,
    timer: Option<Task<()>>,
}

impl WindowMemory {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            rest: Rest::new(now),
            wake: None,
            timer: None,
        }
    }
}

impl Window {
    /// The window drew or presented a frame.
    pub(super) fn memory_used(&mut self, now: Instant, cx: &App) {
        self.memory.rest.activity(now);
        self.schedule_trim(cx);
    }

    pub(super) fn memory_visibility_changed(&mut self, visibility: WindowVisibility, cx: &App) {
        let now = cx.background_executor().now();
        self.memory.rest.set_visible(visibility.is_visible(), now);
        self.schedule_trim(cx);
    }

    /// The system is low on memory.
    pub(crate) fn memory_pressure(&mut self, cx: &App) {
        self.memory
            .rest
            .signal_pressure(cx.background_executor().now());
        self.schedule_trim(cx);
    }

    /// Makes sure that a timer runs no later than the next trim is due. One that runs too early
    /// goes back to sleep, so a window that draws all the time never replaces its timer.
    fn schedule_trim(&mut self, cx: &App) {
        if !cx.reclaims_memory {
            return;
        }
        let Some(deadline) = self.memory.rest.next_deadline() else {
            return;
        };
        if self.memory.wake.is_some_and(|wake| wake <= deadline) {
            return;
        }
        self.memory.wake = Some(deadline);
        let handle = self.handle;
        self.memory.timer = Some(cx.spawn(async move |cx| {
            let executor = cx.background_executor().clone();
            let mut wake = Some(deadline);
            while let Some(at) = wake {
                let wait = at.saturating_duration_since(executor.now());
                if wait > Duration::ZERO {
                    executor.timer(wait).await;
                }
                wake = handle
                    .update(cx, |_, window, cx| window.trim_if_due(cx))
                    // The window was closed.
                    .unwrap_or_default();
            }
        }));
    }

    /// Returns when to look again.
    fn trim_if_due(&mut self, cx: &mut App) -> Option<Instant> {
        if let Some(level) = self.memory.rest.poll(cx.background_executor().now()) {
            self.trim_memory(level, cx);
        }
        self.memory.wake = self.memory.rest.next_deadline();
        self.memory.wake
    }

    fn trim_memory(&mut self, level: TrimLevel, cx: &mut App) {
        // What is on screen counts as used, so the next frame can replay it.
        self.stamp_shown_tiles();
        let draw_id = self.rendered_frame.frame_id;
        let oldest_kept = match level {
            TrimLevel::Idle => draw_id.saturating_sub(RECENT_TILE_DRAWS),
            TrimLevel::Full => draw_id,
        };
        if self.sprite_atlas.evict_unused(oldest_kept) > 0 {
            // The next draw would clear it anyway. This also frees it.
            self.glyph_cache = WindowGlyphCache::new();
        }
        self.rendered_frame.trim_buffers(level);
        self.next_frame.trim_buffers(level);
        self.platform_window.trim_memory(level);
        cx.element_arena.borrow_mut().trim(level);
        cx.event_arena.trim(level);
        cx.schedule_heap_trim();
    }

    /// Stamps the tiles of every 64th draw. More would only cost time, because no trim asks for a
    /// tile's last use that exactly.
    pub(super) fn stamp_shown_tiles_sometimes(&mut self) {
        if self
            .rendered_frame
            .frame_id
            .is_multiple_of(TILE_STAMP_INTERVAL)
        {
            self.stamp_shown_tiles();
        }
    }

    fn stamp_shown_tiles(&mut self) {
        self.sprite_atlas.mark_used(
            self.rendered_frame.frame_id,
            &mut self.rendered_frame.scene.atlas_tiles(),
        );
    }
}
