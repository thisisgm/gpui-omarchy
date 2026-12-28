//! A Unix domain socket that only its owner can use.

use std::{
    ffi::OsString,
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsRawFd as _, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags, Stat},
    io::Errno,
    net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, sockopt::socket_peercred},
    process::getuid,
};

use super::{
    RpcError, Session, protocol,
    transport::{LineBuffer, LineTooLong},
};

/// How many clients may be connected at once. More wait until one leaves.
const MAX_CLIENTS: usize = 8;
/// How many bytes a client may leave unread before its next requests wait.
const MAX_UNREAD: usize = 1 << 20;
/// How long clients have to read the last answers after one of them quits.
const LINGER: Duration = Duration::from_secs(1);

pub(super) struct InspectSocket {
    listener: UnixListener,
    file: SocketFile,
}

/// The file of a bound socket. Dropping it removes the file.
struct SocketFile {
    directory: OwnedFd,
    name: OsString,
    /// The device and inode, so that a file which took the socket's place isn't removed.
    identity: (u64, u64),
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if stat(&self.directory, &self.name)
            .is_ok_and(|stat| stat.is_some_and(|stat| identity(&stat) == self.identity))
        {
            let _ = rustix::fs::unlinkat(&self.directory, &self.name, AtFlags::empty());
        }
    }
}

fn identity(stat: &Stat) -> (u64, u64) {
    #[allow(
        clippy::unnecessary_cast,
        reason = "the types depend on the architecture"
    )]
    (stat.st_dev as u64, stat.st_ino as u64)
}

/// Looks at a file without following it if it is a symbolic link.
fn stat(directory: &OwnedFd, name: &OsString) -> Result<Option<Stat>> {
    match rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl InspectSocket {
    pub fn bind(path: &Path) -> Result<Self> {
        Self::try_bind(path).with_context(|| format!("opening the socket {}", path.display()))
    }

    fn try_bind(path: &Path) -> Result<Self> {
        let name = path.file_name().context("the path names no file")?;
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let directory = rustix::fs::openat2(
            rustix::fs::CWD,
            parent,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|error| match error {
            Errno::LOOP => anyhow::anyhow!("{} goes through a symbolic link", parent.display()),
            error => error.into(),
        })?;
        // The directory can't be exchanged under this path, and long paths fit an address.
        let address = SocketAddrUnix::new(
            PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd())).join(name),
        )?;

        remove_stale(&directory, name.to_owned(), &address)?;
        let socket = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )?;
        // The file takes its mode from the socket, so no other user can open it even for a moment.
        rustix::fs::fchmod(&socket, Mode::RUSR | Mode::WUSR)?;
        rustix::net::bind(&socket, &address)?;
        let created = stat(&directory, &name.to_owned())?.context("the socket is gone")?;
        let file = SocketFile {
            directory,
            name: name.to_owned(),
            identity: identity(&created),
        };
        ensure!(
            FileType::from_raw_mode(created.st_mode) == FileType::Socket
                && created.st_uid == getuid().as_raw()
                && !Mode::from_raw_mode(created.st_mode).intersects(Mode::RWXG | Mode::RWXO),
            "other users could open the socket"
        );
        rustix::net::listen(&socket, MAX_CLIENTS as i32)?;
        Ok(Self {
            listener: UnixListener::from(socket),
            file,
        })
    }

    /// Answers every client until one quits.
    pub fn serve(self, session: &mut Session) -> Result<()> {
        let Self { listener, file } = self;
        let mut clients: Vec<Client> = Vec::new();
        while !session.has_quit() {
            wait(Some(&listener), &clients, None)?;
            while clients.len() < MAX_CLIENTS
                && let Some(client) = accept(&listener)?
            {
                clients.extend(client);
            }
            clients.retain_mut(|client| client.serve(session).unwrap_or(false));
        }
        drop(file);

        let deadline = Instant::now() + LINGER;
        clients.retain(|client| !client.output.is_empty());
        while !clients.is_empty()
            && let Some(left) = deadline.checked_duration_since(Instant::now())
        {
            wait(None, &clients, Some(left))?;
            clients.retain_mut(|client| client.flush().is_ok() && !client.output.is_empty());
        }
        Ok(())
    }
}

/// Removes a socket that this user's earlier process left behind, and refuses anything else.
fn remove_stale(directory: &OwnedFd, name: OsString, address: &SocketAddrUnix) -> Result<()> {
    let Some(existing) = stat(directory, &name)? else {
        return Ok(());
    };
    ensure!(
        FileType::from_raw_mode(existing.st_mode) == FileType::Socket
            && existing.st_uid == getuid().as_raw(),
        "the file exists and isn't a socket of this user"
    );
    let probe = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match rustix::net::connect(&probe, address) {
        Err(Errno::CONNREFUSED) => {
            rustix::fs::unlinkat(directory, &name, AtFlags::empty())?;
            Ok(())
        }
        // A full queue of connections also shows that a process listens.
        Ok(()) | Err(Errno::AGAIN) => bail!("another process listens on it"),
        Err(error) => Err(error.into()),
    }
}

/// Waits until a client connects, sends something, or takes what it is sent.
fn wait(
    listener: Option<&UnixListener>,
    clients: &[Client],
    timeout: Option<Duration>,
) -> Result<()> {
    let mut events: Vec<PollFd> = clients
        .iter()
        .map(|client| PollFd::new(&client.stream, client.interest()))
        .collect();
    if let Some(listener) = listener.filter(|_| clients.len() < MAX_CLIENTS) {
        events.push(PollFd::new(listener, PollFlags::IN));
    }
    let timeout = timeout.map(Timespec::try_from).transpose()?;
    match poll(&mut events, timeout.as_ref()) {
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Takes the next connection. The inner option is `None` if it came from another user.
fn accept(listener: &UnixListener) -> Result<Option<Option<Client>>> {
    let stream = match listener.accept() {
        Ok((stream, _)) => stream,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        // The client gave up while it waited.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
            ) =>
        {
            return Ok(Some(None));
        }
        Err(error) => return Err(error.into()),
    };
    // The file's mode keeps other users out, except for root and whoever got the socket passed.
    if socket_peercred(&stream)?.uid != getuid() {
        return Ok(Some(None));
    }
    stream.set_nonblocking(true)?;
    Ok(Some(Some(Client {
        stream,
        input: LineBuffer::default(),
        output: Vec::new(),
        is_ending: false,
    })))
}

struct Client {
    stream: UnixStream,
    input: LineBuffer,
    output: Vec<u8>,
    /// Whether nothing more is read, and the connection ends once `output` is written.
    is_ending: bool,
}

impl Client {
    fn interest(&self) -> PollFlags {
        let mut interest = PollFlags::empty();
        if !self.is_ending && self.output.len() < MAX_UNREAD {
            interest |= PollFlags::IN;
        }
        if !self.output.is_empty() {
            interest |= PollFlags::OUT;
        }
        interest
    }

    /// Reads, answers and writes as much as is possible now. Returns whether to go on.
    fn serve(&mut self, session: &mut Session) -> io::Result<bool> {
        loop {
            self.answer(session);
            self.flush()?;
            if session.has_quit() || self.output.len() >= MAX_UNREAD {
                break;
            }
            // Lines are left if the client read too little for a while. No event announces them.
            if !self.input.has_unread() && !self.receive()? {
                break;
            }
        }
        Ok(!self.is_ending || !self.output.is_empty() || self.input.has_unread())
    }

    /// Answers the lines that arrived, while the client reads the answers.
    fn answer(&mut self, session: &mut Session) {
        while !session.has_quit() && self.output.len() < MAX_UNREAD {
            match self.input.next_line() {
                Ok(Some(line)) => {
                    if !line.trim_ascii().is_empty()
                        && let Some(response) = protocol::answer(session, &line)
                    {
                        self.output.extend(response);
                    }
                }
                Ok(None) => return,
                Err(LineTooLong) => {
                    self.output
                        .extend(protocol::error_line(RpcError::too_long()));
                    self.input = LineBuffer::default();
                    self.is_ending = true;
                    return;
                }
            }
        }
    }

    /// Reads once. Returns whether anything arrived.
    fn receive(&mut self) -> io::Result<bool> {
        if self.is_ending {
            return Ok(false);
        }
        let mut bytes = [0; 16 * 1024];
        match self.stream.read(&mut bytes) {
            Ok(0) => {
                self.is_ending = true;
                Ok(false)
            }
            Ok(count) => {
                self.input.push(&bytes[..count]);
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Writes as much as the client takes now.
    fn flush(&mut self) -> io::Result<()> {
        while !self.output.is_empty() {
            match self.stream.write(&self.output) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => {
                    self.output.drain(..count);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
