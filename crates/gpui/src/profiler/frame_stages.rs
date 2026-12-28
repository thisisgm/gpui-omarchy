use std::{collections::VecDeque, io::Write, time::Duration};

use gpui_scheduler::Instant;
use serde::Serialize;

use crate::WindowId;

use super::FrameTiming;

const CAPACITY: usize = 256;
const IDLE_REDRAWS: u32 = 30;
const IDLE_GAP: Duration = Duration::from_millis(250);

/// Stage timings for one submission attempt. Durations are CPU wall-clock
/// times. A present without a new draw has zero layout, prepaint, and paint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStageSample {
    /// Monotonic time at the beginning of the frame.
    pub timestamp: Instant,
    /// Root layout, including view rendering and layout requests.
    pub layout: Duration,
    /// Prepaint, including the layout of deferred elements.
    pub prepaint: Duration,
    /// Paint into the scene.
    pub paint: Duration,
    /// CPU time spent submitting the scene.
    pub present: Duration,
    /// Time from the start of the frame to the end of submission.
    pub total: Duration,
    /// Whether this scene reached the platform surface.
    pub presented: bool,
}

pub(super) struct FrameStages {
    epoch: Instant,
    samples: VecDeque<FrameStageSample>,
    idle: IdleWakeups,
}

impl Default for FrameStages {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            samples: VecDeque::with_capacity(CAPACITY),
            idle: IdleWakeups::default(),
        }
    }
}

impl FrameStages {
    pub(super) fn record(
        &mut self,
        window_id: WindowId,
        frame: Option<&FrameTiming>,
        present_start: Instant,
        present_end: Instant,
        presented: bool,
        idle: bool,
    ) {
        let phases = frame.map_or_else(Default::default, |frame| frame.phases);
        let timestamp = frame.map_or(present_start, |frame| frame.draw_start);
        self.push(FrameStageSample {
            timestamp,
            layout: phases.request_layout,
            prepaint: phases.prepaint,
            paint: phases.paint,
            present: present_end.duration_since(present_start),
            total: present_end.duration_since(timestamp),
            presented,
        });
        if self.idle.record(present_end, idle && presented) {
            log::warn!(
                "Window {window_id:?} is repeatedly drawing or presenting without input or scene activity"
            );
        }
    }

    fn push(&mut self, sample: FrameStageSample) {
        if self.samples.len() == CAPACITY {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    pub(super) fn samples(&self) -> impl ExactSizeIterator<Item = &FrameStageSample> {
        self.samples.iter()
    }

    #[cfg(test)]
    pub(super) fn idle_wakeup_streak(&self) -> u32 {
        self.idle.consecutive
    }

    pub(super) fn write_trace(&self, writer: impl Write) -> serde_json::Result<()> {
        #[derive(Serialize)]
        struct Trace {
            #[serde(rename = "traceEvents")]
            events: Vec<Event>,
        }

        #[derive(Serialize)]
        struct Event {
            name: &'static str,
            cat: &'static str,
            ph: &'static str,
            ts: f64,
            dur: f64,
            pid: u32,
            tid: u32,
            args: Outcome,
        }

        #[derive(Serialize)]
        struct Outcome {
            presented: bool,
        }

        let mut events = Vec::with_capacity(self.samples.len() * 5);
        let micros = |duration: Duration| duration.as_secs_f64() * 1_000_000.;
        for sample in &self.samples {
            let start = sample.timestamp.saturating_duration_since(self.epoch);
            let paint_at = start + sample.layout + sample.prepaint;
            let present_at = start + sample.total.saturating_sub(sample.present);
            for (name, timestamp, duration) in [
                ("Frame", start, sample.total),
                ("Layout", start, sample.layout),
                ("Prepaint", start + sample.layout, sample.prepaint),
                ("Paint", paint_at, sample.paint),
                ("Present", present_at, sample.present),
            ] {
                events.push(Event {
                    name,
                    cat: "gpui",
                    ph: "X",
                    ts: micros(timestamp),
                    dur: micros(duration),
                    pid: std::process::id(),
                    tid: 0,
                    args: Outcome {
                        presented: sample.presented,
                    },
                });
            }
        }
        serde_json::to_writer(writer, &Trace { events })
    }
}

#[derive(Default)]
struct IdleWakeups {
    previous: Option<Instant>,
    consecutive: u32,
}

impl IdleWakeups {
    /// Reports once per burst of frequent submissions without draw demand.
    fn record(&mut self, now: Instant, idle: bool) -> bool {
        if !idle {
            self.previous = None;
            self.consecutive = 0;
            return false;
        }
        let spaced_out = self
            .previous
            .is_some_and(|previous| now.duration_since(previous) > IDLE_GAP);
        if spaced_out {
            self.consecutive = 0;
        }
        self.previous = Some(now);
        self.consecutive = self.consecutive.saturating_add(1);
        self.consecutive == IDLE_REDRAWS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_stage_ring_wrap_and_trace() {
        let mut stages = FrameStages::default();
        let step = Duration::from_millis(8);
        let window = WindowId::from(1);
        for i in 0..CAPACITY as u32 + 5 {
            let timestamp = stages.epoch + step * i;
            stages.record(window, None, timestamp, timestamp + step, i % 2 == 0, false);
        }
        assert_eq!(stages.samples().len(), CAPACITY);
        let oldest = stages.samples().next().unwrap();
        assert_eq!(oldest.timestamp, stages.epoch + step * 5);
        assert_eq!(stages.samples().last().unwrap().present, step);
        let mut trace = Vec::new();
        stages.write_trace(&mut trace).unwrap();
        let trace: serde_json::Value = serde_json::from_slice(&trace).unwrap();
        let events = trace["traceEvents"].as_array().unwrap();
        assert_eq!(events.len(), CAPACITY * 5);
        assert_eq!(events[0]["ph"], "X");
        assert_eq!(events[4]["name"], "Present");
        assert_eq!(events[4]["ts"], 40_000.);
        assert_eq!(events[4]["dur"], 8_000.);
        assert_eq!(events[4]["args"]["presented"], false);
    }

    #[test]
    fn idle_wakeups_warn_once_and_rearm_after_activity_or_spacing() {
        let start = Instant::now();
        let step = Duration::from_millis(16);
        let mut detector = IdleWakeups::default();
        for i in 0..IDLE_REDRAWS * 2 {
            let warning = detector.record(start + step * i, true);
            assert_eq!(warning, i + 1 == IDLE_REDRAWS);
        }
        let busy = start + step * (IDLE_REDRAWS * 2);
        assert!(!detector.record(busy, false));
        for i in 1..=IDLE_REDRAWS {
            assert_eq!(detector.record(busy + step * i, true), i == IDLE_REDRAWS);
        }
        for i in 1..=IDLE_REDRAWS {
            assert!(!detector.record(busy + step * IDLE_REDRAWS + (IDLE_GAP + step) * i, true));
        }
    }
}
