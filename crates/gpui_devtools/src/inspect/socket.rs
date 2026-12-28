//! A Unix domain socket that only its owner can use.

use std::{
    ffi::{OsStr, OsString},
    hash::{BuildHasher as _, RandomState},
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsRawFd as _, OwnedFd},
        linux::net::SocketAddrExt as _,
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat},
    io::Errno,
    net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, sockopt::socket_peercred},
    path::Arg,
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
    // Dropped before the listener, which keeps the file's inode from being used again.
    file: SocketFile,
    listener: UnixListener,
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
        let _ = remove(&self.directory, &self.name, self.identity);
    }
}

/// Removes a file unless another one has its name now. Returns whether it did.
fn remove(directory: &OwnedFd, name: &OsStr, file: (u64, u64)) -> Result<bool> {
    match stat(directory, name)? {
        Some(found) if identity(&found) == file => move_and_remove(directory, name, file),
        _ => Ok(false),
    }
}

/// Nothing removes a file only if it is a certain one, and a name can change hands between a check
/// and the removal. So whatever has the name is first moved to where nobody else looks, and moved
/// back if it is another file.
fn move_and_remove(directory: &OwnedFd, name: &OsStr, file: (u64, u64)) -> Result<bool> {
    let private = PrivateDirectory::new(directory)?;
    rename((directory, name), (&private.directory, PRIVATE_FILE))?;
    if private.remove(file)? {
        return Ok(true);
    }
    rename((&private.directory, PRIVATE_FILE), (directory, name))
        .with_context(|| format!("a file was left in {}", private.name))?;
    Ok(false)
}

/// The name of the only file in a [`PrivateDirectory`].
const PRIVATE_FILE: &str = "socket";

/// A new directory that only this user can enter, for a file whose name must not change hands. It
/// has a random name. Dropping it removes the directory if it is empty.
struct PrivateDirectory<'a> {
    parent: &'a OwnedFd,
    name: String,
    directory: OwnedFd,
}

impl<'a> PrivateDirectory<'a> {
    fn new(parent: &'a OwnedFd) -> Result<Self> {
        let name = format!(".{}", random_name());
        rustix::fs::mkdirat(parent, &name, Mode::RWXU)?;
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let directory = rustix::fs::openat(parent, &name, flags, Mode::empty())?;
        // The umask may have taken some of the owner's rights.
        rustix::fs::fchmod(&directory, Mode::RWXU)?;
        Ok(Self {
            parent,
            name,
            directory,
        })
    }

    /// Removes the file in here if it is this one. Returns whether it did.
    fn remove(&self, file: (u64, u64)) -> Result<bool> {
        let is_file =
            stat(&self.directory, PRIVATE_FILE)?.is_some_and(|found| identity(&found) == file);
        if is_file {
            rustix::fs::unlinkat(&self.directory, PRIVATE_FILE, AtFlags::empty())?;
        }
        Ok(is_file)
    }
}

impl Drop for PrivateDirectory<'_> {
    fn drop(&mut self) {
        let _ = rustix::fs::unlinkat(self.parent, &self.name, AtFlags::REMOVEDIR);
    }
}

/// Renames a file, given as a directory and a name in it, unless the new name is taken.
fn rename(
    (from_directory, from): (&OwnedFd, impl Arg),
    (to_directory, to): (&OwnedFd, impl Arg),
) -> Result<()> {
    let flags = RenameFlags::NOREPLACE;
    rustix::fs::renameat_with(from_directory, from, to_directory, to, flags)?;
    Ok(())
}

fn random_name() -> String {
    format!("gpui-inspect-{:016x}", RandomState::new().hash_one(()))
}

/// A path to an open file that stays right when the file is renamed, and fits a socket's address.
fn fd_path(file: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn identity(stat: &Stat) -> (u64, u64) {
    #[allow(
        clippy::unnecessary_cast,
        reason = "the types depend on the architecture"
    )]
    (stat.st_dev as u64, stat.st_ino as u64)
}

fn is_own_socket(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Socket && stat.st_uid == getuid().as_raw()
}

/// Looks at a file without following it if it is a symbolic link.
fn stat(directory: &OwnedFd, name: impl Arg) -> Result<Option<Stat>> {
    match rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl InspectSocket {
    pub fn bind(path: &Path) -> Result<Self> {
        Self::try_bind(path, || ())
            .with_context(|| format!("opening the socket {}", path.display()))
    }

    /// Calls `bound` as soon as the socket has a file, for tests that interfere then.
    fn try_bind(path: &Path, bound: impl FnOnce()) -> Result<Self> {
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

        let address = SocketAddrUnix::new(fd_path(&directory).join(name))?;
        remove_stale(&directory, name, &address)?;
        let socket = unix_socket()?;
        // The file takes its mode from the socket, so no other user can open it even for a moment.
        rustix::fs::fchmod(&socket, Mode::RUSR | Mode::WUSR)?;
        // The socket gets its name only once it listens and its file was found to be its own.
        let private = PrivateDirectory::new(&directory)?;
        let address = fd_path(&private.directory).join(PRIVATE_FILE);
        rustix::net::bind(&socket, &SocketAddrUnix::new(address)?)?;
        bound();
        rustix::net::listen(&socket, MAX_CLIENTS as i32)?;
        let listener = UnixListener::from(socket);
        let own = identity_of_bound(&private.directory, PRIVATE_FILE, &listener)?;
        if let Err(error) = rename((&private.directory, PRIVATE_FILE), (&directory, name)) {
            let _ = private.remove(own);
            return Err(error);
        }
        drop(private);
        let file = SocketFile {
            directory,
            name: name.to_owned(),
            identity: own,
        };
        ensure!(
            stat(&file.directory, name)?.is_some_and(|found| identity(&found) == own),
            "another file took the socket's place"
        );
        Ok(Self { file, listener })
    }

    /// Answers every client until one quits.
    pub fn serve(self, session: &mut Session) -> Result<()> {
        let Self { listener, file } = self;
        let mut clients: Vec<Client> = Vec::new();
        while !session.has_quit() {
            // No event announces a line that already arrived.
            let is_ready = clients.iter().any(Client::has_work);
            wait(
                Some(&listener),
                &clients,
                is_ready.then_some(Duration::ZERO),
            )?;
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

fn unix_socket() -> Result<OwnedFd> {
    Ok(rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?)
}

/// Returns the identity of a file after showing that `listener` is bound to it. Two sockets of one
/// user look the same, so this connects to the file and expects the connection at the listener.
/// The file keeps its inode as long as the listener is open.
fn identity_of_bound(
    directory: &OwnedFd,
    name: &str,
    listener: &UnixListener,
) -> Result<(u64, u64)> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = rustix::fs::openat(directory, name, flags, Mode::empty())?;
    let found = rustix::fs::fstat(&file)?;
    ensure!(
        is_own_socket(&found) && Mode::from_raw_mode(found.st_mode) == Mode::RUSR | Mode::WUSR,
        "the file isn't a socket that only this user can open"
    );
    // Its address tells the probe from any other client. No two open sockets have the same one.
    let probe = unix_socket()?;
    let probe_name = random_name();
    let probe_address = SocketAddrUnix::new_abstract_name(probe_name.as_bytes())?;
    rustix::net::bind(&probe, &probe_address)?;
    // This path leads to the open file, whatever has its name by now.
    rustix::net::connect(&probe, &SocketAddrUnix::new(fd_path(&file))?)?;
    while let Ok((_, client)) = listener.accept() {
        if client.as_abstract_name() == Some(probe_name.as_bytes()) {
            return Ok(identity(&found));
        }
    }
    bail!("another socket took the place of the file")
}

/// Removes a socket that this user's earlier process left behind, and refuses anything else.
fn remove_stale(directory: &OwnedFd, name: &OsStr, address: &SocketAddrUnix) -> Result<()> {
    // Kept open, so that no other file gets the same inode meanwhile.
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let existing = match rustix::fs::openat(directory, name, flags, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(()),
        existing => existing?,
    };
    let found = rustix::fs::fstat(&existing)?;
    ensure!(
        is_own_socket(&found),
        "the file exists and isn't a socket of this user"
    );
    let probe = unix_socket()?;
    match rustix::net::connect(&probe, address) {
        Err(Errno::CONNREFUSED) => {
            ensure!(
                remove(directory, name, identity(&found))?,
                "another process replaced the file"
            );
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

    /// Whether a line may wait for an answer, and the client reads the answers.
    fn has_work(&self) -> bool {
        self.input.has_unread() && self.output.len() < MAX_UNREAD
    }

    /// Takes a turn: reads at most once and answers at most one line, so that a client which never
    /// stops sending doesn't keep the others waiting. Returns whether to go on.
    fn serve(&mut self, session: &mut Session) -> io::Result<bool> {
        self.flush()?;
        if !session.has_quit() && self.output.len() < MAX_UNREAD {
            if !self.input.has_unread() {
                self.receive()?;
            }
            self.answer(session);
            self.flush()?;
        }
        Ok(!self.is_ending || !self.output.is_empty() || self.input.has_unread())
    }

    /// Answers the next line, if all of it has arrived.
    fn answer(&mut self, session: &mut Session) {
        match self.input.next_line() {
            Ok(Some(line)) => {
                if !line.trim_ascii().is_empty()
                    && let Some(response) = protocol::answer(session, &line)
                {
                    self.output.extend(response);
                }
            }
            Ok(None) => {}
            Err(LineTooLong) => {
                self.output
                    .extend(protocol::error_line(RpcError::too_long()));
                self.input = LineBuffer::default();
                self.is_ending = true;
            }
        }
    }

    /// Reads once, if anything arrived.
    fn receive(&mut self) -> io::Result<()> {
        if self.is_ending {
            return Ok(());
        }
        let mut bytes = [0; 16 * 1024];
        match self.stream.read(&mut bytes) {
            Ok(0) => self.is_ending = true,
            Ok(count) => self.input.push(&bytes[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    };

    use super::*;

    /// The names and contents of the files in a directory.
    fn files(directory: &Path) -> Vec<(OsString, String)> {
        fs::read_dir(directory)
            .expect("the directory can be read")
            .map(|entry| {
                let entry = entry.expect("the directory can be read");
                let content = fs::read_to_string(entry.path()).expect("it is a regular file");
                (entry.file_name(), content)
            })
            .collect()
    }

    /// The path of the only file below a directory.
    fn only_file(directory: &Path) -> PathBuf {
        let mut path = directory.to_owned();
        while path.is_dir() {
            let entries: Vec<_> = fs::read_dir(&path)
                .expect("the directory can be read")
                .map(|entry| entry.expect("the directory can be read").path())
                .collect();
            let [entry] = entries.as_slice() else {
                panic!("{} has {} entries", path.display(), entries.len());
            };
            path = entry.clone();
        }
        path
    }

    #[test]
    fn a_file_that_replaces_the_socket_before_it_is_checked_survives() {
        let directory = tempfile::tempdir().expect("a directory");
        let replace_socket = || {
            let path = only_file(directory.path());
            fs::remove_file(&path).expect("the socket was bound");
            fs::write(&path, "keep").expect("the file can be written");
        };
        let path = directory.path().join("inspect.sock");
        assert!(InspectSocket::try_bind(&path, replace_socket).is_err());
        let content = fs::read_to_string(only_file(directory.path()));
        assert_eq!(content.expect("it is a regular file"), "keep");
    }

    /// Nothing in the attributes of the other socket's file tells the two apart.
    #[test]
    fn another_socket_that_replaces_the_socket_before_it_is_checked_survives() {
        let directory = tempfile::tempdir().expect("a directory");
        let mut other = None;
        let replace_socket = || {
            let path = only_file(directory.path());
            fs::remove_file(&path).expect("the socket was bound");
            let listener = UnixListener::bind(&path).expect("the name is free");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("it is our file");
            let inode = fs::metadata(&path).expect("the file exists").ino();
            other = Some((listener, path, inode));
        };
        let path = directory.path().join("inspect.sock");
        let bound = InspectSocket::try_bind(&path, replace_socket);
        assert!(bound.is_err(), "the other socket was taken for this one");
        drop(bound);

        let (_listener, other_path, inode) = other.expect("the socket was replaced");
        assert_eq!(only_file(directory.path()), other_path);
        let found = fs::metadata(&other_path).expect("the other socket survives");
        assert_eq!((found.ino(), found.mode() & 0o777), (inode, 0o600));
        UnixStream::connect(&other_path).expect("the other socket still listens");
    }

    #[test]
    fn a_socket_leaves_nothing_behind() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("inspect.sock");
        let socket = InspectSocket::bind(&path).expect("the name is free");
        assert_eq!(only_file(directory.path()), path);
        drop(socket);
        assert!(files(directory.path()).is_empty());
    }

    #[test]
    fn a_file_that_takes_the_name_of_the_socket_survives() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("inspect.sock");
        let expected = [(OsString::from("inspect.sock"), "keep".to_owned())];

        let take_name = || fs::write(&path, "keep").expect("the file can be written");
        assert!(InspectSocket::try_bind(&path, take_name).is_err());
        assert_eq!(files(directory.path()), expected);

        fs::remove_file(&path).expect("the file exists");
        let socket = InspectSocket::bind(&path).expect("the name is free");
        fs::remove_file(&path).expect("the socket exists");
        fs::write(&path, "keep").expect("the file can be written");
        drop(socket);
        assert_eq!(files(directory.path()), expected);
    }

    #[test]
    fn a_file_that_takes_the_name_after_the_check_is_moved_back() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("inspect.sock");
        let name = OsStr::new("inspect.sock");
        fs::write(&path, "keep")?;
        let file = fs::metadata(&path)?;
        let opened = OwnedFd::from(fs::File::open(directory.path())?);

        assert!(!move_and_remove(
            &opened,
            name,
            (file.dev(), file.ino() + 1)
        )?);
        assert_eq!(
            files(directory.path()),
            [(name.to_owned(), "keep".to_owned())]
        );
        assert!(move_and_remove(&opened, name, (file.dev(), file.ino()))?);
        assert!(files(directory.path()).is_empty());
        Ok(())
    }
}
