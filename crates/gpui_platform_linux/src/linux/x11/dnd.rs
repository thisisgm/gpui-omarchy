//! The drop-target side of XDND version 5.
//!
//! A source learns two things from its target: `XdndStatus` says whether a drop would be taken
//! now, and `XdndFinished` says whether the drop was taken. The data arrives in between, through
//! an ordinary selection conversion, so either answer can depend on a read that is still running.

use super::XcbAtoms;
use gpui::{ExternalPaths, Pixels, Point};
use http_client::Url;
use x11rb::{
    CURRENT_TIME, NONE,
    protocol::xproto::{Atom, CLIENT_MESSAGE_EVENT, ClientMessageEvent, Timestamp, Window},
};

/// How far the read of the dragged data has come.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Read {
    #[default]
    Unrequested,
    Requested(Timestamp),
    Accepted,
    Refused,
}

/// The drag that is over one of this client's windows.
#[derive(Debug, Default)]
pub(crate) struct Xdnd {
    pub(super) source: Window,
    pub(super) target: Window,
    pub(super) drag_type: Atom,
    pub(super) position: Point<Pixels>,
    /// The source sent `XdndDrop` and still waits for `XdndFinished`.
    pub(super) dropped: bool,
    read: Read,
}

impl Xdnd {
    /// A `drag_type` of `NONE` means the source offers nothing this client can read.
    pub(super) fn enter(source: Window, target: Window, drag_type: Atom) -> Self {
        Self {
            source,
            target,
            drag_type,
            read: if drag_type == NONE {
                Read::Refused
            } else {
                Read::Unrequested
            },
            ..Self::default()
        }
    }

    /// Whether a message belongs to this drag rather than to one that ended.
    pub(super) fn is_from(&self, source: Window, target: Window) -> bool {
        self.source != NONE && self.source == source && self.target == target
    }

    /// Whether the data must be requested now. True once per drag.
    pub(super) fn request(&mut self, time: Timestamp) -> bool {
        let first = self.read == Read::Unrequested;
        if first {
            self.read = Read::Requested(time);
        }
        first
    }

    /// Whether a `SelectionNotify` answers this drag's request.
    pub(super) fn awaits(&self, requestor: Window, time: Timestamp) -> bool {
        let Read::Requested(requested) = self.read else {
            return false;
        };
        // Owners may replace CURRENT_TIME, or answer with it.
        self.target == requestor
            && (time == requested || time == CURRENT_TIME || requested == CURRENT_TIME)
    }

    /// Records the result of the read. A source that has no files to give is refused.
    pub(super) fn receive(&mut self, has_paths: bool) {
        self.read = if has_paths {
            Read::Accepted
        } else {
            Read::Refused
        };
    }

    /// Whether the read is over, so that a drop can be answered.
    pub(super) fn is_read(&self) -> bool {
        matches!(self.read, Read::Accepted | Read::Refused)
    }

    /// Whether a drop would be taken, as far as this client knows. A read that is still running
    /// counts as accepted, because the source moves on without waiting for it.
    pub(super) fn accepts(&self) -> bool {
        self.read != Read::Refused
    }

    pub(super) fn status(&self, atoms: &XcbAtoms, accepted: bool) -> ClientMessageEvent {
        // An empty rectangle asks for a position message on every move.
        let data = [
            self.target,
            u32::from(accepted),
            0,
            0,
            accepted_action(atoms, accepted),
        ];
        self.message(atoms.XdndStatus, data)
    }

    pub(super) fn finished(&self, atoms: &XcbAtoms, accepted: bool) -> ClientMessageEvent {
        let data = [
            self.target,
            u32::from(accepted),
            accepted_action(atoms, accepted),
            0,
            0,
        ];
        self.message(atoms.XdndFinished, data)
    }

    fn message(&self, type_: Atom, data: [u32; 5]) -> ClientMessageEvent {
        ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: self.source,
            type_,
            data: data.into(),
        }
    }
}

/// Dropped files are only ever read, so the source must keep them whatever action it proposed.
/// XDND lets a target answer any proposal with a copy.
fn accepted_action(atoms: &XcbAtoms, accepted: bool) -> Atom {
    if accepted { atoms.XdndActionCopy } else { NONE }
}

/// The local files in dropped data: a `text/uri-list`, or text that holds file URLs.
pub(super) fn dropped_paths(data: &[u8]) -> ExternalPaths {
    let Ok(text) = str::from_utf8(data) else {
        return ExternalPaths::default();
    };
    let paths = text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let path = Url::parse(line)
                .ok()
                .and_then(|url| url.to_file_path().ok());
            if path.is_none() {
                log::debug!("dropped item is not a local file");
            }
            path
        })
        .collect();
    ExternalPaths(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: Window = 100;
    const TARGET: Window = 200;
    const URI_LIST: Atom = 12;
    const COPY: Atom = 30;

    fn atoms() -> XcbAtoms {
        XcbAtoms {
            XdndStatus: 20,
            XdndFinished: 21,
            XdndActionCopy: COPY,
            ..Default::default()
        }
    }

    fn status(drag: &Xdnd) -> [u32; 5] {
        let message = drag.status(&atoms(), drag.accepts());
        assert_eq!((message.window, message.type_), (SOURCE, 20));
        message.data.as_data32()
    }

    fn finished(drag: &Xdnd) -> [u32; 5] {
        let message = drag.finished(&atoms(), drag.accepts());
        assert_eq!((message.window, message.type_), (SOURCE, 21));
        message.data.as_data32()
    }

    #[test]
    fn a_drag_with_files_is_accepted_as_a_copy() {
        let mut drag = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        assert!(drag.request(5));
        assert_eq!(status(&drag), [TARGET, 1, 0, 0, COPY]);
        assert!(drag.awaits(TARGET, 5));
        drag.receive(true);
        assert_eq!(status(&drag), [TARGET, 1, 0, 0, COPY]);
        assert_eq!(finished(&drag), [TARGET, 1, COPY, 0, 0]);
    }

    #[test]
    fn an_unsupported_drag_is_rejected_without_a_read() {
        let mut drag = Xdnd::enter(SOURCE, TARGET, NONE);
        assert_eq!(status(&drag), [TARGET, 0, 0, 0, NONE]);
        assert_eq!(finished(&drag), [TARGET, 0, NONE, 0, 0]);
        assert!(!drag.request(5));
        assert!(drag.is_read());
    }

    #[test]
    fn a_read_without_files_turns_the_drag_down() {
        let mut drag = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        assert!(drag.request(5));
        drag.receive(false);
        assert_eq!(status(&drag), [TARGET, 0, 0, 0, NONE]);
        assert_eq!(finished(&drag), [TARGET, 0, NONE, 0, 0]);
    }

    #[test]
    fn the_data_is_requested_once_and_a_drop_waits_for_it() {
        let mut drag = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        assert!(drag.request(5));
        assert!(!drag.request(6));
        assert!(!drag.is_read());
        drag.receive(true);
        assert!(drag.is_read());
        assert!(!drag.request(7));
    }

    #[test]
    fn only_the_answer_to_this_drag_is_read() {
        assert!(!Xdnd::default().awaits(NONE, 5));
        let mut drag = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        assert!(!drag.awaits(TARGET, 5));
        drag.request(5);
        assert!(!drag.awaits(TARGET, 4));
        assert!(!drag.awaits(TARGET + 1, 5));
        assert!(drag.awaits(TARGET, CURRENT_TIME));
        assert!(drag.awaits(TARGET, 5));
        drag.receive(true);
        assert!(!drag.awaits(TARGET, 5));
    }

    #[test]
    fn only_messages_of_this_drag_belong_to_it() {
        assert!(!Xdnd::default().is_from(NONE, NONE));
        let drag = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        assert!(drag.is_from(SOURCE, TARGET));
        assert!(!drag.is_from(SOURCE + 1, TARGET));
        assert!(!drag.is_from(SOURCE, TARGET + 1));
    }

    #[test]
    fn dropped_data_yields_only_local_files() {
        let paths = dropped_paths(
            b"# comment\r\nfile:///tmp/a%20b\r\nhttps://example.com/c\r\n/tmp/bare\r\nfile:///tmp/d\r\n",
        );
        assert_eq!(
            paths.paths(),
            [
                std::path::PathBuf::from("/tmp/a b"),
                std::path::PathBuf::from("/tmp/d")
            ]
        );
        assert!(dropped_paths(b"plain text").paths().is_empty());
        assert!(dropped_paths(&[0xff, 0xfe]).paths().is_empty());
    }
}
