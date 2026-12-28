//! The thread against a notification server on a bus of its own.

use super::super::{NotificationSource, SystemNotificationState, worker::Worker};
use super::*;
use crate::linux::test_bus::TestBus;
use ashpd::zbus::{object_server::SignalEmitter, zvariant::OwnedValue};
use futures::channel::mpsc;
use gpui::{SystemNotification, SystemNotificationAction, SystemNotificationResponse};
use std::{sync::mpsc as std_mpsc, time::Instant};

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

fn worker(
    address: &str,
) -> anyhow::Result<(
    Worker,
    mpsc::UnboundedReceiver<SystemNotificationResponse>,
    std_mpsc::Receiver<()>,
)> {
    let (sender, responses) = mpsc::unbounded();
    let (alive, ended) = std_mpsc::channel::<()>();
    let address = address.to_string();
    let connect = async move || {
        let _alive = &alive;
        DbusServer::connect(Some(&address)).await
    };
    Ok((Worker::start(connect, sender)?, responses, ended))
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
            &["default", "default", "gpui-action-0", "Reply"],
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
        answer(1, "gpui-action-0")?,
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
