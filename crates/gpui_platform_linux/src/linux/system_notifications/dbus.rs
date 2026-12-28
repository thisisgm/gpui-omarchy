//! The XDG notifications D-Bus interface.

use super::{
    DEFAULT_ACTION, action_key,
    worker::{NotificationServer, Request, ServerEvent, ServerId},
};
use anyhow::Context as _;
use ashpd::zbus::{
    self, Connection, MatchRule, Message, MessageStream, connection, message::Type, zvariant::Value,
};
use futures::{
    StreamExt as _,
    future::{Either, select, try_join},
    stream,
};
use std::{collections::HashMap, pin::pin, time::Duration};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";
const BUS: &str = "org.freedesktop.DBus";

/// How long the server may take to answer. The bus may have to start it first.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Signals that can wait while a call is underway. No reply is read while there is no room.
const MAX_WAITING_SIGNALS: usize = 256;

pub(super) struct DbusServer {
    connection: Connection,
    signals: stream::Select<MessageStream, MessageStream>,
}

impl DbusServer {
    /// Connects to the bus at `address`, or to the session bus.
    pub(super) async fn connect(address: Option<&str>) -> anyhow::Result<Self> {
        let builder = match address {
            Some(address) => connection::Builder::address(address),
            None => connection::Builder::session(),
        };
        // An executor of its own would be one more thread. `drive` takes its place.
        let connection = builder?
            .internal_executor(false)
            .method_timeout(CALL_TIMEOUT)
            .build()
            .await
            .context("no connection to the session bus")?;
        let from_server = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface(INTERFACE)?
            .path(PATH)?
            .build();
        let owner_changes = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BUS)?
            .interface(BUS)?
            .member("NameOwnerChanged")?
            .arg(0, SERVICE)?
            .build();
        let subscribe =
            |rule| MessageStream::for_match_rule(rule, &connection, Some(MAX_WAITING_SIGNALS));
        let subscribed = try_join(subscribe(from_server), subscribe(owner_changes));
        let (from_server, owner_changes) = drive(&connection, subscribed).await?;
        Ok(Self {
            signals: stream::select(from_server, owner_changes),
            connection,
        })
    }
}

/// Runs the tasks of the connection, which read and write its socket, until `future` is done.
async fn drive<T>(connection: &Connection, future: impl Future<Output = T>) -> T {
    let executor = connection.executor();
    let tasks = async {
        loop {
            executor.tick().await;
        }
    };
    match select(pin!(future), pin!(tasks)).await {
        Either::Left((output, _)) => output,
        Either::Right((never, _)) => never,
    }
}

impl NotificationServer for DbusServer {
    async fn notify(&mut self, replaces: u32, request: &Request) -> anyhow::Result<ServerId> {
        let notification = &request.notification;
        let keys = (0..notification.actions.len())
            .map(action_key)
            .collect::<Vec<_>>();
        let mut actions = vec![DEFAULT_ACTION, DEFAULT_ACTION];
        for (key, action) in keys.iter().zip(&notification.actions) {
            actions.extend([key.as_str(), action.label.as_ref()]);
        }
        let hints = [
            ("desktop-entry", &request.desktop_entry),
            ("activation-token", &request.activation_token),
        ];
        let hints = hints
            .into_iter()
            .filter_map(|(name, value)| Some((name, Value::from(value.as_deref()?))))
            .collect::<HashMap<_, _>>();
        let icon = "";
        // The server decides how long it shows.
        let expires_in = -1_i32;
        let body = (
            request.app_name.as_str(),
            replaces,
            icon,
            notification.title.as_ref(),
            notification.body.as_ref(),
            actions,
            hints,
            expires_in,
        );
        let connection = &self.connection;
        let call = connection.call_method(Some(SERVICE), PATH, Some(INTERFACE), "Notify", &body);
        let reply = drive(connection, call).await?;
        let id = reply.body().deserialize()?;
        let server = sender(&reply).context("the reply has no sender")?;
        Ok(ServerId { server, id })
    }

    async fn close(&mut self, id: u32) -> anyhow::Result<()> {
        let connection = &self.connection;
        let (method, body) = ("CloseNotification", (id,));
        let call = connection.call_method(Some(SERVICE), PATH, Some(INTERFACE), method, &body);
        drive(connection, call).await?;
        Ok(())
    }

    async fn next_event(&mut self) -> Option<ServerEvent> {
        let signals = &mut self.signals;
        let event = async {
            loop {
                let signal = signals.next().await?.ok()?;
                match server_event(&signal) {
                    Ok(Some(event)) => return Some(event),
                    Ok(None) => {}
                    Err(error) => log::debug!("odd signal from the notification server: {error}"),
                }
            }
        };
        drive(&self.connection, event).await
    }

    fn is_connected(&self) -> bool {
        !self.connection.is_closed()
    }
}

fn sender(message: &Message) -> Option<String> {
    Some(message.header().sender()?.to_string())
}

fn server_event(signal: &Message) -> zbus::Result<Option<ServerEvent>> {
    let header = signal.header();
    let (Some(member), Some(server)) = (header.member(), sender(signal)) else {
        return Ok(None);
    };
    let body = signal.body();
    Ok(match member.as_str() {
        "ActionInvoked" => {
            let (id, action) = body.deserialize()?;
            let id = ServerId { server, id };
            Some(ServerEvent::ActionInvoked { id, action })
        }
        "NotificationClosed" => {
            let (id, _reason): (u32, u32) = body.deserialize()?;
            Some(ServerEvent::Closed(ServerId { server, id }))
        }
        "NameOwnerChanged" => {
            let (_name, old, _new): (&str, String, &str) = body.deserialize()?;
            (!old.is_empty()).then_some(ServerEvent::ServerGone(old))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests;
