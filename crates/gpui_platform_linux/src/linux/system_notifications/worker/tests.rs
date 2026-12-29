//! The thread against a server that only exists here. See `dbus::tests` for one on a real bus.

use super::*;
use futures::future::pending;
use gpui::SystemNotificationAction;
use parking_lot::Mutex;
use std::sync::Arc;
use std::{collections::HashSet, sync::mpsc as std_mpsc, thread::ThreadId};

const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Connect,
    Notify { replaces: u32, title: String },
    Close(u32),
}

/// What the server does with the next calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mood {
    #[default]
    Fine,
    /// Calls fail, and the connection stays.
    Refuses,
    /// Calls fail because the connection is lost. New ones are fine.
    HangsUp,
    /// There is nothing to connect to.
    Dead,
    /// Nothing is ever answered.
    Silent,
}

struct MockState {
    calls: std_mpsc::Sender<Call>,
    mood: Mood,
    /// The unique name of the server on the bus.
    name: String,
    last_id: u32,
    events: Option<mpsc::UnboundedSender<ServerEvent>>,
    /// What the server announces while it is asked to show the next notification.
    during_notify: Vec<ServerEvent>,
    threads: HashSet<ThreadId>,
}

struct MockServer {
    state: Arc<Mutex<MockState>>,
    events: mpsc::UnboundedReceiver<ServerEvent>,
    connected: bool,
}

impl MockServer {
    /// Whether the bus has another server by now.
    fn is_gone(&self, id: &ServerId) -> bool {
        self.state.lock().name != id.server
    }

    /// Records the call and takes its answer. A test that hears of the call changes nothing about
    /// the answer any more.
    async fn answer<T>(
        &mut self,
        call: Call,
        answer: impl FnOnce(&mut MockState, &mut mpsc::UnboundedReceiver<ServerEvent>) -> T,
    ) -> anyhow::Result<T> {
        let (mood, answer) = {
            let mut state = self.state.lock();
            state.threads.insert(std::thread::current().id());
            let fine = state.mood == Mood::Fine && self.connected;
            let answer = fine.then(|| answer(&mut state, &mut self.events));
            state.calls.send(call).ok();
            (state.mood, answer)
        };
        if let Some(answer) = answer {
            return Ok(answer);
        }
        match mood {
            Mood::Silent => pending().await,
            Mood::HangsUp => {
                self.connected = false;
                self.state.lock().mood = Mood::Fine;
                anyhow::bail!("the connection is lost")
            }
            _ => anyhow::bail!("the server refuses"),
        }
    }
}

impl NotificationServer for MockServer {
    async fn notify(
        &mut self,
        _generation: u64,
        replaces: Option<&ServerId>,
        request: &Request,
    ) -> anyhow::Result<Option<Shown>> {
        if replaces.is_some_and(|replaced| self.is_gone(replaced)) {
            return Ok(None);
        }
        let title = request.notification.title.to_string();
        let replaces = replaces.map_or(0, |replaced| replaced.id);
        let shown = self.answer(Call::Notify { replaces, title }, |state, events| {
            let id = if replaces == 0 {
                state.last_id += 1;
                state.last_id
            } else {
                replaces
            };
            let server = state.name.clone();
            let earlier = std::iter::from_fn(|| events.try_recv().ok());
            let earlier = earlier.chain(state.during_notify.drain(..));
            Shown {
                id: ServerId { server, id },
                earlier: earlier.collect(),
            }
        });
        Ok(Some(shown.await?))
    }

    async fn close(&mut self, id: &ServerId) -> anyhow::Result<()> {
        anyhow::ensure!(!self.is_gone(id), "that server is gone");
        self.answer(Call::Close(id.id), |_, _| ()).await
    }

    async fn next_event(&mut self) -> Option<ServerEvent> {
        self.events.next().await
    }

    fn is_connected(&self) -> bool {
        self.connected
    }
}

struct Rig {
    worker: Option<Worker>,
    state: Arc<Mutex<MockState>>,
    calls: std_mpsc::Receiver<Call>,
    responses: mpsc::UnboundedReceiver<SystemNotificationResponse>,
    /// Disconnected when the thread is over.
    ended: std_mpsc::Receiver<()>,
}

/// Long enough for a busy machine. A test that waits for either of them fails.
const LIMITS: Limits = Limits {
    command: Duration::from_secs(60),
    after_drop: Duration::from_secs(60),
};

impl Rig {
    fn new() -> Self {
        Self::with_limits(LIMITS)
    }

    fn with_limits(limits: Limits) -> Self {
        let (calls_sender, calls) = std_mpsc::channel();
        let (alive, ended) = std_mpsc::channel::<()>();
        let (responses_sender, responses) = mpsc::unbounded();
        let state = Arc::new(Mutex::new(MockState {
            calls: calls_sender,
            mood: Mood::Fine,
            name: ":1.7".to_string(),
            last_id: 0,
            events: None,
            during_notify: Vec::new(),
            threads: HashSet::new(),
        }));
        let shared = state.clone();
        let connect = async move || {
            let _alive = &alive;
            let mood = {
                let mut state = shared.lock();
                state.threads.insert(std::thread::current().id());
                state.calls.send(Call::Connect).ok();
                state.mood
            };
            match mood {
                Mood::Dead => anyhow::bail!("there is no bus"),
                Mood::Silent => pending().await,
                _ => {}
            }
            let (sender, events) = mpsc::unbounded();
            shared.lock().events = Some(sender);
            Ok(MockServer {
                state: shared.clone(),
                events,
                connected: true,
            })
        };
        let worker = Worker::start(connect, limits, responses_sender).expect("a thread starts");
        Self {
            worker: Some(worker),
            state,
            calls,
            responses,
            ended,
        }
    }

    fn worker(&mut self) -> &mut Worker {
        self.worker.as_mut().expect("the handle was not dropped")
    }

    fn show(&mut self, tag: &str, title: &str) {
        self.show_with_actions(tag, title, &[]);
    }

    fn show_with_actions(&mut self, tag: &str, title: &str, action_ids: &[&str]) {
        let actions = action_ids.iter().map(|id| SystemNotificationAction {
            id: id.to_string().into(),
            label: "Label".into(),
        });
        let notification = SystemNotification {
            tag: tag.to_string().into(),
            title: title.to_string().into(),
            body: "Body".into(),
            actions: actions.collect(),
        };
        self.worker().show(Request {
            app_name: "Example".to_string(),
            desktop_entry: None,
            activation_token: None,
            notification,
        });
    }

    fn dismiss(&mut self, tag: &str) {
        self.worker().dismiss(tag.to_string().into());
    }

    #[track_caller]
    fn expect(&self, expected: Call) {
        assert_eq!(self.calls.recv_timeout(PATIENCE).as_ref(), Ok(&expected));
    }

    #[track_caller]
    fn expect_notify(&self, replaces: u32, title: &str) {
        let title = title.to_string();
        self.expect(Call::Notify { replaces, title });
    }

    fn send(&self, event: ServerEvent) {
        let state = self.state.lock();
        let events = state.events.as_ref().expect("the thread is connected");
        events.unbounded_send(event).expect("the thread listens");
    }

    fn id(&self, id: u32) -> ServerId {
        let server = self.state.lock().name.clone();
        ServerId { server, id }
    }

    fn act(&self, id: ServerId, action: &str) {
        let action = action.to_string();
        self.send(ServerEvent::ActionInvoked { id, action });
    }

    /// Drops the handle and returns how long that took, once the thread is over.
    fn stop(mut self) -> Duration {
        let start = Instant::now();
        self.worker = None;
        let took = start.elapsed();
        let ended = self.ended.recv_timeout(PATIENCE);
        assert_eq!(ended, Err(std_mpsc::RecvTimeoutError::Disconnected));
        took
    }
}

#[test]
fn one_thread_and_one_connection_serve_every_notification() {
    let mut rig = Rig::new();
    assert!(rig.calls.try_recv().is_err(), "nothing was shown yet");
    for index in 0..30 {
        rig.show(&format!("tag {index}"), "Title");
        if index == 0 {
            rig.expect(Call::Connect);
        }
        rig.expect_notify(0, "Title");
        rig.dismiss(&format!("tag {index}"));
        rig.expect(Call::Close(index + 1));
    }
    let threads = rig.state.lock().threads.clone();
    assert_eq!(threads.len(), 1);
    assert!(!threads.contains(&std::thread::current().id()));
}

#[test]
fn a_tag_that_is_shown_again_replaces_its_notification() {
    let mut rig = Rig::new();
    rig.show("a", "First");
    rig.show("b", "Second");
    rig.show("a", "Third");
    rig.show("a", "Fourth");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.expect_notify(0, "Second");
    rig.expect_notify(1, "Third");
    rig.expect_notify(1, "Fourth");
}

#[test]
fn a_dismissed_notification_is_closed_once_and_forgotten() {
    let mut rig = Rig::new();
    rig.dismiss("a");
    rig.show("a", "First");
    rig.show("b", "Second");
    rig.dismiss("a");
    rig.dismiss("a");
    rig.dismiss("unknown");
    rig.show("a", "Third");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.expect_notify(0, "Second");
    rig.expect(Call::Close(1));
    rig.expect_notify(0, "Third");
}

#[test]
fn a_notification_that_the_server_closed_is_forgotten() {
    let mut rig = Rig::new();
    rig.show("a", "First");
    rig.show("b", "Second");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.expect_notify(0, "Second");
    rig.send(ServerEvent::Closed(rig.id(1)));
    // The same number from another server is another notification.
    rig.send(ServerEvent::Closed(ServerId {
        server: ":1.99".to_string(),
        id: 2,
    }));
    rig.dismiss("a");
    rig.show("a", "Third");
    rig.show("b", "Fourth");
    rig.expect_notify(0, "Third");
    rig.expect_notify(2, "Fourth");
}

#[test]
fn a_new_server_is_not_asked_for_notifications_of_the_old_one() {
    let mut rig = Rig::new();
    rig.show("a", "First");
    rig.show("b", "Second");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.expect_notify(0, "Second");
    let old = {
        let mut state = rig.state.lock();
        state.last_id = 0;
        std::mem::replace(&mut state.name, ":1.8".to_string())
    };
    rig.send(ServerEvent::ServerGone(old));
    rig.dismiss("a");
    rig.show("b", "Third");
    rig.expect_notify(0, "Third");
    // News about the old server that come late don't concern the new notification.
    rig.send(ServerEvent::ServerGone(":1.7".to_string()));
    rig.show("b", "Fourth");
    rig.expect_notify(1, "Fourth");
}

#[test]
fn a_server_that_was_replaced_unnoticed_gets_no_id_of_the_old_one() {
    let mut rig = Rig::new();
    rig.show("a", "First");
    rig.show("b", "Second");
    rig.show("c", "Third");
    rig.expect(Call::Connect);
    for title in ["First", "Second", "Third"] {
        rig.expect_notify(0, title);
    }
    // No event tells about it.
    {
        let mut state = rig.state.lock();
        (state.name, state.last_id) = (":1.8".to_string(), 0);
    }
    rig.dismiss("a");
    rig.show("b", "Fourth");
    rig.expect_notify(0, "Fourth");
    // Everything of the old server is forgotten by now.
    rig.dismiss("c");
    rig.show("c", "Fifth");
    rig.expect_notify(0, "Fifth");
    rig.show("b", "Sixth");
    rig.expect_notify(1, "Sixth");
}

#[test]
fn a_button_of_a_replaced_notification_never_stands_for_one_of_the_next() {
    let mut rig = Rig::new();
    rig.show_with_actions("a", "First", &["previous"]);
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.show_with_actions("a", "Second", &["updated"]);
    rig.expect_notify(1, "Second");
    // The first one isn't there any more.
    rig.act(rig.id(1), "gpui-action-1-0");
    rig.act(rig.id(1), "gpui-action-2-0");
    rig.show("b", "Third");
    rig.expect_notify(0, "Third");
    let updated = SystemNotificationResponse {
        tag: "a".into(),
        action_id: Some("updated".into()),
    };
    assert_eq!(rig.stop_and_take_responses(), [updated]);
}

#[test]
fn events_before_the_answer_are_about_the_notification_that_they_name() {
    let mut rig = Rig::new();
    let click = |id: u32, action: &str| ServerEvent::ActionInvoked {
        id: ServerId {
            server: ":1.7".to_string(),
            id,
        },
        action: action.to_string(),
    };
    // This server announces a click before it even tells the number.
    rig.state.lock().during_notify = vec![click(1, "gpui-action-1-0")];
    rig.show_with_actions("a", "First", &["previous"]);
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    // Here the first one is clicked and closed before the server hears of the second one.
    rig.state.lock().during_notify = vec![
        click(1, "gpui-action-1-0"),
        ServerEvent::Closed(rig.id(1)),
        click(1, "gpui-action-1-0"),
        click(1, "gpui-action-2-0"),
    ];
    rig.show_with_actions("a", "Second", &["updated"]);
    rig.expect_notify(1, "Second");
    rig.show("a", "Third");
    rig.expect_notify(1, "Third");
    // This one is closed at once.
    rig.state.lock().during_notify = vec![ServerEvent::Closed(rig.id(2))];
    rig.show("b", "Fourth");
    rig.expect_notify(0, "Fourth");
    rig.show("b", "Fifth");
    rig.expect_notify(0, "Fifth");
    let actions = ["previous", "previous", "updated"];
    assert_eq!(
        rig.stop_and_take_responses(),
        actions.map(|action_id| SystemNotificationResponse {
            tag: "a".into(),
            action_id: Some(action_id.into()),
        })
    );
}

#[test]
fn an_action_is_answered_with_the_tag_and_the_id_of_the_application() {
    let mut rig = Rig::new();
    rig.show_with_actions("a", "First", &["default", "__closed"]);
    rig.show("b", "Second");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.expect_notify(0, "Second");
    let foreign = ServerId {
        server: ":1.99".to_string(),
        id: 1,
    };
    rig.act(foreign, "default");
    rig.act(rig.id(77), "default");
    rig.act(rig.id(1), "gpui-action-1-2");
    rig.act(rig.id(1), "gpui-action-2-0");
    rig.act(rig.id(1), "gpui-action-1-0");
    rig.act(rig.id(1), "gpui-action-1-1");
    rig.act(rig.id(1), "default");
    rig.act(rig.id(2), "default");
    // Everything before this is handled first.
    rig.show("c", "Third");
    rig.expect_notify(0, "Third");
    assert_eq!(
        rig.stop_and_take_responses(),
        [
            ("a", Some("default")),
            ("a", Some("__closed")),
            ("a", None),
            ("b", None),
        ]
        .map(|(tag, action_id)| SystemNotificationResponse {
            tag: tag.into(),
            action_id: action_id.map(SharedString::from),
        })
    );
}

impl Rig {
    fn stop_and_take_responses(mut self) -> Vec<SystemNotificationResponse> {
        self.worker = None;
        // The thread drops the sender when it ends.
        ashpd::zbus::block_on(self.responses.collect())
    }
}

#[test]
fn only_so_many_notifications_are_remembered() {
    let mut rig = Rig::new();
    for index in 0..=MAX_TRACKED as u32 {
        rig.show(&format!("tag {index}"), "Title");
        if index == 0 {
            rig.expect(Call::Connect);
        }
        rig.expect_notify(0, "Title");
    }
    // The first one had to go. The second one is still known.
    rig.dismiss("tag 0");
    rig.show("tag 1", "Again");
    rig.expect_notify(2, "Again");
    let mut tracked = Tracked::default();
    for id in 0..1000 {
        tracked.insert(TrackedNotification {
            tag: format!("tag {id}").into(),
            id: rig.id(id),
            generation: id.into(),
            action_ids: Vec::new(),
        });
    }
    assert_eq!(tracked.0.len(), MAX_TRACKED);
    assert_eq!(tracked.id(&"tag 999".into()), Some(&rig.id(999)));
}

#[test]
fn without_a_bus_every_notification_tries_again() {
    let mut rig = Rig::new();
    rig.state.lock().mood = Mood::Dead;
    for title in ["First", "Second"] {
        rig.show("a", title);
        rig.dismiss("a");
        rig.expect(Call::Connect);
    }
    rig.wait_until_idle();
    rig.state.lock().mood = Mood::Fine;
    rig.show("a", "Third");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "Third");
    assert!(!rig.worker().is_gone());
}

impl Rig {
    /// Waits until the thread has taken every command. It may still be busy with the last one.
    fn wait_until_idle(&mut self) {
        let start = Instant::now();
        while self
            .worker()
            .commands
            .try_send(Command::Dismiss("".into()))
            .is_err()
        {
            assert!(start.elapsed() < PATIENCE);
            std::thread::yield_now();
        }
    }
}

#[test]
fn a_refused_notification_is_not_sent_again() {
    let mut rig = Rig::new();
    rig.show("a", "First");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");
    rig.state.lock().mood = Mood::Refuses;
    rig.show("a", "Second");
    rig.expect_notify(1, "Second");
    rig.dismiss("a");
    rig.expect(Call::Close(1));
    assert!(rig.calls.try_recv().is_err());
    rig.state.lock().mood = Mood::Fine;
    rig.show("a", "Third");
    rig.expect_notify(0, "Third");
}

#[test]
fn a_lost_connection_is_made_again() {
    let mut rig = Rig::new();
    rig.show("a", "First");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "First");

    // The thread hears about it while it waits.
    rig.state.lock().events = None;
    rig.show("a", "Second");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "Second");

    // It finds out when it sends something, which then goes over a new connection.
    rig.state.lock().mood = Mood::HangsUp;
    rig.show("a", "Third");
    rig.expect_notify(2, "Third");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "Third");
}

#[test]
fn dropping_the_handle_ends_the_thread() {
    let rig = Rig::new();
    assert!(rig.stop() < Duration::from_secs(1), "nothing was shown");

    let mut rig = Rig::new();
    rig.show("a", "Title");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "Title");
    assert!(rig.stop() < Duration::from_secs(1), "it was waiting");
}

#[test]
fn dropping_the_handle_ends_the_thread_even_if_the_bus_never_answers() {
    for connected in [false, true] {
        let mut rig = Rig::with_limits(Limits {
            after_drop: Duration::from_millis(50),
            ..LIMITS
        });
        if connected {
            rig.show("a", "Title");
            rig.expect(Call::Connect);
            rig.expect_notify(0, "Title");
        }
        rig.state.lock().mood = Mood::Silent;
        for _ in 0..10 {
            rig.show("b", "Title");
        }
        let start = Instant::now();
        assert!(rig.stop() < Duration::from_secs(1), "nothing waits");
        assert!(start.elapsed() < PATIENCE);
    }
}

#[test]
fn a_command_that_takes_too_long_is_given_up_with_its_connection() {
    let mut rig = Rig::with_limits(Limits {
        command: Duration::from_millis(50),
        ..LIMITS
    });
    // Connecting counts too.
    rig.state.lock().mood = Mood::Silent;
    rig.show("a", "First");
    rig.expect(Call::Connect);
    rig.show("a", "Second");
    rig.expect(Call::Connect);
    rig.show("a", "Third");
    rig.expect(Call::Connect);
    rig.state.lock().mood = Mood::Fine;
    rig.show("a", "Fourth");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "Fourth");

    rig.state.lock().mood = Mood::Silent;
    rig.show("a", "Fifth");
    rig.expect_notify(1, "Fifth");
    rig.dismiss("a");
    rig.show("a", "Sixth");
    rig.expect(Call::Connect);
    assert!(!rig.worker().is_gone());
}

#[test]
fn what_was_sent_before_the_handle_is_dropped_still_arrives() {
    let mut rig = Rig::new();
    for index in 0..20 {
        rig.show(&format!("tag {index}"), "Title");
    }
    rig.worker = None;
    rig.expect(Call::Connect);
    for _ in 0..20 {
        rig.expect_notify(0, "Title");
    }
    rig.stop();
}

#[test]
fn a_stuck_server_blocks_neither_the_application_nor_grows_the_queue() {
    let mut rig = Rig::new();
    rig.show("a", "Title");
    rig.expect(Call::Connect);
    rig.expect_notify(0, "Title");
    rig.state.lock().mood = Mood::Silent;
    rig.show("a", "Title");
    rig.expect_notify(1, "Title");
    let start = Instant::now();
    for _ in 0..10_000 {
        rig.show("a", "Title");
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(
        rig.calls.try_recv().is_err(),
        "the thread waits for this one"
    );
    let error = rig.worker().commands.try_send(Command::Dismiss("a".into()));
    assert!(error.is_err_and(|error| error.is_full()));
}

#[test]
fn exactly_as_many_commands_wait_as_the_limit_says() {
    let mut rig = Rig::new();
    rig.state.lock().mood = Mood::Silent;
    rig.show("a", "Title");
    // The thread took this one and is stuck with it.
    rig.expect(Call::Connect);
    let mut dismiss = || {
        let commands = &mut rig.worker().commands;
        commands.try_send(Command::Dismiss("a".into()))
    };
    for waiting in 1..=64 {
        assert!(dismiss().is_ok(), "command {waiting}");
    }
    assert!(dismiss().is_err_and(|error| error.is_full()), "command 65");
}
