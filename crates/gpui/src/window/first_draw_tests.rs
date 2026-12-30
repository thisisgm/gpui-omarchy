use super::*;
use crate::{RequestFrameOptions, TestAppContext, WindowHandle, WindowOptions};

actions!(first_draw_test, [Probe]);

type OnRender = Box<dyn FnMut(usize, &mut Window, &mut Context<Root>)>;

struct Root {
    /// The viewport each render saw.
    renders: Rc<RefCell<Vec<Size<Pixels>>>>,
    probes: Rc<Cell<usize>>,
    focus: FocusHandle,
    /// Runs in each render with the number of renders so far.
    on_render: OnRender,
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.borrow_mut().push(window.viewport_size());
        let renders = self.renders.borrow().len();
        (self.on_render)(renders, window, cx);
        let probes = self.probes.clone();
        crate::div()
            .track_focus(&self.focus)
            .on_action(move |_: &Probe, _, _| probes.set(probes.get() + 1))
    }
}

struct Opened {
    window: WindowHandle<Root>,
    renders: Rc<RefCell<Vec<Size<Pixels>>>>,
    probes: Rc<Cell<usize>>,
}

const REQUESTED: Size<Pixels> = Size {
    width: px(900.),
    height: px(600.),
};
const TILED: Size<Pixels> = Size {
    width: px(2560.),
    height: px(1440.),
};

fn open(
    cx: &mut TestAppContext,
    deferred: bool,
    on_open: impl FnOnce(&mut Window, &mut App),
    on_render: impl FnMut(usize, &mut Window, &mut Context<Root>) + 'static,
) -> Opened {
    cx.platform().defers_first_draw.set(deferred);
    let renders = Rc::new(RefCell::new(Vec::new()));
    let probes = Rc::new(Cell::new(0));
    let window = cx
        .application_handle()
        .open_window(options(), |window, cx| {
            on_open(window, cx);
            cx.new(|cx| Root {
                focus: cx.focus_handle(),
                renders: renders.clone(),
                probes: probes.clone(),
                on_render: Box::new(on_render),
            })
        })
        .unwrap();
    cx.platform()
        .expect_window(window.into())
        .enable_frame_feedback();
    Opened {
        window,
        renders,
        probes,
    }
}

fn options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Point::default(),
            size: REQUESTED,
        })),
        // Nothing activates these windows, and these tests request frames back to back.
        inactive_frame_interval: None,
        ..Default::default()
    }
}

impl Opened {
    fn request_frame(&self, cx: &TestAppContext) {
        self.request_frame_with(cx, RequestFrameOptions::default());
    }

    fn request_frame_with(&self, cx: &TestAppContext, options: RequestFrameOptions) {
        cx.platform()
            .expect_window(self.window.into())
            .simulate_frame_request(options);
    }

    fn presents(&self, cx: &TestAppContext) -> u64 {
        let native = cx.platform().expect_window(self.window.into());
        native.presented_frames().unwrap().committed
    }

    fn renders(&self) -> Vec<Size<Pixels>> {
        self.renders.borrow().clone()
    }
}

#[gpui::test]
fn a_deferred_window_draws_once_at_the_size_the_compositor_chose(cx: &mut TestAppContext) {
    let opened = open(cx, true, |_, _| {}, |_, _, _| {});
    assert_eq!(opened.renders(), []);
    assert_eq!(opened.presents(cx), 0);

    cx.platform()
        .expect_window(opened.window.into())
        .simulate_resize(TILED);
    // Wayland forces a render when anything changed the surface, such as its scale.
    opened.request_frame_with(
        cx,
        RequestFrameOptions {
            force_render: true,
            ..Default::default()
        },
    );
    assert_eq!(opened.renders(), [TILED]);
    assert_eq!(opened.presents(cx), 1);

    opened.request_frame(cx);
    assert_eq!(opened.renders(), [TILED], "an idle window draws nothing");
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn a_deferred_window_left_to_choose_its_size_draws_once_at_the_requested_one(
    cx: &mut TestAppContext,
) {
    let opened = open(cx, true, |_, _| {}, |_, _, _| {});
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED]);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn other_platforms_still_draw_before_open_window_returns(cx: &mut TestAppContext) {
    let opened = open(cx, false, |_, _| {}, |_, _, _| {});
    assert_eq!(opened.renders(), [REQUESTED]);
    assert_eq!(opened.presents(cx), 0, "only a frame request presents");
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED]);
    assert_eq!(opened.presents(cx), 1);

    cx.platform()
        .expect_window(opened.window.into())
        .simulate_resize(TILED);
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED, TILED]);
    assert_eq!(opened.presents(cx), 2);
}

#[gpui::test]
fn next_frame_callbacks_see_a_drawn_window_and_their_changes_are_in_the_first_present(
    cx: &mut TestAppContext,
) {
    for deferred in [false, true] {
        let presents_seen = Rc::new(Cell::new(None));
        let opened = open(
            cx,
            deferred,
            {
                let presents_seen = presents_seen.clone();
                move |window, _| {
                    window.on_next_frame(move |window, _| {
                        assert!(window.has_drawn());
                        presents_seen.set(
                            window
                                .platform_window
                                .presented_frames()
                                .map(|f| f.committed),
                        );
                        window.refresh();
                    })
                }
            },
            |_, _, _| {},
        );
        opened.request_frame(cx);
        assert_eq!(opened.renders(), [REQUESTED, REQUESTED]);
        assert_eq!(presents_seen.get(), Some(0));
        assert_eq!(opened.presents(cx), 1);
    }
}

#[gpui::test]
fn a_first_draw_that_asks_for_another_is_not_presented_by_itself(cx: &mut TestAppContext) {
    let opened = open(
        cx,
        true,
        |_, _| {},
        |renders, window, cx| {
            if renders == 1 {
                window.defer(cx, |window, _| window.refresh());
            }
        },
    );
    cx.platform()
        .expect_window(opened.window.into())
        .simulate_resize(TILED);
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [TILED, TILED]);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn a_window_that_sizes_itself_is_first_presented_at_that_size(cx: &mut TestAppContext) {
    let fitted = size(px(320.), px(240.));
    let opened = open(
        cx,
        true,
        |_, _| {},
        move |_, window, _| window.resize(fitted),
    );
    let native = cx.platform().expect_window(opened.window.into());
    opened.request_frame(cx);
    assert_eq!(opened.presents(cx), 0);
    assert!(native.frame_scheduled(), "the held frame is retried");

    cx.platform()
        .expect_window(opened.window.into())
        .simulate_resize(fitted);
    opened.request_frame(cx);
    assert_eq!(opened.renders().last(), Some(&fitted));
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn setting_bounds_in_first_render_holds_the_first_present(cx: &mut TestAppContext) {
    let fitted = size(px(320.), px(240.));
    let opened = open(
        cx,
        true,
        |_, _| {},
        move |renders, window, _| {
            if renders == 1 {
                window.set_bounds(Bounds::new(Point::default(), fitted), None);
            }
        },
    );
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED]);
    assert_eq!(opened.presents(cx), 0, "the old size must not be presented");
    assert!(
        cx.platform()
            .expect_window(opened.window.into())
            .frame_scheduled()
    );

    cx.run_until_parked();
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED, fitted]);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn a_resize_the_platform_ignores_holds_only_one_frame(cx: &mut TestAppContext) {
    let opened = open(
        cx,
        true,
        |_, _| {},
        |_, window, _| window.resize(size(px(320.), px(240.))),
    );
    opened.request_frame(cx);
    assert_eq!(opened.presents(cx), 0);
    opened.request_frame(cx);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn an_undrawn_window_answers_queries_and_dispatches_actions(cx: &mut TestAppContext) {
    let opened = open(cx, true, |_, _| {}, |_, _, _| {});
    opened
        .window
        .update(cx, |root, window, cx| {
            window.focus(&root.focus, cx);
            assert!(!window.is_action_available(&Probe, cx));
            assert!(window.context_stack().is_empty());
            window.available_actions(cx);
            assert!(!window.has_drawn());
            window.dispatch_action(Box::new(Probe), cx);
        })
        .unwrap();
    assert_eq!(opened.probes.get(), 1);
    assert_eq!(opened.renders(), [REQUESTED]);

    // The compositor's size still arrives before anything is shown.
    cx.platform()
        .expect_window(opened.window.into())
        .simulate_resize(TILED);
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED, TILED]);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn the_platform_can_ask_for_the_first_draw_early(cx: &mut TestAppContext) {
    let opened = open(cx, true, |_, _| {}, |_, _, _| {});
    let native = cx.platform().expect_window(opened.window.into());
    native.simulate_first_draw_needed();
    native.simulate_first_draw_needed();
    assert_eq!(opened.renders(), [REQUESTED]);
    assert_eq!(opened.presents(cx), 0);
    opened.request_frame(cx);
    assert_eq!(opened.renders(), [REQUESTED]);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn finishing_the_open_hands_the_window_its_final_atlas(cx: &mut TestAppContext) {
    let stand_in = Rc::new(RefCell::new(None));
    let opened = open(
        cx,
        true,
        {
            let stand_in = stand_in.clone();
            move |window, _| *stand_in.borrow_mut() = Some(window.sprite_atlas.clone())
        },
        |_, _, _| {},
    );
    opened
        .window
        .update(cx, |_, window, _| {
            assert!(Rc::ptr_eq(
                &window.sprite_atlas,
                &window.platform_window.sprite_atlas()
            ));
            assert!(!Rc::ptr_eq(
                &window.sprite_atlas,
                stand_in.borrow().as_ref().unwrap()
            ));
        })
        .unwrap();
}

#[gpui::test]
fn a_failure_to_finish_opening_is_the_result_of_open_window(cx: &mut TestAppContext) {
    let platform = cx.platform();
    platform.finish_opening_error.set(Some("no usable GPU"));
    let root = Rc::new(RefCell::new(None));
    let result = cx
        .application_handle()
        .open_window(options(), |window, cx| {
            window.on_next_frame(|_, _| {});
            let view = cx.new(|_| crate::Empty);
            *root.borrow_mut() = Some(view.downgrade());
            view
        });
    assert_eq!(result.unwrap_err().to_string(), "no usable GPU");
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
    let root = root.borrow_mut().take().unwrap();
    assert!(root.upgrade().is_none(), "the root view is released");

    // The app is still usable, so it may open another window.
    platform.finish_opening_error.set(None);
    let opened = open(cx, true, |_, _| {}, |_, _, _| {});
    opened.request_frame(cx);
    assert_eq!(opened.presents(cx), 1);
}

#[gpui::test]
fn focus_next_and_focus_prev_draw_an_undrawn_window_for_tab_stops(cx: &mut TestAppContext) {
    struct TwoStops {
        first: FocusHandle,
        second: FocusHandle,
    }
    impl Render for TwoStops {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            crate::div()
                .child(crate::div().track_focus(&self.first))
                .child(crate::div().track_focus(&self.second))
        }
    }

    for forward in [true, false] {
        cx.platform().defers_first_draw.set(true);
        let window = cx
            .application_handle()
            .open_window(options(), |_window, cx| {
                cx.new(|cx| TwoStops {
                    first: cx.focus_handle().tab_stop(true).tab_index(0),
                    second: cx.focus_handle().tab_stop(true).tab_index(1),
                })
            })
            .unwrap();
        window
            .update(cx, |_, window, cx| {
                assert!(!window.has_drawn());
                if forward {
                    window.focus_next(cx);
                } else {
                    window.focus_prev(cx);
                }
            })
            .unwrap();
        window
            .update(cx, |root, window, _| {
                assert!(window.has_drawn());
                if forward {
                    assert!(root.first.is_focused(window));
                } else {
                    assert!(root.second.is_focused(window));
                }
            })
            .unwrap();
    }
}
