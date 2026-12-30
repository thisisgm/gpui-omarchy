use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::{
    AnyElement, App, AppContext, ClickEvent, Context, Empty, Entity, FocusHandle,
    InteractiveElement, IntoElement, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, PlatformInput, Point, Render, StatefulInteractiveElement,
    StyleRefinement, Styled, TestAppContext, Window, WindowHandle, div, memo, modal_scope, point,
    px, size,
};

crate::actions!(round2, [GlobalAction, LocalAction]);

type Build = dyn Fn(&mut Window, &mut App) -> AnyElement;

struct Surface(Box<Build>);

impl Render for Surface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        (self.0)(window, cx)
    }
}

fn open(
    cx: &mut TestAppContext,
    build: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
) -> WindowHandle<Surface> {
    cx.open_window(size(px(300.), px(200.)), |_, _| Surface(Box::new(build)))
}

fn draw<V: 'static>(cx: &mut TestAppContext, handle: WindowHandle<V>) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx);
        window.present(cx);
    })
    .unwrap();
}

fn redraw(cx: &mut TestAppContext, handle: WindowHandle<Surface>) {
    handle.update(cx, |_, _, cx| cx.notify()).unwrap();
    draw(cx, handle);
}

fn send<V: 'static>(cx: &mut TestAppContext, handle: WindowHandle<V>, input: PlatformInput) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_event(input, cx);
    })
    .unwrap();
}

fn move_pointer<V: 'static>(
    cx: &mut TestAppContext,
    handle: WindowHandle<V>,
    position: Point<Pixels>,
) {
    send(
        cx,
        handle,
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        }),
    );
}

fn down<V: 'static>(cx: &mut TestAppContext, handle: WindowHandle<V>, position: Point<Pixels>) {
    send(
        cx,
        handle,
        PlatformInput::MouseDown(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
    );
}

fn up<V: 'static>(cx: &mut TestAppContext, handle: WindowHandle<V>, position: Point<Pixels>) {
    send(
        cx,
        handle,
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
    );
}

fn click<V: 'static>(cx: &mut TestAppContext, handle: WindowHandle<V>, position: Point<Pixels>) {
    move_pointer(cx, handle, position);
    down(cx, handle, position);
    up(cx, handle, position);
}

fn focus(cx: &mut TestAppContext, handle: WindowHandle<Surface>, focus: &FocusHandle) {
    handle
        .update(cx, |_, window, cx| focus.focus(window, cx))
        .unwrap();
}

fn focused(cx: &mut TestAppContext, handle: WindowHandle<Surface>) -> Option<FocusHandle> {
    handle
        .update(cx, |_, window, cx| window.focused(cx))
        .unwrap()
}

fn handles<const N: usize>(cx: &TestAppContext) -> [FocusHandle; N] {
    cx.update(|cx| std::array::from_fn(|_| cx.focus_handle().tab_stop(true)))
}

fn overlay(focus: &FocusHandle) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .child(div().id("overlay-control").size(px(30.)).track_focus(focus))
}

#[gpui::test]
fn round2_failed_present_dispatches_one_pointer_generation(cx: &mut TestAppContext) {
    let generation = Rc::new(Cell::new(0));
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let outside = Rc::new(Cell::new(0));
    let window = open(cx, {
        let (generation, clicks, outside) = (generation.clone(), clicks.clone(), outside.clone());
        move |_, _| {
            let rendered = generation.get();
            let (clicks, outside) = (clicks.clone(), outside.clone());
            div()
                .size_full()
                .child(
                    div()
                        .id("stable")
                        .absolute()
                        .left(px(if rendered == 2 { 100. } else { 0. }))
                        .size(px(40.))
                        .on_click(move |event, _, _| {
                            if let ClickEvent::Mouse(event) = event {
                                clicks.borrow_mut().push((rendered, event.up.position.x));
                            }
                        })
                        .on_mouse_up_out(MouseButton::Left, move |_, _, _| {
                            outside.set(outside.get() + 1)
                        }),
                )
                .into_any_element()
        }
    });
    window
        .update(cx, |_, window, _| window.set_layout_mirrored(true))
        .unwrap();
    redraw(cx, window);
    click(cx, window, point(px(290.), px(10.)));
    assert_eq!(*clicks.borrow(), [(0, px(10.))]);

    for failed_generation in [1, 2] {
        generation.set(failed_generation);
        if failed_generation == 2 {
            window
                .update(cx, |_, window, _| window.set_layout_mirrored(false))
                .unwrap();
        }
        cx.platform()
            .expect_window(window.into())
            .skip_next_present();
        redraw(cx, window);
        click(cx, window, point(px(290.), px(10.)));
    }
    assert_eq!(*clicks.borrow(), [(0, px(10.)); 3]);
    assert_eq!(outside.get(), 0);

    cx.update_window(window.into(), |_, window, cx| window.present(cx))
        .unwrap();
    click(cx, window, point(px(110.), px(10.)));
    assert_eq!(clicks.borrow().last(), Some(&(2, px(110.))));
    assert_eq!(clicks.borrow().len(), 4);
    assert_eq!(outside.get(), 0);
}

#[gpui::test]
fn round2_idle_host_keeps_skipped_sibling_focus(cx: &mut TestAppContext) {
    let [sibling] = handles(cx);
    let shown = Rc::new(Cell::new(true));
    let window = open(cx, {
        let (shown, sibling) = (shown.clone(), sibling.clone());
        move |_, _| {
            let control = || div().id("sibling").size(px(20.)).track_focus(&sibling);
            div()
                .size_full()
                .child(modal_scope("idle"))
                .children(shown.get().then(control))
                .into_any_element()
        }
    });
    focus(cx, window, &sibling);
    redraw(cx, window);
    shown.set(false);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(sibling.clone()));
    shown.set(true);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(sibling));
}

fn focus_fixture(
    cx: &mut TestAppContext,
) -> (WindowHandle<Surface>, Rc<Cell<bool>>, [FocusHandle; 3]) {
    let [background, first, other] = handles(cx);
    let shown = Rc::new(Cell::new(false));
    let window = open(cx, {
        let (shown, background, first, other) = (
            shown.clone(),
            background.clone(),
            first.clone(),
            other.clone(),
        );
        move |_, _| {
            let background = div()
                .id("background")
                .size(px(20.))
                .track_focus(&background);
            let mut host = modal_scope("host")
                .size_full()
                .child(background)
                .child(div().id("other").size(px(20.)).track_focus(&other));
            if shown.get() {
                host = host.overlay("first", &first, overlay(&first));
            }
            host.into_any_element()
        }
    });
    focus(cx, window, &background);
    redraw(cx, window);
    (window, shown, [background, first, other])
}

#[gpui::test]
fn round2_explicit_open_saves_previous_focus(cx: &mut TestAppContext) {
    let (window, shown, [background, first, _]) = focus_fixture(cx);
    shown.set(true);
    focus(cx, window, &first);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(first));
    shown.set(false);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(background));
}

#[gpui::test]
fn round2_explicit_focus_on_close_takes_precedence(cx: &mut TestAppContext) {
    let (window, shown, [_, first, other]) = focus_fixture(cx);
    shown.set(true);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(first.clone()));

    focus(cx, window, &other);
    draw(cx, window);
    assert_eq!(focused(cx, window), Some(first));

    shown.set(false);
    focus(cx, window, &other);
    redraw(cx, window);
    assert_eq!(focused(cx, window), Some(other));
}

#[gpui::test]
fn round2_inert_block_mouse_still_occludes(cx: &mut TestAppContext) {
    let [first] = handles(cx);
    let shown = Rc::new(Cell::new(false));
    let covered_clicks = Rc::new(Cell::new(0));
    let window = open(cx, {
        let (shown, covered_clicks) = (shown.clone(), covered_clicks.clone());
        move |_, _| {
            let covered_clicks = covered_clicks.clone();
            let mut host = modal_scope("host")
                .absolute()
                .top_0()
                .left_0()
                .size(px(150.))
                .child(div().size_full().occlude());
            if shown.get() {
                host = host.overlay("first", &first, overlay(&first));
            }
            let under = div()
                .id("under")
                .size_full()
                .on_click(move |_, _, _| covered_clicks.set(covered_clicks.get() + 1));
            div()
                .size_full()
                .child(under)
                .child(host)
                .into_any_element()
        }
    });
    let covered = point(px(120.), px(120.));
    let exposed = point(px(175.), px(120.));
    redraw(cx, window);
    click(cx, window, covered);
    assert_eq!(covered_clicks.get(), 0);
    shown.set(true);
    redraw(cx, window);
    click(cx, window, covered);
    assert_eq!(covered_clicks.get(), 0);
    click(cx, window, exposed);
    assert_eq!(covered_clicks.get(), 1);
    cx.platform()
        .expect_window(window.into())
        .skip_next_present();
    redraw(cx, window);
    click(cx, window, covered);
    assert_eq!(covered_clicks.get(), 1);
}

fn covered_press(cx: &mut TestAppContext, draggable: bool) {
    let [first] = handles(cx);
    let shown = Rc::new(Cell::new(false));
    let clicks = Rc::new(Cell::new(0));
    let window = open(cx, {
        let (shown, clicks) = (shown.clone(), clicks.clone());
        move |_, _| {
            let clicks = clicks.clone();
            let item = div()
                .id("item")
                .size(px(60.))
                .bg(crate::black())
                .active(|style| style.bg(crate::white()))
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
            let item = if draggable {
                item.on_drag(1_u32, |_, _, _, cx| cx.new(|_| Empty))
            } else {
                item
            };
            let mut host = modal_scope("host").size_full().child(item);
            if shown.get() {
                host = host.overlay("first", &first, overlay(&first));
            }
            host.into_any_element()
        }
    });
    let inside = point(px(50.), px(50.));
    let outside = point(px(180.), px(100.));
    redraw(cx, window);
    move_pointer(cx, window, inside);
    down(cx, window, inside);
    draw(cx, window);
    let item_is_active = |cx: &mut TestAppContext| {
        cx.update_window(window.into(), |_, window, _| {
            let quads = &window.rendered_frame.scene.quads;
            let white = crate::white().into();
            quads.iter().any(|quad| quad.background == white)
        })
        .unwrap()
    };
    assert!(item_is_active(cx), "control was armed");
    shown.set(true);
    redraw(cx, window);
    up(cx, window, inside);
    shown.set(false);
    redraw(cx, window);

    if draggable {
        move_pointer(cx, window, outside);
        assert!(!cx.update(|cx| cx.has_active_drag()));
    } else {
        down(cx, window, outside);
        move_pointer(cx, window, inside);
        up(cx, window, inside);
        assert_eq!(clicks.get(), 0);
    }
    assert!(
        !item_is_active(cx),
        "covered press left the active style set"
    );
    click(cx, window, inside);
    assert_eq!(clicks.get(), 1);
}

#[gpui::test]
fn round2_covering_press_cancels_pending_drag(cx: &mut TestAppContext) {
    covered_press(cx, true);
}

#[gpui::test]
fn round2_covering_press_cancels_pending_click(cx: &mut TestAppContext) {
    covered_press(cx, false);
}

#[gpui::test]
fn round2_removed_covered_layer_passes_focus_back(cx: &mut TestAppContext) {
    for (mounted, sibling_wins) in [(true, false), (false, false), (true, true)] {
        let [background, first, second, sibling] = handles(cx);
        let state = Rc::new(Cell::new((false, false, true)));
        let window = open(cx, {
            let (state, background, first, second, sibling) = (
                state.clone(),
                background.clone(),
                first.clone(),
                second.clone(),
                sibling.clone(),
            );
            move |_, _| {
                let (a, b, show_background) = state.get();
                let mut host = modal_scope("host")
                    .size(px(90.))
                    .children(show_background.then(|| {
                        div()
                            .id("background")
                            .size(px(20.))
                            .track_focus(&background)
                    }));
                if a {
                    host = host.overlay("a", &first, overlay(&first));
                }
                if b {
                    host = host.overlay("b", &second, overlay(&second));
                }
                div()
                    .flex()
                    .child(host)
                    .child(div().id("sibling").size(px(20.)).track_focus(&sibling))
                    .into_any_element()
            }
        });
        focus(cx, window, &background);
        redraw(cx, window);
        for (state_value, expected) in [
            ((true, false, true), &first),
            ((true, true, true), &second),
            ((false, true, mounted), &second),
        ] {
            state.set(state_value);
            redraw(cx, window);
            assert_eq!(focused(cx, window).as_ref(), Some(expected));
        }
        if sibling_wins {
            focus(cx, window, &sibling);
        }
        state.set((false, false, mounted));
        redraw(cx, window);
        let expected = if sibling_wins {
            Some(sibling)
        } else {
            mounted.then_some(background)
        };
        assert_eq!(focused(cx, window), expected);
    }
}

#[gpui::test]
fn round2_tab_respects_keymap_and_focused_key_listener(cx: &mut TestAppContext) {
    let [first, second] = handles(cx);
    let keys = Rc::new(Cell::new(0));
    let actions = Rc::new(Cell::new(0));
    cx.update(|cx| cx.bind_keys([KeyBinding::new("shift-tab", LocalAction, None)]));
    let window = open(cx, {
        let (first, second, keys, actions) =
            (first.clone(), second.clone(), keys.clone(), actions.clone());
        move |_, _| {
            let (keys, actions) = (keys.clone(), actions.clone());
            modal_scope("host")
                .size_full()
                .overlay(
                    "dialog",
                    &first,
                    div()
                        .flex()
                        .child(
                            div()
                                .id("first")
                                .track_focus(&first)
                                .on_key_down(move |event, _, cx| {
                                    if event.keystroke.key == "tab" {
                                        keys.set(keys.get() + 1);
                                        cx.stop_propagation();
                                    }
                                })
                                .on_action(move |_: &LocalAction, _, cx| {
                                    actions.set(actions.get() + 1);
                                    cx.stop_propagation();
                                }),
                        )
                        .child(div().id("second").track_focus(&second)),
                )
                .into_any_element()
        }
    });
    redraw(cx, window);
    cx.simulate_keystrokes(window.into(), "tab shift-tab");
    assert_eq!(keys.get(), 1);
    assert_eq!(actions.get(), 1);
    assert_eq!(focused(cx, window), Some(first.clone()));
    focus(cx, window, &second);
    cx.simulate_keystrokes(window.into(), "tab");
    assert_eq!(focused(cx, window), Some(first));
}

#[gpui::test]
fn round2_action_availability_matches_modal_dispatch(cx: &mut TestAppContext) {
    let [first, background, sibling] = handles(cx);
    cx.update(|cx| {
        cx.on_action(|_: &GlobalAction, _| {});
    });
    let window = open(cx, {
        let (background, sibling) = (background.clone(), sibling.clone());
        move |_, _| {
            div()
                .child(
                    modal_scope("host")
                        .child(
                            div()
                                .id("background")
                                .track_focus(&background)
                                .on_action(|_: &LocalAction, _, _| {}),
                        )
                        .overlay(
                            "dialog",
                            &first,
                            div()
                                .id("first")
                                .track_focus(&first)
                                .on_action(|_: &LocalAction, _, _| {}),
                        ),
                )
                .child(div().id("sibling").track_focus(&sibling))
                .into_any_element()
        }
    });
    redraw(cx, window);
    window
        .update(cx, |_, window, cx| {
            assert!(window.is_action_available(&LocalAction, cx));
            assert!(!window.is_action_available(&GlobalAction, cx));
            assert!(!window.is_action_available_in(&LocalAction, &background, cx));
            assert!(window.is_action_available_in(&GlobalAction, &sibling, cx));
        })
        .unwrap();
}

#[gpui::test]
fn round2_modal_scope_paints_and_clips_its_style(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        modal_scope("styled")
            .size(px(40.))
            .bg(crate::white())
            .border_1()
            .border_color(crate::black())
            .overflow_hidden()
            .text_size(px(23.))
            .child(
                div()
                    .absolute()
                    .size(px(80.))
                    .occlude()
                    .child("styled text"),
            )
            .into_any_element()
    });
    window
        .update(cx, |_, window, _| window.set_a11y_inspected(true))
        .unwrap();
    redraw(cx, window);
    window
        .update(cx, |_, window, _| {
            let frame = &window.rendered_frame;
            let quads = &frame.scene.quads;
            let white = crate::white().into();
            let black = crate::black();
            assert!(quads.iter().any(|quad| quad.background == white));
            assert!(quads.iter().any(|quad| quad.border_color == black));
            assert!(frame.hit_test(point(px(60.), px(10.))).ids.is_empty());
            assert_eq!(window.rendered_texts()[0].font_size, px(23.));
        })
        .unwrap();
}

struct CachedControl {
    renders: Rc<Cell<usize>>,
    clicks: Rc<Cell<usize>>,
}

impl Render for CachedControl {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let clicks = self.clicks.clone();
        div()
            .id("cached-control")
            .size_full()
            .role(accesskit::Role::Button)
            .aria_label("cached control")
            .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
    }
}

struct CachedHost {
    offset: Pixels,
    shown: Rc<Cell<bool>>,
    focus: FocusHandle,
    cached: Entity<CachedControl>,
    memo_renders: Rc<Cell<usize>>,
}

impl Render for CachedHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let memo_renders = self.memo_renders.clone();
        let cached = self
            .cached
            .clone()
            .cached(StyleRefinement::default().size(px(20.)));
        let measured = memo("fixed", (), move |_, _| {
            memo_renders.set(memo_renders.get() + 1);
            div()
                .id("memo-control")
                .size_full()
                .role(accesskit::Role::Button)
                .aria_label("memo control")
                .occlude()
        })
        .size(px(20.));
        let mut host = modal_scope("host")
            .absolute()
            .top_0()
            .left(self.offset)
            .size(px(60.))
            .child(cached)
            .child(measured);
        if self.shown.get() {
            host = host.overlay("dialog", &self.focus, overlay(&self.focus));
        }
        div().size_full().child(host)
    }
}

#[gpui::test]
fn round2_idle_host_replays_cached_view_and_memo_with_accesskit(cx: &mut TestAppContext) {
    let renders = Rc::new(Cell::new(0));
    let memo_renders = Rc::new(Cell::new(0));
    let clicks = Rc::new(Cell::new(0));
    let shown = Rc::new(Cell::new(false));
    let window = cx.open_window(size(px(300.), px(200.)), |window, cx| {
        window.set_a11y_inspected(true);
        CachedHost {
            offset: px(0.),
            shown: shown.clone(),
            focus: cx.focus_handle(),
            cached: cx.new(|_| CachedControl {
                renders: renders.clone(),
                clicks: clicks.clone(),
            }),
            memo_renders: memo_renders.clone(),
        }
    });
    move_pointer(cx, window, point(px(299.), px(199.)));
    draw(cx, window);
    let initial = (renders.get(), memo_renders.get());
    window
        .update(cx, |host, _, cx| {
            host.offset = px(80.);
            cx.notify();
        })
        .unwrap();
    draw(cx, window);
    assert_eq!(
        (renders.get(), memo_renders.get()),
        initial,
        "idle shift replay"
    );
    window
        .update(cx, |_, window, _| {
            assert_eq!(window.frame_cache_stats().hits, 2);
            let update = window.a11y.last_tree_update().unwrap();
            let expected = 80. * f64::from(window.scale_factor());
            for label in ["cached control", "memo control"] {
                let (_, node) = update
                    .nodes
                    .iter()
                    .find(|(_, node)| node.label() == Some(label))
                    .unwrap();
                assert_eq!(node.bounds().unwrap().x0, expected);
            }
        })
        .unwrap();

    click(cx, window, point(px(10.), px(10.)));
    assert_eq!(clicks.get(), 0);
    click(cx, window, point(px(90.), px(10.)));
    assert_eq!(clicks.get(), 1);

    for open in [true, false] {
        cx.update_window(window.into(), |_, window, cx| {
            let before = (renders.get(), memo_renders.get());
            shown.set(open);
            window.draw(cx);
            window.present(cx);
            assert_eq!(
                (renders.get(), memo_renders.get()),
                (before.0 + 1, before.1 + 1),
                "rebuild during transition to open={open}"
            );
            let update = window.a11y.last_tree_update().unwrap();
            let shown_to_accesskit = update
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some("cached control"));
            assert_eq!(shown_to_accesskit, !open);
        })
        .unwrap();
        click(cx, window, point(px(90.), px(10.)));
        assert_eq!(clicks.get(), if open { 1 } else { 2 });
    }

    cx.run_frame();
    let after_close = (renders.get(), memo_renders.get());
    draw(cx, window);
    assert_eq!((renders.get(), memo_renders.get()), after_close);
}

#[cfg(feature = "profiler")]
#[gpui::test]
fn round2_present_retry_does_not_sample_draw_phases_twice(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| div().size_full().into_any_element());
    cx.platform()
        .expect_window(window.into())
        .skip_next_present();
    redraw(cx, window);
    cx.update_window(window.into(), |_, window, cx| {
        let failed = *window.frame_stage_samples().last().unwrap();
        assert!(!failed.presented);
        assert!(failed.layout + failed.prepaint + failed.paint > std::time::Duration::ZERO);
        let retry = std::time::Instant::now();
        window.present(cx);
        let passed = window.frame_stage_samples().last().unwrap();
        assert!(passed.presented);
        assert!(passed.timestamp >= retry);
        assert_eq!(
            passed.layout + passed.prepaint + passed.paint,
            std::time::Duration::ZERO
        );
        assert_eq!(passed.total, passed.present);
    })
    .unwrap();
}

#[cfg(feature = "profiler")]
#[gpui::test]
fn round2_active_pointer_sustain_does_not_count_as_idle(cx: &mut TestAppContext) {
    use crate::{PlatformWindow, RequestFrameOptions, WindowOptions};

    let window = cx
        .application_handle()
        .open_window(WindowOptions::default(), |_, cx| {
            cx.new(|_| {
                Surface(Box::new(|_, _| {
                    div()
                        .size_full()
                        .on_mouse_move(|_, window, _| window.refresh())
                        .into_any_element()
                }))
            })
        })
        .unwrap();
    let platform = cx.platform().expect_window(window.into());
    platform.enable_frame_feedback();
    platform.simulate_active_status_change(true);
    platform.simulate_frame_request(RequestFrameOptions::default());
    for x in 0..8 {
        platform.simulate_input(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(x as f32), px(5.)),
            ..Default::default()
        }));
    }
    let before = platform.presented_frames().unwrap().committed;
    for _ in 0..40 {
        platform.simulate_frame_request(RequestFrameOptions::default());
    }
    assert_eq!(platform.presented_frames().unwrap().committed - before, 40);
    let streak = cx
        .update_window(window.into(), |_, window, _| {
            window.window_profiler.idle_wakeup_streak()
        })
        .unwrap();
    assert_eq!(streak, 0);
}

mod round3;
mod round4;
