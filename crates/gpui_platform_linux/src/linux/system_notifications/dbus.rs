//! The XDG notifications D-Bus interface.

use super::{
    DEFAULT_ACTION, action_key,
    worker::{NotificationServer, Request, ServerEvent, ServerId, Shown},
};
use anyhow::Context as _;
use ashpd::zbus::{
    self, Address, Connection, MatchRule, Message, MessageStream, Variant,
    address::transport::{Transport, UnixSocket},
    connection,
    message::Type,
};
use futures::{StreamExt as _, future::try_join};
use std::{
    collections::{HashMap, VecDeque},
    ffi::CString,
    io, mem,
    num::NonZeroUsize,
    os::{
        fd::{AsRawFd as _, FromRawFd as _},
        unix::{ffi::OsStrExt as _, net::UnixStream},
    },
    time::Duration,
};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";
const BUS: &str = "org.freedesktop.DBus";

/// Signals that can wait while a call is underway. No reply is read while there is no room.
const MAX_WAITING_SIGNALS: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// How long to wait before the next attempt to connect to a bus whose queue is full.
const CONNECT_PAUSE: Duration = Duration::from_millis(20);

pub(super) struct DbusServer {
    connection: Connection,
    /// Everything that arrives, replies too. A stream for a match rule would keep the connection
    /// open: when it is dropped, it leaves a task to the connection that nothing runs any more.
    messages: MessageStream,
    waiting: VecDeque<ServerEvent>,
}

impl DbusServer {
    /// Connects to the bus at `address`, or to the session bus.
    pub(super) async fn connect(address: Option<&str>) -> anyhow::Result<Self> {
        let address = match address {
            Some(address) => address.try_into()?,
            None => Address::session()?,
        };
        let guid = address.guid().map(|guid| guid.to_owned());
        // Keep Unix-domain connection attempts cancelable and retry a full kernel queue.
        let builder = match socket_name(&address)? {
            Some(name) => {
                let stream = connect_unix(&name).await;
                let stream = stream.with_context(|| format!("no connection to {address}"))?;
                connection::Builder::unix_stream(stream)
            }
            None => connection::Builder::address(address),
        };
        let connection = builder
            .max_queued(MAX_WAITING_SIGNALS)
            .build()
            .await
            .context("no connection to the session bus")?;
        // zbus only checks this if it gets the address.
        anyhow::ensure!(
            guid.is_none_or(|guid| *connection.server_guid() == guid),
            "the bus is not the one in its address"
        );
        let from_server = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface(INTERFACE)
            .path(PATH)
            .build()?;
        let owner_changes = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BUS)
            .interface(BUS)
            .member("NameOwnerChanged")
            .arg(0, SERVICE)
            .build()?;
        let messages = MessageStream::from(&connection);
        let subscribe = async |rule: MatchRule<'_>| {
            let rule = (rule.to_string(),);
            let path = "/org/freedesktop/DBus";
            let call = connection.call_method(Some(BUS), path, Some(BUS), "AddMatch", &rule);
            call.await
        };
        let subscribed = try_join(subscribe(from_server), subscribe(owner_changes));
        subscribed.await?;
        Ok(Self {
            messages,
            connection,
            waiting: VecDeque::new(),
        })
    }
}

/// What the kernel calls the Unix socket at `address`, if zbus would connect to one.
fn socket_name(address: &Address) -> anyhow::Result<Option<Vec<u8>>> {
    let Transport::Unix(unix) = address.transport() else {
        return Ok(None);
    };
    Ok(match unix.path() {
        UnixSocket::File(path) => {
            Some(CString::new(path.as_os_str().as_bytes())?.into_bytes_with_nul())
        }
        #[cfg(target_os = "linux")]
        UnixSocket::Abstract(name) => Some([b"\0", name.as_bytes()].concat()),
        _ => None,
    })
}

/// Connects without ever blocking in the kernel. The socket is closed if the future is dropped.
async fn connect_unix(name: &[u8]) -> io::Result<UnixStream> {
    // SAFETY: zeros are valid for every field.
    let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
    if name.len() > address.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path of the socket is too long",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    let length = mem::offset_of!(libc::sockaddr_un, sun_path) + name.len();

    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: this takes no pointers.
    let socket = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
    if socket < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the socket was just opened, and nothing else owns it.
    let stream = unsafe { UnixStream::from_raw_fd(socket) };
    loop {
        // SAFETY: `address` is initialized for `length` bytes, and outlives the call.
        let result = unsafe {
            libc::connect(
                stream.as_raw_fd(),
                (&raw const address).cast(),
                length as libc::socklen_t,
            )
        };
        if result == 0 {
            return Ok(stream);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EISCONN) => return Ok(stream),
            // Linux says `EAGAIN` while the queue is full, and nothing tells when there is room.
            // The others are for a connection that is underway. The next call has its outcome.
            Some(libc::EAGAIN | libc::EINPROGRESS | libc::EALREADY | libc::EINTR) => {
                zruntime::SharedRuntime::current()?
                    .sleep(CONNECT_PAUSE)
                    .await;
            }
            _ => return Err(error),
        }
    }
}

impl NotificationServer for DbusServer {
    async fn notify(
        &mut self,
        generation: u64,
        replaces: Option<&ServerId>,
        request: &Request,
    ) -> anyhow::Result<Option<Shown>> {
        let notification = &request.notification;
        let keys = (0..notification.actions.len())
            .map(|index| action_key(generation, index))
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
            .filter_map(|(name, value)| Some((name, Variant::from(value.as_deref()?))))
            .collect::<HashMap<_, _>>();
        let icon = "";
        // The server decides how long it shows.
        let expires_in = -1_i32;
        let body = (
            request.app_name.as_str(),
            replaces.map_or(0, |replaced| replaced.id),
            icon,
            notification.title.as_ref(),
            notification.body.as_ref(),
            actions,
            hints,
            expires_in,
        );
        // A replacement must go to the same daemon and only retry after the bus
        // itself says that daemon is gone. zbus 6 converts well-known errors into
        // variants that do not carry the reply sender.
        let server = replaces.map_or(SERVICE, |replaced| &replaced.server);
        let call = Message::method_call(PATH, "Notify")
            .interface(INTERFACE)
            .destination(server)
            .build(&body)?;
        let serial = call.primary_header().serial_num();
        self.connection.send(&call).await?;
        while let Some(message) = self.messages.next().await {
            let message = message?;
            if message.header().reply_serial() == Some(serial) {
                return match message.message_type() {
                    Type::MethodReturn => {
                        let id = message.body().deserialize()?;
                        let server = sender(&message).context("the reply has no sender")?;
                        let earlier = self.waiting.drain(..).collect();
                        Ok(Some(Shown {
                            id: ServerId { server, id },
                            earlier,
                        }))
                    }
                    Type::Error if replaces.is_some() && is_gone(&message) => Ok(None),
                    _ => Err(zbus::Error::from(message).into()),
                };
            }
            if let Some(event) = server_event(&message) {
                self.waiting.push_back(event);
                if self.waiting.len() >= MAX_WAITING_SIGNALS.get() {
                    // Keep the events for the worker to dispatch before it resets this connection.
                    std::future::pending::<()>().await;
                }
            }
        }
        anyhow::bail!("the bus disconnected before replying to Notify");
    }

    async fn close(&mut self, id: &ServerId) -> anyhow::Result<()> {
        let connection = &self.connection;
        let (server, body) = (Some(id.server.as_str()), (id.id,));
        let method = "CloseNotification";
        let call = connection.call_method(server, PATH, Some(INTERFACE), method, &body);
        call.await?;
        Ok(())
    }

    async fn next_event(&mut self) -> Option<ServerEvent> {
        if let Some(event) = self.waiting.pop_front() {
            return Some(event);
        }
        loop {
            let message = self.messages.next().await?.ok()?;
            if let Some(event) = server_event(&message) {
                return Some(event);
            }
        }
    }

    fn is_connected(&self) -> bool {
        !self.connection.is_closed()
    }
}

fn sender(message: &Message) -> Option<String> {
    Some(message.header().sender()?.to_string())
}

/// Whether the bus answered that the server isn't there, or that it left without an answer.
fn is_gone(reply: &Message) -> bool {
    let header = reply.header();
    let name = header
        .error_name()
        .and_then(|name| name.as_str().strip_prefix("org.freedesktop.DBus.Error."));
    matches!(name, Some("ServiceUnknown" | "NameHasNoOwner" | "NoReply"))
        && header.sender().is_some_and(|sender| sender.as_str() == BUS)
}

/// What a message tells about the notifications of a server, if anything.
fn server_event(message: &Message) -> Option<ServerEvent> {
    parse_event(message).unwrap_or_else(|error| {
        log::debug!("odd signal from the notification server: {error}");
        None
    })
}

fn parse_event(message: &Message) -> zbus::Result<Option<ServerEvent>> {
    let header = message.header();
    let (Type::Signal, Some(interface), Some(member), Some(server)) = (
        message.message_type(),
        header.interface(),
        header.member(),
        sender(message),
    ) else {
        return Ok(None);
    };
    let from_path = |path: &str| header.path().is_some_and(|from| from.as_str() == path);
    let body = message.body();
    Ok(match (interface.as_str(), member.as_str()) {
        (INTERFACE, "ActionInvoked") if from_path(PATH) => {
            let (id, action) = body.deserialize()?;
            let id = ServerId { server, id };
            Some(ServerEvent::ActionInvoked { id, action })
        }
        (INTERFACE, "NotificationClosed") if from_path(PATH) => {
            let (id, _reason): (u32, u32) = body.deserialize()?;
            Some(ServerEvent::Closed(ServerId { server, id }))
        }
        (BUS, "NameOwnerChanged") if server == BUS => {
            let (name, old, _new): (&str, String, &str) = body.deserialize()?;
            (name == SERVICE && !old.is_empty()).then_some(ServerEvent::ServerGone(old))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests;
