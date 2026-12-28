//! The thread against a notification server on a bus of its own.

use super::super::{
    NotificationSource, SystemNotificationState,
    worker::{Limits, Worker},
};
use super::*;
use crate::linux::test_bus::TestBus;
use ashpd::zbus::{object_server::SignalEmitter, zvariant::OwnedValue};
use futures::channel::mpsc;
use gpui::{SystemNotification, SystemNotificationAction, SystemNotificationResponse};
use parking_lot::Mutex;
use std::{
    io::{self, Read as _},
    mem,
    os::{
        fd::AsRawFd,
        unix::{
            fs::DirBuilderExt as _,
            net::{UnixListener, UnixStream},
        },
    },
    path::PathBuf,
    sync::{Arc, mpsc as std_mpsc},
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq)]
enum Call {
    Notify {
        app_name: String,
        replaces: u32,
        text: [String; 2],
        actions: Vec<String>,
        /// Sorted by name.
        hints: Vec<(String, String)>,
        expires_in: i32,
    },
    Close(u32),
}

struct MockDaemon {
    calls: std_mpsc::Sender<Call>,
    last_id: u32,
}

#[ashpd::zbus::interface(name = "org.freedesktop.Notifications", crate = "ashpd::zbus")]
impl MockDaemon {
    #[expect(clippy::too_many_arguments, reason = "the protocol has this many")]
    fn notify(
        &mut self,
        app_name: String,
        replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let mut hints = hints
            .into_iter()
            .map(|(name, value)| (name, String::try_from(value).unwrap_or_default()))
            .collect::<Vec<_>>();
        hints.sort();
        self.calls
            .send(Call::Notify {
                app_name,
                replaces: replaces_id,
                text: [summary, body],
                actions,
                hints,
                expires_in: expire_timeout,
            })
            .ok();
        if replaces_id != 0 {
            return replaces_id;
        }
        self.last_id += 1;
        self.last_id
    }

    async fn close_notification(
        &mut self,
        id: u32,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.calls.send(Call::Close(id)).ok();
        Ok(Self::notification_closed(&emitter, id, 3).await?)
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(emitter: &SignalEmitter<'_>, id: u32, key: &str) -> zbus::Result<()>;
}

/// A server, and what it is asked to do.
struct Daemon {
    connection: Connection,
    calls: std_mpsc::Receiver<Call>,
}

impl Daemon {
    fn start(address: &str) -> anyhow::Result<Self> {
        let (sender, calls) = std_mpsc::channel();
        let daemon = MockDaemon {
            calls: sender,
            last_id: 0,
        };
        let connection = zbus::block_on(
            connection::Builder::address(address)?
                .name(SERVICE)?
                .serve_at(PATH, daemon)?
                .build(),
        )?;
        Ok(Self { connection, calls })
    }

    fn next_call(&self) -> anyhow::Result<Call> {
        Ok(self.calls.recv_timeout(PATIENCE)?)
    }

    /// The number of the notification that the next call replaces.
    fn next_replaced(&self) -> anyhow::Result<u32> {
        match self.next_call()? {
            Call::Notify { replaces, .. } => Ok(replaces),
            call => anyhow::bail!("{call:?}"),
        }
    }

    fn emitter(&self) -> anyhow::Result<SignalEmitter<'_>> {
        Ok(SignalEmitter::new(&self.connection, PATH)?)
    }
}

type Responses = mpsc::UnboundedReceiver<SystemNotificationResponse>;

fn worker(address: &str) -> anyhow::Result<(Worker, Responses, std_mpsc::Receiver<()>)> {
    worker_with_limits(address, Limits::default())
}

fn worker_with_limits(
    address: &str,
    limits: Limits,
) -> anyhow::Result<(Worker, Responses, std_mpsc::Receiver<()>)> {
    let (sender, responses) = mpsc::unbounded();
    let (alive, ended) = std_mpsc::channel::<()>();
    let address = address.to_string();
    let connect = async move || {
        let _alive = &alive;
        DbusServer::connect(Some(&address)).await
    };
    Ok((Worker::start(connect, limits, sender)?, responses, ended))
}

/// Where a test holds a call back: the thread has decided on it, and the bus hasn't got it.
#[derive(Clone, Default)]
struct Gate(Arc<Mutex<Option<(std_mpsc::Sender<()>, std_mpsc::Receiver<()>)>>>);

impl Gate {
    /// Holds the next call back. The receiver tells when it is there, and the sender lets it go.
    fn close(&self) -> (std_mpsc::Receiver<()>, std_mpsc::Sender<()>) {
        let (arrived, arrival) = std_mpsc::channel();
        let (go, going) = std_mpsc::channel();
        *self.0.lock() = Some((arrived, going));
        (arrival, go)
    }

    fn pass(&self) {
        let held = self.0.lock().take();
        if let Some((arrived, going)) = held {
            arrived.send(()).ok();
            going.recv_timeout(PATIENCE).ok();
        }
    }
}

struct GatedServer {
    server: DbusServer,
    gate: Gate,
}

impl NotificationServer for GatedServer {
    async fn notify(
        &mut self,
        generation: u64,
        replaces: Option<&ServerId>,
        request: &Request,
    ) -> anyhow::Result<Option<Shown>> {
        self.gate.pass();
        self.server.notify(generation, replaces, request).await
    }

    async fn close(&mut self, id: &ServerId) -> anyhow::Result<()> {
        self.gate.pass();
        self.server.close(id).await
    }

    async fn next_event(&mut self) -> Option<ServerEvent> {
        self.server.next_event().await
    }

    fn is_connected(&self) -> bool {
        self.server.is_connected()
    }
}

fn gated_worker(address: &str) -> anyhow::Result<(Worker, Responses, Gate)> {
    let (sender, responses) = mpsc::unbounded();
    let gate = Gate::default();
    let (address, held) = (address.to_string(), gate.clone());
    let connect = async move || {
        Ok(GatedServer {
            server: DbusServer::connect(Some(&address)).await?,
            gate: held.clone(),
        })
    };
    // The time at the gate counts.
    let limits = Limits {
        command: 2 * PATIENCE,
        ..Limits::default()
    };
    Ok((Worker::start(connect, limits, sender)?, responses, gate))
}

fn request(tag: &str) -> Request {
    Request {
        app_name: "Example".to_string(),
        desktop_entry: Some("dev.example.App".to_string()),
        activation_token: None,
        notification: SystemNotification {
            tag: tag.to_string().into(),
            title: "Title".into(),
            body: "Body".into(),
            actions: Vec::new(),
        },
    }
}

fn wait_for_end(ended: &std_mpsc::Receiver<()>) {
    let ended = ended.recv_timeout(PATIENCE);
    assert_eq!(ended, Err(std_mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn a_notification_is_shown_replaced_answered_and_dismissed() -> anyhow::Result<()> {
    let (_bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let (mut worker, mut responses, ended) = worker(&address)?;

    let mut first = request("tag");
    first.activation_token = Some("token".to_string());
    first.notification.actions = vec![SystemNotificationAction {
        id: "default".into(),
        label: "Reply".into(),
    }];
    worker.show(first);
    let strings = |strings: &[&str]| strings.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let hint = |name: &str, value: &str| (name.to_string(), value.to_string());
    let entry = hint("desktop-entry", "dev.example.App");
    let notify = |replaces: u32, actions: &[&str], hints: Vec<(String, String)>| Call::Notify {
        app_name: "Example".to_string(),
        replaces,
        text: ["Title".to_string(), "Body".to_string()],
        actions: strings(actions),
        hints,
        expires_in: -1,
    };
    assert_eq!(
        daemon.next_call()?,
        notify(
            0,
            &["default", "default", "gpui-action-1-0", "Reply"],
            vec![hint("activation-token", "token"), entry.clone()],
        )
    );

    // The signal is sent after the reply, so the thread knows the number by then.
    let mut answer = |id: u32, key: &str| -> anyhow::Result<_> {
        zbus::block_on(MockDaemon::action_invoked(&daemon.emitter()?, id, key))?;
        let response = zbus::block_on(responses.next()).context("the thread is gone")?;
        Ok((response.tag.to_string(), response.action_id))
    };
    zbus::block_on(MockDaemon::action_invoked(
        &daemon.emitter()?,
        55,
        "default",
    ))?;
    let tag = "tag".to_string();
    assert_eq!(
        answer(1, "gpui-action-1-0")?,
        (tag.clone(), Some("default".into()))
    );
    assert_eq!(answer(1, "default")?, (tag, None));

    worker.show(request("tag"));
    let default_action = ["default", "default"];
    assert_eq!(daemon.next_call()?, notify(1, &default_action, vec![entry]));
    worker.dismiss("tag".into());
    assert_eq!(daemon.next_call()?, Call::Close(1));
    worker.show(request("tag"));
    assert_eq!(daemon.next_replaced()?, 0);

    drop(worker);
    wait_for_end(&ended);
    Ok(())
}

#[test]
fn the_platform_uses_one_thread_for_all_its_notifications() -> anyhow::Result<()> {
    let (_bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let mut state = SystemNotificationState::new();
    let source = NotificationSource {
        app_id: Some("dev.example.App.desktop".to_string()),
        ..NotificationSource::default()
    };
    // Only a thread that showed the first one knows what the second one replaces.
    for expected in [0, 1] {
        state.show_on(
            Some(address.clone()),
            source.clone(),
            request("tag").notification,
        );
        let call = daemon.next_call()?;
        let Call::Notify {
            replaces, hints, ..
        } = call
        else {
            anyhow::bail!("{call:?}");
        };
        assert_eq!(replaces, expected);
        let entry = ("desktop-entry".to_string(), "dev.example.App".to_string());
        assert_eq!(hints, [entry]);
    }
    state.dismiss("tag");
    assert_eq!(daemon.next_call()?, Call::Close(1));
    Ok(())
}

#[test]
fn a_notification_that_expired_is_forgotten() -> anyhow::Result<()> {
    let (_bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let (mut worker, mut responses, _ended) = worker(&address)?;
    worker.show(request("a"));
    worker.show(request("b"));
    assert_eq!((daemon.next_replaced()?, daemon.next_replaced()?), (0, 0));
    zbus::block_on(MockDaemon::notification_closed(&daemon.emitter()?, 1, 1))?;
    // This one comes after it, so both are handled when the response is there.
    zbus::block_on(MockDaemon::action_invoked(&daemon.emitter()?, 2, "default"))?;
    let response = zbus::block_on(responses.next()).context("the thread is gone")?;
    assert_eq!(response.tag, "b");
    worker.dismiss("a".into());
    worker.show(request("a"));
    worker.show(request("b"));
    assert_eq!((daemon.next_replaced()?, daemon.next_replaced()?), (0, 2));
    Ok(())
}

#[test]
fn a_server_that_starts_late_or_again_is_used() -> anyhow::Result<()> {
    let (_bus, address) = TestBus::start()?;
    let (mut worker, _responses, _ended) = worker(&address)?;
    // The bus answers at once that there is no such service.
    worker.show(request("lost"));

    let daemon = Daemon::start(&address)?;
    worker.show(request("lost"));
    worker.show(request("a"));
    // The first call may have been answered by the daemon already.
    while !matches!(daemon.next_replaced()?, 0 | 1) {}
    let mut calls = 1;
    while daemon
        .calls
        .recv_timeout(Duration::from_millis(500))
        .is_ok()
    {
        calls += 1;
    }
    assert!((2..=3).contains(&calls), "{calls}");

    zbus::block_on(daemon.connection.close())?;
    let daemon = Daemon::start(&address)?;
    worker.show(request("a"));
    assert_eq!(daemon.next_replaced()?, 0, "this server never showed it");
    worker.show(request("a"));
    assert_eq!(daemon.next_replaced()?, 1);
    Ok(())
}

#[test]
fn a_bus_that_dies_or_was_never_there_ends_nothing_but_the_connection() -> anyhow::Result<()> {
    let (bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let (mut lasting, _responses, ended) = worker(&address)?;
    lasting.show(request("a"));
    assert_eq!(daemon.next_replaced()?, 0);
    drop(bus);
    for tag in ["a", "b"] {
        lasting.show(request(tag));
        lasting.dismiss(tag.to_string().into());
    }
    assert!(!lasting.is_gone());
    let start = Instant::now();
    drop(lasting);
    assert!(start.elapsed() < Duration::from_secs(1), "nothing waits");
    wait_for_end(&ended);

    for address in ["unix:path=/nonexistent/bus", "not an address"] {
        let (mut worker, _responses, ended) = worker(address)?;
        worker.show(request("a"));
        worker.dismiss("a".into());
        assert!(!worker.is_gone());
        drop(worker);
        wait_for_end(&ended);
    }
    Ok(())
}

/// Shows a notification from another application, which has nothing to do with the worker.
fn show_foreign(address: &str) -> anyhow::Result<u32> {
    let connection = zbus::block_on(connection::Builder::address(address)?.build())?;
    let hints = HashMap::<&str, Value<'_>>::new();
    let actions = Vec::<&str>::new();
    let body = ("Other", 0_u32, "", "Other", "", actions, hints, -1_i32);
    let call = connection.call_method(Some(SERVICE), PATH, Some(INTERFACE), "Notify", &body);
    Ok(zbus::block_on(call)?.body().deserialize()?)
}

#[test]
fn a_server_that_starts_during_a_call_gets_no_id_of_the_old_one() -> anyhow::Result<()> {
    for dismiss in [true, false] {
        let (_bus, address) = TestBus::start()?;
        let daemon = Daemon::start(&address)?;
        let (mut worker, _responses, gate) = gated_worker(&address)?;
        worker.show(request("a"));
        assert_eq!(daemon.next_replaced()?, 0);

        let (arrival, go) = gate.close();
        if dismiss {
            worker.dismiss("a".into());
        } else {
            worker.show(request("a"));
        }
        arrival.recv_timeout(PATIENCE)?;
        zbus::block_on(daemon.connection.close())?;
        let daemon = Daemon::start(&address)?;
        assert_eq!(show_foreign(&address)?, 1, "the number is given out again");
        assert_eq!(daemon.next_replaced()?, 0);
        go.send(())?;

        // Neither closed nor replaced: what comes next is a new notification.
        worker.show(request("b"));
        assert_eq!(daemon.next_replaced()?, 0, "dismissed: {dismiss}");
        if !dismiss {
            assert_eq!(daemon.next_replaced()?, 0, "the one after it");
            worker.show(request("a"));
            assert_eq!(daemon.next_replaced()?, 2, "it was shown again");
        }
    }
    Ok(())
}

#[test]
fn a_click_during_a_replacement_is_answered_with_the_button_that_was_clicked() -> anyhow::Result<()>
{
    let (_bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let (mut worker, mut responses, gate) = gated_worker(&address)?;
    let with_button = |id: &str| {
        let mut request = request("a");
        request.notification.actions = vec![SystemNotificationAction {
            id: id.to_string().into(),
            label: "Label".into(),
        }];
        request
    };
    // The key of the first button, as the server got it.
    let next_key = || match daemon.next_call()? {
        Call::Notify { actions, .. } => Ok(actions[2].clone()),
        call => Err(anyhow::anyhow!("{call:?}")),
    };
    let click = |key: &str| -> anyhow::Result<()> {
        let emitter = daemon.emitter()?;
        Ok(zbus::block_on(MockDaemon::action_invoked(
            &emitter, 1, key,
        ))?)
    };

    worker.show(with_button("previous"));
    let previous = next_key()?;
    let (arrival, go) = gate.close();
    worker.show(with_button("updated"));
    arrival.recv_timeout(PATIENCE)?;
    click(&previous)?;
    go.send(())?;
    let updated = next_key()?;
    // The daemon has answered before it gets this one.
    worker.show(request("b"));
    assert_eq!(daemon.next_replaced()?, 0);
    // The old button isn't there any more, so this click means nothing.
    click(&previous)?;
    click(&updated)?;
    let mut next_action = || {
        let response = zbus::block_on(responses.next()).context("the thread is gone")?;
        response.action_id.context("a button was clicked")
    };
    assert_eq!(next_action()?, "previous");
    assert_eq!(next_action()?, "updated");
    drop(worker);
    assert_eq!(zbus::block_on(responses.next()), None);
    Ok(())
}

#[test]
fn a_notification_that_closed_during_its_replacement_leaves_the_new_one_known() -> anyhow::Result<()>
{
    let (_bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let (mut worker, _responses, gate) = gated_worker(&address)?;
    worker.show(request("a"));
    assert_eq!(daemon.next_replaced()?, 0);
    let (arrival, go) = gate.close();
    worker.show(request("a"));
    arrival.recv_timeout(PATIENCE)?;
    zbus::block_on(MockDaemon::notification_closed(&daemon.emitter()?, 1, 1))?;
    go.send(())?;
    // The server gives the new one the number that was asked for.
    assert_eq!(daemon.next_replaced()?, 1);
    worker.dismiss("a".into());
    assert_eq!(daemon.next_call()?, Call::Close(1));
    Ok(())
}

#[test]
fn only_signals_of_the_server_and_the_bus_are_events() -> anyhow::Result<()> {
    let event = |sender: &str, interface: &str, path: &str, member: &str, serial: bool| {
        let builder = Message::signal(path, interface, member)?.sender(sender)?;
        let message = if serial {
            builder.build(&(1_u32, "default"))?
        } else {
            builder.build(&(SERVICE, ":1.7", ""))?
        };
        anyhow::Ok(server_event(&message))
    };
    let clicked = |sender, interface, path| event(sender, interface, path, "ActionInvoked", true);
    let id = ServerId {
        server: ":1.7".to_string(),
        id: 1,
    };
    let action = "default".to_string();
    assert_eq!(
        clicked(":1.7", INTERFACE, PATH)?,
        Some(ServerEvent::ActionInvoked { id, action })
    );
    assert_eq!(clicked(":1.7", "org.example.Other", PATH)?, None);
    assert_eq!(clicked(":1.7", INTERFACE, "/org/example")?, None);

    let changed = |sender, interface| event(sender, interface, "/", "NameOwnerChanged", false);
    let gone = Some(ServerEvent::ServerGone(":1.7".to_string()));
    assert_eq!(changed(BUS, BUS)?, gone);
    assert_eq!(changed(":1.9", BUS)?, None);
    assert_eq!(changed(BUS, INTERFACE)?, None);

    let call = Message::method_call(PATH, "ActionInvoked")?
        .sender(":1.7")?
        .interface(INTERFACE)?
        .build(&(1_u32, "default"))?;
    assert_eq!(server_event(&call), None, "a call isn't a signal");
    Ok(())
}

/// Runs a test in a process of its own, where no other test opens sockets.
#[expect(
    clippy::disallowed_methods,
    reason = "this test owns and reaps its own process"
)]
fn alone(name: &str, test: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
    const VARIABLE: &str = "GPUI_TEST_ALONE";
    if std::env::var_os(VARIABLE).is_some() {
        return test();
    }
    let module = module_path!().split_once("::").context("no crate name")?.1;
    let output = gpui_util::new_std_command(std::env::current_exe()?)
        .args([&format!("{module}::{name}"), "--exact", "--nocapture"])
        .env(VARIABLE, "1")
        .output()?;
    let printed = String::from_utf8_lossy(&output.stdout);
    print!("{printed}{}", String::from_utf8_lossy(&output.stderr));
    anyhow::ensure!(output.status.success() && printed.contains("1 passed"));
    Ok(())
}

fn open_sockets() -> anyhow::Result<usize> {
    let is_socket = |fd: &libc::c_int| {
        // SAFETY: zeros are valid for every field, and `fstat` only writes to `stat`.
        let (result, stat) = unsafe {
            let mut stat: libc::stat = mem::zeroed();
            (libc::fstat(*fd, &mut stat), stat)
        };
        result == 0 && stat.st_mode & libc::S_IFMT == libc::S_IFSOCK
    };
    // The lowest free number is always taken, and no test comes near this many.
    Ok((0..1024).filter(is_socket).count())
}

/// Threads that zbus started for calls that block.
#[cfg(target_os = "linux")]
fn blocking_threads() -> anyhow::Result<usize> {
    let mut threads = 0;
    for entry in std::fs::read_dir("/proc/self/task")? {
        // A thread may end before it is looked at.
        let name = std::fs::read_to_string(entry?.path().join("comm")).unwrap_or_default();
        threads += usize::from(name.starts_with("blocking-"));
    }
    Ok(threads)
}

/// Sockets that a bus could have, and that nothing answers.
struct SilentBuses {
    directory: PathBuf,
    /// With their addresses.
    listeners: Vec<(UnixListener, String)>,
}

impl SilentBuses {
    /// One with a path, and on Linux also one with an abstract name.
    fn start(name: &str) -> anyhow::Result<Self> {
        let name = format!("gpui-{name}-{}", std::process::id());
        let directory = std::env::temp_dir().join(&name);
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let mut buses = Self {
            directory,
            listeners: Vec::new(),
        };
        let path = buses.directory.join("bus");
        let address = format!("unix:path={}", path.display());
        buses.listeners.push((UnixListener::bind(path)?, address));
        #[cfg(target_os = "linux")]
        {
            use std::os::{linux::net::SocketAddrExt as _, unix::net::SocketAddr};
            let listener = UnixListener::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
            let address = format!("unix:abstract={name}");
            buses.listeners.push((listener, address));
        }
        Ok(buses)
    }
}

impl Drop for SilentBuses {
    fn drop(&mut self) {
        std::fs::remove_file(self.directory.join("bus")).ok();
        std::fs::remove_dir(&self.directory).ok();
    }
}

/// Accepts a connection, if one comes in time.
fn accept(listener: &UnixListener) -> anyhow::Result<UnixStream> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    loop {
        match listener.accept() {
            Ok((connection, _)) => {
                connection.set_nonblocking(false)?;
                connection.set_read_timeout(Some(PATIENCE))?;
                return Ok(connection);
            }
            Err(error) if error.kind() != io::ErrorKind::WouldBlock => return Err(error.into()),
            Err(_) => anyhow::ensure!(start.elapsed() < PATIENCE, "nothing connects"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fills the queue of `listener`, until the result is accepted.
fn fill_queue(listener: &UnixListener) -> anyhow::Result<UnixStream> {
    // SAFETY: this takes no pointers. A socket that listens already gets a new limit.
    let result = unsafe { libc::listen(AsRawFd::as_raw_fd(listener), 0) };
    anyhow::ensure!(result == 0, io::Error::last_os_error());
    Ok(UnixStream::connect_addr(&listener.local_addr()?)?)
}

/// Waits until `count` is back at `expected`. The thread and the bus take a moment to let go.
#[track_caller]
fn settles(what: &str, expected: usize, count: impl Fn() -> anyhow::Result<usize>) {
    let start = Instant::now();
    loop {
        let counted = count().expect("it can be counted");
        if counted <= expected {
            return;
        }
        let waited = start.elapsed();
        assert!(
            waited < Duration::from_secs(5),
            "{counted} {what} are left of {expected}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_thread_that_ended_leaves_no_connection_behind() -> anyhow::Result<()> {
    alone("a_thread_that_ended_leaves_no_connection_behind", || {
        let (_bus, address) = TestBus::start()?;
        let daemon = Daemon::start(&address)?;
        let bus_names = || {
            let call = daemon
                .connection
                .call_method(Some(BUS), "/", Some(BUS), "ListNames", &());
            let names: Vec<String> = zbus::block_on(call)?.body().deserialize()?;
            Ok(names.iter().filter(|name| name.starts_with(':')).count())
        };
        let (names, sockets) = (bus_names()?, open_sockets()?);
        for _ in 0..20 {
            let (mut worker, _responses, ended) = worker(&address)?;
            worker.show(request("a"));
            assert_eq!(daemon.next_replaced()?, 0);
            assert_eq!((bus_names()?, open_sockets()?), (names + 1, sockets + 1));
            drop(worker);
            wait_for_end(&ended);
            settles("names on the bus", names, &bus_names);
            settles("open sockets", sockets, open_sockets);
        }
        Ok(())
    })
}

#[test]
fn a_connection_that_is_lost_or_given_up_is_closed() -> anyhow::Result<()> {
    alone("a_connection_that_is_lost_or_given_up_is_closed", || {
        let address = Arc::new(Mutex::new(String::new()));
        let current = address.clone();
        let connect = async move || {
            let address = current.lock().clone();
            DbusServer::connect(Some(&address)).await
        };
        let (sender, _responses) = mpsc::unbounded();
        let mut worker = Worker::start(connect, Limits::default(), sender)?;
        let sockets = open_sockets()?;
        for _ in 0..10 {
            let (bus, new_address) = TestBus::start()?;
            *address.lock() = new_address.clone();
            let daemon = Daemon::start(&new_address)?;
            worker.show(request("a"));
            assert_eq!(daemon.next_replaced()?, 0);
            zbus::block_on(daemon.connection.close())?;
            drop(bus);
            settles("open sockets", sockets, open_sockets);
        }
        Ok(())
    })
}

/// More than fits into the buffers of a socket.
fn large_request() -> Request {
    let mut request = request("large");
    request.notification.body = "x".repeat(2 << 20).into();
    request
}

#[test]
fn a_bus_that_stops_reading_is_given_up_and_used_again_later() -> anyhow::Result<()> {
    let (bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let limits = Limits {
        command: Duration::from_millis(500),
        ..Limits::default()
    };
    let (mut worker, _responses, _ended) = worker_with_limits(&address, limits)?;
    worker.show(request("a"));
    assert_eq!(daemon.next_replaced()?, 0);
    bus.set_paused(true)?;
    worker.show(large_request());
    // Both are given up, the second one while it connects.
    worker.show(large_request());
    std::thread::sleep(3 * limits.command);
    bus.set_paused(false)?;
    let start = Instant::now();
    loop {
        worker.show(request("b"));
        match daemon.calls.recv_timeout(limits.command) {
            Ok(Call::Notify { replaces, text, .. }) => {
                assert_eq!((replaces, text[1].len()), (0, "Body".len()));
                return Ok(());
            }
            other => assert!(start.elapsed() < PATIENCE, "{other:?}"),
        }
    }
}

#[test]
fn dropping_the_handle_ends_a_thread_that_is_stuck_in_a_write() -> anyhow::Result<()> {
    let (bus, address) = TestBus::start()?;
    let daemon = Daemon::start(&address)?;
    let (mut worker, _responses, ended) = worker(&address)?;
    worker.show(request("a"));
    assert_eq!(daemon.next_replaced()?, 0);
    bus.set_paused(true)?;
    worker.show(large_request());
    let start = Instant::now();
    drop(worker);
    wait_for_end(&ended);
    let took = start.elapsed();
    assert!(took < Limits::default().command / 2, "it took {took:?}");
    Ok(())
}

#[test]
fn a_bus_that_accepts_and_says_nothing_is_given_up() -> anyhow::Result<()> {
    let buses = SilentBuses::start("silent-bus")?;
    let limits = Limits {
        command: Duration::from_millis(200),
        ..Limits::default()
    };
    for (listener, address) in &buses.listeners {
        let (mut worker, _responses, ended) = worker_with_limits(address, limits)?;
        for _ in 0..2 {
            worker.show(request("a"));
            let mut connection = accept(listener)?;
            connection.set_read_timeout(Some(Limits::default().command / 2))?;
            // This is over once the thread closes its end.
            connection.read_to_end(&mut Vec::new())?;
        }
        drop(worker);
        wait_for_end(&ended);
    }
    Ok(())
}

/// Linux lets a connection wait for room in the queue. FreeBSD refuses it at once.
#[test]
fn a_bus_with_a_full_queue_is_given_up_without_a_trace() -> anyhow::Result<()> {
    alone(
        "a_bus_with_a_full_queue_is_given_up_without_a_trace",
        || {
            let buses = SilentBuses::start("full-bus")?;
            let short = Limits {
                command: Duration::from_millis(200),
                ..Limits::default()
            };
            for (listener, address) in &buses.listeners {
                let _queued = fill_queue(listener)?;
                let sockets = open_sockets()?;
                for (limits, shows) in [(short, 3), (Limits::default(), 1)] {
                    let (entered, entries) = std_mpsc::channel();
                    let (sender, _responses) = mpsc::unbounded();
                    let address = address.clone();
                    let connect = async move || {
                        entered.send(()).ok();
                        DbusServer::connect(Some(&address)).await
                    };
                    let mut worker = Worker::start(connect, limits, sender)?;
                    let start = Instant::now();
                    for _ in 0..shows {
                        worker.show(request("a"));
                    }
                    for _ in 0..shows {
                        entries.recv_timeout(PATIENCE)?;
                    }
                    if shows > 1 {
                        // The thread still runs, and has given up on all of them.
                        std::thread::sleep(2 * limits.command);
                        settles("open sockets", sockets, open_sockets);
                    }
                    drop(worker);
                    wait_for_end(&entries);
                    let took = start.elapsed();
                    assert!(took < Limits::default().command / 2, "it took {took:?}");
                    settles("open sockets", sockets, open_sockets);
                    #[cfg(target_os = "linux")]
                    assert_eq!(blocking_threads()?, 0);
                }
            }
            Ok(())
        },
    )
}

#[cfg(target_os = "linux")]
#[test]
fn a_bus_with_a_full_queue_is_used_once_there_is_room() -> anyhow::Result<()> {
    let buses = SilentBuses::start("busy-bus")?;
    for (listener, address) in &buses.listeners {
        let _queued = fill_queue(listener)?;
        let (mut worker, _responses, _ended) = worker(address)?;
        worker.show(request("a"));
        std::thread::sleep(Duration::from_millis(100));
        accept(listener)?;
        let mut connection = accept(listener)?;
        let mut start = [0; 5];
        connection.read_exact(&mut start)?;
        assert_eq!(&start, b"\0AUTH");
    }
    Ok(())
}

#[test]
fn only_the_bus_that_the_address_names_is_used() -> anyhow::Result<()> {
    let (_bus, address) = TestBus::start()?;
    zbus::block_on(DbusServer::connect(Some(&address)))?;
    let (path, guid) = address.split_once(",guid=").context("no guid")?;
    zbus::block_on(DbusServer::connect(Some(path)))?;
    let other = format!("{path},guid={}", guid.chars().rev().collect::<String>());
    assert!(zbus::block_on(DbusServer::connect(Some(&other))).is_err());
    Ok(())
}
