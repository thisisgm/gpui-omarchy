use super::fd_lifetime_tests::{join_all, runnable};
use super::*;
use gpui::BackgroundExecutor;
use std::{
    collections::HashSet,
    sync::{Barrier, Condvar, mpsc},
};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Holds runnables on their worker until opened, as a task that blocks does.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn wait(&self) {
        let open = self.open.lock().unwrap();
        let (_open, timeout) = self
            .changed
            .wait_timeout_while(open, TIMEOUT, |open| !*open)
            .unwrap();
        assert!(!timeout.timed_out(), "the gate never opened");
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

fn dispatcher(max_workers: usize) -> LinuxDispatcher {
    let (main_sender, _main_receiver) = PriorityQueueCalloopReceiver::new();
    LinuxDispatcher::with_max_workers(main_sender, max_workers)
}

fn dispatch(dispatcher: &LinuxDispatcher, work: impl FnOnce() + Send + 'static) {
    let (runnable, task) = runnable(async move { work() });
    task.detach();
    dispatcher.dispatch(runnable, Priority::Medium);
}

fn live(dispatcher: &LinuxDispatcher) -> usize {
    dispatcher.workers.counts.live.load(Ordering::SeqCst)
}

/// Waits until workers have counted out every runnable, which they do just after running it.
fn wait_until_idle(dispatcher: &LinuxDispatcher) {
    let deadline = std::time::Instant::now() + TIMEOUT;
    while dispatcher.workers.counts.outstanding.load(Ordering::SeqCst) != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "runnables never ended"
        );
        thread::yield_now();
    }
}

fn shut_down(dispatcher: LinuxDispatcher) {
    let LinuxDispatcher {
        main_sender,
        timer_sender,
        background_sender,
        workers,
        _timer_thread: timer_thread,
        ..
    } = dispatcher;
    drop((main_sender, timer_sender, background_sender));
    let counts = workers.counts.clone();
    join_all(workers, timer_thread);
    assert_eq!(counts.live.load(Ordering::SeqCst), 0);
    assert_eq!(counts.outstanding.load(Ordering::SeqCst), 0);
}

#[test]
fn an_idle_dispatcher_runs_the_minimum_and_serial_work_never_grows_it() {
    let dispatcher = dispatcher(12);
    assert_eq!(live(&dispatcher), MIN_THREADS);
    for _ in 0..50 {
        let (sender, receiver) = mpsc::channel();
        dispatch(&dispatcher, move || sender.send(()).unwrap());
        receiver.recv_timeout(TIMEOUT).unwrap();
        wait_until_idle(&dispatcher);
    }
    assert_eq!(live(&dispatcher), MIN_THREADS);
    shut_down(dispatcher);
}

#[test]
fn a_blocked_burst_grows_to_the_cap_and_no_further() {
    const CAP: usize = 6;
    const BURST: usize = 40;
    let dispatcher = dispatcher(CAP);
    let gate = Arc::new(Gate::default());
    let (started_sender, started) = mpsc::channel();
    for dispatched in 1..=BURST {
        let gate = gate.clone();
        let started = started_sender.clone();
        dispatch(&dispatcher, move || {
            started
                .send(thread::current().name().unwrap().to_owned())
                .unwrap();
            gate.wait();
        });
        // Each dispatch leaves a worker for every unfinished runnable, before it returns.
        assert_eq!(live(&dispatcher), dispatched.clamp(MIN_THREADS, CAP));
    }

    let names: HashSet<String> = (0..CAP)
        .map(|_| started.recv_timeout(TIMEOUT).unwrap())
        .collect();
    let expected: HashSet<String> = (0..CAP).map(|index| format!("Worker-{index}")).collect();
    assert_eq!(names, expected);
    assert!(
        started.recv_timeout(Duration::from_millis(50)).is_err(),
        "more runnables ran at once than the cap allows"
    );

    gate.open();
    for _ in CAP..BURST {
        started.recv_timeout(TIMEOUT).unwrap();
    }
    wait_until_idle(&dispatcher);
    assert_eq!(
        live(&dispatcher),
        CAP,
        "workers are kept for the next burst"
    );
    shut_down(dispatcher);
}

#[test]
fn concurrent_dispatches_never_pass_the_cap() {
    const CAP: usize = 5;
    let dispatcher = dispatcher(CAP);
    let gate = Arc::new(Gate::default());
    let start = Barrier::new(8);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                start.wait();
                for _ in 0..25 {
                    let gate = gate.clone();
                    dispatch(&dispatcher, move || gate.wait());
                }
            });
        }
    });
    assert_eq!(live(&dispatcher), CAP);
    gate.open();
    wait_until_idle(&dispatcher);
    let deadline = std::time::Instant::now() + TIMEOUT;
    while dispatcher.workers.threads.lock().unwrap().len() < CAP {
        assert!(
            std::time::Instant::now() < deadline,
            "workers never spawned"
        );
        thread::yield_now();
    }
    assert_eq!(dispatcher.workers.threads.lock().unwrap().len(), CAP);
    shut_down(dispatcher);
}

#[test]
fn tasks_that_block_on_nested_tasks_make_progress() {
    const DEPTH: usize = 7;

    fn nest(executor: BackgroundExecutor, depth: usize) -> usize {
        if depth == 0 {
            return 0;
        }
        let nested = executor.spawn({
            let executor = executor.clone();
            async move { nest(executor, depth - 1) }
        });
        // Holds this worker until the nested task ends on another one.
        1 + futures::executor::block_on(nested)
    }

    // The outermost task and each nested one hold a worker at once, so this needs every one.
    let dispatcher = Arc::new(dispatcher(DEPTH + 1));
    let executor = gpui::ForegroundExecutor::new(dispatcher.clone()).background_executor();
    let (sender, receiver) = mpsc::channel();
    executor
        .spawn({
            let executor = executor.clone();
            async move { sender.send(nest(executor, DEPTH)).unwrap() }
        })
        .detach();
    assert_eq!(receiver.recv_timeout(TIMEOUT).unwrap(), DEPTH);
    assert!(live(&dispatcher) <= DEPTH + 1);
}

#[test]
fn queued_work_finishes_after_the_dispatcher_is_dropped() {
    let dispatcher = dispatcher(3);
    let gate = Arc::new(Gate::default());
    let (sender, receiver) = mpsc::channel();
    for index in 0..10 {
        let gate = gate.clone();
        let sender = sender.clone();
        dispatch(&dispatcher, move || {
            gate.wait();
            sender.send(index).unwrap();
        });
    }
    drop(sender);
    let counts = dispatcher.workers.counts.clone();
    gate.open();
    shut_down(dispatcher);
    let mut finished: Vec<i32> = receiver.iter().collect();
    finished.sort_unstable();
    assert_eq!(finished, (0..10).collect::<Vec<_>>());
    assert_eq!(counts.live.load(Ordering::SeqCst), 0);
}

#[test]
fn the_cap_is_never_below_the_minimum() {
    let dispatcher = dispatcher(1);
    let gate = Arc::new(Gate::default());
    for _ in 0..5 {
        let gate = gate.clone();
        dispatch(&dispatcher, move || gate.wait());
    }
    assert_eq!(live(&dispatcher), MIN_THREADS);
    gate.open();
    shut_down(dispatcher);
}

#[cfg(target_os = "linux")]
#[test]
fn lazy_workers_do_not_inherit_caller_cpu_affinity() {
    fn current_cpus() -> Vec<usize> {
        let mut set = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        assert_eq!(
            unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) },
            0
        );
        (0..libc::CPU_SETSIZE as usize)
            .filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &set) })
            .collect()
    }

    let parent_cpus = current_cpus();
    if parent_cpus.len() < 2 {
        return;
    }
    let dispatcher = Arc::new(dispatcher(MIN_THREADS + 1));
    let gate = Arc::new(Gate::default());
    let (started_tx, started_rx) = mpsc::channel();
    for _ in 0..MIN_THREADS {
        let gate = gate.clone();
        let tx = started_tx.clone();
        dispatch(&dispatcher, move || {
            tx.send(current_cpus()).unwrap();
            gate.wait();
        });
    }
    for _ in 0..MIN_THREADS {
        started_rx.recv_timeout(TIMEOUT).unwrap();
    }
    // Pin a caller thread to a single CPU, then dispatch one more runnable to trigger lazy growth.
    let pinned_cpu = parent_cpus[0];
    let dispatcher_for_caller = dispatcher.clone();
    let gate_for_caller = gate.clone();
    let tx_for_caller = started_tx;
    thread::spawn(move || {
        let mut set = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        unsafe { libc::CPU_ZERO(&mut set) };
        unsafe { libc::CPU_SET(pinned_cpu, &mut set) };
        assert_eq!(
            unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) },
            0
        );
        assert_eq!(current_cpus(), vec![pinned_cpu]);
        dispatch(&dispatcher_for_caller, move || {
            tx_for_caller.send(current_cpus()).unwrap();
            gate_for_caller.wait();
        });
    })
    .join()
    .unwrap();
    let worker_cpus = started_rx.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(
        worker_cpus, parent_cpus,
        "lazy worker must inherit startup affinity, not the pinned caller's"
    );
    gate.open();
    wait_until_idle(&dispatcher);
    let dispatcher = Arc::try_unwrap(dispatcher).ok().expect("sole owner");
    shut_down(dispatcher);
}
