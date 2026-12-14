//! Forces the interleaving where a reversed state and RNG lock order deadlocks, on every run.

use super::{LockOrderPoint, TestScheduler};
use crate::Scheduler;
use parking_lot::{Condvar, Mutex};
use std::{
    pin::pin,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

/// How long each step of the check waits before it reports the step as stuck.
const STEP_LIMIT: Duration = Duration::from_secs(10);

/// The timed block's timeout; any `Some` takes the RNG path, so the length does not matter.
const TIMED_WAIT_TIMEOUT: Duration = Duration::from_secs(1);

/// Which kind of runnable the wake from another thread schedules.
#[derive(Clone, Copy, Debug)]
enum ExternalWake {
    Foreground,
    Background,
}

#[derive(Default)]
struct Progress {
    timed_wait_arrived: bool,
    wake_arrived: bool,
    timed_wait_released: bool,
}

/// The two barriers. Each holds only the first path that reaches it after the check is armed.
#[derive(Default)]
pub(super) struct LockOrderProbe {
    progress: Mutex<Progress>,
    changed: Condvar,
}

impl LockOrderProbe {
    pub(super) fn reach(&self, point: LockOrderPoint) {
        let mut progress = self.progress.lock();
        match point {
            LockOrderPoint::TimedWait => {
                if progress.timed_wait_arrived {
                    return;
                }
                progress.timed_wait_arrived = true;
                self.changed.notify_all();
                let deadline = Instant::now() + STEP_LIMIT;
                while !progress.timed_wait_released {
                    if self.changed.wait_until(&mut progress, deadline).timed_out() {
                        break;
                    }
                }
            }
            LockOrderPoint::WakeHoldingState => {
                // A wake before the timed block arrives is setup, not the wake under test.
                if progress.wake_arrived || !progress.timed_wait_arrived {
                    return;
                }
                progress.wake_arrived = true;
                self.changed.notify_all();
            }
        }
    }

    fn wait_for(&self, reached: impl Fn(&Progress) -> bool) -> bool {
        let deadline = Instant::now() + STEP_LIMIT;
        let mut progress = self.progress.lock();
        while !reached(&progress) {
            if self.changed.wait_until(&mut progress, deadline).timed_out() {
                return reached(&progress);
            }
        }
        true
    }

    fn release_timed_wait(&self) {
        self.progress.lock().timed_wait_released = true;
        self.changed.notify_all();
    }
}

impl TestScheduler {
    /// Lock-order check, foreground wake; allows parking, and a failure leaks two stuck threads.
    pub fn check_timed_wait_against_foreground_wake(self: &Arc<Self>) -> Result<(), String> {
        self.check_timed_wait_against(ExternalWake::Foreground)
    }

    /// [`Self::check_timed_wait_against_foreground_wake`] with a background wake.
    pub fn check_timed_wait_against_background_wake(self: &Arc<Self>) -> Result<(), String> {
        self.check_timed_wait_against(ExternalWake::Background)
    }

    fn check_timed_wait_against(self: &Arc<Self>, wake: ExternalWake) -> Result<(), String> {
        // A wake takes the RNG lock under state only when runnables are placed at random.
        if !self.state.lock().randomize_order {
            return Err(
                "the lock-order check needs randomize_order, or the wake never takes RNG".into(),
            );
        }
        // A test whose futures are woken from other threads allows parking.
        self.allow_parking();
        let (sender, receiver) = futures::channel::oneshot::channel::<()>();
        let listener = match wake {
            ExternalWake::Foreground => self.foreground().spawn(async move {
                receiver.await.ok();
            }),
            ExternalWake::Background => self.background().spawn(async move {
                receiver.await.ok();
            }),
        };
        // One poll leaves the listener waiting on the channel, so the send below schedules it.
        self.run();
        if self.has_pending_tasks() {
            return Err(format!(
                "{wake:?} listener was still queued after its first poll"
            ));
        }

        let probe = Arc::new(LockOrderProbe::default());
        *self.lock_order_probe.lock() = Some(probe.clone());
        let result = self.drive(&probe, sender, wake);
        *self.lock_order_probe.lock() = None;
        if let Err(error) = result {
            // Dropping a task can schedule it, which would wait on the stuck state lock.
            std::mem::forget(listener);
            return Err(error);
        }

        self.run();
        if self.has_pending_tasks() {
            return Err(format!("{wake:?} listener was still queued after the wake"));
        }
        drop(listener);
        Ok(())
    }

    fn drive(
        self: &Arc<Self>,
        probe: &LockOrderProbe,
        sender: futures::channel::oneshot::Sender<()>,
        wake: ExternalWake,
    ) -> Result<(), String> {
        let (finished, finishes) = mpsc::channel::<&'static str>();
        let scheduler = self.clone();
        let timed_wait_finished = finished.clone();
        thread::Builder::new()
            .name("lock-order-timed-wait".into())
            .spawn(move || {
                // A ready future, as App::shutdown blocks on when no quit handler is pending.
                let mut ready = pin!(async {});
                scheduler.block(None, ready.as_mut(), Some(TIMED_WAIT_TIMEOUT));
                timed_wait_finished.send("timed wait").ok();
            })
            .map_err(|error| format!("could not start the timed wait thread: {error}"))?;
        if !probe.wait_for(|progress| progress.timed_wait_arrived) {
            return Err(format!(
                "the timed wait did not reach its lock boundary within {STEP_LIMIT:?}"
            ));
        }

        thread::Builder::new()
            .name("lock-order-wake".into())
            .spawn(move || {
                sender.send(()).ok();
                finished.send("wake").ok();
            })
            .map_err(|error| format!("could not start the wake thread: {error}"))?;
        if !probe.wait_for(|progress| progress.wake_arrived) {
            probe.release_timed_wait();
            return Err(format!(
                "the {wake:?} wake did not schedule its listener within {STEP_LIMIT:?}"
            ));
        }

        probe.release_timed_wait();
        let deadline = Instant::now() + STEP_LIMIT;
        let mut done = Vec::new();
        while done.len() < 2 {
            match finishes.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(name) => done.push(name),
                Err(_) => {
                    return Err(format!(
                        "deadlock: {STEP_LIMIT:?} after the timed wait was released, only {done:?} \
                         of the timed wait and the {wake:?} wake had finished; the two paths take \
                         the scheduler's state and RNG locks in opposite orders"
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestSchedulerConfig;
    use std::{
        io::Read,
        process::{Command, Stdio},
    };

    /// Kills a deadlocked child check so the suite fails instead of hanging.
    const WATCHDOG: Duration = Duration::from_secs(60);

    /// How often the watchdog polls the child test process.
    const CHILD_POLL: Duration = Duration::from_millis(50);

    #[test]
    fn timed_wait_finishes_against_wakes_from_another_thread() {
        let failures: Vec<String> = ["foreground_wake_child", "background_wake_child"]
            .into_iter()
            .filter_map(|child| {
                run_child(&format!("test_scheduler::lock_order::tests::{child}")).err()
            })
            .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    }

    #[test]
    #[ignore = "run in a child process by timed_wait_finishes_against_wakes_from_another_thread"]
    fn foreground_wake_child() {
        let scheduler = Arc::new(TestScheduler::new(TestSchedulerConfig::default()));
        if let Err(error) = scheduler.check_timed_wait_against_foreground_wake() {
            panic!("{error}");
        }
    }

    #[test]
    #[ignore = "run in a child process by timed_wait_finishes_against_wakes_from_another_thread"]
    fn background_wake_child() {
        let scheduler = Arc::new(TestScheduler::new(TestSchedulerConfig::default()));
        if let Err(error) = scheduler.check_timed_wait_against_background_wake() {
            panic!("{error}");
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "the child test process needs piped std stdio and runs off any executor"
    )]
    fn run_child(name: &str) -> Result<(), String> {
        let exe = std::env::current_exe().expect("test binary path");
        let mut child = Command::new(exe)
            .args([
                "--exact",
                name,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the child test process");
        // Drained while the child runs, so a full pipe can never stall it into a false deadlock.
        let stdout = drain(child.stdout.take().expect("child stdout pipe"));
        let stderr = drain(child.stderr.take().expect("child stderr pipe"));
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll the child test process") {
                break Some(status);
            }
            if started.elapsed() >= WATCHDOG {
                child.kill().ok();
                child.wait().ok();
                break None;
            }
            thread::sleep(CHILD_POLL);
        };
        let stdout = stdout.join().expect("child stdout reader");
        let stderr = stderr.join().expect("child stderr reader");
        match status {
            None => Err(format!(
                "{name} was still running after {WATCHDOG:?} and was killed\n{stdout}\n{stderr}"
            )),
            Some(status) if status.success() && stdout.contains("test result: ok. 1 passed") => {
                Ok(())
            }
            Some(status) => Err(format!("{name} failed with {status}\n{stdout}\n{stderr}")),
        }
    }

    /// Reads a child pipe to its end on its own thread.
    fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).ok();
            String::from_utf8_lossy(&bytes).into_owned()
        })
    }
}
