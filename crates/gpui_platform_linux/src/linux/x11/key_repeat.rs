use std::mem;

use gpui_util::collections::FxHashSet;
use x11rb::protocol::{Event, xproto};

#[derive(Default)]
pub(super) struct KeyRepeat {
    /// `None` until the server first reports its keys. Every press is fresh until then.
    pressed: Option<FxHashSet<xproto::Keycode>>,
    focus_moved: bool,
}

impl KeyRepeat {
    /// A press that another program sends is fresh and says nothing about the key itself.
    pub(super) fn observe(&mut self, event: &Event) -> bool {
        if event.sent_event() {
            return false;
        }
        match event {
            Event::KeyPress(press) => {
                return self
                    .pressed
                    .as_mut()
                    .is_some_and(|pressed| !pressed.insert(press.detail));
            }
            Event::KeyRelease(release) => {
                if let Some(pressed) = &mut self.pressed {
                    pressed.remove(&release.detail);
                }
            }
            Event::FocusIn(focus) => self.focus_moved = focus.mode == xproto::NotifyMode::NORMAL,
            Event::KeymapNotify(keymap) => self.resync(&keymap.keys),
            _ => {}
        }
        false
    }

    /// The server reports its keys right after each EnterNotify and FocusIn, starting at keycode 8.
    fn resync(&mut self, keys: &[u8; 31]) {
        let is_down =
            |code: &xproto::Keycode| keys[usize::from(code / 8) - 1] & (1 << (code % 8)) != 0;
        let pressed = self.pressed.get_or_insert_default();
        pressed.retain(is_down);
        // Otherwise a key that is down can still arrive as a fresh press, replayed from a grab.
        if mem::take(&mut self.focus_moved) {
            pressed.extend((8..=xproto::Keycode::MAX).filter(is_down));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: xproto::Keycode = 40;

    fn press(detail: xproto::Keycode) -> Event {
        Event::KeyPress(xproto::KeyPressEvent {
            detail,
            ..Default::default()
        })
    }

    fn release(detail: xproto::Keycode) -> Event {
        Event::KeyRelease(xproto::KeyReleaseEvent {
            detail,
            ..Default::default()
        })
    }

    fn focus_in(mode: xproto::NotifyMode) -> Event {
        Event::FocusIn(xproto::FocusInEvent {
            mode,
            ..Default::default()
        })
    }

    fn keymap(down: &[xproto::Keycode]) -> Event {
        let mut keys = [0; 31];
        for code in down {
            keys[usize::from(code / 8) - 1] |= 1 << (code % 8);
        }
        Event::KeymapNotify(xproto::KeymapNotifyEvent {
            keys,
            ..Default::default()
        })
    }

    fn entered() -> KeyRepeat {
        let mut repeat = KeyRepeat::default();
        repeat.observe(&keymap(&[]));
        repeat
    }

    #[test]
    fn repeats_track_each_key_until_release() {
        let mut repeat = entered();
        for code in [D, 41] {
            assert!(!repeat.observe(&press(code)));
        }
        // Remapping a key or switching to another keyboard releases nothing.
        repeat.observe(&Event::XkbMapNotify(Default::default()));
        repeat.observe(&Event::XkbNewKeyboardNotify(Default::default()));
        repeat.observe(&Event::FocusOut(Default::default()));
        for code in [D, 41] {
            assert!(repeat.observe(&press(code)));
            repeat.observe(&release(code));
            assert!(!repeat.observe(&press(code)));
        }
    }

    #[test]
    fn keys_sent_by_another_program_change_nothing() {
        const SENT: u8 = 0x80;
        let sent_press = Event::KeyPress(xproto::KeyPressEvent {
            response_type: xproto::KEY_PRESS_EVENT | SENT,
            detail: D,
            ..Default::default()
        });
        let sent_release = Event::KeyRelease(xproto::KeyReleaseEvent {
            response_type: xproto::KEY_RELEASE_EVENT | SENT,
            detail: D,
            ..Default::default()
        });
        let mut repeat = entered();
        assert!(!repeat.observe(&sent_press));
        assert!(!repeat.observe(&press(D)));
        assert!(!repeat.observe(&sent_press));
        repeat.observe(&sent_release);
        assert!(repeat.observe(&press(D)));
    }

    #[test]
    fn keymap_drops_keys_released_elsewhere_and_keeps_held_keys() {
        for mode in [
            None,
            Some(xproto::NotifyMode::NORMAL),
            Some(xproto::NotifyMode::UNGRAB),
        ] {
            let mut repeat = entered();
            for code in [8, D, 255] {
                repeat.observe(&press(code));
            }
            if let Some(mode) = mode {
                repeat.observe(&focus_in(mode));
            }
            repeat.observe(&keymap(&[8, 255]));
            assert!(repeat.observe(&press(8)), "{mode:?}");
            assert!(!repeat.observe(&press(D)), "{mode:?}");
            assert!(repeat.observe(&press(255)), "{mode:?}");
        }
    }

    #[test]
    fn only_a_focus_move_adds_keys_pressed_elsewhere() {
        for (mode, held) in [
            (xproto::NotifyMode::NORMAL, true),
            (xproto::NotifyMode::UNGRAB, false),
            (xproto::NotifyMode::WHILE_GRABBED, false),
        ] {
            let mut repeat = entered();
            repeat.observe(&focus_in(mode));
            repeat.observe(&keymap(&[D]));
            assert_eq!(repeat.observe(&press(D)), held, "{mode:?}");
        }

        // The pointer entering the window after a focus move adds nothing.
        let mut repeat = entered();
        repeat.observe(&focus_in(xproto::NotifyMode::NORMAL));
        repeat.observe(&keymap(&[]));
        repeat.observe(&keymap(&[D]));
        assert!(!repeat.observe(&press(D)));
    }

    #[test]
    fn presses_are_fresh_until_the_server_reports_its_keys() {
        let mut repeat = KeyRepeat::default();
        repeat.observe(&focus_in(xproto::NotifyMode::NORMAL));
        assert!(!repeat.observe(&press(D)));
        assert!(!repeat.observe(&press(D)));
    }
}
