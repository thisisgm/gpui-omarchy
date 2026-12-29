//! An item delay schedule with an optional cap for long lists.

use std::time::Duration;

/// Spreads starts across an ordered list. A cap compresses the whole schedule.
#[derive(Clone, Copy, Debug)]
pub struct Stagger {
    /// Delay between neighboring items before applying the cap.
    pub interval: Duration,
    /// If provided, the latest start cannot exceed this delay.
    pub max_total_delay: Option<Duration>,
}

impl Stagger {
    /// Returns the delay for an item. Out-of-range indices use the last delay.
    pub fn delay_for(self, index: usize, count: usize) -> Duration {
        let last = count.saturating_sub(1) as u128;
        if last == 0 {
            return Duration::ZERO;
        }
        let index = (index as u128).min(last);
        let cap = self.max_total_delay.unwrap_or(Duration::MAX).as_nanos();
        let total = self.interval.as_nanos().saturating_mul(last).min(cap);
        let ns = total / last * index + total % last * index / last;
        Duration::new((ns / 1_000_000_000) as u64, (ns % 1_000_000_000) as u32)
    }

    /// Returns item progress in `[0, 1]`. A zero-duration item completes at its start.
    pub fn progress_for(
        self,
        index: usize,
        count: usize,
        elapsed: Duration,
        item_duration: Duration,
    ) -> f32 {
        let Some(age) = elapsed.checked_sub(self.delay_for(index, count)) else {
            return 0.;
        };
        if age >= item_duration {
            return 1.;
        }
        (age.as_secs_f64() / item_duration.as_secs_f64()) as f32
    }

    /// Returns item progress or one when reduced motion is enabled.
    pub fn progress_for_with_reduce_motion(
        self,
        index: usize,
        count: usize,
        elapsed: Duration,
        item_duration: Duration,
        reduce_motion: bool,
    ) -> f32 {
        if reduce_motion {
            1.
        } else {
            self.progress_for(index, count, elapsed, item_duration)
        }
    }
}
