//! When a window gives back the memory it no longer needs.
//!
//! Buffers, caches and arenas grow to the largest frame a window ever drew. [`Rest`] decides when a
//! window may shrink them again, and [`HighWater`] decides how far. Neither reads a clock, so tests
//! pass the time in.
//!
//! | State         | Entered                          | Trims                          |
//! |---------------|----------------------------------|--------------------------------|
//! | `Active`      | the window draws                 | nothing                        |
//! | `VisibleIdle` | 10 s without a frame             | to what recent frames needed   |
//! | `Hidden`      | the platform hides the window    | to the last frame, after 1 s   |
//! | `Pressure`    | a warning of low memory, 1 s ago | to the last frame              |
//!
//! A window trims once at each level until it draws again, and waits 30 s before it repeats one. It
//! can also start out hidden. A warning about low memory stays in force until the full trim it asks
//! for, even if that has to wait, and also trims a window that keeps drawing.

use std::{
    cmp::Reverse,
    collections::{HashMap, VecDeque},
    ffi::OsStr,
    hash::{BuildHasher, Hash},
    mem::{self, size_of},
    sync::Arc,
    time::Duration,
};

use gpui_scheduler::Instant;
use parking_lot::Mutex;

use crate::BackgroundExecutor;

/// How long a visible window goes without a frame before it counts as idle.
const IDLE_DELAY: Duration = Duration::from_secs(10);

/// How long a window stays hidden before a trim, because passing over a workspace shouldn't cost it
/// its buffers. A warning of low memory waits as long, so that the app can free its caches first.
const SETTLE_DELAY: Duration = Duration::from_secs(1);

/// The least time between two trims of the same kind.
const TRIM_COOLDOWN: Duration = Duration::from_secs(30);

/// How long a heap trim waits, so that it covers the windows that one memory warning trims and the
/// GPU buffers they drop, which are freed a moment later.
const HEAP_TRIM_DELAY: Duration = Duration::from_secs(2);

/// A buffer at most this large isn't worth an allocation to shrink.
const SMALL_BUFFER_BYTES: usize = 4 * 1024;

/// Turns all of this off if set to anything but an empty value or `0`.
pub(crate) const DISABLE_RECLAIM_VARIABLE: &str = "GPUI_DISABLE_MEMORY_RECLAIM";

pub(crate) fn reclaim_enabled(disable: Option<&OsStr>) -> bool {
    disable.is_none_or(|value| value.is_empty() || value == "0")
}

/// How much memory a trim gives back.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrimLevel {
    /// Keeps what recent frames needed, for a window that may draw again at any moment.
    Idle,
    /// Keeps only what the last frame needed.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestState {
    Active,
    VisibleIdle,
    Hidden,
    Pressure,
}

/// Follows one window and says when it trims, and how far.
#[derive(Debug)]
pub(crate) struct Rest {
    last_activity: Instant,
    hidden_since: Option<Instant>,
    pressure_since: Option<Instant>,
    /// The most that was trimmed since the last activity.
    trimmed: Option<TrimLevel>,
    last_trim: Option<(Instant, TrimLevel)>,
}

impl Rest {
    pub(crate) fn new(now: Instant, visible: bool) -> Self {
        Self {
            last_activity: now,
            hidden_since: (!visible).then_some(now),
            pressure_since: None,
            trimmed: None,
            last_trim: None,
        }
    }

    /// The window drew or presented a frame.
    pub(crate) fn activity(&mut self, now: Instant) {
        self.last_activity = now;
        self.trimmed = None;
    }

    pub(crate) fn set_visible(&mut self, visible: bool, now: Instant) {
        self.hidden_since = (!visible).then(|| self.hidden_since.unwrap_or(now));
    }

    /// The system is low on memory. A signal lasts until the next full trim uses it up, even if
    /// memory is no longer low by then.
    pub(crate) fn signal_pressure(&mut self, now: Instant) {
        if self.trimmed != Some(TrimLevel::Full) {
            self.pressure_since.get_or_insert(now);
        }
    }

    pub(crate) fn state(&self, now: Instant) -> RestState {
        if self
            .pressure_since
            .is_some_and(|since| now >= since + SETTLE_DELAY)
        {
            RestState::Pressure
        } else if self.hidden_since.is_some() {
            RestState::Hidden
        } else if now >= self.last_activity + IDLE_DELAY {
            RestState::VisibleIdle
        } else {
            RestState::Active
        }
    }

    /// When [`Self::poll`] next has something to trim, or `None` while the window is at rest.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.next_trim().map(|(at, _)| at)
    }

    /// Returns what to trim now, and counts it as done.
    pub(crate) fn poll(&mut self, now: Instant) -> Option<TrimLevel> {
        let (_, level) = self.next_trim().filter(|(at, _)| now >= *at)?;
        log::debug!(
            "trimming a window at {level:?} in state {:?}",
            self.state(now)
        );
        self.trimmed = Some(level);
        self.last_trim = Some((now, level));
        if level == TrimLevel::Full {
            self.pressure_since = None;
        }
        Some(level)
    }

    fn next_trim(&self) -> Option<(Instant, TrimLevel)> {
        let pressure = self
            .pressure_since
            .map(|since| (since + SETTLE_DELAY, TrimLevel::Full));
        let rest = match self.hidden_since {
            Some(since) => (since + SETTLE_DELAY, TrimLevel::Full),
            None => (self.last_activity + IDLE_DELAY, TrimLevel::Idle),
        };
        let rest = Some(rest).filter(|(_, level)| self.trimmed < Some(*level));
        [pressure, rest]
            .into_iter()
            .flatten()
            .map(|(at, level)| (self.after_cooldown(at, level), level))
            // A full trim does what an idle one would, so it goes first if both are due.
            .min_by_key(|(at, level)| (*at, Reverse(*level)))
    }

    /// A deeper trim than the last one doesn't wait, because it still has something to free.
    fn after_cooldown(&self, at: Instant, level: TrimLevel) -> Instant {
        match self.last_trim {
            Some((last, last_level)) if last_level >= level => at.max(last + TRIM_COOLDOWN),
            _ => at,
        }
    }
}

/// How much of a buffer frames use: the last one, and the most that recent ones did.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HighWater {
    last: usize,
    mark: usize,
}

impl HighWater {
    /// Counts one frame. The mark falls by a sixteenth each time, so it forgets a spike within
    /// about a hundred frames but never drops below what the current frame uses.
    pub fn record(&mut self, used: usize) {
        self.last = used;
        self.mark = used.max(self.mark - self.mark.div_ceil(16));
    }

    /// What a trim at `level` keeps.
    pub fn target(&self, level: TrimLevel) -> usize {
        match level {
            TrimLevel::Idle => self.mark,
            TrimLevel::Full => self.last,
        }
    }
}

/// A growable collection that can give spare capacity back.
#[doc(hidden)]
pub trait TrimBuffer {
    fn len(&self) -> usize;
    fn capacity(&self) -> usize;
    fn item_bytes(&self) -> usize;
    fn shrink_to(&mut self, capacity: usize);
}

macro_rules! impl_trim_buffer {
    ($buffer:ty, $item:ty, [$($generics:tt)*]) => {
        impl<$($generics)*> TrimBuffer for $buffer {
            fn len(&self) -> usize {
                self.len()
            }

            fn capacity(&self) -> usize {
                self.capacity()
            }

            fn item_bytes(&self) -> usize {
                size_of::<$item>()
            }

            fn shrink_to(&mut self, capacity: usize) {
                self.shrink_to(capacity);
            }
        }
    };
}

impl_trim_buffer!(Vec<T>, T, [T]);
impl_trim_buffer!(VecDeque<T>, T, [T]);
impl_trim_buffer!(HashMap<K, V, S>, (K, V), [K: Eq + Hash, V, S: BuildHasher]);

/// Shrinks `buffer` to `target` items if it holds more than twice that. Its items all stay, and a
/// buffer that a frame could soon fill again is left alone.
#[doc(hidden)]
pub fn trim_buffer(buffer: &mut dyn TrimBuffer, target: usize) {
    let capacity = buffer.capacity();
    if capacity * buffer.item_bytes() > SMALL_BUFFER_BYTES && capacity / 2 > target {
        buffer.shrink_to(target);
    }
}

/// How much frames use of each of `N` buffers that are filled together.
pub(crate) struct BufferMarks<const N: usize>([HighWater; N]);

impl<const N: usize> Default for BufferMarks<N> {
    fn default() -> Self {
        Self([HighWater::default(); N])
    }
}

impl<const N: usize> BufferMarks<N> {
    /// Counts one frame, once its buffers are filled.
    pub(crate) fn record(&mut self, buffers: [&mut dyn TrimBuffer; N]) {
        for (mark, buffer) in self.0.iter_mut().zip(buffers) {
            mark.record(buffer.len());
        }
    }

    /// Takes over what the last frame of `latest` used. The most that recent ones did stays.
    pub(crate) fn expect_same_use(&mut self, latest: &Self) {
        for (mark, latest) in self.0.iter_mut().zip(&latest.0) {
            mark.last = latest.last;
        }
    }

    pub(crate) fn trim(&self, buffers: [&mut dyn TrimBuffer; N], level: TrimLevel) {
        for (mark, buffer) in self.0.iter().zip(buffers) {
            trim_buffer(buffer, mark.target(level));
        }
    }
}

/// Returns freed heap memory to the system, off the main thread and at most once per cooldown.
#[derive(Default)]
pub(crate) struct HeapTrim(Arc<Mutex<HeapTrimState>>);

#[derive(Default)]
struct HeapTrimState {
    /// A job has still to trim, and covers all that is freed until then.
    is_waiting: bool,
    last_trim: Option<Instant>,
}

impl HeapTrim {
    /// Returns a job that calls `trim` soon, or `None` while an earlier one has still to do so.
    pub(crate) fn request(
        &self,
        executor: BackgroundExecutor,
        trim: impl FnOnce() + Send + 'static,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        if mem::replace(&mut self.0.lock().is_waiting, true) {
            return None;
        }
        let state = self.0.clone();
        Some(async move {
            executor.timer(HEAP_TRIM_DELAY).await;
            // A busy thread pool can run this late, so the cooldown is only checked now.
            loop {
                let wait = state.lock().start(executor.now());
                if wait.is_zero() {
                    break;
                }
                executor.timer(wait).await;
            }
            trim();
        })
    }
}

impl HeapTrimState {
    /// Counts a trim as started, unless the cooldown lasts longer. Then it returns how much.
    fn start(&mut self, now: Instant) -> Duration {
        let wait = self.last_trim.map_or(Duration::ZERO, |last| {
            (last + TRIM_COOLDOWN).saturating_duration_since(now)
        });
        if wait.is_zero() {
            self.is_waiting = false;
            self.last_trim = Some(now);
        }
        wait
    }
}

/// Asks the allocator to return free pages. It can take milliseconds, so never on the main thread.
/// Other allocators than glibc's do this on their own.
pub(crate) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: malloc_trim only releases free heap pages and may be called at any time.
        unsafe { malloc_trim(0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TestRuntime, TestSchedulerConfig};

    const SECOND: Duration = Duration::from_secs(1);

    fn at_rest() -> (Rest, Instant) {
        let start = Instant::now();
        (Rest::new(start, true), start)
    }

    #[test]
    fn a_window_goes_from_active_to_idle_to_hidden_to_pressure() {
        let (mut rest, start) = at_rest();
        assert_eq!(rest.state(start), RestState::Active);
        assert_eq!(
            rest.state(start + IDLE_DELAY - Duration::from_nanos(1)),
            RestState::Active
        );
        let now = start + IDLE_DELAY;
        assert_eq!(rest.state(now), RestState::VisibleIdle);
        rest.set_visible(false, now);
        assert_eq!(rest.state(now), RestState::Hidden);
        rest.signal_pressure(now);
        assert_eq!(rest.state(now), RestState::Hidden, "pressure is debounced");
        assert_eq!(rest.state(now + SETTLE_DELAY), RestState::Pressure);

        assert_eq!(rest.poll(now + SETTLE_DELAY), Some(TrimLevel::Full));
        assert_eq!(rest.state(now + SETTLE_DELAY), RestState::Hidden);
        rest.set_visible(true, now + SECOND);
        rest.activity(now + SECOND);
        assert_eq!(rest.state(now + SECOND), RestState::Active);
    }

    #[test]
    fn an_idle_window_trims_once_and_then_sleeps() {
        let (mut rest, start) = at_rest();
        assert_eq!(rest.next_deadline(), Some(start + IDLE_DELAY));
        assert_eq!(rest.poll(start + IDLE_DELAY - SECOND), None);
        assert_eq!(rest.poll(start + IDLE_DELAY), Some(TrimLevel::Idle));
        assert_eq!(rest.next_deadline(), None);
        assert_eq!(rest.poll(start + 1000 * IDLE_DELAY), None);
    }

    #[test]
    fn a_window_that_opens_hidden_trims_after_a_second() {
        let start = Instant::now();
        let mut rest = Rest::new(start, false);
        assert_eq!(rest.state(start), RestState::Hidden);
        rest.activity(start);
        assert_eq!(rest.next_deadline(), Some(start + SETTLE_DELAY));
        assert_eq!(rest.poll(start + SETTLE_DELAY), Some(TrimLevel::Full));

        let mut rest = Rest::new(start, false);
        rest.set_visible(true, start + SETTLE_DELAY / 2);
        assert_eq!(rest.poll(start + SETTLE_DELAY), None);
    }

    #[test]
    fn a_visible_window_that_keeps_drawing_never_trims_by_itself() {
        let (mut rest, start) = at_rest();
        for tick in 0..10_000 {
            let now = start + Duration::from_millis(16) * tick;
            rest.activity(now);
            assert_eq!(rest.poll(now), None);
        }
    }

    #[test]
    fn a_window_that_draws_now_and_then_waits_for_the_cooldown() {
        let (mut rest, start) = at_rest();
        let mut trims = Vec::new();
        // One frame every 11 s, so each time the window has only just become idle.
        for second in 0..110 {
            let now = start + SECOND * second;
            if second % 11 == 0 {
                rest.activity(now);
            }
            if rest.poll(now).is_some() {
                trims.push(second);
            }
        }
        assert_eq!(trims, [10, 43, 76, 109]);
    }

    #[test]
    fn a_glimpse_of_another_workspace_trims_nothing() {
        let (mut rest, start) = at_rest();
        rest.set_visible(false, start);
        assert_eq!(rest.poll(start + SETTLE_DELAY / 2), None);
        rest.set_visible(true, start + SETTLE_DELAY / 2);
        assert_eq!(rest.poll(start + SETTLE_DELAY), None);

        rest.set_visible(false, start + SECOND * 2);
        // Another report of the same state doesn't start over.
        rest.set_visible(false, start + SECOND * 2 + SETTLE_DELAY / 2);
        assert_eq!(
            rest.next_deadline(),
            Some(start + SECOND * 2 + SETTLE_DELAY)
        );
        assert_eq!(
            rest.poll(start + SECOND * 2 + SETTLE_DELAY),
            Some(TrimLevel::Full)
        );
        assert_eq!(rest.next_deadline(), None);
    }

    #[test]
    fn a_deeper_trim_skips_the_cooldown_and_a_repeat_does_not() {
        let (mut rest, start) = at_rest();
        let idle = start + IDLE_DELAY;
        assert_eq!(rest.poll(idle), Some(TrimLevel::Idle));
        rest.signal_pressure(idle);
        assert_eq!(rest.poll(idle + SETTLE_DELAY), Some(TrimLevel::Full));

        // Nothing was drawn since, so there is nothing more to free.
        rest.signal_pressure(idle + SECOND * 2);
        assert_eq!(rest.next_deadline(), None);

        let drawn = idle + SECOND * 3;
        rest.activity(drawn);
        rest.signal_pressure(drawn);
        let next = idle + SETTLE_DELAY + TRIM_COOLDOWN;
        assert_eq!(rest.next_deadline(), Some(next));
        assert_eq!(rest.poll(next - SECOND), None);
        assert_eq!(rest.poll(next), Some(TrimLevel::Full));
    }

    #[test]
    fn a_spike_fades_from_the_high_water_mark() {
        let mut used = HighWater::default();
        used.record(100_000);
        used.record(10);
        assert_eq!(used.target(TrimLevel::Full), 10);
        assert_eq!(used.target(TrimLevel::Idle), 93_750);
        for _ in 0..200 {
            used.record(10);
        }
        assert_eq!(used.target(TrimLevel::Idle), 10);
    }

    #[test]
    fn a_buffer_shrinks_only_when_it_is_far_too_large() {
        let mut buffer: Vec<u64> = Vec::with_capacity(10_000);
        buffer.extend(0..100);
        trim_buffer(&mut buffer, 5_000);
        assert_eq!(buffer.capacity(), 10_000, "half full is close enough");
        trim_buffer(&mut buffer, 10);
        assert_eq!(buffer.capacity(), 100, "items are never lost");
        assert!(buffer.iter().copied().eq(0..100));

        let mut small: Vec<u64> = Vec::with_capacity(SMALL_BUFFER_BYTES / 8);
        trim_buffer(&mut small, 0);
        assert_eq!(small.capacity(), SMALL_BUFFER_BYTES / 8);

        let mut empty: Vec<u64> = Vec::new();
        trim_buffer(&mut empty, 0);
        assert_eq!(empty.capacity(), 0);
    }

    #[test]
    fn heap_trims_run_30_seconds_apart_even_if_their_threads_are_late() {
        let runtime = TestRuntime::new(TestSchedulerConfig::with_seed(0));
        let scheduler = runtime.scheduler();
        let foreground = crate::ForegroundExecutor::from(scheduler.foreground());
        let executor = foreground.background_executor();
        let start = executor.now();
        let heap = HeapTrim::default();
        let trims = Arc::new(Mutex::new(Vec::new()));
        let request = || {
            let (executor, trims) = (executor.clone(), trims.clone());
            heap.request(executor.clone(), move || {
                trims.lock().push(executor.now() - start)
            })
        };
        let run = |job| executor.spawn(job).detach();
        let at = |second| {
            scheduler.advance_clock(start + SECOND * second - executor.now());
            scheduler.run();
        };

        // The first job finds no free thread for 5 s, and then waits its 2 s.
        let late = request().expect("no other job waits");
        at(5);
        run(late);
        at(6);
        request().map(run);
        at(8);
        assert_eq!(*trims.lock(), [SECOND * 7]);
        request().map(run);
        assert!(request().is_none(), "one job covers both");
        at(36);
        assert_eq!(trims.lock().len(), 1);
        at(37);
        assert_eq!(*trims.lock(), [SECOND * 7, SECOND * 37]);

        // One that starts long after the cooldown still lets the next one wait for all of it.
        at(60);
        let late = request().expect("no other job waits");
        at(100);
        run(late);
        at(103);
        request().map(run);
        at(200);
        assert_eq!(trims.lock()[2..], [SECOND * 102, SECOND * 132]);
    }

    #[test]
    fn only_a_set_variable_turns_reclaim_off() {
        assert!(reclaim_enabled(None));
        assert!(reclaim_enabled(Some(OsStr::new(""))));
        assert!(reclaim_enabled(Some(OsStr::new("0"))));
        assert!(!reclaim_enabled(Some(OsStr::new("1"))));
    }

    #[test]
    fn a_heap_trim_may_run_on_any_thread() {
        std::thread::spawn(trim_heap)
            .join()
            .expect("it never panics");
    }
}
