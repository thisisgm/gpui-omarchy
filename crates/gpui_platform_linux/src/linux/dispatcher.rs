use calloop::{
    EventLoop, PostAction,
    channel::{self, Sender},
    timer::TimeoutAction,
};
use gpui_util::ResultExt;

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
    ThreadPriority, profiler,
};

enum TimerCommand {
    After {
        duration: Duration,
        runnable: RunnableVariant,
    },
    SpawnWorker(usize),
}

pub(crate) struct LinuxDispatcher {
    main_sender: PriorityQueueCalloopSender<RunnableVariant>,
    timer_sender: Sender<TimerCommand>,
    background_sender: PriorityQueueSender<RunnableVariant>,
    workers: Arc<WorkerPool>,
    _timer_thread: thread::JoinHandle<()>,
    main_thread_id: thread::ThreadId,
}

/// The workers every dispatcher starts with, and the least it is ever capped at.
const MIN_THREADS: usize = 2;

#[derive(Default)]
struct WorkerCounts {
    /// Runnables dispatched and not finished yet, queued or running.
    outstanding: AtomicUsize,
    /// Worker threads started and not exited.
    live: AtomicUsize,
    /// Monotonic worker name counter so panic replacements never collide with live names.
    next_id: AtomicUsize,
}

impl WorkerCounts {
    /// Claims the slot of one more worker while unfinished runnables outnumber the workers.
    fn claim_worker(&self, max_workers: usize) -> Option<usize> {
        self.live
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |live| {
                (live < max_workers && self.outstanding.load(Ordering::SeqCst) > live)
                    .then_some(live + 1)
            })
            .ok()
            .map(|_| self.next_id.fetch_add(1, Ordering::Relaxed))
    }
}

/// Decrements its counter when dropped, so a runnable that panics is counted out too.
struct CountOut<'a>(&'a AtomicUsize);

impl Drop for CountOut<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Releases `live` before `outstanding` when a runnable unwinds, so concurrent dispatches never skip growth.
struct LiveOnPanic<'a>(&'a AtomicUsize);

impl Drop for LiveOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Releases `live` on normal worker exit; panic exits are released earlier by [`LiveOnPanic`].
struct LiveOnExit<'a>(&'a AtomicUsize);

impl Drop for LiveOnExit<'_> {
    fn drop(&mut self) {
        if !thread::panicking() {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Background workers that start with [`MIN_THREADS`] and grow on demand up to a cap.
///
/// Every dispatch leaves at least as many workers as there are unfinished runnables, up to the
/// cap, so a runnable waits for a worker only when a pool started at the cap would make it wait.
struct WorkerPool {
    counts: Arc<WorkerCounts>,
    max_workers: usize,
    /// Cloned for each worker. Workers end when the sender is dropped, whether or not this is.
    receiver: Mutex<PriorityQueueReceiver<RunnableVariant>>,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
}

impl WorkerPool {
    fn new(receiver: PriorityQueueReceiver<RunnableVariant>, max_workers: usize) -> Arc<Self> {
        let pool = Arc::new(Self {
            counts: Arc::default(),
            max_workers: max_workers.max(MIN_THREADS),
            receiver: Mutex::new(receiver),
            threads: Mutex::default(),
        });
        for _ in 0..MIN_THREADS {
            pool.counts.live.fetch_add(1, Ordering::SeqCst);
            let index = pool.counts.next_id.fetch_add(1, Ordering::Relaxed);
            pool.start_worker(index)
                .expect("failed to start a background worker");
        }
        pool
    }

    /// Counts a runnable in before it is queued, so no worker can count it out first.
    fn runnable_dispatched(&self) {
        self.counts.outstanding.fetch_add(1, Ordering::SeqCst);
    }

    /// Claims a worker slot if the runnable just queued would otherwise wait for a busy one.
    fn claim_worker(&self) -> Option<usize> {
        // The common case, once the pool has the size its load needs, takes no lock.
        self.counts.claim_worker(self.max_workers)
    }

    /// Returns a claimed worker slot when spawning could not be scheduled.
    fn release_worker(&self) {
        self.counts.live.fetch_sub(1, Ordering::SeqCst);
    }

    /// Starts the worker whose slot in `live` the caller has claimed; a failure gives it back.
    fn start_worker(&self, index: usize) -> std::io::Result<()> {
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let counts = self.counts.clone();
        let thread = thread::Builder::new()
            .name(format!("Worker-{index}"))
            .spawn(move || {
                let _live = LiveOnExit(&counts.live);
                for runnable in receiver.iter() {
                    let _outstanding = CountOut(&counts.outstanding);
                    let _panic_live = LiveOnPanic(&counts.live);
                    let location = runnable.metadata().location;
                    let spawned = runnable.metadata().spawned;
                    profiler::update_running_task(spawned, location);
                    runnable.run();
                    profiler::save_task_timing();
                }
            })
            .inspect_err(|_| {
                self.counts.live.fetch_sub(1, Ordering::SeqCst);
            })?;
        self.threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(thread);
        Ok(())
    }
}

impl LinuxDispatcher {
    pub fn new(main_sender: PriorityQueueCalloopSender<RunnableVariant>) -> Self {
        let max_workers =
            thread::available_parallelism().map_or(MIN_THREADS, |i| i.get().max(MIN_THREADS));
        Self::with_max_workers(main_sender, max_workers)
    }

    fn with_max_workers(
        main_sender: PriorityQueueCalloopSender<RunnableVariant>,
        max_workers: usize,
    ) -> Self {
        let (background_sender, background_receiver) = PriorityQueueReceiver::new();
        let workers = WorkerPool::new(background_receiver, max_workers);
        let timer_workers = workers.clone();

        let (timer_sender, timer_channel) = calloop::channel::channel::<TimerCommand>();
        let timer_thread = std::thread::Builder::new()
            .name("Timer".to_owned())
            .spawn(move || {
                let mut event_loop: EventLoop<()> =
                    EventLoop::try_new().expect("Failed to initialize timer loop!");

                let handle = event_loop.handle();
                let timer_handle = event_loop.handle();
                let signal = event_loop.get_signal();
                handle
                    .insert_source(timer_channel, move |e, _, _| {
                        // The dispatcher owning the sender is gone; timers already
                        // scheduled would run tasks nothing can observe.
                        if let channel::Event::Closed = e {
                            signal.stop();
                        }
                        if let channel::Event::Msg(command) = e {
                            match command {
                                TimerCommand::After { duration, runnable } => {
                                    let mut runnable = Some(runnable);
                                    timer_handle
                                        .insert_source(
                                            calloop::timer::Timer::from_duration(duration),
                                            move |_, _, _| {
                                                if let Some(runnable) = runnable.take() {
                                                    let location = runnable.metadata().location;
                                                    let spawned = runnable.metadata().spawned;
                                                    profiler::update_running_task(
                                                        spawned, location,
                                                    );
                                                    runnable.run();
                                                    profiler::save_task_timing();
                                                }
                                                TimeoutAction::Drop
                                            },
                                        )
                                        .expect("Failed to start timer");
                                }
                                TimerCommand::SpawnWorker(index) => {
                                    // Spawning from the startup-inherited Timer thread keeps lazy workers
                                    // from inheriting caller scheduling policy, nice value, affinity or signals.
                                    if let Err(error) = timer_workers.start_worker(index) {
                                        log::error!(
                                            "failed to start background worker {index}: {error}"
                                        );
                                    }
                                }
                            }
                        }
                    })
                    .expect("Failed to start timer thread");

                event_loop.run(None, &mut (), |_| {}).log_err();
            })
            .unwrap();

        Self {
            main_sender,
            timer_sender,
            background_sender,
            workers,
            _timer_thread: timer_thread,
            main_thread_id: thread::current().id(),
        }
    }
}

impl PlatformDispatcher for LinuxDispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread_id
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        self.workers.runnable_dispatched();
        self.background_sender
            .send(priority, runnable)
            .unwrap_or_else(|_| panic!("blocking sender returned without value"));
        if let Some(index) = self.workers.claim_worker()
            && self
                .timer_sender
                .send(TimerCommand::SpawnWorker(index))
                .is_err()
        {
            self.workers.release_worker();
        }
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, priority: Priority) {
        self.main_sender
            .send(priority, runnable)
            .unwrap_or_else(|runnable| {
                // NOTE: Runnable may wrap a Future that is !Send.
                //
                // This is usually safe because we only poll it on the main thread.
                // However if the send fails, we know that:
                // 1. main_receiver has been dropped (which implies the app is shutting down)
                // 2. we are on a background thread.
                // It is not safe to drop something !Send on the wrong thread, and
                // the app will exit soon anyway, so we must forget the runnable.
                std::mem::forget(runnable);
            });
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        if let Err(err) = self
            .timer_sender
            .send(TimerCommand::After { duration, runnable })
        {
            // The timer thread has shut down. Dropping a scheduled runnable cancels its task
            // and makes the next poll of any awaiter panic. Leaking leaves the task pending,
            // which is acceptable during shutdown.
            std::mem::forget(err);
        }
    }

    fn spawn_dedicated_thread(
        &self,
        name: String,
        priority: ThreadPriority,
        body: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        thread::Builder::new().name(name).spawn(move || {
            match priority {
                ThreadPriority::Normal
                | ThreadPriority::UserInteractive
                | ThreadPriority::Utility => {}
                ThreadPriority::High => set_realtime_priority(),
            }
            body();
        })?;
        Ok(())
    }
}

#[cfg(target_os = "illumos")]
fn set_realtime_priority() {}

#[cfg(not(target_os = "illumos"))]
fn set_realtime_priority() {
    use std::mem::MaybeUninit;
    // SAFETY: always safe to call
    let thread_id = unsafe { libc::pthread_self() };

    let policy = libc::SCHED_FIFO;
    let sched_priority = 65;

    // SAFETY: all sched_param members are valid when initialized to zero.
    let mut sched_param = unsafe { MaybeUninit::<libc::sched_param>::zeroed().assume_init() };
    sched_param.sched_priority = sched_priority;
    // SAFETY: sched_param is a valid initialized structure
    let result = unsafe { libc::pthread_setschedparam(thread_id, policy, &sched_param) };
    if result != 0 {
        log::warn!("failed to set realtime thread priority");
    }
}

pub struct PriorityQueueCalloopSender<T> {
    sender: PriorityQueueSender<T>,
    ping: calloop::ping::Ping,
}

impl<T> PriorityQueueCalloopSender<T> {
    fn new(tx: PriorityQueueSender<T>, ping: calloop::ping::Ping) -> Self {
        Self { sender: tx, ping }
    }

    fn send(&self, priority: Priority, item: T) -> Result<(), gpui::queue::SendError<T>> {
        let res = self.sender.send(priority, item);
        if res.is_ok() {
            self.ping.ping();
        }
        res
    }
}

impl<T> Drop for PriorityQueueCalloopSender<T> {
    fn drop(&mut self) {
        self.ping.ping();
    }
}

pub struct PriorityQueueCalloopReceiver<T> {
    receiver: PriorityQueueReceiver<T>,
    source: calloop::ping::PingSource,
    ping: calloop::ping::Ping,
}

impl<T> PriorityQueueCalloopReceiver<T> {
    pub fn new() -> (PriorityQueueCalloopSender<T>, Self) {
        let (ping, source) = calloop::ping::make_ping().expect("Failed to create a Ping.");

        let (tx, rx) = PriorityQueueReceiver::new();

        (
            PriorityQueueCalloopSender::new(tx, ping.clone()),
            Self {
                receiver: rx,
                source,
                ping,
            },
        )
    }
}

use calloop::channel::Event;

#[derive(Debug)]
pub struct ChannelError(calloop::ping::PingError);

impl std::fmt::Display for ChannelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for ChannelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl<T> calloop::EventSource for PriorityQueueCalloopReceiver<T> {
    type Event = Event<T>;
    type Metadata = ();
    type Ret = ();
    type Error = ChannelError;

    fn process_events<F>(
        &mut self,
        readiness: calloop::Readiness,
        token: calloop::Token,
        mut callback: F,
    ) -> Result<calloop::PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let mut clear_readiness = false;
        let mut disconnected = false;

        let action = self
            .source
            .process_events(readiness, token, |(), &mut ()| {
                let mut is_empty = true;

                let receiver = self.receiver.clone();
                for runnable in receiver.try_iter() {
                    match runnable {
                        Ok(r) => {
                            callback(Event::Msg(r), &mut ());
                            is_empty = false;
                        }
                        Err(_) => {
                            disconnected = true;
                        }
                    }
                }

                if disconnected {
                    callback(Event::Closed, &mut ());
                }

                if is_empty {
                    clear_readiness = true;
                }
            })
            .map_err(ChannelError)?;

        if disconnected {
            Ok(PostAction::Remove)
        } else if clear_readiness {
            Ok(action)
        } else {
            // Re-notify the ping source so we can try again.
            self.ping.ping();
            Ok(PostAction::Continue)
        }
    }

    fn register(
        &mut self,
        poll: &mut calloop::Poll,
        token_factory: &mut calloop::TokenFactory,
    ) -> calloop::Result<()> {
        self.source.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut calloop::Poll,
        token_factory: &mut calloop::TokenFactory,
    ) -> calloop::Result<()> {
        self.source.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut calloop::Poll) -> calloop::Result<()> {
        self.source.unregister(poll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calloop_works() {
        let mut event_loop = calloop::EventLoop::try_new().unwrap();
        let handle = event_loop.handle();

        let (tx, rx) = PriorityQueueCalloopReceiver::new();

        struct Data {
            got_msg: bool,
            got_closed: bool,
        }

        let mut data = Data {
            got_msg: false,
            got_closed: false,
        };

        let _channel_token = handle
            .insert_source(rx, move |evt, &mut (), data: &mut Data| match evt {
                Event::Msg(()) => {
                    data.got_msg = true;
                }

                Event::Closed => {
                    data.got_closed = true;
                }
            })
            .unwrap();

        // nothing is sent, nothing is received
        event_loop
            .dispatch(Some(::std::time::Duration::ZERO), &mut data)
            .unwrap();

        assert!(!data.got_msg);
        assert!(!data.got_closed);
        // a message is send

        tx.send(Priority::Medium, ()).unwrap();
        event_loop
            .dispatch(Some(::std::time::Duration::ZERO), &mut data)
            .unwrap();

        assert!(data.got_msg);
        assert!(!data.got_closed);

        // the sender is dropped
        drop(tx);
        event_loop
            .dispatch(Some(::std::time::Duration::ZERO), &mut data)
            .unwrap();

        assert!(data.got_msg);
        assert!(data.got_closed);
    }
}

#[cfg(test)]
#[path = "dispatcher/fd_lifetime_tests.rs"]
mod fd_lifetime_tests;

#[cfg(test)]
#[path = "dispatcher/worker_growth_tests.rs"]
mod worker_growth_tests;
