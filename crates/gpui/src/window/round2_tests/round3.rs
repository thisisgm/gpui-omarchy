use super::{down, focus, focused, handles, move_pointer, open, overlay, redraw, up};
use crate::{
    AnyElement, AppContext, ClickEvent, Context, FocusHandle, HitboxBehavior, InteractiveElement,
    IntoElement, Keystroke, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, StatefulInteractiveElement, StyleRefinement, Styled, TestAppContext, Window,
    canvas, div, memo, modal_scope, point, px,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
pub(super) struct Slider {
    pub(super) dragging: Cell<bool>,
    pub(super) positions: RefCell<Vec<Point<Pixels>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Recapture {
    Never,
    Prepaint,
    Paint,
}

pub(super) fn slider(state: Rc<Slider>, recapture: Recapture) -> impl IntoElement {
    let prepaint = state.clone();
    canvas(
        move |bounds, window, _| {
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            if recapture == Recapture::Prepaint && prepaint.dragging.get() {
                window.capture_pointer(hitbox.id);
            }
            hitbox
        },
        move |_, hitbox, window, _| {
            if recapture == Recapture::Paint && state.dragging.get() {
                window.capture_pointer(hitbox.id);
            }

            let hit = hitbox.clone();
            let slider = state.clone();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, window, _| {
                if phase.bubble() && hit.is_hovered(window) {
                    slider.dragging.set(true);
                    window.capture_pointer(hit.id);
                }
            });

            let hit = hitbox.clone();
            let slider = state.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase.bubble() && slider.dragging.get() && hit.is_hovered(window) {
                    assert_eq!(event.position, window.mouse_position());
                    slider.positions.borrow_mut().push(event.position);
                }
            });

            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _| {
                if phase.bubble() && hitbox.is_hovered(window) {
                    if recapture == Recapture::Prepaint {
                        window.release_pointer();
                    }
                    state.dragging.set(false);
                    state.positions.borrow_mut().push(event.position);
                }
            });
        },
    )
    .size(px(40.))
}

#[gpui::test]
fn capture_recapture_waits_for_a_successful_present(cx: &mut TestAppContext) {
    for recapture in [Recapture::Paint, Recapture::Prepaint] {
        let state = Rc::new(Slider::default());
        let original = state.clone();
        let window = open(cx, move |_, _| {
            slider(original.clone(), recapture).into_any_element()
        });
        redraw(cx, window);
        let inside = point(px(10.), px(10.));
        let outside = point(px(310.), px(220.));
        down(cx, window, inside);
        cx.platform()
            .expect_window(window.into())
            .skip_next_present();
        redraw(cx, window);
        move_pointer(cx, window, outside);
        up(cx, window, outside);
        assert_eq!(
            *state.positions.borrow(),
            [outside, outside],
            "retained slider"
        );
        assert!(!state.dragging.get(), "retained slider released");
        window
            .update(cx, |_, window, cx| window.present(cx))
            .unwrap();
        assert!(
            window
                .update(cx, |_, window, _| window.captured_hitbox().is_none())
                .unwrap(),
            "retry did not resurrect the released capture"
        );
    }
}

#[gpui::test]
fn prepaint_capture_uses_presented_mirror_topology(cx: &mut TestAppContext) {
    let unmirrored = Rc::new(Cell::new(false));
    let seen = Rc::new(Cell::new(None));
    let window = open(cx, {
        let unmirrored = unmirrored.clone();
        let seen = seen.clone();
        move |_, _| {
            let unmirrored = unmirrored.get();
            let seen = seen.clone();
            canvas(
                move |bounds, window, _| {
                    let hit = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                    if unmirrored {
                        window.capture_pointer(hit.id);
                    }
                    hit
                },
                move |bounds, hit, window, _| {
                    if unmirrored {
                        window.with_unmirrored(bounds, |window| {
                            window.on_mouse_event(
                                move |event: &MouseMoveEvent, phase, window, _| {
                                    if phase.bubble() && hit.is_hovered(window) {
                                        seen.set(Some(event.position));
                                    }
                                },
                            );
                        });
                    }
                },
            )
            .size(px(40.))
            .into_any_element()
        }
    });
    window
        .update(cx, |_, window, _| window.set_layout_mirrored(true))
        .unwrap();
    redraw(cx, window);
    move_pointer(cx, window, point(px(270.), px(10.)));
    unmirrored.set(true);
    redraw(cx, window);
    for (physical, logical) in [(310., 50.), (320., 60.)] {
        seen.set(None);
        move_pointer(cx, window, point(px(physical), px(10.)));
        assert_eq!(
            seen.get(),
            Some(point(px(logical), px(10.))),
            "prepaint capture uses the successfully presented coordinates"
        );
        cx.platform()
            .expect_window(window.into())
            .skip_next_present();
        redraw(cx, window);
    }
}

#[gpui::test]
fn failed_sibling_modal_keeps_mirrored_capture(cx: &mut TestAppContext) {
    let [initial] = handles(cx);
    let opened = Rc::new(Cell::new(false));
    let same_host = Rc::new(Cell::new(false));
    let state = Rc::new(Slider::default());
    let window = open(cx, {
        let opened = opened.clone();
        let same_host = same_host.clone();
        let state = state.clone();
        move |_, _| {
            let slider = slider(state.clone(), Recapture::Never).into_any_element();
            let mut host = modal_scope("pane").size(px(80.));
            let mut root = div().size_full().flex();
            if same_host.get() {
                host = host.child(slider);
            } else {
                root = root.child(slider);
            }
            if opened.get() {
                host = host.overlay("dialog", &initial, overlay(&initial));
            }
            root.child(host).into_any_element()
        }
    });
    window
        .update(cx, |_, window, _| window.set_layout_mirrored(true))
        .unwrap();
    redraw(cx, window);
    down(cx, window, point(px(290.), px(10.)));
    assert!(state.dragging.get(), "press reached mirrored slider");

    opened.set(true);
    let mut expected = Vec::new();
    for x in [310., 320.] {
        cx.platform()
            .expect_window(window.into())
            .skip_next_present();
        redraw(cx, window);
        move_pointer(cx, window, point(px(x), px(10.)));
        expected.push(point(px(300. - x), px(10.)));
    }
    up(cx, window, point(px(330.), px(10.)));
    expected.push(point(px(-30.), px(10.)));
    assert_eq!(
        *state.positions.borrow(),
        expected,
        "mirrored move and release before retry"
    );
    assert!(!state.dragging.get(), "mirrored slider released");
    window
        .update(cx, |_, window, cx| window.present(cx))
        .unwrap();
    assert!(
        window
            .update(cx, |_, window, _| window.captured_hitbox().is_none())
            .unwrap()
    );

    same_host.set(true);
    opened.set(false);
    redraw(cx, window);
    down(cx, window, point(px(290.), px(10.)));
    assert!(state.dragging.get(), "press before the covering modal");
    opened.set(true);
    redraw(cx, window);
    assert!(
        window
            .update(cx, |_, window, _| window.captured_hitbox().is_none())
            .unwrap(),
        "a successfully presented covering modal releases capture"
    );
}

#[gpui::test]
fn click_dispatch_uses_held_geometry_and_scopes_after_present(cx: &mut TestAppContext) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let window = open(cx, {
        let events = events.clone();
        move |_, _| {
            let parent = events.clone();
            let release = events.clone();
            let child = events.clone();
            div()
                .id("parent")
                .size_full()
                .on_click(move |event: &ClickEvent, window, _| {
                    assert_eq!(event.position(), point(px(10.), px(10.)));
                    assert_eq!(window.mouse_position(), event.position());
                    parent.borrow_mut().push("parent");
                })
                .child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
                                if phase.bubble() {
                                    release.borrow_mut().push("release");
                                }
                            });
                        },
                    )
                    .size(px(1.)),
                )
                .child(
                    div()
                        .id("child")
                        .size(px(40.))
                        .on_click(move |_, window, cx| {
                            child.borrow_mut().push("child");
                            window.set_layout_mirrored(false);
                            window.refresh();
                            window.dispatch_keystroke(Keystroke::parse("a").unwrap(), cx);
                            window.present(cx);
                        }),
                )
                .into_any_element()
        }
    });
    window
        .update(cx, |_, window, _| window.set_layout_mirrored(true))
        .unwrap();
    redraw(cx, window);
    let at = point(px(290.), px(10.));
    move_pointer(cx, window, at);
    down(cx, window, at);
    up(cx, window, at);
    assert_eq!(
        *events.borrow(),
        ["child", "release", "parent"],
        "held mouse-up listeners"
    );
}

fn fields(first: &FocusHandle, second: &FocusHandle) -> impl IntoElement {
    div()
        .absolute()
        .size(px(60.))
        .child(div().id("first").size(px(20.)).track_focus(first))
        .child(div().id("second").size(px(20.)).track_focus(second))
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Dialogs {
    #[default]
    Closed,
    First,
    Nested,
    Replacement,
}

struct FocusPane {
    opener: FocusHandle,
    first: FocusHandle,
    field: FocusHandle,
    second: FocusHandle,
}

impl FocusPane {
    fn element(&self, dialogs: Dialogs, opener_mounted: bool) -> AnyElement {
        let mut host = modal_scope("host").size(px(90.)).children(
            opener_mounted.then(|| div().id("opener").size(px(20.)).track_focus(&self.opener)),
        );
        if matches!(dialogs, Dialogs::First | Dialogs::Nested) {
            host = host.overlay("a", &self.first, fields(&self.first, &self.field));
        }
        if matches!(dialogs, Dialogs::Nested | Dialogs::Replacement) {
            host = host.overlay("b", &self.second, overlay(&self.second));
        }
        host.into_any_element()
    }
}

type PaneState = Rc<Cell<(Dialogs, bool)>>;

fn focus_pane(cx: &TestAppContext) -> Rc<FocusPane> {
    let [opener, first, field, second] = handles(cx);
    Rc::new(FocusPane {
        opener,
        first,
        field,
        second,
    })
}

#[gpui::test]
fn cached_idle_host_remembers_the_unmounted_opener(cx: &mut TestAppContext) {
    struct CachedPane {
        pane: Rc<FocusPane>,
        opened: bool,
        renders: Rc<Cell<usize>>,
    }

    impl Render for CachedPane {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let dialogs = if self.opened {
                Dialogs::First
            } else {
                Dialogs::Closed
            };
            self.pane.element(dialogs, !self.opened)
        }
    }

    let pane = focus_pane(cx);
    let renders = Rc::new(Cell::new(0));
    let cached = cx.update(|cx| {
        cx.new(|_| CachedPane {
            pane: pane.clone(),
            opened: false,
            renders: renders.clone(),
        })
    });
    let window = open(cx, {
        let cached = cached.clone();
        move |_, _| {
            div()
                .child(
                    cached
                        .clone()
                        .cached(StyleRefinement::default().size(px(90.))),
                )
                .into_any_element()
        }
    });
    focus(cx, window, &pane.opener);
    redraw(cx, window);
    let before = renders.get();
    redraw(cx, window);
    assert_eq!(renders.get(), before, "idle view replay");
    for (opened, expected) in [(true, &pane.first), (false, &pane.opener)] {
        cx.update(|cx| {
            cached.update(cx, |cached, cx| {
                cached.opened = opened;
                cx.notify();
            })
        });
        redraw(cx, window);
        assert_eq!(
            focused(cx, window).as_ref(),
            Some(expected),
            "cached opener transition"
        );
    }
}

#[gpui::test]
fn memoized_idle_host_restores_the_remounted_opener(cx: &mut TestAppContext) {
    let pane = focus_pane(cx);
    let opened = Rc::new(Cell::new(false));
    let renders = Rc::new(Cell::new(0));
    let window = open(cx, {
        let (pane, opened, renders) = (pane.clone(), opened.clone(), renders.clone());
        move |_, _| {
            let (pane, renders) = (pane.clone(), renders.clone());
            let opened = opened.get();
            div()
                .child(
                    memo("pane", opened, move |_, _| {
                        renders.set(renders.get() + 1);
                        let dialogs = if opened {
                            Dialogs::First
                        } else {
                            Dialogs::Closed
                        };
                        pane.element(dialogs, !opened)
                    })
                    .size(px(90.)),
                )
                .into_any_element()
        }
    });
    focus(cx, window, &pane.opener);
    redraw(cx, window);
    let before = renders.get();
    redraw(cx, window);
    assert_eq!(renders.get(), before, "idle memo replay");
    opened.set(true);
    redraw(cx, window);
    focus(cx, window, &pane.first);
    redraw(cx, window);
    opened.set(false);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window).as_ref(),
        Some(&pane.opener),
        "memoized opener restored"
    );
}

#[gpui::test]
fn covered_focus_request_keeps_the_current_field(cx: &mut TestAppContext) {
    let pane = focus_pane(cx);
    let rendered = pane.clone();
    let window = open(cx, move |_, _| rendered.element(Dialogs::First, true));
    focus(cx, window, &pane.field);
    redraw(cx, window);
    focus(cx, window, &pane.opener);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window).as_ref(),
        Some(&pane.field),
        "current dialog field"
    );
}

#[gpui::test]
fn self_focusing_nested_dialog_restores_the_actual_opener(cx: &mut TestAppContext) {
    let pane = focus_pane(cx);
    let dialogs = Rc::new(Cell::new(Dialogs::First));
    let window = open(cx, {
        let (pane, dialogs) = (pane.clone(), dialogs.clone());
        move |_, _| pane.element(dialogs.get(), true)
    });
    focus(cx, window, &pane.field);
    redraw(cx, window);
    dialogs.set(Dialogs::Nested);
    focus(cx, window, &pane.second);
    redraw(cx, window);
    dialogs.set(Dialogs::First);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window).as_ref(),
        Some(&pane.field),
        "nested return focus"
    );

    let [third, middle_field] = handles(cx);
    let deepest = Rc::new(Cell::new(false));
    let window = open(cx, {
        let (pane, middle_field, third, deepest) = (
            pane.clone(),
            middle_field.clone(),
            third.clone(),
            deepest.clone(),
        );
        move |_, _| {
            let mut host = modal_scope("three-deep")
                .size(px(90.))
                .overlay("a", &pane.first, overlay(&pane.first))
                .overlay("b", &pane.second, fields(&pane.second, &middle_field));
            if deepest.get() {
                host = host.overlay("c", &third, overlay(&third));
            }
            host.into_any_element()
        }
    });
    focus(cx, window, &middle_field);
    redraw(cx, window);
    deepest.set(true);
    focus(cx, window, &third);
    redraw(cx, window);
    deepest.set(false);
    redraw(cx, window);
    assert_eq!(
        focused(cx, window).as_ref(),
        Some(&middle_field),
        "three-layer return focus"
    );
}

#[gpui::test]
fn single_frame_overlay_replacement_inherits_the_opener(cx: &mut TestAppContext) {
    let pane = focus_pane(cx);
    let dialogs = Rc::new(Cell::new(Dialogs::Closed));
    let window = open(cx, {
        let (pane, dialogs) = (pane.clone(), dialogs.clone());
        move |_, _| pane.element(dialogs.get(), true)
    });
    focus(cx, window, &pane.opener);
    redraw(cx, window);
    for (state, expected) in [
        (Dialogs::First, &pane.first),
        (Dialogs::Replacement, &pane.second),
        (Dialogs::Closed, &pane.opener),
    ] {
        dialogs.set(state);
        redraw(cx, window);
        assert_eq!(
            focused(cx, window).as_ref(),
            Some(expected),
            "replacement return chain"
        );
    }
}

#[gpui::test]
fn fuzz_modal_focus_across_mounts_and_focus_requests(cx: &mut TestAppContext) {
    let pane = focus_pane(cx);
    let state: PaneState = Rc::new(Cell::new((Dialogs::Closed, true)));
    let window = open(cx, {
        let (pane, state) = (pane.clone(), state.clone());
        move |_, _| {
            let (dialogs, opener_mounted) = state.get();
            pane.element(dialogs, opener_mounted)
        }
    });
    let mut seed = 0xd569_2aee_04bc_5371_u64;
    for step in 0..256 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        focus(cx, window, &pane.opener);
        redraw(cx, window);
        let show_opener = seed & 1 == 0;
        state.set((Dialogs::First, show_opener));
        redraw(cx, window);
        assert_eq!(
            focused(cx, window).as_ref(),
            Some(&pane.first),
            "step {step}: take focus"
        );
        if seed & 2 != 0 {
            focus(cx, window, &pane.field);
            redraw(cx, window);
            if show_opener {
                focus(cx, window, &pane.opener);
                redraw(cx, window);
            }
            assert_eq!(
                focused(cx, window).as_ref(),
                Some(&pane.field),
                "step {step}: preserve field"
            );
        }
        if seed & 4 != 0 {
            state.set((Dialogs::Nested, show_opener));
            if seed & 8 != 0 {
                focus(cx, window, &pane.second);
            }
            redraw(cx, window);
            assert_eq!(
                focused(cx, window).as_ref(),
                Some(&pane.second),
                "step {step}: nested focus"
            );
        }
        state.set((Dialogs::Closed, true));
        redraw(cx, window);
        assert_eq!(
            focused(cx, window).as_ref(),
            Some(&pane.opener),
            "step {step}: return focus"
        );
    }
}
