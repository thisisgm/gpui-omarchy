use super::round3::{Recapture, Slider, slider};
use super::{Surface, down, focus, focused, handles, move_pointer, open, overlay, redraw, up};
use crate::{
    AppContext, HitboxBehavior, InteractiveElement, IntoElement, KeyDownEvent, Keystroke,
    MouseDownEvent, MouseUpEvent, ParentElement, Pixels, PlatformInput, Point, Styled,
    TestAppContext, WindowHandle, canvas, div, memo, modal_scope, point, px,
};
use std::{cell::Cell, rc::Rc};

const INSIDE: Point<Pixels> = point(px(10.), px(10.));
const OUTSIDE: Point<Pixels> = point(px(210.), px(100.));

fn slider_window(
    cx: &mut TestAppContext,
    recapture: Recapture,
    cached: bool,
) -> (WindowHandle<Surface>, Rc<Slider>) {
    let state = Rc::new(Slider::default());
    let window = open(cx, {
        let state = state.clone();
        move |_, _| {
            let state = state.clone();
            if cached {
                memo("slider", (), move |_, _| slider(state.clone(), recapture))
                    .size(px(40.))
                    .into_any_element()
            } else {
                slider(state, recapture).into_any_element()
            }
        }
    });
    (window, state)
}

fn notify(cx: &mut TestAppContext, window: WindowHandle<Surface>) {
    window.update(cx, |_, _, cx| cx.notify()).unwrap();
}

fn present(cx: &mut TestAppContext, window: WindowHandle<Surface>) {
    cx.update_window(window.into(), |_, window, cx| window.present(cx))
        .unwrap();
}

fn assert_released(state: &Slider, positions: &[Point<Pixels>], route: &str) {
    assert_eq!(
        &*state.positions.borrow(),
        positions,
        "{route}: pointer delivery"
    );
    assert!(!state.dragging.get(), "{route}: drag released");
}

fn key_during_drag(cx: &mut TestAppContext, recapture: Recapture) {
    let (handle, slider) = slider_window(cx, recapture, false);
    redraw(cx, handle);
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: INSIDE,
                button: crate::MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx);
        window.present(cx);
        window.refresh();
        window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("shift-a").unwrap(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseMove(crate::MouseMoveEvent {
                position: OUTSIDE,
                pressed_button: Some(crate::MouseButton::Left),
                ..Default::default()
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: OUTSIDE,
                button: crate::MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        assert_released(&slider, &[OUTSIDE, OUTSIDE], "key-triggered draw");
        window.present(cx);
        assert!(
            window.captured_hitbox().is_none(),
            "present resurrected capture"
        );
    })
    .unwrap();
}

#[gpui::test]
fn d8_key_during_drag_prepaint(cx: &mut TestAppContext) {
    key_during_drag(cx, Recapture::Prepaint);
}

#[gpui::test]
fn d8_key_during_drag_paint(cx: &mut TestAppContext) {
    key_during_drag(cx, Recapture::Paint);
}

#[gpui::test]
fn d2_memo_capture_across_unpresented_draw(cx: &mut TestAppContext) {
    let (window, state) = slider_window(cx, Recapture::Never, true);
    redraw(cx, window);
    down(cx, window, INSIDE);
    notify(cx, window);
    move_pointer(cx, window, OUTSIDE);
    up(cx, window, OUTSIDE);
    assert_released(&state, &[OUTSIDE, OUTSIDE], "memo draw without present");
}

#[gpui::test]
fn d2b_capture_taken_on_an_unpresented_frame(cx: &mut TestAppContext) {
    let (window, state) = slider_window(cx, Recapture::Never, true);
    redraw(cx, window);
    notify(cx, window);
    down(cx, window, INSIDE);
    redraw(cx, window);
    move_pointer(cx, window, OUTSIDE);
    up(cx, window, OUTSIDE);
    assert_released(&state, &[OUTSIDE, OUTSIDE], "memo press before present");
}

#[gpui::test]
fn d3_public_test_harness_draws_without_present(cx: &mut TestAppContext) {
    let (window, state) = slider_window(cx, Recapture::Paint, false);
    notify(cx, window);
    down(cx, window, INSIDE);
    notify(cx, window);
    move_pointer(cx, window, OUTSIDE);
    notify(cx, window);
    move_pointer(cx, window, OUTSIDE);
    up(cx, window, OUTSIDE);
    assert_released(&state, &[OUTSIDE; 3], "draw-only harness");
}

#[gpui::test]
fn d4_press_on_retained_frame_then_retry(cx: &mut TestAppContext) {
    let (window, state) = slider_window(cx, Recapture::Paint, false);
    redraw(cx, window);
    cx.platform()
        .expect_window(window.into())
        .skip_next_present();
    redraw(cx, window);
    down(cx, window, INSIDE);
    assert!(state.dragging.get(), "press reached the retained slider");
    cx.platform()
        .expect_window(window.into())
        .skip_next_present();
    present(cx, window);
    move_pointer(cx, window, OUTSIDE);
    assert_eq!(
        &*state.positions.borrow(),
        &[OUTSIDE],
        "failed retry kept capture"
    );
    present(cx, window);
    move_pointer(cx, window, OUTSIDE);
    up(cx, window, OUTSIDE);
    assert_released(&state, &[OUTSIDE; 3], "retry after retained press");
}

fn unpresented_press_then_failed_present(cx: &mut TestAppContext, recapture: Recapture) {
    let (window, state) = slider_window(cx, recapture, false);
    redraw(cx, window);
    notify(cx, window);
    down(cx, window, INSIDE);
    assert!(state.dragging.get(), "press reached the unpresented slider");
    cx.platform()
        .expect_window(window.into())
        .skip_next_present();
    present(cx, window);
    move_pointer(cx, window, OUTSIDE);
    up(cx, window, OUTSIDE);
    assert_released(&state, &[OUTSIDE, OUTSIDE], "unpresented press");
    window
        .update(cx, |_, window, _| {
            assert_eq!(window.pointer_frame_id(), window.presented_pointer.frame_id);
            assert!(window.captured_hitbox().is_none());
        })
        .unwrap();
}

#[gpui::test]
fn r5_unpresented_press_prepaint(cx: &mut TestAppContext) {
    unpresented_press_then_failed_present(cx, Recapture::Prepaint);
}

#[gpui::test]
fn r5_unpresented_press_paint(cx: &mut TestAppContext) {
    unpresented_press_then_failed_present(cx, Recapture::Paint);
}

fn retained_press_then_memo_retry(cx: &mut TestAppContext, recapture: Recapture) {
    let (window, state) = slider_window(cx, recapture, true);
    redraw(cx, window);
    cx.platform()
        .expect_window(window.into())
        .skip_next_present();
    cx.update_window(window.into(), |_, window, cx| {
        window.refresh();
        window.draw(cx);
        window.present(cx);
    })
    .unwrap();
    down(cx, window, INSIDE);
    assert!(state.dragging.get(), "press reached the retained slider");
    present(cx, window);
    move_pointer(cx, window, OUTSIDE);
    up(cx, window, OUTSIDE);
    assert_released(&state, &[OUTSIDE, OUTSIDE], "cached recovery draw");
}

#[gpui::test]
fn r5_retained_memo_prepaint(cx: &mut TestAppContext) {
    retained_press_then_memo_retry(cx, Recapture::Prepaint);
}

#[gpui::test]
fn r5_retained_memo_paint(cx: &mut TestAppContext) {
    retained_press_then_memo_retry(cx, Recapture::Paint);
}

#[gpui::test]
fn d7_release_after_redraw_is_visible_to_held_event(cx: &mut TestAppContext) {
    let released = Rc::new(Cell::new(None));
    let window = open(cx, {
        let released = released.clone();
        move |_, _| {
            let released = released.clone();
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hit, window, _| {
                    window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                        if phase.bubble() && hit.is_hovered(window) {
                            window.capture_pointer(hit.id);
                            window.refresh();
                            window.draw(cx);
                            window.present(cx);
                            window.release_pointer();
                            released.set(Some(window.captured_hitbox().is_none()));
                        }
                    });
                },
            )
            .size(px(40.))
            .into_any_element()
        }
    });
    redraw(cx, window);
    down(cx, window, INSIDE);
    assert_eq!(
        released.get(),
        Some(true),
        "capture cleared inside held event"
    );
    window
        .update(cx, |_, window, _| {
            assert!(window.captured_hitbox().is_none())
        })
        .unwrap();
}

struct Random(u64);

impl Random {
    fn next(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

#[gpui::test]
fn d6_fuzz_drag_with_unpresented_draws(cx: &mut TestAppContext) {
    let (window, state) = slider_window(cx, Recapture::Paint, false);
    let mut random = Random(0x2545f4914f6cdd1d);
    for step in 0..2000 {
        state.positions.borrow_mut().clear();
        redraw(cx, window);
        down(cx, window, INSIDE);
        redraw(cx, window);
        let moves = random.next(6);
        for turn in 0..moves {
            match random.next(4) {
                0 => {
                    cx.platform()
                        .expect_window(window.into())
                        .skip_next_present();
                    redraw(cx, window);
                }
                1 => redraw(cx, window),
                2 => present(cx, window),
                _ => notify(cx, window),
            }
            move_pointer(cx, window, OUTSIDE);
            assert_eq!(
                state.positions.borrow().len(),
                turn + 1,
                "captured move {turn} during drag {step}"
            );
        }
        up(cx, window, OUTSIDE);
        assert_released(&state, &vec![OUTSIDE; moves + 1], "mixed draw and present");
        window
            .update(cx, |_, window, _| {
                assert!(window.captured_hitbox().is_none())
            })
            .unwrap();
    }
}

fn late_sibling(cx: &mut TestAppContext, close: bool) {
    let [opener, field, row] = handles(cx);
    let opened = Rc::new(Cell::new(true));
    let mounted = Rc::new(Cell::new(false));
    let window = open(cx, {
        let (field, opener, row) = (field.clone(), opener.clone(), row.clone());
        let (opened, mounted) = (opened.clone(), mounted.clone());
        move |_, _| {
            let mut host = modal_scope("pane").child(overlay(&opener));
            if opened.get() {
                host = host.overlay("dialog", &field, overlay(&field));
            }
            div()
                .child(host)
                .children(mounted.get().then(|| div().id("sibling").track_focus(&row)))
                .into_any_element()
        }
    });
    opened.set(false);
    focus(cx, window, &opener);
    redraw(cx, window);
    opened.set(true);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(field));
    opened.set(!close);
    focus(cx, window, &row);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window).as_ref(),
        Some(&row),
        "unmounted sibling focus"
    );
    mounted.set(true);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(row), "mounted sibling focus");
}

#[gpui::test]
fn e1_late_sibling_while_open(cx: &mut TestAppContext) {
    late_sibling(cx, false);
}

#[gpui::test]
fn e1_late_sibling_while_closing(cx: &mut TestAppContext) {
    late_sibling(cx, true);
}

#[gpui::test]
fn replacement_reusing_a_focused_handle_restores_the_opener(cx: &mut TestAppContext) {
    let [opener, initial, shared] = handles(cx);
    let dialog = Rc::new(Cell::new(None));
    let window = open(cx, {
        let (opener, shared, dialog) = (opener.clone(), shared.clone(), dialog.clone());
        move |_, _| {
            let mut host = modal_scope("pane").child(overlay(&opener));
            if let Some(id) = dialog.get() {
                host = host.overlay(
                    id,
                    &initial,
                    div()
                        .child(div().id("initial").track_focus(&initial))
                        .child(div().id("shared").track_focus(&shared)),
                );
            }
            host.into_any_element()
        }
    });
    focus(cx, window, &opener);
    redraw(cx, window);
    dialog.set(Some("first"));
    redraw(cx, window);
    focus(cx, window, &shared);
    redraw(cx, window);
    dialog.set(Some("replacement"));
    redraw(cx, window);
    assert_eq!(
        focused(cx, window),
        Some(shared),
        "replacement kept the shared field"
    );
    dialog.set(None);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window),
        Some(opener),
        "replacement restored the opener"
    );
}

#[gpui::test]
fn e6_replacement_after_a_sibling_opener(cx: &mut TestAppContext) {
    let [opener, first, second] = handles(cx);
    let active = Rc::new(Cell::new(None));
    let window = open(cx, {
        let (opener, first, second, active) = (
            opener.clone(),
            first.clone(),
            second.clone(),
            active.clone(),
        );
        move |_, _| {
            let mut host = modal_scope("pane");
            if let Some((id, field)) = active.get() {
                let focus = if field { &second } else { &first };
                host = host.overlay(id, focus, overlay(focus));
            }
            div()
                .child(host)
                .child(div().id("sibling").track_focus(&opener))
                .into_any_element()
        }
    });
    focus(cx, window, &opener);
    redraw(cx, window);
    active.set(Some(("first", false)));
    focus(cx, window, &first);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(first));
    active.set(Some(("replacement", true)));
    redraw(cx, window);
    assert_eq!(
        focused(cx, window),
        Some(second),
        "replacement dialog takes focus"
    );
    active.set(None);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window),
        Some(opener),
        "sibling opener regains focus"
    );
}
