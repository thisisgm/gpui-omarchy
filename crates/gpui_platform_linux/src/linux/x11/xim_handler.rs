use std::{collections::VecDeque, default::Default};

use x11rb::protocol::{Event, xproto};
use xim::{AHashMap, AttributeName, Client, ClientError, ClientHandler, InputStyle};

pub enum XimCallbackEvent {
    XimXEvent(x11rb::protocol::Event, bool),
    XimPreeditEvent(xproto::Window, String),
    XimCommitEvent(xproto::Window, String),
}

/// From one time to another on the server's clock, which starts over after 49 days.
#[derive(Clone, Copy)]
struct TimeSpan {
    first: xproto::Timestamp,
    last: xproto::Timestamp,
}

impl TimeSpan {
    fn contains(self, time: xproto::Timestamp) -> bool {
        time.wrapping_sub(self.first) <= self.last.wrapping_sub(self.first)
    }
}

/// Repeats of one key that the input method got in one window with no other press between them.
/// Runs do not overlap in time. A reply can come much later, after any number of other presses.
struct ForwardedRepeats {
    window: xproto::Window,
    keycode: xproto::Keycode,
    times: TimeSpan,
}

const MAX_FORWARDED_RUNS: usize = 256;

pub struct XimHandler {
    pub im_id: u16,
    pub ic_id: u16,
    pub connected: bool,
    pub window: xproto::Window,
    pub last_callback_event: Option<XimCallbackEvent>,
    forwarded_repeats: VecDeque<ForwardedRepeats>,
    /// Whether the last press was a repeat, so the next one can belong to the same run.
    repeating: bool,
    /// The runs that no longer fit, while the input method has not answered past them.
    forgotten: Option<TimeSpan>,
}

impl XimHandler {
    pub fn new() -> Self {
        Self {
            im_id: Default::default(),
            ic_id: Default::default(),
            connected: false,
            window: Default::default(),
            last_callback_event: None,
            forwarded_repeats: VecDeque::new(),
            repeating: false,
            forgotten: None,
        }
    }

    pub(super) fn remember_key_press(&mut self, press: xproto::KeyPressEvent, is_held: bool) {
        let same_run = self.repeating
            && self
                .forwarded_repeats
                .back()
                .is_some_and(|run| (run.window, run.keycode) == (press.event, press.detail));
        self.repeating = is_held;
        if !is_held {
            return;
        }
        if same_run && let Some(run) = self.forwarded_repeats.back_mut() {
            run.times.last = press.time;
            return;
        }
        if self.forwarded_repeats.len() == MAX_FORWARDED_RUNS {
            self.forget_oldest();
        }
        self.forwarded_repeats.push_back(ForwardedRepeats {
            window: press.event,
            keycode: press.detail,
            times: TimeSpan {
                first: press.time,
                last: press.time,
            },
        });
    }

    /// An input method that consumes every press answers none, so old runs also leave by count.
    fn forget_oldest(&mut self) {
        if let Some(repeats) = self.forwarded_repeats.pop_front() {
            self.forgotten = Some(TimeSpan {
                first: self
                    .forgotten
                    .map_or(repeats.times.first, |span| span.first),
                last: repeats.times.last,
            });
        }
    }

    /// Whether a press that came back is a repeat. One that GPUI did not forward, such as one an
    /// input method makes itself, is fresh. Among forgotten runs a press counts as a repeat,
    /// because a repeat taken for a fresh press can confirm an action that nobody confirmed.
    fn answered_press_is_held(&mut self, press: xproto::KeyPressEvent) -> bool {
        if let Some(span) = self.forgotten {
            if span.contains(press.time) {
                return true;
            }
            if (press.time.wrapping_sub(span.last) as i32) > 0 {
                self.forgotten = None;
            }
        }
        let run = self.forwarded_repeats.iter().position(|run| {
            (run.window, run.keycode) == (press.event, press.detail)
                && run.times.contains(press.time)
        });
        // Answers come in order, so every older run is answered or consumed.
        if let Some(run) = run {
            self.forwarded_repeats.drain(..run);
        }
        run.is_some()
    }
}

impl<C: Client<XEvent = xproto::KeyPressEvent>> ClientHandler<C> for XimHandler {
    fn handle_connect(&mut self, client: &mut C) -> Result<(), ClientError> {
        client.open("C")
    }

    fn handle_open(&mut self, client: &mut C, input_method_id: u16) -> Result<(), ClientError> {
        self.im_id = input_method_id;

        client.get_im_values(input_method_id, &[AttributeName::QueryInputStyle])
    }

    fn handle_get_im_values(
        &mut self,
        client: &mut C,
        input_method_id: u16,
        _attributes: AHashMap<AttributeName, Vec<u8>>,
    ) -> Result<(), ClientError> {
        let ic_attributes = client
            .build_ic_attributes()
            .push(AttributeName::InputStyle, InputStyle::PREEDIT_CALLBACKS)
            .push(AttributeName::ClientWindow, self.window)
            .push(AttributeName::FocusWindow, self.window)
            .build();
        client.create_ic(input_method_id, ic_attributes)
    }

    fn handle_create_ic(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        self.connected = true;
        self.ic_id = input_context_id;
        Ok(())
    }

    fn handle_commit(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        text: &str,
    ) -> Result<(), ClientError> {
        self.last_callback_event = Some(XimCallbackEvent::XimCommitEvent(
            self.window,
            String::from(text),
        ));
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        _flag: xim::ForwardEventFlag,
        xev: C::XEvent,
    ) -> Result<(), ClientError> {
        match xev.response_type {
            x11rb::protocol::xproto::KEY_PRESS_EVENT => {
                let is_held = self.answered_press_is_held(xev);
                self.last_callback_event =
                    Some(XimCallbackEvent::XimXEvent(Event::KeyPress(xev), is_held));
            }
            x11rb::protocol::xproto::KEY_RELEASE_EVENT => {
                self.last_callback_event =
                    Some(XimCallbackEvent::XimXEvent(Event::KeyRelease(xev), false));
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_close(&mut self, client: &mut C, _input_method_id: u16) -> Result<(), ClientError> {
        client.disconnect()
    }

    fn handle_preedit_draw(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        _caret: i32,
        _chg_first: i32,
        _chg_len: i32,
        _status: xim::PreeditDrawStatus,
        preedit_string: &str,
        _feedbacks: Vec<xim::Feedback>,
    ) -> Result<(), ClientError> {
        // XIMReverse: 1, XIMPrimary: 8, XIMTertiary: 32: selected text
        // XIMUnderline: 2, XIMSecondary: 16: underlined text
        // XIMHighlight: 4: normal text
        // XIMVisibleToForward: 64, XIMVisibleToBackward: 128, XIMVisibleCenter: 256: text align position
        // XIMPrimary, XIMHighlight, XIMSecondary, XIMTertiary are not specified,
        // but interchangeable as above
        // Currently there's no way to support these.
        self.last_callback_event = Some(XimCallbackEvent::XimPreeditEvent(
            self.window,
            String::from(preedit_string),
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: xproto::Timestamp) -> xproto::KeyPressEvent {
        xproto::KeyPressEvent {
            detail: 40,
            event: 1,
            time,
            ..Default::default()
        }
    }

    #[test]
    fn late_xim_replies_keep_the_repeat_flag_of_every_press() {
        let mut xim = XimHandler::new();
        // The clock wraps during the hold, and the hold is longer than the history.
        let start = xproto::Timestamp::MAX - 1_000;
        xim.remember_key_press(at(start), false);
        for repeat in 1..=1_000 {
            xim.remember_key_press(at(start.wrapping_add(repeat * 25)), true);
        }
        let taps = [start.wrapping_add(26_000), start.wrapping_add(26_100)];
        for tap in taps {
            xim.remember_key_press(at(tap), false);
        }

        assert!(!xim.answered_press_is_held(at(start)));
        for repeat in 1..=1_000 {
            assert!(
                xim.answered_press_is_held(at(start.wrapping_add(repeat * 25))),
                "{repeat}"
            );
        }
        for tap in taps {
            assert!(!xim.answered_press_is_held(at(tap)));
        }
    }

    #[test]
    fn taps_after_a_hold_do_not_push_it_out() {
        let mut xim = XimHandler::new();
        xim.remember_key_press(at(1_000), false);
        for time in [1_200, 1_225, 1_250] {
            xim.remember_key_press(at(time), true);
        }
        for tap in 0..10_000 {
            let other = xproto::KeyPressEvent {
                detail: 41,
                ..at(2_000 + tap * 10)
            };
            xim.remember_key_press(other, false);
        }
        assert!(!xim.answered_press_is_held(at(1_000)));
        for time in [1_200, 1_225, 1_250] {
            assert!(xim.answered_press_is_held(at(time)), "{time}");
        }
    }

    #[test]
    fn a_full_history_never_turns_a_repeat_into_a_fresh_press() {
        let mut xim = XimHandler::new();
        let holds = 3 * MAX_FORWARDED_RUNS as u32;
        for hold in 0..holds {
            xim.remember_key_press(at(hold * 1_000 + 1), false);
            xim.remember_key_press(at(hold * 1_000 + 200), true);
            xim.remember_key_press(at(hold * 1_000 + 300), true);
        }
        assert_eq!(xim.forwarded_repeats.len(), MAX_FORWARDED_RUNS);
        // Answers come in order, so a fresh press before the first repeat comes back first.
        assert!(!xim.answered_press_is_held(at(1)));
        for hold in 0..holds {
            assert!(xim.answered_press_is_held(at(hold * 1_000 + 200)), "{hold}");
            assert!(xim.answered_press_is_held(at(hold * 1_000 + 300)), "{hold}");
        }
        // The input method has answered past every other run, so nothing of them is left.
        assert!(xim.forgotten.is_none());
        assert_eq!(xim.forwarded_repeats.len(), 1);
        assert!(!xim.answered_press_is_held(at((holds - 1) * 1_000 + 1)));
        assert!(!xim.answered_press_is_held(at(holds * 1_000)));
    }

    #[test]
    fn a_hold_that_moves_between_windows_keeps_every_repeat_and_no_tap() {
        for runs in [
            2,
            MAX_FORWARDED_RUNS as u32 + 1,
            MAX_FORWARDED_RUNS as u32 + 2,
        ] {
            let mut xim = XimHandler::new();
            let in_window = |event, time| xproto::KeyPressEvent { event, ..at(time) };
            // A hold in the first window, never pressed again there.
            xim.remember_key_press(in_window(1, 100), false);
            xim.remember_key_press(in_window(1, 200), true);
            for run in 1..runs - 1 {
                let other = |time| xproto::KeyPressEvent {
                    detail: 41,
                    ..in_window(2, run * 1_000 + time)
                };
                xim.remember_key_press(other(0), false);
                xim.remember_key_press(other(200), true);
            }
            // The same key held in the second window, then back in the first during the hold.
            xim.remember_key_press(in_window(2, 900_000), false);
            for time in [900_200, 900_225] {
                xim.remember_key_press(in_window(2, time), true);
            }
            for time in [900_250, 900_275] {
                xim.remember_key_press(in_window(1, time), true);
            }
            for hold in 0..2_u32 {
                let other = |time| xproto::KeyPressEvent {
                    detail: 42,
                    ..in_window(1, 910_000 + hold * 1_000 + time)
                };
                xim.remember_key_press(other(0), false);
                xim.remember_key_press(other(200), true);
            }

            assert!(!xim.answered_press_is_held(in_window(2, 900_000)), "{runs}");
            for time in [900_200, 900_225] {
                assert!(
                    xim.answered_press_is_held(in_window(2, time)),
                    "{runs} {time}"
                );
            }
            for time in [900_250, 900_275] {
                assert!(
                    xim.answered_press_is_held(in_window(1, time)),
                    "{runs} {time}"
                );
            }
        }
    }

    #[test]
    fn a_press_without_a_time_does_not_stretch_a_hold() {
        let mut xim = XimHandler::new();
        xim.remember_key_press(at(1_000), false);
        xim.remember_key_press(at(1_200), true);
        // Another program sends the key during the hold, with no time in it.
        xim.remember_key_press(at(0), false);
        xim.remember_key_press(at(1_225), true);
        for (time, held) in [(1_200, true), (0, false), (1_225, true), (5_000, false)] {
            assert_eq!(xim.answered_press_is_held(at(time)), held, "{time}");
        }
    }

    #[test]
    fn xim_reply_matches_window_and_key() {
        let mut xim = XimHandler::new();
        // Pressed in another window, so the first press here is a repeat already.
        xim.remember_key_press(at(100), true);
        xim.remember_key_press(at(125), true);
        assert!(xim.answered_press_is_held(at(100)));
        assert!(xim.answered_press_is_held(at(125)));
        assert!(!xim.answered_press_is_held(at(150)));
        for other in [
            xproto::KeyPressEvent {
                detail: 41,
                ..at(125)
            },
            xproto::KeyPressEvent {
                event: 2,
                ..at(125)
            },
        ] {
            assert!(!xim.answered_press_is_held(other));
        }
    }
}
