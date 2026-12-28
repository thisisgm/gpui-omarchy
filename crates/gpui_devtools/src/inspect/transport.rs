//! Lines of requests on a stream of bytes.

use std::io::{BufRead, Read as _, Write};

use anyhow::{Result, bail};

use super::{MAX_REQUEST, RpcError, Session, protocol};

/// Serves one client until it closes its end or quits.
pub(super) fn serve_stream(
    session: &mut Session,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> Result<()> {
    let mut line = Vec::new();
    while !session.has_quit() {
        line.clear();
        // One byte more than a line may have, to tell a long line from one that fits.
        let read = (&mut reader)
            .take(MAX_REQUEST as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        } else if line.len() > MAX_REQUEST {
            writer.write_all(&protocol::error_line(RpcError::too_long()))?;
            writer.flush()?;
            bail!("a request is longer than {MAX_REQUEST} bytes");
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        if let Some(response) = protocol::answer(session, &line) {
            writer.write_all(&response)?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Bytes that arrived, until they make a line.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct LineBuffer {
    bytes: Vec<u8>,
    /// How many bytes at the start are known to hold no line break.
    searched: usize,
}

/// The bytes so far are too many for a line.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq)]
pub(super) struct LineTooLong;

#[cfg(target_os = "linux")]
impl LineBuffer {
    pub fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// Takes the next line, without its line break, if all of it has arrived.
    pub fn next_line(&mut self) -> Result<Option<Vec<u8>>, LineTooLong> {
        let found = self.bytes[self.searched..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| self.searched + offset);
        if found.unwrap_or(self.bytes.len()) > MAX_REQUEST {
            return Err(LineTooLong);
        }
        let Some(end) = found else {
            self.searched = self.bytes.len();
            return Ok(None);
        };
        let rest = self.bytes.split_off(end + 1);
        let mut line = std::mem::replace(&mut self.bytes, rest);
        line.pop();
        self.searched = 0;
        Ok(Some(line))
    }

    /// Whether a line may still be in the buffer.
    pub fn has_unread(&self) -> bool {
        self.bytes.len() > self.searched
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_wherever_they_arrive() {
        let mut buffer = LineBuffer::default();
        buffer.push(b"on");
        assert_eq!(buffer.next_line(), Ok(None));
        assert!(!buffer.has_unread());
        buffer.push(b"e\n\ntwo\nthr");
        assert_eq!(buffer.next_line(), Ok(Some(b"one".to_vec())));
        assert_eq!(buffer.next_line(), Ok(Some(Vec::new())));
        assert!(buffer.has_unread());
        assert_eq!(buffer.next_line(), Ok(Some(b"two".to_vec())));
        assert_eq!(buffer.next_line(), Ok(None));
    }

    #[test]
    fn a_line_may_have_the_limit_and_no_more() {
        let mut buffer = LineBuffer::default();
        buffer.push(&vec![b'a'; MAX_REQUEST]);
        assert_eq!(buffer.next_line(), Ok(None));
        buffer.push(b"\n");
        assert_eq!(
            buffer.next_line().map(|line| line.map(|line| line.len())),
            Ok(Some(MAX_REQUEST))
        );
        buffer.push(&vec![b'a'; MAX_REQUEST + 1]);
        assert_eq!(buffer.next_line(), Err(LineTooLong));
    }
}
