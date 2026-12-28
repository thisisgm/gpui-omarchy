//! The thread that talks to the notification server.

use super::{DEFAULT_ACTION, action_key};
use anyhow::Context as _;
use futures::{
    FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::{Either, select},
};
use gpui::{SharedString, SystemNotification, SystemNotificationResponse};
use std::{
    cell::Cell,
    collections::VecDeque,
    future::poll_fn,
    pin::pin,
    sync::Arc,
    task::{self, Poll, Wake},
    thread::{self, Thread},
    time::{Duration, Instant},
};

/// Commands that wait for the thread, at most. A server that answers this slowly is stuck.
const MAX_WAITING_COMMANDS: usize = 64;

/// The most notifications that can be replaced, dismissed or answered at a time. Servers keep far
/// fewer on screen, and some never tell when one that they put in a list is gone.
const MAX_TRACKED: usize = 128;

/// How long the thread waits for the bus and the server.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// For all that one command takes: to connect, to send, and to get the answer. The bus may
    /// have to start the server first.
    pub(super) command: Duration,
    /// For everything that is left to do when the handle is dropped.
    pub(super) after_drop: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            command: Duration::from_secs(10),
            after_drop: Duration::from_secs(1),
        }
    }
}

/// A notification, with what the server is told about who sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Request {
    pub(super) app_name: String,
    pub(super) desktop_entry: Option<String>,
    pub(super) activation_token: Option<String>,
    pub(super) notification: SystemNotification,
}

/// A notification as its server knows it. Another server gives out the same numbers again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ServerId {
    /// The unique name of the server on the bus.
    pub(super) server: String,
    pub(super) id: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ServerEvent {
    ActionInvoked {
        id: ServerId,
        action: String,
    },
    Closed(ServerId),
    /// The server with this unique name left the bus, and its notifications with it.
    ServerGone(String),
}

/// The answer to a notification.
#[derive(Debug)]
pub(super) struct Shown {
    pub(super) id: ServerId,
    /// What the server announced before it answered. The id may stand for the notification that
    /// was replaced there.
    pub(super) earlier: Vec<ServerEvent>,
}

/// A connection to the notification server. If a call is dropped before it is done, a part of it
/// may have been sent, and the connection is of no more use.
pub(super) trait NotificationServer {
    /// Shows a notification whose buttons have the keys of `generation`. If it `replaces` one,
    /// only the server that has that one is asked, and `None` means that this server is gone.
    async fn notify(
        &mut self,
        generation: u64,
        replaces: Option<&ServerId>,
        request: &Request,
    ) -> anyhow::Result<Option<Shown>>;
    /// Closes a notification. No other server than the one that has it is asked.
    async fn close(&mut self, id: &ServerId) -> anyhow::Result<()>;
    /// Waits for the next event, or returns `None` once the connection is lost. No event is lost
    /// if the future is dropped.
    async fn next_event(&mut self) -> Option<ServerEvent>;
    fn is_connected(&self) -> bool;
}

enum Command {
    Show(Box<Request>),
    Dismiss(SharedString),
}

/// The handle of the thread, which ends when this is dropped. Dropping doesn't wait for that: what
/// was sent before may take until [`Limits::after_drop`].
pub(super) struct Worker {
    commands: mpsc::Sender<Command>,
    _stop: oneshot::Sender<()>,
}

impl Worker {
    /// Starts the thread, which connects when it is first asked to show something.
    pub(super) fn start<S: NotificationServer>(
        connect: impl AsyncFnMut() -> anyhow::Result<S> + Send + 'static,
        limits: Limits,
        responses: mpsc::UnboundedSender<SystemNotificationResponse>,
    ) -> std::io::Result<Self> {
        // The channel has room for one more from each sender, and there is one sender.
        let (commands, waiting) = mpsc::channel(MAX_WAITING_COMMANDS - 1);
        let (stop, stopped) = oneshot::channel();
        thread::Builder::new()
            .name("gpui-notify".to_string())
            .spawn(move || {
                let client = Client {
                    connect,
                    limits,
                    server: None,
                    tracked: Tracked::default(),
                    generation: 0,
                    responses,
                };
                let alarm = Cell::new(None);
                block_on(&alarm, client.run(&alarm, waiting, stopped));
            })?;
        Ok(Self {
            commands,
            _stop: stop,
        })
    }

    /// Whether the thread is gone, which only a panic does while there is a handle.
    pub(super) fn is_gone(&self) -> bool {
        self.commands.is_closed()
    }

    pub(super) fn show(&mut self, request: Request) {
        self.send(Command::Show(Box::new(request)));
    }

    pub(super) fn dismiss(&mut self, tag: SharedString) {
        self.send(Command::Dismiss(tag));
    }

    fn send(&mut self, command: Command) {
        if let Err(error) = self.commands.try_send(command) {
            let action = match error.into_inner() {
                Command::Show(_) => "show",
                Command::Dismiss(_) => "dismiss",
            };
            log::warn!("the notification server is stuck, so a notification to {action} is lost");
        }
    }
}

/// Runs `future` on this thread. It is also polled at the time in `alarm`, which it sets itself.
/// zbus has a thread that waits for its sockets, but no timer that can be used from outside.
fn block_on<T>(alarm: &Cell<Option<Instant>>, future: impl Future<Output = T>) -> T {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(thread::current())).into();
    let mut context = task::Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        match alarm.get() {
            Some(at) => thread::park_timeout(at.saturating_duration_since(Instant::now())),
            None => thread::park(),
        }
    }
}

/// A notification that the server still has, as far as it told.
struct TrackedNotification {
    tag: SharedString,
    id: ServerId,
    /// Tells its buttons from those of a notification that had the same id before.
    generation: u64,
    action_ids: Vec<SharedString>,
}

/// From the one shown first to the one shown last.
#[derive(Default)]
struct Tracked(VecDeque<TrackedNotification>);

impl Tracked {
    fn id(&self, tag: &SharedString) -> Option<&ServerId> {
        let mut tracked = self.0.iter();
        Some(&tracked.find(|tracked| tracked.tag == *tag)?.id)
    }

    fn insert(&mut self, notification: TrackedNotification) {
        self.0
            .retain(|other| other.tag != notification.tag && other.id != notification.id);
        if self.0.len() == MAX_TRACKED {
            self.0.pop_front();
        }
        self.0.push_back(notification);
    }

    fn remove(&mut self, tag: &SharedString) -> Option<ServerId> {
        let index = self.0.iter().position(|tracked| tracked.tag == *tag)?;
        Some(self.0.remove(index)?.id)
    }

    fn remove_server(&mut self, server: &str) {
        self.0.retain(|tracked| tracked.id.server != server);
    }

    /// The response that an action of a notification stands for.
    fn response(&self, id: &ServerId, action: &str) -> Option<SystemNotificationResponse> {
        // Other applications' notifications are announced too.
        let tracked = self.0.iter().find(|tracked| tracked.id == *id)?;
        let action_id = if action == DEFAULT_ACTION {
            None
        } else {
            let mut action_ids = tracked.action_ids.iter().enumerate();
            let known =
                action_ids.find(|(index, _)| action_key(tracked.generation, *index) == action);
            let Some((_, action_id)) = known else {
                // Most likely the notification was replaced just now.
                log::debug!("system notification returned unknown action {action:?}");
                return None;
            };
            Some(action_id.clone())
        };
        Some(SystemNotificationResponse {
            tag: tracked.tag.clone(),
            action_id,
        })
    }
}

/// What the thread runs.
struct Client<S, C> {
    connect: C,
    limits: Limits,
    server: Option<S>,
    tracked: Tracked,
    /// Counts the notifications that were sent.
    generation: u64,
    responses: mpsc::UnboundedSender<SystemNotificationResponse>,
}

impl<S: NotificationServer, C: AsyncFnMut() -> anyhow::Result<S>> Client<S, C> {
    /// Runs until the handle is dropped, which resolves `stopped`, and what it sent before is done.
    async fn run(
        mut self,
        alarm: &Cell<Option<Instant>>,
        mut commands: mpsc::Receiver<Command>,
        mut stopped: oneshot::Receiver<()>,
    ) {
        let limits = self.limits;
        // When to give up on everything, once the handle is dropped.
        let mut end = None;
        loop {
            let next = match &mut self.server {
                None => Either::Left(commands.next().await),
                Some(server) => {
                    let event = pin!(server.next_event());
                    match select(commands.next(), event).await {
                        Either::Left((command, _)) => Either::Left(command),
                        Either::Right((event, _)) => Either::Right(event),
                    }
                }
            };
            let command = match next {
                Either::Left(Some(command)) => command,
                Either::Left(None) => return,
                Either::Right(event) => {
                    self.handle(event);
                    continue;
                }
            };
            self.handle_waiting_events();

            let deadline = Instant::now() + limits.command;
            let too_late = poll_fn(|context| {
                if end.is_none() && stopped.poll_unpin(context).is_ready() {
                    end = Some(Instant::now() + limits.after_drop);
                }
                let until = end.map_or(deadline, |end| deadline.min(end));
                alarm.set(Some(until));
                if Instant::now() < until {
                    return Poll::Pending;
                }
                Poll::Ready(())
            });
            let result = match select(pin!(self.execute(&command)), too_late).await {
                Either::Left((result, _)) => Some(result),
                Either::Right(_) => None,
            };
            alarm.set(None);
            let error = match result {
                Some(Ok(())) => continue,
                Some(Err(error)) => error,
                None => {
                    if end.is_some() {
                        log::warn!("the notification server is stuck, so the thread gives up");
                        return;
                    }
                    self.handle_waiting_events();
                    // It may be in the middle of a message, and nothing else can be sent then.
                    self.disconnect();
                    anyhow::anyhow!("no answer within {:?}", limits.command)
                }
            };
            match command {
                Command::Show(_) => log::warn!("failed to show system notification: {error:#}"),
                // Most likely it closed just now.
                Command::Dismiss(_) => {
                    log::debug!("failed to dismiss system notification: {error:#}");
                }
            }
        }
    }

    /// Handles the events that are there already, so that a command doesn't go to a notification
    /// that is gone.
    fn handle_waiting_events(&mut self) {
        while let Some(server) = &mut self.server
            && let Some(event) = server.next_event().now_or_never()
        {
            self.handle(event);
        }
    }

    fn handle(&mut self, event: Option<ServerEvent>) {
        match event {
            Some(event) => _ = self.apply(&event),
            None => self.disconnect(),
        }
    }

    /// Returns whether the event was about a notification that is known.
    fn apply(&mut self, event: &ServerEvent) -> bool {
        let known = self.tracked.0.len();
        match event {
            ServerEvent::ActionInvoked { id, action } => {
                let response = self.tracked.response(id, action);
                return response
                    .map(|response| self.responses.unbounded_send(response).ok())
                    .is_some();
            }
            ServerEvent::Closed(id) => self.tracked.0.retain(|tracked| tracked.id != *id),
            ServerEvent::ServerGone(server) => self.tracked.remove_server(server),
        }
        self.tracked.0.len() < known
    }

    /// Drops the connection. The next notification makes a new one.
    fn disconnect(&mut self) {
        self.server = None;
        self.tracked.0.clear();
    }

    async fn execute(&mut self, command: &Command) -> anyhow::Result<()> {
        match command {
            Command::Show(request) => self.show(request).await,
            Command::Dismiss(tag) => self.dismiss(tag).await,
        }
    }

    async fn show(&mut self, request: &Request) -> anyhow::Result<()> {
        let had_connection = self.server.is_some();
        let result = self.try_show(request).await;
        // A bus that went away while nothing was sent may be back.
        if had_connection && self.server.is_none() {
            return self.try_show(request).await;
        }
        result
    }

    async fn try_show(&mut self, request: &Request) -> anyhow::Result<()> {
        let mut server = match &mut self.server {
            Some(server) => server,
            None => self.server.insert((self.connect)().await?),
        };
        self.generation += 1;
        let generation = self.generation;
        let notification = &request.notification;
        let replaced = self.tracked.id(&notification.tag).cloned();
        let mut shown = server.notify(generation, replaced.as_ref(), request).await;
        if let (Ok(None), Some(replaced)) = (&shown, &replaced) {
            // Another server may be there by now, which never had that one.
            self.handle_waiting_events();
            self.tracked.remove_server(&replaced.server);
            server = self.server.as_mut().context("the connection is lost")?;
            shown = server.notify(generation, None, request).await;
        }
        let shown = match shown {
            Ok(shown) => shown,
            Err(error) => {
                if !server.is_connected() {
                    self.disconnect();
                }
                return Err(error);
            }
        };
        let Some(Shown { id, earlier }) = shown else {
            anyhow::bail!("there is no notification server");
        };
        // Most of this is about earlier notifications. A server may also be quick to tell about the
        // new one, which isn't known yet.
        let mut unknown = earlier;
        unknown.retain(|event| !self.apply(event));
        let action_ids = notification.actions.iter().map(|action| action.id.clone());
        self.tracked.insert(TrackedNotification {
            tag: notification.tag.clone(),
            id,
            generation,
            action_ids: action_ids.collect(),
        });
        for event in unknown {
            self.apply(&event);
        }
        Ok(())
    }

    async fn dismiss(&mut self, tag: &SharedString) -> anyhow::Result<()> {
        let (Some(id), Some(server)) = (self.tracked.remove(tag), &mut self.server) else {
            return Ok(());
        };
        let result = server.close(&id).await;
        if result.is_err() && !server.is_connected() {
            self.disconnect();
        }
        result
    }
}

#[cfg(test)]
mod tests;
