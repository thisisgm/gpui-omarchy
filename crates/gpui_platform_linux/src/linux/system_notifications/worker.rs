//! The thread that talks to the notification server.

use super::{DEFAULT_ACTION, action_key};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::{Either, select},
};
use gpui::{SharedString, SystemNotification, SystemNotificationResponse};
use std::{collections::VecDeque, pin::pin};

/// Commands that wait for the thread, at most. A server that answers this slowly is stuck.
const MAX_WAITING_COMMANDS: usize = 64;

/// The most notifications that can be replaced, dismissed or answered at a time. Servers keep far
/// fewer on screen, and some never tell when one that they put in a list is gone.
const MAX_TRACKED: usize = 128;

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

/// A connection to the notification server.
pub(super) trait NotificationServer {
    /// Shows a notification, in place of the one with the id `replaces` unless that is 0.
    async fn notify(&mut self, replaces: u32, request: &Request) -> anyhow::Result<ServerId>;
    async fn close(&mut self, id: u32) -> anyhow::Result<()>;
    /// Waits for the next event, or returns `None` once the connection is lost. No event is lost
    /// if the future is dropped.
    async fn next_event(&mut self) -> Option<ServerEvent>;
    fn is_connected(&self) -> bool;
}

enum Command {
    Show(Box<Request>),
    Dismiss(SharedString),
}

/// The handle of the thread, which ends when this is dropped. Dropping doesn't wait for that: a
/// call that is underway may take until its timeout.
pub(super) struct Worker {
    commands: mpsc::Sender<Command>,
    _stop: oneshot::Sender<()>,
}

impl Worker {
    /// Starts the thread, which connects when it is first asked to show something.
    pub(super) fn start<S: NotificationServer>(
        connect: impl AsyncFnMut() -> anyhow::Result<S> + Send + 'static,
        responses: mpsc::UnboundedSender<SystemNotificationResponse>,
    ) -> std::io::Result<Self> {
        let (commands, waiting) = mpsc::channel(MAX_WAITING_COMMANDS);
        let (stop, stopped) = oneshot::channel();
        std::thread::Builder::new()
            .name("gpui-notify".to_string())
            .spawn(move || {
                let client = Client {
                    connect,
                    stopped,
                    server: None,
                    tracked: Tracked::default(),
                    responses,
                };
                ashpd::zbus::block_on(client.run(waiting));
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

/// A notification that the server still has, as far as it told.
struct TrackedNotification {
    tag: SharedString,
    id: ServerId,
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

    /// The response that an action of a notification stands for.
    fn response(&self, id: &ServerId, action: &str) -> Option<SystemNotificationResponse> {
        // Other applications' notifications are announced too.
        let tracked = self.0.iter().find(|tracked| tracked.id == *id)?;
        let action_id = if action == DEFAULT_ACTION {
            None
        } else {
            let mut action_ids = tracked.action_ids.iter().enumerate();
            let known = action_ids.find(|(index, _)| action_key(*index) == action);
            let Some((_, action_id)) = known else {
                log::warn!("system notification returned unknown action {action:?}");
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
    /// Resolves when the handle is dropped.
    stopped: oneshot::Receiver<()>,
    server: Option<S>,
    tracked: Tracked,
    responses: mpsc::UnboundedSender<SystemNotificationResponse>,
}

impl<S: NotificationServer, C: AsyncFnMut() -> anyhow::Result<S>> Client<S, C> {
    /// Runs until the handle is dropped and what it sent before is done.
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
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
            let result = match &command {
                Command::Show(request) => self.show(request).await,
                Command::Dismiss(tag) => self.dismiss(tag).await,
            };
            if let Err(error) = result {
                match command {
                    Command::Show(_) => log::warn!("failed to show system notification: {error:#}"),
                    // Most likely it closed just now.
                    Command::Dismiss(_) => {
                        log::debug!("failed to dismiss system notification: {error:#}");
                    }
                }
                // Waiting for a server that doesn't answer once per command could take minutes.
                if (&mut self.stopped).now_or_never().is_some() {
                    return;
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
            Some(ServerEvent::ActionInvoked { id, action }) => {
                if let Some(response) = self.tracked.response(&id, &action) {
                    self.responses.unbounded_send(response).ok();
                }
            }
            Some(ServerEvent::Closed(id)) => self.tracked.0.retain(|tracked| tracked.id != id),
            Some(ServerEvent::ServerGone(server)) => {
                self.tracked.0.retain(|tracked| tracked.id.server != server);
            }
            None => self.disconnect(),
        }
    }

    /// Drops the connection. The next notification makes a new one.
    fn disconnect(&mut self) {
        self.server = None;
        self.tracked.0.clear();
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
        if self.server.is_none() {
            // Connecting has no timeout of its own.
            let connecting = pin!((self.connect)());
            let server = match select(connecting, &mut self.stopped).await {
                Either::Left((server, _)) => server?,
                Either::Right(_) => anyhow::bail!("the application is quitting"),
            };
            self.server = Some(server);
        }
        let Some(server) = &mut self.server else {
            anyhow::bail!("there is no connection");
        };
        let notification = &request.notification;
        let replaces = self.tracked.id(&notification.tag).map_or(0, |id| id.id);
        match server.notify(replaces, request).await {
            Ok(id) => {
                let action_ids = notification.actions.iter().map(|action| action.id.clone());
                self.tracked.insert(TrackedNotification {
                    tag: notification.tag.clone(),
                    id,
                    action_ids: action_ids.collect(),
                });
                Ok(())
            }
            Err(error) => {
                if !server.is_connected() {
                    self.disconnect();
                }
                Err(error)
            }
        }
    }

    async fn dismiss(&mut self, tag: &SharedString) -> anyhow::Result<()> {
        let (Some(id), Some(server)) = (self.tracked.remove(tag), &mut self.server) else {
            return Ok(());
        };
        let result = server.close(id.id).await;
        if result.is_err() && !server.is_connected() {
            self.disconnect();
        }
        result
    }
}

#[cfg(test)]
mod tests;
