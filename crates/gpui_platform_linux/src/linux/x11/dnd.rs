//! The drop-target side of XDND version 5.
//!
//! A source learns two things from its target: `XdndStatus` says whether a drop would be taken
//! now, and `XdndFinished` says whether the drop was taken. The data arrives in between, through
//! an ordinary selection conversion, so either answer can depend on a read that is still running.
//!
//! Every read has a requestor window of its own. An answer that comes late, or never, belongs to
//! that window, so it cannot reach the drag that follows.

use super::XcbAtoms;
use gpui::{ExternalPaths, Pixels, Point};
use http_client::Url;
use x11rb::{
    NONE,
    protocol::xproto::{
        Atom, CLIENT_MESSAGE_EVENT, ClientMessageEvent, GetPropertyReply, SelectionNotifyEvent,
        Window,
    },
};

/// How far the read of the dragged data has come.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Read {
    #[default]
    Unrequested,
    /// Holds the requestor window of the read.
    Requested(Window),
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

    /// Whether the data must still be requested. A drag is read once.
    pub(super) fn is_unrequested(&self) -> bool {
        self.read == Read::Unrequested
    }

    /// Records the requestor window of the read, or that the read could not start.
    pub(super) fn request(&mut self, requestor: Option<Window>) {
        self.read = requestor.map_or(Read::Refused, Read::Requested);
    }

    /// Whether the read that uses `requestor` is still running.
    pub(super) fn is_reading(&self, requestor: Window) -> bool {
        self.read == Read::Requested(requestor)
    }

    /// Whether a `SelectionNotify` answers this drag's request, with data or with a failure.
    /// Its time proves nothing, because owners may answer with `CURRENT_TIME`.
    /// Qt leaves the target out of a failure, and the requestor window still names the read.
    pub(super) fn awaits(&self, event: &SelectionNotifyEvent, atoms: &XcbAtoms) -> bool {
        self.is_reading(event.requestor)
            && event.selection == atoms.XdndSelection
            && match event.property {
                NONE => event.target == self.drag_type || event.target == NONE,
                property => property == atoms.XDND_DATA && event.target == self.drag_type,
            }
    }

    /// Ends a running read and returns its requestor window, which must be destroyed.
    /// A source that has no files to give is refused.
    pub(super) fn end_read(&mut self, has_paths: bool) -> Option<Window> {
        let Read::Requested(requestor) = self.read else {
            return None;
        };
        self.read = if has_paths {
            Read::Accepted
        } else {
            Read::Refused
        };
        Some(requestor)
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

/// The local files in a source's answer to a request for `drag_type`.
pub(super) fn answered_paths(
    reply: &GetPropertyReply,
    drag_type: Atom,
    atoms: &XcbAtoms,
) -> ExternalPaths {
    if reply.type_ == atoms.INCR {
        log::warn!("refused a drag that sends its data in parts (INCR)");
        return ExternalPaths::default();
    }
    // The owner of a text target may name the encoding it chose.
    let is_text = drag_type != atoms.TextUriList
        && (reply.type_ == atoms.UTF8_STRING || reply.type_ == atoms.STRING);
    if reply.format != 8 || !(reply.type_ == drag_type || is_text) || reply.bytes_after != 0 {
        log::warn!(
            "refused dragged data of type {} and format {}, with {} bytes unread",
            reply.type_,
            reply.format,
            reply.bytes_after
        );
        return ExternalPaths::default();
    }
    dropped_paths(&reply.value)
}

/// The local files in dropped data: a `text/uri-list`, or text that holds file URLs.
fn dropped_paths(data: &[u8]) -> ExternalPaths {
    let Ok(text) = str::from_utf8(data) else {
        return ExternalPaths::default();
    };
    let paths = text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let path = Url::parse(line)
                .ok()
                // `to_file_path` does not look at the scheme.
                .filter(|url| url.scheme() == "file")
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
    #[test]
    fn reads_complete_x11_uri_list_past_four_kibibytes() {
        use std::fmt::Write as _;
        let atoms = XcbAtoms {
            TextUriList: 1,
            ..Default::default()
        };
        let mut uris = String::new();
        for index in 0..150 {
            write!(
                &mut uris,
                "file:///tmp/clipboard-test/long-path/item-{index:03}.txt\r\n"
            )
            .unwrap();
        }
        assert!(uris.len() > 4096);
        let reply = GetPropertyReply {
            type_: atoms.TextUriList,
            format: 8,
            value_len: uris.len() as u32,
            value: uris.into_bytes(),
            ..Default::default()
        };
        let paths = answered_paths(&reply, atoms.TextUriList, &atoms);
        assert_eq!(paths.paths().len(), 150);
        assert_eq!(
            paths.paths()[149].to_str().unwrap(),
            "/tmp/clipboard-test/long-path/item-149.txt"
        );
    }

    use super::*;

    const SOURCE: Window = 100;
    const TARGET: Window = 200;
    /// The requestor windows of two reads.
    const FIRST: Window = 300;
    const SECOND: Window = 301;
    const URI_LIST: Atom = 12;
    const TEXT: Atom = 13;
    const COPY: Atom = 30;
    const SELECTION: Atom = 31;
    const DATA: Atom = 32;
    const INCR: Atom = 33;

    fn atoms() -> XcbAtoms {
        XcbAtoms {
            XdndStatus: 20,
            XdndFinished: 21,
            XdndActionCopy: COPY,
            XdndSelection: SELECTION,
            XDND_DATA: DATA,
            INCR,
            TextUriList: URI_LIST,
            TEXT,
            UTF8_STRING: 14,
            STRING: 15,
            ..Default::default()
        }
    }

    fn read(requestor: Window) -> Xdnd {
        let mut drag = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        assert!(drag.is_unrequested());
        drag.request(Some(requestor));
        drag
    }

    fn answer(requestor: Window) -> SelectionNotifyEvent {
        SelectionNotifyEvent {
            requestor,
            selection: SELECTION,
            target: URI_LIST,
            property: DATA,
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
        let mut drag = read(FIRST);
        assert_eq!(status(&drag), [TARGET, 1, 0, 0, COPY]);
        assert_eq!(drag.end_read(true), Some(FIRST));
        assert_eq!(status(&drag), [TARGET, 1, 0, 0, COPY]);
        assert_eq!(finished(&drag), [TARGET, 1, COPY, 0, 0]);
    }

    #[test]
    fn an_unsupported_drag_is_rejected_without_a_read() {
        let drag = Xdnd::enter(SOURCE, TARGET, NONE);
        assert_eq!(status(&drag), [TARGET, 0, 0, 0, NONE]);
        assert_eq!(finished(&drag), [TARGET, 0, NONE, 0, 0]);
        assert!(!drag.is_unrequested());
        assert!(drag.is_read());
    }

    #[test]
    fn a_read_without_files_turns_the_drag_down() {
        let mut failed = read(FIRST);
        failed.end_read(false);
        let mut not_started = Xdnd::enter(SOURCE, TARGET, URI_LIST);
        not_started.request(None);
        for drag in [failed, not_started] {
            assert!(drag.is_read());
            assert_eq!(status(&drag), [TARGET, 0, 0, 0, NONE]);
            assert_eq!(finished(&drag), [TARGET, 0, NONE, 0, 0]);
        }
    }

    #[test]
    fn the_data_is_requested_once_and_a_drop_waits_for_it() {
        let mut drag = read(FIRST);
        assert!(!drag.is_unrequested());
        assert!(!drag.is_read());
        assert_eq!(drag.end_read(true), Some(FIRST));
        assert!(drag.is_read());
        assert!(!drag.is_unrequested());
        // The requestor window is given up once, and the result stays.
        assert_eq!(drag.end_read(false), None);
        assert!(drag.accepts());
    }

    #[test]
    fn a_late_answer_does_not_reach_the_next_drag() {
        // The same source left and came back. It answers the first request without a time.
        let mut drag = read(SECOND);
        for property in [DATA, NONE] {
            let late = SelectionNotifyEvent {
                property,
                ..answer(FIRST)
            };
            assert!(!drag.awaits(&late, &atoms()));
        }
        // Nor does the timeout of the first read end the second.
        assert!(!drag.is_reading(FIRST));
        assert!(drag.is_reading(SECOND));
        assert!(drag.awaits(&answer(SECOND), &atoms()));
        drag.end_read(true);
        assert!(!drag.awaits(&answer(SECOND), &atoms()));
    }

    #[test]
    fn only_the_answer_to_this_request_is_read() {
        let none = SelectionNotifyEvent::default();
        assert!(!Xdnd::default().awaits(&none, &atoms()));
        let drag = read(FIRST);
        let right = answer(FIRST);
        let refusal = SelectionNotifyEvent {
            property: NONE,
            ..right
        };
        assert!(drag.awaits(&right, &atoms()));
        assert!(drag.awaits(&refusal, &atoms()));
        for wrong in [
            SelectionNotifyEvent {
                target: TEXT,
                ..right
            },
            SelectionNotifyEvent {
                selection: SELECTION + 1,
                ..right
            },
            SelectionNotifyEvent {
                property: DATA + 1,
                ..right
            },
        ] {
            assert!(!drag.awaits(&wrong, &atoms()), "{wrong:?}");
        }
    }

    #[test]
    fn a_failure_may_leave_out_the_target() {
        let drag = read(SECOND);
        let failure = SelectionNotifyEvent {
            target: NONE,
            property: NONE,
            ..answer(SECOND)
        };
        assert!(drag.awaits(&failure, &atoms()));
        for wrong in [
            SelectionNotifyEvent {
                requestor: FIRST,
                ..failure
            },
            SelectionNotifyEvent {
                selection: SELECTION + 1,
                ..failure
            },
            SelectionNotifyEvent {
                target: TEXT,
                ..failure
            },
            // Data still needs its type.
            SelectionNotifyEvent {
                property: DATA,
                ..failure
            },
        ] {
            assert!(!drag.awaits(&wrong, &atoms()), "{wrong:?}");
        }
    }

    #[test]
    fn only_whole_data_of_the_requested_type_is_parsed() {
        let count = |drag_type, type_, format, bytes_after| {
            let reply = GetPropertyReply {
                type_,
                format,
                bytes_after,
                value: b"file:///tmp/a\r\n".to_vec(),
                ..Default::default()
            };
            answered_paths(&reply, drag_type, &atoms()).paths().len()
        };
        assert_eq!(count(URI_LIST, URI_LIST, 8, 0), 1);
        // The owner of a text target chooses the encoding.
        for type_ in [TEXT, atoms().UTF8_STRING, atoms().STRING] {
            assert_eq!(count(TEXT, type_, 8, 0), 1);
        }
        assert_eq!(count(URI_LIST, INCR, 32, 0), 0);
        assert_eq!(count(URI_LIST, INCR, 8, 0), 0);
        assert_eq!(count(URI_LIST, TEXT, 8, 0), 0);
        assert_eq!(count(URI_LIST, atoms().STRING, 8, 0), 0);
        assert_eq!(count(URI_LIST, URI_LIST, 32, 0), 0);
        assert_eq!(count(URI_LIST, URI_LIST, 8, 4), 0);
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

    #[test]
    fn urls_of_other_schemes_are_not_local_files() {
        for url in [
            "trash:///notes.txt",
            "trash:///etc",
            "recent:///abc",
            "smb:///x",
            "http://localhost/etc/passwd",
        ] {
            let paths = dropped_paths(url.as_bytes());
            assert!(paths.paths().is_empty(), "{url} gave {:?}", paths.paths());
        }
        let paths = dropped_paths(b"trash:///etc\r\nfile://localhost/tmp/a\r\n");
        assert_eq!(paths.paths(), [std::path::PathBuf::from("/tmp/a")]);
    }
}
