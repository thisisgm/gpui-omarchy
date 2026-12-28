//! Notices when the system, or the app's own cgroup, runs low on memory.
//!
//! The kernel's pressure stall information (PSI) tells how long tasks waited for memory. A thread
//! registers a trigger on it and sleeps until the kernel wakes it, so an idle system costs nothing.
//! It falls back to a look every 10 seconds where the kernel doesn't offer that:
//!
//! 1. A trigger on `/proc/pressure/memory`. Linux 6.4 and later allow one without privileges.
//! 2. The averages in the same file.
//! 3. `MemAvailable` in `/proc/meminfo`, for a kernel without PSI.
//!
//! A cgroup v2 with a memory limit can run low while the system doesn't, so its own files are
//! watched the same way. Files that are missing, unreadable or malformed count as no pressure, except
//! that a cgroup near its limit counts as low if nothing tells whether it stalls.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    os::{
        fd::{AsFd as _, AsRawFd as _, BorrowedFd},
        unix::{fs::OpenOptionsExt as _, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// Wakes the thread once some task has waited for memory for 200 ms within 2 s, systemd's default
/// for `MemoryPressureThresholdSec`. Without privileges, the window must be a multiple of 2 s. The
/// kernel overwrites the last byte, so there has to be one to spare.
const STALL_TRIGGER: &[u8] = b"some 200000 2000000\0";

/// The same share of time as [`STALL_TRIGGER`], in the averages over 10 s.
const SOME_STALLED_PERCENT: f32 = 10.;
/// All tasks waiting at once is worse, so less of it is enough.
const FULL_STALLED_PERCENT: f32 = 5.;

const LOW_AVAILABLE_PERCENT: u64 = 5;
const HIGH_CGROUP_USE_PERCENT: u64 = 90;

/// How often the thread wakes.
#[derive(Clone, Copy)]
struct Intervals {
    /// Between two looks at files that have no trigger.
    sample: Duration,
    /// From one warning to the next while memory stays low.
    repeat: Duration,
}

const INTERVALS: Intervals = Intervals {
    sample: Duration::from_secs(10),
    repeat: Duration::from_secs(10),
};

/// Watches from its own thread until it is dropped.
pub(crate) struct MemoryPressureMonitor {
    /// Closing it stops the thread.
    _stop: UnixStream,
}

impl MemoryPressureMonitor {
    /// Calls `warn` from the thread each time memory is low. The thread ends once that returns
    /// false.
    pub(crate) fn start(warn: impl FnMut() -> bool + Send + 'static) -> io::Result<Self> {
        Self::start_at(Path::new("/"), INTERVALS, warn)
    }

    fn start_at(
        root: &Path,
        intervals: Intervals,
        warn: impl FnMut() -> bool + Send + 'static,
    ) -> io::Result<Self> {
        let root = root.to_owned();
        let (stop, stopped) = UnixStream::pair()?;
        std::thread::Builder::new()
            .name("memory-pressure".into())
            .spawn(move || {
                let sources = Sources::find(&root);
                let triggers = sources.arm_triggers();
                watch(sources, triggers, intervals, &stopped, warn);
            })?;
        Ok(Self { _stop: stop })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Wake {
    Stopped,
    Stalled,
    TimedOut,
}

/// What `poll` reports about a trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerEvent {
    Quiet,
    Stalled,
    Gone,
}

impl TriggerEvent {
    fn from_revents(revents: libc::c_short) -> Self {
        // Once its cgroup is removed, a trigger reports an event and an error at the same time, and
        // never stops. So errors go first.
        if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            Self::Gone
        } else if revents & libc::POLLPRI != 0 {
            Self::Stalled
        } else {
            Self::Quiet
        }
    }
}

fn watch(
    mut sources: Sources,
    mut triggers: Vec<File>,
    intervals: Intervals,
    stopped: &UnixStream,
    mut warn: impl FnMut() -> bool,
) {
    loop {
        sources.forget_removed_cgroup();
        let timeout = (triggers.len() < sources.wanted_triggers()).then_some(intervals.sample);
        let low = match wait(stopped, &mut triggers, timeout) {
            Ok(Wake::Stopped) => return,
            Ok(Wake::Stalled) => true,
            Ok(Wake::TimedOut) => sources.are_low(),
            Err(error) => {
                log::debug!("memory pressure is no longer watched: {error}");
                return;
            }
        };
        if !low {
            continue;
        }
        if !warn() {
            return;
        }
        if !matches!(
            wait(stopped, &mut Vec::new(), Some(intervals.repeat)),
            Ok(Wake::TimedOut)
        ) {
            return;
        }
        // Forgets stalls from before the pause, which that warning already covered.
        if matches!(
            wait(stopped, &mut triggers, Some(Duration::ZERO)),
            Ok(Wake::Stopped)
        ) {
            return;
        }
    }
}

/// Sleeps until the monitor is dropped, a trigger fires or `timeout` passes. Reading a trigger's
/// event resets it. A trigger that is gone is removed from `triggers`, and ends the wait as if it
/// had timed out, so that what it watched is sampled instead.
fn wait(
    stopped: &UnixStream,
    triggers: &mut Vec<File>,
    timeout: Option<Duration>,
) -> io::Result<Wake> {
    let poll_fd = |fd: BorrowedFd, events| libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    };
    let mut fds = vec![poll_fd(stopped.as_fd(), libc::POLLIN)];
    fds.extend(
        triggers
            .iter()
            .map(|trigger| poll_fd(trigger.as_fd(), libc::POLLPRI)),
    );
    let timeout = timeout.map_or(-1, |timeout| {
        libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX)
    });
    loop {
        // SAFETY: `fds` holds as many entries as it says, and their files outlive the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if fds[0].revents != 0 {
            return Ok(Wake::Stopped);
        }
        let events = fds[1..]
            .iter()
            .map(|fd| TriggerEvent::from_revents(fd.revents));
        let is_stalled = events.clone().any(|event| event == TriggerEvent::Stalled);
        let mut is_gone = events.map(|event| event == TriggerEvent::Gone);
        triggers.retain(|_| !is_gone.next().unwrap_or_default());
        return Ok(if is_stalled {
            Wake::Stalled
        } else {
            Wake::TimedOut
        });
    }
}

/// The files that tell how much memory is left.
struct Sources {
    pressure: PathBuf,
    meminfo: PathBuf,
    /// The app's own cgroup, if it has a memory limit.
    limited_cgroup: Option<PathBuf>,
}

impl Sources {
    fn find(root: &Path) -> Self {
        let limited_cgroup = read(&root.join("proc/self/cgroup"))
            .and_then(|text| {
                parse_cgroup_path(&text).map(|path| root.join("sys/fs/cgroup").join(path))
            })
            .filter(|cgroup| read_cgroup_limit(cgroup).is_some());
        Self {
            pressure: root.join("proc/pressure/memory"),
            meminfo: root.join("proc/meminfo"),
            limited_cgroup,
        }
    }

    /// Once the app has moved to another cgroup, its first one may be removed. Then there is nothing
    /// left to sample.
    fn forget_removed_cgroup(&mut self) {
        self.limited_cgroup.take_if(|cgroup| !cgroup.exists());
    }

    fn pressure_files(&self) -> impl Iterator<Item = PathBuf> {
        let cgroup = self.limited_cgroup.as_ref();
        [
            Some(self.pressure.clone()),
            cgroup.map(|cgroup| cgroup.join("memory.pressure")),
        ]
        .into_iter()
        .flatten()
    }

    /// With this many triggers, nothing has to be sampled.
    fn wanted_triggers(&self) -> usize {
        self.pressure_files().count()
    }

    fn arm_triggers(&self) -> Vec<File> {
        self.pressure_files()
            .filter_map(|path| {
                arm_trigger(&path)
                    .inspect_err(|error| {
                        log::debug!("{} is sampled instead: {error}", path.display());
                    })
                    .ok()
            })
            .collect()
    }

    fn are_low(&self) -> bool {
        let system_is_low = match read(&self.pressure).and_then(|text| Stalls::parse(&text)) {
            Some(stalls) => stalls.are_high(),
            None => read(&self.meminfo)
                .and_then(|text| parse_meminfo(&text))
                .is_some_and(|(available, total)| {
                    available.saturating_mul(100) <= total.saturating_mul(LOW_AVAILABLE_PERCENT)
                }),
        };
        system_is_low || self.limited_cgroup.as_deref().is_some_and(cgroup_is_low)
    }
}

fn arm_trigger(path: &Path) -> io::Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let written = file.write(STALL_TRIGGER)?;
    if written == STALL_TRIGGER.len() {
        Ok(file)
    } else {
        Err(io::ErrorKind::WriteZero.into())
    }
}

/// A cgroup near its limit is often just full of cached files, which the kernel drops first. So it
/// also has to stall, unless the kernel can't tell.
fn cgroup_is_low(cgroup: &Path) -> bool {
    let used =
        read(&cgroup.join("memory.current")).and_then(|text| text.trim().parse::<u64>().ok());
    let is_near_limit = used
        .zip(read_cgroup_limit(cgroup))
        .is_some_and(|(used, limit)| {
            used.saturating_mul(100) >= limit.saturating_mul(HIGH_CGROUP_USE_PERCENT)
        });
    is_near_limit
        && read(&cgroup.join("memory.pressure"))
            .and_then(|text| Stalls::parse(&text))
            .is_none_or(Stalls::are_high)
}

/// The lower one of the limit where the kernel slows the cgroup down and the one where it kills.
fn read_cgroup_limit(cgroup: &Path) -> Option<u64> {
    ["memory.high", "memory.max"]
        .into_iter()
        .filter_map(|name| parse_cgroup_limit(&read(&cgroup.join(name))?))
        .min()
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// The share of the last 10 s that tasks waited for memory, in percent.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stalls {
    /// At least one task waited.
    some: f32,
    /// Every task waited.
    full: f32,
}

impl Stalls {
    /// Parses lines such as `some avg10=0.12 avg60=0.03 avg300=0.00 total=1234`.
    fn parse(text: &str) -> Option<Self> {
        let average = |kind: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(kind)?.strip_prefix(' '))?
                .split_whitespace()
                .find_map(|field| field.strip_prefix("avg10="))?
                .parse::<f32>()
                .ok()
        };
        Some(Self {
            some: average("some")?,
            full: average("full").unwrap_or_default(),
        })
    }

    fn are_high(self) -> bool {
        self.some >= SOME_STALLED_PERCENT || self.full >= FULL_STALLED_PERCENT
    }
}

/// Returns `MemAvailable` and `MemTotal` in KiB.
fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    Some((field("MemAvailable")?, field("MemTotal")?)).filter(|(_, total)| *total > 0)
}

/// Returns `None` for `max`, which means no limit, and for anything that isn't a number.
fn parse_cgroup_limit(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

/// Finds the cgroup v2 path in `/proc/self/cgroup`, relative to where the hierarchy is mounted.
fn parse_cgroup_path(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.strip_prefix("0::/"))
        // The cgroup is outside of what this process can see.
        .filter(|path| !path.split('/').any(|part| part == ".."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    const CALM: &str = "some avg10=0.00 avg60=1.50 avg300=0.20 total=677255562\n\
                        full avg10=0.00 avg60=1.00 avg300=0.10 total=660391448\n";
    const STALLED: &str = "some avg10=12.50 avg60=1.50 avg300=0.20 total=677255562\n\
                           full avg10=1.25 avg60=1.00 avg300=0.10 total=660391448\n";
    const FAST: Intervals = Intervals {
        sample: Duration::from_millis(1),
        repeat: Duration::from_millis(1),
    };
    const DEADLINE: Duration = Duration::from_secs(30);

    /// A file system root of its own for one test, removed again afterwards.
    struct Root(PathBuf);

    impl Root {
        fn new(files: &[(&str, &str)]) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "gpui-memory-pressure-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let root = Self(std::env::temp_dir().join(name));
            fs::create_dir(&root.0).expect("the root is new");
            for (path, text) in files {
                root.write(path, text);
            }
            root
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().expect("a file is in a directory"))
                .expect("the directory can be created");
            // Replaced at once, so the watching thread never reads half a file.
            let new = path.with_extension("new");
            fs::write(&new, text).expect("the file can be written");
            fs::rename(new, path).expect("the file can be replaced");
        }

        fn sources(&self) -> Sources {
            Sources::find(&self.0)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn stalls_are_parsed_and_compared() {
        let calm = Stalls::parse(CALM).expect("the kernel's format");
        assert!(!calm.are_high());
        let stalled = Stalls::parse(STALLED).expect("the kernel's format");
        assert_eq!((stalled.some, stalled.full), (12.5, 1.25));
        assert!(stalled.are_high());

        let stalls = |some, full| Stalls { some, full };
        assert!(!stalls(9.99, 4.99).are_high());
        assert!(stalls(10., 0.).are_high());
        assert!(stalls(5., 5.).are_high());
        assert_eq!(
            Stalls::parse("some avg10=3.00 avg60=0.00 avg300=0.00 total=1"),
            Some(stalls(3., 0.)),
            "a missing full line counts as none"
        );
        for malformed in [
            "",
            "some",
            "some avg60=1.00",
            "some avg10=",
            "some avg10=lots",
            "something avg10=90.00",
            "full avg10=90.00",
        ] {
            assert_eq!(Stalls::parse(malformed), None, "{malformed:?}");
        }
    }

    #[test]
    fn meminfo_is_parsed() {
        let text = "MemTotal:       32768000 kB\nMemFree:  1 kB\nMemAvailable:    1638400 kB\n";
        assert_eq!(parse_meminfo(text), Some((1_638_400, 32_768_000)));
        for malformed in [
            "",
            "MemTotal: 100 kB",
            "MemAvailable: 100 kB",
            "MemTotal: 0 kB\nMemAvailable: 0 kB",
            "MemTotal: many kB\nMemAvailable: 1 kB",
            "MemTotal:\nMemAvailable:",
        ] {
            assert_eq!(parse_meminfo(malformed), None, "{malformed:?}");
        }
    }

    #[test]
    fn cgroup_files_are_parsed() {
        assert_eq!(parse_cgroup_limit("1073741824\n"), Some(1 << 30));
        for unlimited in ["max\n", "", "-1", "1G"] {
            assert_eq!(parse_cgroup_limit(unlimited), None, "{unlimited:?}");
        }

        assert_eq!(
            parse_cgroup_path("0::/user.slice/app.scope\n"),
            Some("user.slice/app.scope")
        );
        assert_eq!(parse_cgroup_path("0::/\n"), Some(""), "a container's root");
        assert_eq!(
            parse_cgroup_path("12:memory:/v1\n0::/v2\n"),
            Some("v2"),
            "a hybrid hierarchy"
        );
        for unusable in ["", "12:memory:/v1\n", "0::/../other", "0::"] {
            assert_eq!(parse_cgroup_path(unusable), None, "{unusable:?}");
        }
    }

    #[test]
    fn the_system_is_low_when_tasks_stall_or_little_is_available() {
        let meminfo = |available: u32| format!("MemTotal: 1000 kB\nMemAvailable: {available} kB\n");
        // PSI decides while there is any.
        let root = Root::new(&[
            ("proc/pressure/memory", CALM),
            ("proc/meminfo", &meminfo(1)),
        ]);
        assert!(!root.sources().are_low());
        root.write("proc/pressure/memory", STALLED);
        assert!(root.sources().are_low());

        root.write("proc/pressure/memory", "not what we expect");
        assert!(root.sources().are_low());
        root.write("proc/meminfo", &meminfo(50));
        assert!(root.sources().are_low());
        root.write("proc/meminfo", &meminfo(51));
        assert!(!root.sources().are_low());
    }

    #[test]
    fn files_that_cannot_be_read_count_as_no_pressure() {
        assert!(!Root::new(&[]).sources().are_low());

        // Reading a directory fails for every user, unlike a file without permissions.
        let root = Root::new(&[
            ("proc/pressure/memory/file", STALLED),
            ("proc/meminfo/file", ""),
            ("proc/self/cgroup/file", ""),
        ]);
        let sources = root.sources();
        assert!(!sources.are_low());
        assert!(sources.limited_cgroup.is_none());
        assert!(sources.arm_triggers().is_empty());

        use std::os::unix::fs::PermissionsExt as _;
        let root = Root::new(&[("proc/pressure/memory", CALM), ("proc/meminfo", "")]);
        for file in ["proc/pressure/memory", "proc/meminfo"] {
            fs::set_permissions(root.0.join(file), fs::Permissions::from_mode(0o0))
                .expect("the file is ours");
        }
        assert!(!root.sources().are_low());
    }

    #[test]
    fn a_limited_cgroup_is_low_when_it_is_nearly_full_and_stalls() {
        let root = Root::new(&[
            ("proc/pressure/memory", CALM),
            ("proc/self/cgroup", "0::/app.scope\n"),
            ("sys/fs/cgroup/app.scope/memory.current", "900\n"),
            ("sys/fs/cgroup/app.scope/memory.high", "max\n"),
            ("sys/fs/cgroup/app.scope/memory.max", "max\n"),
        ]);
        assert!(root.sources().limited_cgroup.is_none());
        assert_eq!(root.sources().wanted_triggers(), 1);

        root.write("sys/fs/cgroup/app.scope/memory.max", "1000\n");
        assert_eq!(root.sources().wanted_triggers(), 2);
        assert!(root.sources().are_low(), "nothing tells whether it stalls");
        root.write("sys/fs/cgroup/app.scope/memory.pressure", CALM);
        assert!(!root.sources().are_low(), "it may only hold cached files");
        root.write("sys/fs/cgroup/app.scope/memory.pressure", STALLED);
        assert!(root.sources().are_low());

        root.write("sys/fs/cgroup/app.scope/memory.current", "899\n");
        assert!(!root.sources().are_low());
        root.write("sys/fs/cgroup/app.scope/memory.high", "990\n");
        assert!(root.sources().are_low(), "the lower limit counts");
        root.write("sys/fs/cgroup/app.scope/memory.current", "a lot\n");
        assert!(!root.sources().are_low());
    }

    #[test]
    fn a_monitor_warns_again_and_again_while_memory_stays_low() {
        let low = "MemTotal: 1000 kB\nMemAvailable: 10 kB\n";
        let root = Root::new(&[("proc/meminfo", "MemTotal: 1000 kB\nMemAvailable: 900 kB\n")]);
        let (warnings, received) = mpsc::channel();
        let monitor =
            MemoryPressureMonitor::start_at(&root.0, FAST, move || warnings.send(()).is_ok())
                .expect("the thread starts");
        assert_eq!(
            received.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        root.write("proc/meminfo", low);
        for _ in 0..3 {
            assert_eq!(received.recv_timeout(DEADLINE), Ok(()));
        }
        drop(monitor);
        // The thread owned the sender, so this ends only once the thread did.
        while received.recv_timeout(DEADLINE).is_ok() {}
        assert_eq!(
            received.recv_timeout(DEADLINE),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    /// A file that `poll` reports as the kernel reports a trigger whose cgroup is gone: one of sysfs
    /// that was never read has an event and an error, over and over.
    fn gone_trigger() -> File {
        let file = File::open("/sys/devices/system/cpu/online").expect("sysfs is mounted");
        let mut fd = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        };
        // SAFETY: `fd` is one entry, and its file outlives the call.
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 1);
        assert_eq!(fd.revents, libc::POLLPRI | libc::POLLERR);
        file
    }

    #[test]
    fn a_trigger_that_is_gone_is_no_stall() {
        assert_eq!(libc::POLLPRI | libc::POLLERR, 0xa);
        for gone in [0xa, libc::POLLERR, libc::POLLHUP, libc::POLLNVAL] {
            assert_eq!(TriggerEvent::from_revents(gone), TriggerEvent::Gone);
        }
        assert_eq!(
            TriggerEvent::from_revents(libc::POLLPRI),
            TriggerEvent::Stalled
        );
        assert_eq!(TriggerEvent::from_revents(0), TriggerEvent::Quiet);
    }

    #[test]
    fn only_the_trigger_that_is_gone_is_dropped() {
        let (_stop, stopped) = UnixStream::pair().expect("a socket pair");
        let (_peer, quiet) = UnixStream::pair().expect("a socket pair");
        let quiet = File::from(std::os::fd::OwnedFd::from(quiet));
        let quiet_fd = quiet.as_raw_fd();
        let mut triggers = vec![gone_trigger(), quiet, gone_trigger()];
        for _ in 0..2 {
            let wake = wait(&stopped, &mut triggers, Some(Duration::ZERO)).ok();
            assert_eq!(wake, Some(Wake::TimedOut));
            let left: Vec<_> = triggers.iter().map(|trigger| trigger.as_raw_fd()).collect();
            assert_eq!(left, [quiet_fd]);
        }
    }

    #[test]
    fn a_monitor_whose_cgroup_is_removed_warns_only_when_memory_is_low() {
        let root = Root::new(&[
            ("proc/pressure/memory", CALM),
            ("proc/self/cgroup", "0::/app.scope\n"),
            ("sys/fs/cgroup/app.scope/memory.max", "1000\n"),
        ]);
        let mut sources = root.sources();
        assert_eq!(sources.wanted_triggers(), 2);
        fs::remove_dir_all(root.0.join("sys/fs/cgroup/app.scope")).expect("the cgroup is ours");
        sources.forget_removed_cgroup();
        assert_eq!(sources.wanted_triggers(), 1, "there is nothing to sample");

        let (stop, stopped) = UnixStream::pair().expect("a socket pair");
        let (warnings, received) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            watch(sources, vec![gone_trigger()], FAST, &stopped, move || {
                warnings.send(()).is_ok()
            });
        });
        assert_eq!(
            received.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        root.write("proc/pressure/memory", STALLED);
        assert_eq!(received.recv_timeout(DEADLINE), Ok(()));
        drop(stop);
        thread.join().expect("the monitor never panics");
    }

    #[test]
    fn a_monitor_of_this_system_stops_while_it_waits_for_the_kernel() {
        let (alive, ended) = mpsc::channel::<()>();
        let monitor = MemoryPressureMonitor::start(move || {
            let _ = &alive;
            true
        })
        .expect("the thread starts");
        drop(monitor);
        assert_eq!(
            ended.recv_timeout(DEADLINE),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_trigger_of_this_system_is_quiet_until_tasks_stall() {
        let sources = Sources::find(Path::new("/"));
        let mut triggers = sources.arm_triggers();
        let (_stop, stopped) = UnixStream::pair().expect("a socket pair");
        let wake = wait(&stopped, &mut triggers, Some(Duration::ZERO)).expect("the triggers work");
        println!(
            "armed {} of {} triggers: {wake:?}",
            triggers.len(),
            sources.wanted_triggers()
        );
        assert_ne!(wake, Wake::Stopped);
    }
}
