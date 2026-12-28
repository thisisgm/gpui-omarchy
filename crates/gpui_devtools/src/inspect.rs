//! Drives a [`Host`] with JSON-RPC 2.0, over a Unix domain socket or standard input and output.
//!
//! Each request, response, or batch is one line of JSON. The crate's README lists the methods.

mod methods;
mod protocol;
mod server;
#[cfg(target_os = "linux")]
mod socket;
mod transport;

use std::{io::Read as _, path::Path};

use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

pub use methods::{METHODS, Session};
pub use protocol::RpcError;
pub use server::Server;

/// The most bytes a request line, or a script, may have.
pub const MAX_REQUEST: usize = 1 << 20;
/// The most requests a batch may hold.
pub const MAX_BATCH: usize = 64;

/// A request of a script, which has no id.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScriptRequest {
    pub method: String,
    pub params: Option<Value>,
}

/// Reads a script: a JSON list of requests, or one request on each line.
pub(crate) fn read_script(path: &Path) -> Result<Vec<ScriptRequest>> {
    let read = || {
        let mut text = String::new();
        std::fs::File::open(path)?
            .take(MAX_REQUEST as u64 + 1)
            .read_to_string(&mut text)?;
        anyhow::Ok(text)
    };
    let text = read().with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        text.len() <= MAX_REQUEST,
        "{} is longer than {MAX_REQUEST} bytes",
        path.display()
    );
    if text.trim_start().starts_with('[') {
        return serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()));
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str(line)
                .with_context(|| format!("reading {}, line {}", path.display(), index + 1))
        })
        .collect()
}
