use anyhow::Context as _;
use std::{
    io::{BufRead as _, BufReader},
    process::{Child, Stdio},
};

/// A session bus of its own for a test, which ends with it.
pub(crate) struct TestBus(Child);

impl TestBus {
    #[expect(
        clippy::disallowed_methods,
        reason = "this integration test owns and reaps a real D-Bus daemon"
    )]
    pub(crate) fn start() -> anyhow::Result<(Self, String)> {
        let child = gpui_util::new_std_command("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut bus = Self(child);
        let stdout = bus
            .0
            .stdout
            .take()
            .context("missing D-Bus address output")?;
        let mut address = String::new();
        BufReader::new(stdout).read_line(&mut address)?;
        Ok((bus, address.trim().to_owned()))
    }
}

#[cfg(feature = "notifications")]
impl TestBus {
    /// Stops the bus from doing anything, or lets it go on. Its sockets stay open.
    pub(crate) fn set_paused(&self, paused: bool) -> anyhow::Result<()> {
        let signal = if paused { libc::SIGSTOP } else { libc::SIGCONT };
        // SAFETY: the child isn't reaped before this is dropped, so the id is still its own.
        let result = unsafe { libc::kill(self.0.id() as libc::pid_t, signal) };
        anyhow::ensure!(result == 0, std::io::Error::last_os_error());
        Ok(())
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        if let Err(error) = self.0.kill() {
            log::warn!("failed to stop test D-Bus daemon: {error}");
        }
        if let Err(error) = self.0.wait() {
            log::warn!("failed to reap test D-Bus daemon: {error}");
        }
    }
}
