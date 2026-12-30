//! What a window does to give memory back. [`Rest`](crate::rest::Rest) decides when, and the app's
//! one timer calls [`Window::trim_if_due`].

use gpui_scheduler::Instant;

use super::{Window, WindowGlyphCache};
use crate::{App, WindowVisibility, rest::TrimLevel};

/// A window stamps the atlas tiles it shows once in this many draws, and before each trim.
const TILE_STAMP_INTERVAL: u64 = 64;

/// An idle trim keeps the tiles that were stamped within this many draws.
const RECENT_TILE_DRAWS: u64 = 256;

impl Window {
    /// The window drew or presented a frame.
    pub(super) fn memory_used(&mut self, now: Instant, cx: &mut App) {
        self.rest.activity(now);
        cx.schedule_trim(self.next_trim());
    }

    pub(super) fn memory_visibility_changed(&mut self, visibility: WindowVisibility, cx: &mut App) {
        let now = cx.background_executor().now();
        self.rest.set_visible(visibility.is_visible(), now);
        cx.schedule_trim(self.next_trim());
    }

    /// The system is low on memory. The caller schedules the trim.
    pub(crate) fn memory_pressure(&mut self, now: Instant) {
        self.rest.signal_pressure(now);
    }

    /// When [`Self::trim_if_due`] next has something to do.
    pub(crate) fn next_trim(&self) -> Option<Instant> {
        self.rest.next_deadline()
    }

    /// Trims the window's own memory if it is time to, and returns how far. The caller trims what
    /// windows share.
    pub(crate) fn trim_if_due(&mut self, now: Instant) -> Option<TrimLevel> {
        let level = self.rest.poll(now)?;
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
        if level == TrimLevel::Full {
            // The two frames take turns, so this one last held the frame before the one on screen.
            self.next_frame.expect_same_use(&self.rendered_frame);
        }
        self.rendered_frame.trim_buffers(level);
        self.next_frame.trim_buffers(level);
        self.frame_records.trim_to_high_water(level);
        self.platform_window.trim_memory(level);
        Some(level)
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
