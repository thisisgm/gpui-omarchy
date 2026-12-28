use std::io;

use anyhow::Result;

use super::{Session, transport};
use crate::Endpoint;

/// A place where clients reach a [`Session`].
pub struct Server(Listener);

enum Listener {
    Stdio,
    #[cfg(target_os = "linux")]
    Socket(super::socket::InspectSocket),
}

impl Server {
    /// Prepares an endpoint. A socket takes connections from here on, and is removed when the
    /// server is dropped.
    pub fn bind(endpoint: &Endpoint) -> Result<Self> {
        Ok(Self(match endpoint {
            Endpoint::Stdio => Listener::Stdio,
            #[cfg(target_os = "linux")]
            Endpoint::Socket(path) => Listener::Socket(super::socket::InspectSocket::bind(path)?),
            #[cfg(not(target_os = "linux"))]
            Endpoint::Socket(_) => anyhow::bail!("sockets are only supported on Linux"),
        }))
    }

    /// Answers requests until a client quits, or standard input ends.
    pub fn serve(self, session: &mut Session) -> Result<()> {
        match self.0 {
            Listener::Stdio => {
                transport::serve_stream(session, io::stdin().lock(), io::stdout().lock())
            }
            #[cfg(target_os = "linux")]
            Listener::Socket(socket) => socket.serve(session),
        }
    }
}
