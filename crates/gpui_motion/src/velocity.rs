//! A fixed-size history for pointer or scroll velocity.

use gpui::{Instant, Pixels, Point, point, px};
use std::time::Duration;

const CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug)]
struct Sample {
    position: Point<Pixels>,
    time: Instant,
}

/// Estimates velocity from the oldest and newest recent samples, in pixels per second.
///
/// A duplicate timestamp replaces the latest sample. Earlier timestamps and
/// non-finite positions are ignored.
#[derive(Clone, Debug)]
pub struct VelocityTracker {
    samples: [Option<Sample>; CAPACITY],
    first: usize,
    len: usize,
    horizon: Duration,
}

impl Default for VelocityTracker {
    fn default() -> Self {
        Self::new(Duration::from_millis(100))
    }
}

impl VelocityTracker {
    /// Starts an empty history for the given time horizon.
    pub fn new(horizon: Duration) -> Self {
        Self {
            samples: [None; CAPACITY],
            first: 0,
            len: 0,
            horizon,
        }
    }

    /// Removes every sample.
    pub fn clear(&mut self) {
        self.first = 0;
        self.len = 0;
    }

    /// Records a position at the supplied timestamp.
    pub fn record(&mut self, position: Point<Pixels>, time: Instant) {
        if !position.x.as_f32().is_finite() || !position.y.as_f32().is_finite() {
            return;
        }

        let sample = Some(Sample { position, time });
        if let Some(previous) = self.latest() {
            if time < previous.time {
                return;
            }
            if time == previous.time {
                self.samples[(self.first + self.len - 1) % CAPACITY] = sample;
                return;
            }
        }

        while self.len > 0
            && (self.len == CAPACITY || time.duration_since(self.sample(0).time) > self.horizon)
        {
            self.first = (self.first + 1) % CAPACITY;
            self.len -= 1;
        }
        self.samples[(self.first + self.len) % CAPACITY] = sample;
        self.len += 1;
    }

    /// Estimates the velocity at the most recent sample.
    pub fn velocity(&self) -> Point<Pixels> {
        self.latest()
            .map_or(Point::default(), |last| self.velocity_at(last.time))
    }

    /// Estimates the velocity at the supplied time, excluding expired samples.
    pub fn velocity_at(&self, now: Instant) -> Point<Pixels> {
        let Some(last) = self.latest().filter(|last| last.time <= now) else {
            return Point::default();
        };
        let Some(first) = (0..self.len)
            .map(|index| self.sample(index))
            .find(|sample| now.duration_since(sample.time) <= self.horizon)
        else {
            return Point::default();
        };
        let seconds = last.time.duration_since(first.time).as_secs_f64();
        if seconds == 0. {
            return Point::default();
        }
        let rate = |from: Pixels, to: Pixels| {
            let value = ((f64::from(to.as_f32()) - f64::from(from.as_f32())) / seconds) as f32;
            px(if value.is_finite() { value } else { 0. })
        };
        point(
            rate(first.position.x, last.position.x),
            rate(first.position.y, last.position.y),
        )
    }

    fn sample(&self, index: usize) -> Sample {
        self.samples[(self.first + index) % CAPACITY].unwrap()
    }

    fn latest(&self) -> Option<Sample> {
        (self.len > 0).then(|| self.sample(self.len - 1))
    }
}
