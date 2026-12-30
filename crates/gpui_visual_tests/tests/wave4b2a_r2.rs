#![cfg(feature = "test-support")]

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use core::prelude::v1::test;
use gpui::{prelude::*, *};
use image::RgbaImage;

const BLUE: u32 = 0x3080c0;
const RED: u32 = 0xff0000;

type Build = Box<dyn Fn(&mut Window, &mut App) -> AnyElement>;

struct Root(Build);

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        (self.0)(window, cx)
    }
}

struct Harness {
    app: TestAppContext,
    handle: WindowHandle<Root>,
}

impl Harness {
    fn new(
        width: f32,
        height: f32,
        build: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        let app = TestAppContext::builder()
            .with_text_system(gpui_visual_tests::text_system().unwrap())
            .with_renderer_factory(gpui_platform::current_headless_renderer)
            .build();
        let handle = app
            .open_headless_window(size(px(width), px(height)), |window, cx| {
                window.set_a11y_inspected(true);
                cx.new(|_| Root(Box::new(build)))
            })
            .unwrap();
        app.platform()
            .window(handle.into())
            .expect("open simulated window")
            .simulate_scale_factor_change(1.);
        let mut harness = Self { app, handle };
        harness.draw();
        harness
    }

    fn window<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        self.app
            .update_window(self.handle.into(), |_, window, cx| f(window, cx))
            .unwrap()
    }

    fn draw(&mut self) {
        self.window(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
    }

    fn redraw_root(&mut self) {
        let handle = self.handle;
        self.app
            .update(|cx| handle.update(cx, |_, _, cx| cx.notify()).unwrap());
        self.window(|window, cx| window.draw(cx));
    }

    fn present(&mut self) {
        self.app
            .platform()
            .window(self.handle.into())
            .expect("open simulated window")
            .simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
    }

    fn wait_for_tooltip(&mut self) {
        self.app.run_until_parked_with_frame();
        self.app.advance_clock(Duration::from_millis(700));
        self.app.run_until_parked_with_frame();
    }

    fn screenshot(&mut self) -> RgbaImage {
        self.app
            .capture_screenshot(self.handle.into())
            .unwrap()
            .into_rgba()
    }

    fn dispatch(&mut self, event: PlatformInput) {
        self.window(|window, cx| window.dispatch_event(event, cx));
        self.draw();
    }

    fn move_pointer(&mut self, x: f32, y: f32, pressed: bool) {
        self.dispatch(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(x), px(y)),
            pressed_button: pressed.then_some(MouseButton::Left),
            modifiers: Modifiers::default(),
        }));
    }

    fn down(&mut self, x: f32, y: f32) {
        self.dispatch(PlatformInput::MouseDown(MouseDownEvent {
            position: point(px(x), px(y)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }));
    }

    fn up(&mut self, x: f32, y: f32) {
        self.dispatch(PlatformInput::MouseUp(MouseUpEvent {
            position: point(px(x), px(y)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        }));
    }

    fn click(&mut self, x: f32, y: f32) {
        self.move_pointer(x, y, false);
        self.down(x, y);
        self.up(x, y);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.window(|window, _| window.remove_window());
        }
    }
}

fn at(x: f32, y: f32, width: f32, height: f32) -> Div {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(width))
        .h(px(height))
}

fn scaled(scale: f32, element: impl IntoElement) -> impl IntoElement {
    present_transform(
        PresentTransform {
            scale,
            origin: Point::default(),
        },
        element,
    )
}

fn white_root() -> Div {
    div().size_full().bg(rgb(0xffffff))
}

fn color_rows(image: &RgbaImage, color: u32) -> Vec<u32> {
    let target = [(color >> 16) as u8, (color >> 8) as u8, color as u8];
    image
        .rows()
        .enumerate()
        .filter(|(_, row)| row.clone().any(|pixel| pixel.0[..3] == target))
        .map(|(y, _)| y as u32)
        .collect()
}

fn first_pixel(image: &RgbaImage, color: u32) -> Option<(u32, u32)> {
    let target = [(color >> 16) as u8, (color >> 8) as u8, color as u8];
    image
        .enumerate_pixels()
        .find_map(|(x, y, pixel)| (pixel.0[..3] == target).then_some((x, y)))
}

fn font_with_fallback() -> Font {
    let mut font = font("Lilex");
    font.fallbacks = Some(gpui_visual_tests::fallback_fonts(&[]));
    font
}

#[derive(Clone, Copy)]
enum HeaderContent {
    QuadOverText,
    ChildShadow,
    BadgeOverImage,
}

fn header_capture(content: HeaderContent, sticky: bool) -> RgbaImage {
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    state.splice_with_headers(0..0, (0..8).map(|row| (None, sticky && row == 0)));
    let mut harness = Harness::new(160., 120., move |_, _| {
        white_root()
            .child(
                list(state.clone(), move |row, _, _| {
                    let header = div()
                        .relative()
                        .w_full()
                        .h(px(40.))
                        .bg(rgb(0xe0e0e0))
                        .font_family("IBM Plex Sans")
                        .text_size(px(20.))
                        .text_color(rgb(0));
                    if row != 0 {
                        return div().h(px(30.)).w_full().into_any_element();
                    }
                    match content {
                        HeaderContent::QuadOverText => header
                            .child("HHHHHHHHHHHH")
                            .child(at(40., 4., 50., 32.).bg(rgb(RED))),
                        HeaderContent::ChildShadow => {
                            header.child(at(30., 10., 40., 16.).bg(rgb(0xffffff)).shadow(vec![
                                BoxShadow::new(px(0.), px(3.), black()).blur_radius(px(3.)),
                            ]))
                        }
                        HeaderContent::BadgeOverImage => {
                            let pixels =
                                RgbaImage::from_pixel(24, 24, image::Rgba([0, 160, 0, 255]));
                            let image = Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]));
                            header
                                .child(
                                    img(ImageSource::Render(image))
                                        .absolute()
                                        .left(px(8.))
                                        .top(px(8.))
                                        .w(px(24.))
                                        .h(px(24.)),
                                )
                                .child(at(20., 20., 10., 10.).bg(rgb(RED)))
                        }
                    }
                    .into_any_element()
                })
                .size_full(),
            )
            .into_any_element()
    });
    harness.screenshot()
}

fn assert_header_pixels(content: HeaderContent) {
    let baseline = header_capture(content, false);
    let sticky = header_capture(content, true);
    let differences = baseline
        .pixels()
        .zip(sticky.pixels())
        .filter(|(left, right)| left != right)
        .count();
    assert_eq!(differences, 0, "pinned header changed element paint order");
}

#[test]
fn sticky_quad_over_text() {
    assert_header_pixels(HeaderContent::QuadOverText);
}

#[test]
fn sticky_child_shadow() {
    assert_header_pixels(HeaderContent::ChildShadow);
}

#[test]
fn sticky_badge_over_image() {
    assert_header_pixels(HeaderContent::BadgeOverImage);
}

fn show(state: &ListState, row: usize, offset: f32, harness: &mut Harness) {
    state.scroll_to(ListOffset {
        item_ix: row,
        offset_in_item: px(offset),
    });
    harness.draw();
}

fn check_sticky_order(scroll: f32) {
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    state.splice_with_headers(0..0, (0..5).map(|row| (None, row == 0)));
    let focus = Rc::new(RefCell::new(Vec::<FocusHandle>::new()));
    let handles = focus.clone();
    let scroll_state = state.clone();
    let mut harness = Harness::new(100., 100., move |_, cx| {
        if handles.borrow().is_empty() {
            *handles.borrow_mut() = (0..5)
                .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                .collect();
        }
        let handles = handles.clone();
        white_root()
            .child(
                list(scroll_state.clone(), move |row, _, _| {
                    div()
                        .id(row)
                        .role(if row == 0 {
                            Role::Heading
                        } else {
                            Role::Button
                        })
                        .aria_label(format!("Row {row}"))
                        .track_focus(&handles.borrow()[row])
                        .h(px(20.))
                        .w_full()
                        .into_any_element()
                })
                .size_full(),
            )
            .into_any_element()
    });
    show(&state, 0, scroll, &mut harness);
    let labels = harness.window(|window, _| {
        let update = window.last_a11y_update().unwrap();
        let nodes: std::collections::HashMap<_, _> = update
            .tree
            .nodes
            .iter()
            .map(|(id, node)| (*id, node))
            .collect();
        let root = update.tree.tree.as_ref().unwrap().root;
        nodes[&root]
            .children()
            .iter()
            .map(|id| nodes[id].label().unwrap().to_owned())
            .collect::<Vec<_>>()
    });
    let tab_order = (0..5)
        .map(|_| {
            let index = harness.window(|window, cx| {
                window.focus_next(cx);
                focus
                    .borrow()
                    .iter()
                    .position(|handle| handle.is_focused(window))
                    .unwrap()
            });
            harness.draw();
            index
        })
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        ["Row 0", "Row 1", "Row 2", "Row 3", "Row 4"],
        "sticky tree order"
    );
    assert_eq!(tab_order, [0, 1, 2, 3, 4], "sticky Tab order");
}

#[test]
fn sticky_reading_order_at_rest() {
    check_sticky_order(0.);
}

#[test]
fn sticky_reading_order_when_scrolled() {
    check_sticky_order(5.);
}

fn check_reveal(from: usize, to: usize, single_header: bool) {
    let height = if single_header { 60. } else { 100. };
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    state.splice_with_headers(
        0..0,
        (0..500).map(|row| {
            (
                None,
                if single_header {
                    row == 50
                } else {
                    row % 10 == 0
                },
            )
        }),
    );
    let clicks = Rc::new(Cell::new(None));
    let seen = clicks.clone();
    let scroll_state = state.clone();
    let mut harness = Harness::new(100., height, move |_, _| {
        let seen = seen.clone();
        white_root()
            .child(
                list(scroll_state.clone(), move |row, _, _| {
                    let seen = seen.clone();
                    let color = if row == to {
                        BLUE
                    } else if row % 10 == 0 {
                        RED
                    } else {
                        0xffffff
                    };
                    div()
                        .id(row)
                        .h(px(20.))
                        .w_full()
                        .bg(rgb(color))
                        .on_click(move |_, _, _| seen.set(Some(row)))
                        .into_any_element()
                })
                .size_full(),
            )
            .into_any_element()
    });
    show(&state, from, 0., &mut harness);
    state.scroll_to_reveal_item(to);
    harness.draw();
    let visible = color_rows(&harness.screenshot(), BLUE);
    assert_eq!(
        visible.len(),
        20,
        "revealed row {to} from {from} on first draw"
    );
    harness.click(40., visible[0] as f32 + 2.);
    assert_eq!(clicks.get(), Some(to), "revealed row receives clicks");
}

#[test]
fn sticky_reveal_unmeasured_row() {
    check_reveal(0, 51, true);
}

#[test]
fn sticky_reveal_section_boundary() {
    check_reveal(400, 399, false);
}

#[test]
fn sticky_reveal_far_jumps() {
    check_reveal(450, 9, false);
    check_reveal(0, 305, false);
}

#[test]
fn sticky_autoscroll_uses_header_bottom() {
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    state.splice_with_headers(0..0, (0..40).map(|row| (None, row == 0)));
    let request = Rc::new(Cell::new(false));
    let active = request.clone();
    let scroll_state = state.clone();
    let mut harness = Harness::new(100., 100., move |_, _| {
        let active = active.clone();
        white_root()
            .child(
                list(scroll_state.clone(), move |row, _, _| {
                    let active = active.clone();
                    canvas(
                        move |bounds, window, _| {
                            if row == 10 && active.get() {
                                window.request_autoscroll(bounds);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .h(px(20.))
                    .w_full()
                    .into_any_element()
                })
                .size_full(),
            )
            .into_any_element()
    });
    show(&state, 10, 5., &mut harness);
    request.set(true);
    harness.draw();
    assert_eq!(
        state.bounds_for_item(10).unwrap().top(),
        px(20.),
        "autoscrolled caret is below header"
    );
}

#[test]
fn sticky_reveal_and_autoscroll_show_caret_on_first_draw() {
    for sticky in [false, true] {
        let state = ListState::new(0, ListAlignment::Top, px(0.));
        state.splice_with_headers(0..0, (0..40).map(|row| (None, sticky && row == 0)));
        let scroll_state = state.clone();
        let mut harness = Harness::new(60., 100., move |_, _| {
            white_root()
                .child(
                    list(scroll_state.clone(), |row, _, _| {
                        if row == 10 {
                            div().relative().w_full().h(px(300.)).child(
                                at(5., 250., 10., 6.).bg(rgb(RED)).child(
                                    canvas(
                                        |bounds, window, _| window.request_autoscroll(bounds),
                                        |_, _, _, _| {},
                                    )
                                    .size_full(),
                                ),
                            )
                        } else {
                            div().w_full().h(px(20.))
                        }
                        .into_any_element()
                    })
                    .size_full(),
                )
                .into_any_element()
        });
        state.scroll_to_reveal_item(10);
        harness.draw();
        assert_eq!(
            color_rows(&harness.screenshot(), RED).len(),
            6,
            "caret must be fully visible after one draw, sticky={sticky}"
        );
    }
}

#[test]
fn sticky_geometry_pin_push_swap_splice_reset() {
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    state.splice_with_headers(0..0, (0..10).map(|row| (None, row == 1 || row == 4)));
    let scroll_state = state.clone();
    let mut harness = Harness::new(100., 60., move |_, _| {
        white_root()
            .child(
                list(scroll_state.clone(), |row, _, _| {
                    div()
                        .h(px(20.))
                        .w_full()
                        .bg(rgb(if row == 1 { BLUE } else { RED }))
                        .into_any_element()
                })
                .size_full(),
            )
            .into_any_element()
    });
    let check = |index, top| {
        let bounds = state
            .bounds_for_item(index)
            .expect("pinned header geometry");
        assert_eq!(
            bounds,
            Bounds::new(point(px(0.), px(top)), size(px(100.), px(20.)))
        );
        assert_eq!(state.item_is_above_viewport(index), Some(false));
    };
    show(&state, 2, 2., &mut harness);
    check(1, 0.);
    show(&state, 3, 8., &mut harness);
    check(1, -8.);
    show(&state, 4, 0., &mut harness);
    check(4, 0.);
    state.splice(4..5, 0);
    show(&state, 4, 0., &mut harness);
    check(1, 0.);
    state.reset(10);
    harness.draw();
    assert_eq!(state.sticky_header_for_scroll(), None);
    assert_eq!(state.bounds_for_item(1).unwrap().top(), px(20.));
}

#[test]
fn present_accesskit_click_uses_painted_center() {
    for mirrored in [false, true] {
        let activations = Rc::new(RefCell::new(Vec::new()));
        let seen = activations.clone();
        let mut harness = Harness::new(200., 100., move |window, _| {
            window.set_layout_mirrored(mirrored);
            let scaled_click = seen.clone();
            let sibling_click = seen.clone();
            white_root()
                .child(scaled(
                    0.5,
                    at(80., 40., 40., 40.)
                        .id("scaled")
                        .role(Role::Button)
                        .aria_label("Scaled button")
                        .bg(rgb(BLUE))
                        .on_click(move |_, _, _| scaled_click.borrow_mut().push("scaled")),
                ))
                .child(
                    at(80., 40., 40., 40.)
                        .id("sibling")
                        .role(Role::Button)
                        .aria_label("Sibling")
                        .bg(rgb(RED))
                        .on_click(move |_, _, _| sibling_click.borrow_mut().push("sibling")),
                )
                .into_any_element()
        });
        harness.window(|window, cx| {
            let update = window.last_a11y_update().unwrap();
            let (target_node, node) = update
                .tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some("Scaled button"))
                .unwrap();
            assert!(node.supports_action(accesskit::Action::Click));
            window.perform_a11y_action(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: *target_node,
                    data: None,
                },
                cx,
            );
        });
        assert_eq!(
            *activations.borrow(),
            ["scaled"],
            "AccessKit clicked wrong control, mirrored={mirrored}"
        );
    }
}

#[test]
fn present_window_mouse_position_is_physical() {
    let actual = Rc::new(Cell::new(Point::default()));
    let seen = actual.clone();
    let mut harness = Harness::new(200., 200., move |window, _| {
        seen.set(window.mouse_position());
        white_root()
            .child(scaled(
                0.5,
                at(100., 100., 60., 60.)
                    .id("scaled")
                    .on_mouse_move(|_, _, _| {}),
            ))
            .into_any_element()
    });
    harness.move_pointer(60., 60., false);
    assert_eq!(
        actual.get(),
        point(px(60.), px(60.)),
        "root pointer coordinates"
    );
}

struct Solid(f32);

impl Render for Solid {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(self.0)).bg(rgb(RED))
    }
}

#[test]
fn present_tooltip_follows_pointer() {
    for (scale, pointer) in [(1., 110.), (0.5, 55.)] {
        let mut harness = Harness::new(200., 200., move |_, _| {
            white_root()
                .child(scaled(
                    scale,
                    at(100., 100., 60., 60.)
                        .id("target")
                        .bg(rgb(BLUE))
                        .tooltip(|_, cx| cx.new(|_| Solid(10.)).into()),
                ))
                .into_any_element()
        });
        harness.move_pointer(pointer, pointer, false);
        harness.app.advance_clock(Duration::from_millis(700));
        harness.app.run_until_parked_with_frame();
        harness.draw();
        let corner = pointer as u32 + 1;
        assert_eq!(
            first_pixel(&harness.screenshot(), RED),
            Some((corner, corner)),
            "tooltip anchor"
        );
    }
}

fn check_scaled_text_tooltip(redraw_before_timer: bool) {
    let received_index = Rc::new(Cell::new(None));
    let index = received_index.clone();
    let enabled = Rc::new(Cell::new(redraw_before_timer));
    let tooltip_enabled = enabled.clone();
    let mut harness = Harness::new(200., 200., move |_, _| {
        let mut text = InteractiveText::new("text", StyledText::new("WWW"));
        if tooltip_enabled.get() {
            let index = index.clone();
            text = text.tooltip(move |character, _, cx| {
                index.set(Some(character));
                Some(cx.new(|_| Solid(10.)).into())
            });
        }
        white_root()
            .child(scaled(
                0.5,
                at(100., 100., 80., 30.)
                    .font(font_with_fallback())
                    .text_size(px(20.))
                    .line_height(px(25.))
                    .child(text),
            ))
            .into_any_element()
    });
    harness.present();
    if !redraw_before_timer {
        // Prime hover before attaching a tooltip so the show path sees no hover-driven redraw.
        harness.move_pointer(52., 55., false);
        enabled.set(true);
        harness.redraw_root();
        harness.present();
    }
    harness.window(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(52.), px(55.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    });
    if redraw_before_timer {
        harness.redraw_root();
        harness.present();
    }
    harness.wait_for_tooltip();
    assert_eq!(received_index.get(), Some(0), "delayed tooltip glyph index");
    assert_eq!(
        first_pixel(&harness.screenshot(), RED),
        Some((53, 56)),
        "initial tooltip is visible"
    );
    harness.present();
    for redraw in 1..=2 {
        harness.redraw_root();
        harness.present();
        assert_eq!(
            first_pixel(&harness.screenshot(), RED),
            Some((53, 56)),
            "visible tooltip after redraw {redraw}"
        );
    }

    harness.move_pointer(10., 10., false);
    assert_eq!(first_pixel(&harness.screenshot(), RED), None);
}

#[test]
fn scaled_text_tooltip_resolves_index_after_presented_redraw() {
    check_scaled_text_tooltip(true);
}

#[test]
fn scaled_text_tooltip_stays_visible_after_presented_redraws() {
    check_scaled_text_tooltip(false);
}

#[test]
fn round4_tooltip_builder_matches_presented_text() {
    let multiline = Rc::new(Cell::new(false));
    let render_multiline = multiline.clone();
    let received = Rc::new(Cell::new(None));
    let render_received = received.clone();
    let mut harness = Harness::new(200., 200., move |_, _| {
        let (label, top, height) = if render_multiline.get() {
            ("W\nW", 75., 60.)
        } else {
            ("W", 100., 30.)
        };
        let received = render_received.clone();
        let text =
            InteractiveText::new("text", StyledText::new(label)).tooltip(move |index, _, cx| {
                assert!(
                    index < label.len() && label.is_char_boundary(index),
                    "tooltip builder for {label:?} received byte index {index}"
                );
                received.set(Some((label, index, &label[index..])));
                Some(cx.new(|_| Solid(10.)).into())
            });
        white_root()
            .child(scaled(
                0.5,
                at(100., top, 80., height)
                    .font(font_with_fallback())
                    .text_size(px(20.))
                    .line_height(px(25.))
                    .child(text),
            ))
            .into_any_element()
    });
    harness.present();
    harness.move_pointer(52., 55., false);
    multiline.set(true);
    harness.redraw_root();
    harness.present();
    harness.wait_for_tooltip();
    assert_eq!(received.get(), Some(("W\nW", 2, "W")), "presented builder");
    assert_eq!(
        first_pixel(&harness.screenshot(), RED),
        Some((53, 56)),
        "tooltip for the replacement text"
    );
}

fn clipped_text_tooltip(clip_height: Rc<Cell<f32>>) -> Harness {
    Harness::new(200., 200., move |_, _| {
        let text = InteractiveText::new("text", StyledText::new("WWW"))
            .tooltip(|_, _, cx| Some(cx.new(|_| Solid(10.)).into()));
        white_root()
            .child(scaled(
                0.5,
                at(100., 100., 80., clip_height.get())
                    .overflow_hidden()
                    .child(
                        at(0., 0., 80., 30.)
                            .font(font_with_fallback())
                            .text_size(px(20.))
                            .line_height(px(25.))
                            .child(text),
                    ),
            ))
            .into_any_element()
    })
}

#[test]
fn round4_tooltip_hides_on_clip_exit() {
    let mut harness = clipped_text_tooltip(Rc::new(Cell::new(14.)));
    harness.present();
    harness.move_pointer(52., 55., false);
    harness.wait_for_tooltip();
    assert_eq!(
        first_pixel(&harness.screenshot(), RED),
        Some((53, 56)),
        "tooltip starts inside the clip"
    );
    harness.move_pointer(52., 59., false);
    for _ in 0..2 {
        harness.redraw_root();
        harness.present();
    }
    assert_eq!(
        first_pixel(&harness.screenshot(), RED),
        None,
        "tooltip remained visible beyond the parent clip"
    );
}

#[test]
fn round4_tooltip_stays_hidden_when_clip_tightens() {
    let clip_height = Rc::new(Cell::new(14.));
    let mut harness = clipped_text_tooltip(clip_height.clone());
    harness.present();
    harness.move_pointer(52., 55., false);
    clip_height.set(8.);
    harness.redraw_root();
    harness.present();
    harness.wait_for_tooltip();
    assert_eq!(
        first_pixel(&harness.screenshot(), RED),
        None,
        "tooltip opened after the parent clip excluded the still pointer"
    );
}

#[test]
fn present_drag_ghost_follows_pointer() {
    for (scale, pointer) in [(1., 110.), (0.5, 55.)] {
        let mut harness = Harness::new(200., 200., move |_, _| {
            white_root()
                .child(scaled(
                    scale,
                    at(100., 100., 60., 60.)
                        .id("target")
                        .bg(rgb(BLUE))
                        .on_drag((), |_, _, _, cx| cx.new(|_| Solid(20.))),
                ))
                .into_any_element()
        });
        harness.move_pointer(pointer, pointer, false);
        harness.down(pointer, pointer);
        harness.move_pointer(pointer + 4., pointer + 4., true);
        let grab_offset = pointer + 4. - 100. * scale;
        for position in [pointer + 6., pointer + 10., pointer + 20., 170.] {
            harness.move_pointer(position, position, true);
            let corner = (position - grab_offset) as u32;
            assert_eq!(
                first_pixel(&harness.screenshot(), RED),
                Some((corner, corner)),
                "drag ghost anchor"
            );
        }
        harness.up(170., 170.);
    }
}

#[test]
fn present_is_hovered_at_uses_hitbox_coordinates() {
    for mirrored in [false, true] {
        let hovered = Rc::new(Cell::new(None));
        let result = hovered.clone();
        let mut harness = Harness::new(200., 200., move |window, _| {
            window.set_layout_mirrored(mirrored);
            let result = result.clone();
            let target = canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
                        if phase.bubble() {
                            result.set(Some((
                                hitbox.is_hovered(window),
                                hitbox.is_hovered_at(event.position, window),
                            )));
                        }
                    });
                },
            )
            .size_full();
            white_root()
                .child(scaled(0.5, at(100., 100., 60., 60.).child(target)))
                .into_any_element()
        });
        let x = if mirrored { 30. } else { 60. };
        harness.move_pointer(x, 60., false);
        harness.down(x, 60.);
        assert_eq!(
            hovered.get(),
            Some((true, true)),
            "explicit hover, mirrored={mirrored}"
        );
    }
}

#[test]
fn present_deferred_popup_escapes_clip() {
    for scale in [1., 0.5] {
        let clicks = Rc::new(Cell::new(0));
        let seen = clicks.clone();
        let mut harness = Harness::new(100., 100., move |_, _| {
            let seen = seen.clone();
            let popup = at(0., 30., 50., 60.)
                .id("popup")
                .bg(rgb(RED))
                .on_click(move |_, _, _| seen.set(seen.get() + 1));
            white_root()
                .child(scaled(
                    scale,
                    at(0., 0., 60., 40.)
                        .overflow_hidden()
                        .bg(rgb(BLUE))
                        .child(deferred(popup)),
                ))
                .into_any_element()
        });
        let (x, y) = (10. * scale, 80. * scale);
        assert_eq!(
            harness.screenshot().get_pixel(x as u32, y as u32).0,
            [255, 0, 0, 255],
            "popup pixels beyond clip"
        );
        harness.click(x, y);
        assert_eq!(
            clicks.get(),
            1,
            "popup accepts clicks outside ancestor clip"
        );
    }
}

struct DeferredPanel {
    activations: Rc<Cell<usize>>,
}

impl Render for DeferredPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let activations = self.activations.clone();
        div().size_full().child(deferred(
            div().size_full().child(deferred(scaled(
                0.5,
                at(80., 40., 40., 40.)
                    .id("deferred-button")
                    .bg(rgb(BLUE))
                    .on_click(move |_, _, _| activations.set(activations.get() + 1)),
            ))),
        ))
    }
}

#[test]
fn present_deferred_cached_panel_keeps_input() {
    let activations = Rc::new(Cell::new(0));
    let hits = activations.clone();
    let panel = RefCell::new(None::<Entity<DeferredPanel>>);
    let mut harness = Harness::new(200., 120., move |_, cx| {
        let mut panel = panel.borrow_mut();
        let entity = panel.get_or_insert_with(|| {
            cx.new(|_| DeferredPanel {
                activations: hits.clone(),
            })
        });
        white_root()
            .child(entity.clone().cached(div().size_full().style().clone()))
            .into_any_element()
    });
    for pass in 0..=2 {
        if pass > 0 {
            harness.redraw_root();
        }
        assert_eq!(
            harness.screenshot().get_pixel(50, 30).0,
            [0x30, 0x80, 0xc0, 255]
        );
        // Dispatch without refreshing between mouse down and up so the cached
        // listener is the one handling the click.
        harness.window(|window, cx| {
            for (x, y) in [(50., 30.), (100., 60.)] {
                let position = point(px(x), px(y));
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                assert_eq!(
                    activations.get(),
                    pass + 1,
                    "deferred click at ({x}, {y}) on frame {pass}"
                );
            }
        });
    }
}

#[test]
fn fade_fitting_mirrored_fractional_labels() {
    for text_right in [false, true] {
        for (scale, dpi) in [(1., 1.5), (1.3, 1.), (1.3, 1.5)] {
            let capture = |width| {
                let mut harness = Harness::new(240., 440., move |window, _| {
                    window.set_layout_mirrored(true);
                    let rows = [
                        "M", "Mi", "File", "Open", "Rename", "Copy to", "a", "Trash", "Delete",
                        "Paste",
                    ];
                    let transform = PresentTransform {
                        scale,
                        origin: point(px(240.), px(0.)),
                    };
                    white_root()
                        .child(present_transform(
                            transform,
                            div().size_full().children(rows.into_iter().enumerate().map(
                                |(index, label)| {
                                    let line =
                                        at(20. + index as f32, index as f32 * 30., 120., 30.)
                                            .overflow_hidden()
                                            .font(font_with_fallback())
                                            .text_size(px(15.))
                                            .line_height(px(30.))
                                            .whitespace_nowrap()
                                            .text_color(rgb(0))
                                            .text_overflow_fade(px(width))
                                            .child(label);
                                    if text_right {
                                        line.text_right()
                                    } else {
                                        line.text_left()
                                    }
                                },
                            )),
                        ))
                        .into_any_element()
                });
                harness
                    .app
                    .platform()
                    .window(harness.handle.into())
                    .expect("open simulated window")
                    .simulate_scale_factor_change(dpi);
                harness.draw();
                harness.screenshot()
            };
            let plain = capture(0.);
            let fade = capture(24.);
            let different = plain
                .pixels()
                .zip(fade.pixels())
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(
                different, 0,
                "fitting text faded, right={text_right}, scale={scale}, dpi={dpi}"
            );
        }
    }
}

#[test]
fn fade_fitting_unmirrored_scaled_menu_labels() {
    let settings = Rc::new(Cell::new((1., 0.)));
    let render_settings = settings.clone();
    let mut harness = Harness::new(240., 240., move |_, _| {
        let (scale, fade) = render_settings.get();
        let rows = [
            ("Open", "^O"),
            ("Open with", "F2"),
            ("Rename", "^C"),
            ("Copy", "Del"),
            ("Move to Trash", "^I"),
            ("Info", "Esc"),
        ];
        let label = |text| {
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_overflow_fade(px(fade))
                .child(text)
        };
        let menu = at(30., 40., 180., 150.)
            .bg(rgb(0xf0f0f0))
            .font(font_with_fallback())
            .text_size(px(14.))
            .line_height(px(24.))
            .text_color(rgb(0))
            .children(rows.map(|(name, key)| {
                div()
                    .flex()
                    .justify_between()
                    .h(px(24.))
                    .px(px(10.))
                    .child(label(name))
                    .child(label(key).w(px(40.)).text_right())
            }));
        white_root()
            .child(present_transform(
                PresentTransform {
                    scale,
                    origin: point(px(120.), px(115.)),
                },
                menu,
            ))
            .into_any_element()
    });

    let mut failures = Vec::new();
    for dpi in [1., 1.5, 2.] {
        harness
            .app
            .platform()
            .window(harness.handle.into())
            .expect("open simulated window")
            .simulate_scale_factor_change(dpi);
        for step in 0..=20 {
            let scale = (900 + step * 5) as f32 / 1000.;
            let mut capture = |fade| {
                settings.set((scale, fade));
                harness.draw();
                harness.screenshot()
            };
            let plain = capture(0.);
            let faded = capture(24.);
            let different = plain
                .pixels()
                .zip(faded.pixels())
                .filter(|(a, b)| a != b)
                .count();
            if different != 0 {
                failures.push((dpi, scale, different));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "fitting unmirrored menu labels faded: {failures:?}"
    );
}

#[test]
fn fade_overflowing_unmirrored_scaled_label() {
    let width = Rc::new(Cell::new(0.));
    let fade = width.clone();
    let mut harness = Harness::new(240., 240., move |_, _| {
        white_root()
            .child(present_transform(
                PresentTransform {
                    scale: 0.925,
                    origin: point(px(120.), px(115.)),
                },
                at(30., 40., 80., 24.)
                    .overflow_hidden()
                    .font(font_with_fallback())
                    .text_size(px(14.))
                    .line_height(px(24.))
                    .whitespace_nowrap()
                    .text_color(rgb(0))
                    .text_overflow_fade(px(fade.get()))
                    .child("This label is too long for the text box"),
            ))
            .into_any_element()
    });
    let plain = harness.screenshot();
    width.set(24.);
    harness.draw();
    let faded = harness.screenshot();
    assert!(
        plain
            .pixels()
            .zip(faded.pixels())
            .any(|(a, b)| a.0[0] < b.0[0]),
        "overflowing label must lose coverage in the fade band"
    );
}

fn unmirrored_label_captures(dpi: f32, x: f32, label: &'static str) -> (RgbaImage, RgbaImage) {
    let fade = Rc::new(Cell::new(0.));
    let render_fade = fade.clone();
    let mut harness = Harness::new(300., 200., move |window, _| {
        window.set_layout_mirrored(true);
        let label = div()
            .size_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .font(font_with_fallback())
            .text_size(px(15.))
            .line_height(px(22.))
            .text_right()
            .text_color(rgb(0))
            .text_overflow_fade(px(render_fade.get()))
            .child(label)
            .into_any_element();
        let region = canvas(
            move |bounds, window, cx| {
                let mut label = label;
                label.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                label
            },
            |bounds, mut label, window, cx| {
                window.with_unmirrored(bounds, |window| label.paint(window, cx));
            },
        )
        .size_full();
        white_root()
            .child(at(x, 4., 140., 22.).child(region))
            .into_any_element()
    });
    harness
        .app
        .platform()
        .window(harness.handle.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(dpi);
    harness.draw();
    let plain = harness.screenshot();
    assert!(plain.pixels().any(|pixel| pixel.0[0] < 255), "label ink");
    fade.set(24.);
    harness.draw();
    (plain, harness.screenshot())
}

fn assert_round4_fitting_label(dpi: f32, x: f32) {
    let (plain, faded) = unmirrored_label_captures(dpi, x, "Rename");
    let different = plain
        .pixels()
        .zip(faded.pixels())
        .filter(|(left, right)| left != right)
        .count();
    assert_eq!(different, 0, "fitting unmirrored label faded at {dpi}x");
}

#[test]
fn round4_fade_fitting_unmirrored_at_125_percent() {
    assert_round4_fitting_label(1.25, 34.);
}

#[test]
fn round4_fade_fitting_unmirrored_at_150_percent() {
    assert_round4_fitting_label(1.5, 47.);
}

#[test]
fn round4_fade_overflowing_unmirrored_label() {
    for (dpi, x) in [(1.25, 34.), (1.5, 47.)] {
        let (plain, faded) =
            unmirrored_label_captures(dpi, x, "This label is too long for the text box");
        assert!(
            plain
                .pixels()
                .zip(faded.pixels())
                .any(|(left, right)| left.0[0] < right.0[0]),
            "overflowing unmirrored label must fade at {dpi}x"
        );
    }
}

#[test]
fn fade_preserves_transformed_vertical_clip() {
    let capture = |fade: Option<f32>| {
        let mut harness = Harness::new(100., 100., move |_, _| {
            let label = at(20., 120., 100., 20.)
                .font(font_with_fallback())
                .text_size(px(16.))
                .line_height(px(20.))
                .whitespace_nowrap()
                .text_color(rgb(0))
                .child("Test");
            let label = match fade {
                Some(width) => label.text_overflow_fade(px(width)),
                None => label,
            };
            white_root().child(scaled(0.5, label)).into_any_element()
        });
        harness.screenshot()
    };
    let baseline = capture(None);
    assert!((60..70).any(|y| (10..60).any(|x| baseline.get_pixel(x, y).0[0] < 100)));
    for width in [0., 24.] {
        let fade = capture(Some(width));
        let differences = baseline
            .pixels()
            .zip(fade.pixels())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            differences, 0,
            "fade width {width} changed visible ink below y=50"
        );
    }
}

fn check_link(centred: bool) {
    let text = "\u{05d0}\u{05d1}\u{05d2}\u{05d3}\u{05d4}\u{05d5}\u{05d6}\u{05d7}\u{05d8}\u{05d9}\u{05da}\u{05db}\u{05dc}\u{05dd}\u{05de}\u{05df}";
    let interactive_layout = Rc::new(RefCell::new(None::<TextLayout>));
    let captured_layout = interactive_layout.clone();
    let hovered = Rc::new(Cell::new(None));
    let hover = hovered.clone();
    let clicked = Rc::new(Cell::new(None));
    let click = clicked.clone();
    let ranges = (0..text.len())
        .step_by(2)
        .map(|start| start..start + 2)
        .collect::<Vec<_>>();
    let mut harness = Harness::new(200., 60., move |_, _| {
        let styled = StyledText::new(text);
        *captured_layout.borrow_mut() = Some(styled.layout().clone());
        let (hover, click) = (hover.clone(), click.clone());
        let label = at(20., 10., 96., 40.)
            .font(font_with_fallback())
            .text_size(px(24.))
            .line_height(px(40.))
            .whitespace_nowrap()
            .overflow_hidden()
            .text_overflow_fade(px(24.))
            .text_color(rgb(0))
            .child(
                InteractiveText::new("links", styled)
                    .on_hover(move |index, _, _, _| hover.set(index))
                    .on_click(ranges.clone(), move |index, _, _| click.set(Some(index))),
            );
        white_root()
            .child(if centred { label.text_center() } else { label })
            .into_any_element()
    });
    let layout = interactive_layout.borrow().clone().unwrap();
    let line = layout.line_layout_for_index(0).unwrap();
    let excess = line.size(px(40.)).width - px(96.);
    assert!(excess > px(50.));
    let shift = if centred { excess / 2. } else { excess };
    let point_in_label = point(px(72.), px(20.));
    let expected = line
        .index_for_position(point_in_label + point(shift, px(0.)), px(40.))
        .unwrap();
    let point_in_window = point(px(20.), px(10.)) + point_in_label;
    harness.click(f32::from(point_in_window.x), f32::from(point_in_window.y));
    assert_eq!(
        hovered.get(),
        Some(expected),
        "hover sees the visible RTL glyph"
    );
    assert_eq!(
        clicked.get(),
        Some(expected / 2),
        "click opens the visible RTL link"
    );
    let caret = layout.position_for_index(expected).unwrap();
    let shaped_caret = line.position_for_index(expected, px(40.)).unwrap();
    assert_eq!(
        caret.x,
        px(20.) + shaped_caret.x - shift,
        "caret shares the paint origin"
    );
    assert_eq!(layout.index_for_position(point_in_window), Ok(expected));
}

#[test]
fn fade_rtl_link_matches_painted_origin() {
    check_link(false);
}

#[test]
fn fade_centred_link_matches_painted_origin() {
    check_link(true);
}

#[test]
fn scaled_unmirrored_clip_matches_painted_button() {
    const GREEN: u32 = 0x00ff00;
    let hits = Rc::new(Cell::new(0));
    let clicks = hits.clone();
    let mut harness = Harness::new(300., 200., move |window, _| {
        window.set_layout_mirrored(true);
        let clicks = clicks.clone();
        let button = at(0., 0., 140., 60.)
            .bg(rgb(GREEN))
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                clicks.set(clicks.get() + 1)
            });
        let mut clipped = at(40., 60., 100., 60.)
            .overflow_hidden()
            .child(button)
            .into_any_element();
        let region = canvas(
            move |bounds, window, cx| {
                clipped.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                clipped
            },
            |bounds, mut clipped, window, cx| {
                window.with_unmirrored(bounds, |window| clipped.paint(window, cx));
            },
        )
        .size_full();
        white_root()
            .child(scaled(0.8, div().size_full().child(region)))
            .into_any_element()
    });

    assert_scaled_unmirrored_hits(&mut harness, &hits);
}

#[test]
fn scaled_unmirrored_outer_clip_matches_painted_button() {
    for (left, width, inner_clip) in [(0., 300., false), (10., 220., true)] {
        let hits = Rc::new(Cell::new(0));
        let clicks = hits.clone();
        let mut harness = Harness::new(300., 200., move |window, _| {
            window.set_layout_mirrored(true);
            let clicks = clicks.clone();
            let button = at(0., 0., width, 60.)
                .bg(rgb(0x00ff00))
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    clicks.set(clicks.get() + 1)
                });
            let container = if inner_clip {
                at(40., 60., 100., 60.).overflow_hidden().child(button)
            } else {
                at(0., 60., width, 60.).child(button)
            };
            let mut body = container.into_any_element();
            // The outer mask reflects to x=100..300 before it is scaled.
            let mask = ContentMask {
                bounds: Bounds::new(point(px(0.), px(0.)), size(px(200.), px(200.))),
            };
            let region = canvas(
                move |bounds, window, cx| {
                    window.with_content_mask(Some(mask), |window| {
                        body.prepaint_as_root(
                            bounds.origin,
                            bounds.size.map(AvailableSpace::Definite),
                            window,
                            cx,
                        );
                    });
                    body
                },
                move |bounds, mut body, window, cx| {
                    window.with_content_mask(Some(mask), |window| {
                        window.with_unmirrored(bounds, |window| body.paint(window, cx));
                    });
                },
            )
            .absolute()
            .left(px(left))
            .top(px(0.))
            .w(px(width))
            .h(px(200.));
            white_root()
                .child(scaled(0.8, div().size_full().child(region)))
                .into_any_element()
        });
        let image = harness.screenshot();
        let green_x = if inner_clip { 110 } else { 200 };
        assert_eq!(image.get_pixel(green_x, 72).0[..3], [0, 255, 0]);
        assert_scaled_unmirrored_hits(&mut harness, &hits);
    }
}

fn assert_scaled_unmirrored_hits(harness: &mut Harness, hits: &Cell<usize>) {
    let image = harness.screenshot();
    let (mut painted, mut missed, mut outside) = (0, 0, 0);
    for x in (3..299).step_by(9) {
        for y in (3..199).step_by(9) {
            let pixel = image.get_pixel(x, y);
            if pixel != image.get_pixel(x - 1, y - 1) || pixel != image.get_pixel(x + 1, y + 1) {
                continue;
            }
            let green = pixel.0[..3] == [0, 255, 0];
            let before = hits.get();
            harness.click(x as f32 + 0.5, y as f32 + 0.5);
            let clicked = hits.get() > before;
            painted += usize::from(green);
            missed += usize::from(green && !clicked);
            outside += usize::from(!green && clicked);
        }
    }
    assert!(painted >= 30, "fixture painted only {painted} green points");
    println!("N11: {painted} painted points, {missed} missed, {outside} outside hits");
    assert_eq!(
        (missed, outside),
        (0, 0),
        "N11: hit bounds differ from the clipped paint"
    );
}

#[test]
fn scaled_unmirrored_pinned_header_does_not_block_button_at_08() {
    check_pushed_header(0.8);
}

#[test]
fn scaled_unmirrored_pinned_header_does_not_block_button_at_125() {
    check_pushed_header(1.25);
}

fn check_pushed_header(scale: f32) {
    let hits = Rc::new(Cell::new(0));
    let clicks = hits.clone();
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    state.splice_with_headers(0..0, (0..12).map(|i| (None, i % 3 == 0)));
    let list_state = state.clone();
    let mut harness = Harness::new(300., 220., move |window, _| {
        window.set_layout_mirrored(true);
        let clicks = clicks.clone();
        let button = at(20., 10., 160., 40.)
            .bg(rgb(0x00ff00))
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                clicks.set(clicks.get() + 1)
            });
        let rows = list(list_state.clone(), |index, _, _| {
            let color = if index % 3 == 0 { 0x0000ff } else { 0xdddddd };
            div().w_full().h(px(30.)).bg(rgb(color)).into_any_element()
        })
        .size_full();
        let mut body = div()
            .size_full()
            .child(button)
            .child(at(20., 50., 160., 90.).child(rows))
            .into_any_element();
        let region = canvas(
            move |bounds, window, cx| {
                body.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                body
            },
            |bounds, mut body, window, cx| {
                window.with_unmirrored(bounds, |window| body.paint(window, cx));
            },
        )
        .size_full();
        white_root()
            .child(scaled(scale, div().size_full().child(region)))
            .into_any_element()
    });
    state.scroll_to(ListOffset {
        item_ix: 2,
        offset_in_item: px(20.),
    });
    harness.draw();
    harness.draw();
    assert_eq!(state.sticky_header_for_scroll(), Some((0, px(-20.))));

    let image = harness.screenshot();
    let mut painted = 0;
    for y in (2..218).step_by(3) {
        for x in (2..298).step_by(5) {
            if image.get_pixel(x, y).0[..3] == [0, 255, 0] {
                dispatch_click(&mut harness, x as f32 + 0.5, y as f32 + 0.5);
                painted += 1;
            }
        }
    }
    assert!(painted > 200, "only {painted} green samples");
    println!(
        "Pinned header at {scale}: {} hits in {painted} green samples",
        hits.get()
    );
    assert_eq!(
        hits.get(),
        painted,
        "pinned header stole clicks at scale {scale}"
    );
}

#[test]
fn scaled_unmirrored_direct_canvas_keeps_centered_mask() {
    check_direct_canvas_mask(0.0..300.0, None, 100.0..200.0, (0.8, 0.), 80..160, 48..96);
}

#[test]
fn scaled_unmirrored_direct_canvas_keeps_shifted_mask() {
    check_direct_canvas_mask(10.0..230.0, None, 70.0..170.0, (0.8, 0.), 104..184, 48..96);
}

#[test]
fn scaled_unmirrored_direct_canvas_shared_edge() {
    check_direct_canvas_mask(
        0.0..300.0,
        Some(0.0..200.0),
        100.0..200.0,
        (0.8, 0.),
        80..160,
        48..96,
    );
}

#[test]
fn scaled_unmirrored_direct_canvas_wider_local_mask() {
    check_direct_canvas_mask(
        0.0..300.0,
        Some(0.0..200.0),
        100.0..300.0,
        (0.8, 0.),
        80..240,
        48..96,
    );
}

#[test]
fn scaled_unmirrored_direct_canvas_empty_intersection() {
    check_direct_canvas_mask(
        0.0..300.0,
        Some(0.0..100.0),
        100.0..200.0,
        (0.8, 0.),
        0..0,
        48..96,
    );
}

#[test]
fn scaled_unmirrored_direct_canvas_negative_delta() {
    check_direct_canvas_mask(
        70.0..290.0,
        Some(0.0..230.0),
        130.0..230.0,
        (1.25, 40.),
        77..203,
        75..150,
    );
}

#[test]
fn scaled_unmirrored_direct_canvas_cut_by_ancestor() {
    check_direct_canvas_mask(
        0.0..300.0,
        Some(20.0..180.0),
        100.0..200.0,
        (0.8, 0.),
        96..160,
        48..96,
    );
}

#[test]
fn scaled_unmirrored_direct_canvas_cut_by_window() {
    check_direct_canvas_mask(-50.0..210.0, None, 0.0..70.0, (0.8, 0.), 112..168, 48..96);
}

fn check_direct_canvas_mask(
    region_x: Range<f32>,
    outer_x: Option<Range<f32>>,
    local_x: Range<f32>,
    (scale, origin_x): (f32, f32),
    green_x: Range<u32>,
    green_y: Range<u32>,
) {
    let hits = Rc::new(Cell::new(0));
    let clicks = hits.clone();
    let left = region_x.start;
    let width = region_x.end - left;
    let mask = ContentMask {
        bounds: Bounds::new(
            point(px(local_x.start), px(60.)),
            size(px(local_x.end - local_x.start), px(60.)),
        ),
    };
    let outer = outer_x.map(|x| ContentMask {
        bounds: Bounds::new(
            point(px(x.start), px(0.)),
            size(px(x.end - x.start), px(200.)),
        ),
    });
    let mut harness = Harness::new(300., 200., move |window, _| {
        window.set_layout_mirrored(true);
        let clicks = clicks.clone();
        let region = canvas(
            move |bounds, window, _| {
                window.with_content_mask(outer, |window| {
                    window.with_content_mask(Some(mask), |window| {
                        window.insert_hitbox(bounds, HitboxBehavior::Normal)
                    })
                })
            },
            move |bounds, hitbox, window, _| {
                window.with_content_mask(outer, |window| {
                    window.with_unmirrored(bounds, |window| {
                        window.with_content_mask(Some(mask), |window| {
                            window.paint_quad(fill(bounds, rgb(0x00ff00)));
                        });
                        window.on_mouse_event(move |_: &MouseDownEvent, phase, window, _| {
                            if phase.bubble() && hitbox.is_hovered(window) {
                                clicks.set(clicks.get() + 1);
                            }
                        });
                    });
                });
            },
        );
        white_root()
            .child(present_transform(
                PresentTransform {
                    scale,
                    origin: point(px(origin_x), px(0.)),
                },
                div()
                    .size_full()
                    .child(at(left, 0., width, 200.).child(region.size_full())),
            ))
            .into_any_element()
    });

    let image = harness.screenshot();
    assert_green_rect(&image, &green_x, &green_y);
    let (_, missed, outside) = sweep_green_hits(&mut harness, &hits, &image, dispatch_click);
    println!(
        "Direct canvas at x={left}: {} hits, {missed} missed, {outside} outside hits",
        hits.get()
    );
    assert_eq!(
        (missed, outside),
        (0, 0),
        "direct canvas hit bounds differ from paint"
    );
}

#[test]
fn round5_nested_mask_zoom() {
    check_nested_mask(Some(2.), false, 80..240, 48..96);
}

#[test]
fn round5_nested_mask_without_zoom() {
    check_nested_mask(None, false, 80..160, 48..96);
}

#[test]
fn round5_nested_mask_identity() {
    check_nested_mask(Some(1.25), false, 100..200, 60..96);
}

#[test]
fn round5_nested_mask_before_presentation() {
    check_nested_mask(Some(1.25), true, 100..200, 60..120);
}

fn check_nested_mask(
    zoom: Option<f32>,
    mask_before_presentation: bool,
    green_x: Range<u32>,
    green_y: Range<u32>,
) {
    fn under_local_mask<R>(
        window: &mut Window,
        origin: Point<Pixels>,
        scale: f32,
        f: impl FnOnce(&mut Window) -> R,
    ) -> R {
        let mask = ContentMask {
            bounds: Bounds::new(point(px(100.), px(60.)), size(px(100.), px(60.))),
        };
        window.with_present_transform(PresentTransform { scale, origin }, |window| {
            window.with_content_mask(Some(mask), |window| {
                window.with_present_transform(
                    PresentTransform {
                        scale: scale.recip(),
                        origin,
                    },
                    f,
                )
            })
        })
    }

    let hits = Rc::new(Cell::new(0));
    let clicks = hits.clone();
    let origin = if zoom == Some(2.) {
        point(px(100.), px(60.))
    } else {
        Point::default()
    };
    let scale = zoom.unwrap_or(1.);
    let outer = Some(ContentMask {
        bounds: Bounds::new(point(px(0.), px(60.)), size(px(200.), px(60.))),
    });
    let presentation = PresentTransform {
        scale: 0.8,
        origin: Point::default(),
    };
    let mut harness = Harness::new(300., 200., move |window, _| {
        window.set_layout_mirrored(true);
        let clicks = clicks.clone();
        let outer = if mask_before_presentation {
            None
        } else {
            outer
        };
        let region = canvas(
            move |bounds, window, _| {
                let insert =
                    |window: &mut Window| window.insert_hitbox(bounds, HitboxBehavior::Normal);
                if mask_before_presentation {
                    // Push the same mask before any presentation scope exists.
                    under_local_mask(window, origin, 1., |window| {
                        window.with_present_transform(presentation, insert)
                    })
                } else {
                    window.with_present_transform(presentation, |window| {
                        window.with_content_mask(outer, |window| {
                            under_local_mask(window, origin, scale, insert)
                        })
                    })
                }
            },
            move |bounds, hitbox, window, _| {
                window.with_present_transform(presentation, |window| {
                    window.with_content_mask(outer, |window| {
                        window.with_unmirrored(bounds, |window| {
                            under_local_mask(window, origin, scale, |window| {
                                window.paint_quad(fill(bounds, rgb(0x00ff00)));
                            });
                            window.on_mouse_event(move |_: &MouseDownEvent, phase, window, _| {
                                if phase.bubble() && hitbox.is_hovered(window) {
                                    clicks.set(clicks.get() + 1);
                                }
                            });
                        });
                    });
                });
            },
        );
        white_root().child(region.size_full()).into_any_element()
    });
    let image = harness.screenshot();
    assert_green_rect(&image, &green_x, &green_y);
    let painted = green_x.len() * green_y.len();
    let (green, missed, outside) = sweep_green_hits(&mut harness, &hits, &image, dispatch_click);
    println!(
        "Nested mask {zoom:?}, before presentation {mask_before_presentation}: {} hits, {missed} missed, {outside} outside",
        hits.get()
    );
    assert_eq!(
        (green, hits.get(), missed, outside),
        (painted, painted, 0, 0),
        "nested mask hit bounds differ from paint"
    );
}

fn unmirrored_child(mut child: AnyElement) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            child.prepaint_as_root(
                bounds.origin,
                bounds.size.map(AvailableSpace::Definite),
                window,
                cx,
            );
            child
        },
        |bounds, mut child, window, cx| {
            window.with_unmirrored(bounds, |window| child.paint(window, cx));
        },
    )
    .size_full()
}

fn green_target(hits: Rc<Cell<usize>>) -> Div {
    div()
        .size_full()
        .bg(rgb(0x00ff00))
        .on_mouse_down(MouseButton::Left, move |_, _, _| hits.set(hits.get() + 1))
}

#[test]
fn round5_uniform_list_outside_unmirrored() {
    check_uniform_list(false);
}

#[test]
fn round5_uniform_list_inside_unmirrored() {
    check_uniform_list(true);
}

fn check_uniform_list(list_inside: bool) {
    let cases = [0.8, 1.25].map(|scale| {
        let hits = Rc::new(Cell::new(0));
        let clicks = hits.clone();
        let mut harness = Harness::new(300., 200., move |window, _| {
            window.set_layout_mirrored(true);
            let clicks = clicks.clone();
            let mut rows = uniform_list("rows", 5, move |range, _, _| {
                range
                    .map(|_| {
                        let button = green_target(clicks.clone());
                        let row = div().relative().w_full().h(px(30.));
                        if list_inside {
                            row.child(at(-30., 3., 160., 24.).child(button))
                        } else {
                            row.child(
                                at(0., 0., 80., 30.).overflow_hidden().child(
                                    at(0., 3., 160., 24.)
                                        .child(unmirrored_child(button.into_any_element())),
                                ),
                            )
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .size_full();
            let list = if list_inside {
                // The list still prepaints under its bounds when paint permits overflow.
                rows.style().overflow.y = Some(Overflow::Visible);
                let rows = rows.track_scroll(&UniformListScrollHandle::default());
                unmirrored_child(rows.into_any_element()).into_any_element()
            } else {
                rows.into_any_element()
            };
            white_root()
                .child(scaled(
                    scale,
                    div().size_full().child(at(40., 30., 120., 100.).child(list)),
                ))
                .into_any_element()
        });
        let image = harness.screenshot();
        let (green, missed, outside) = sweep_green_hits(&mut harness, &hits, &image, dispatch_click);
        println!(
            "Uniform list inside {list_inside} at {scale}: {green} painted, {missed} missed, {outside} outside"
        );
        assert!(green > 1_000, "uniform list rows must paint");
        (missed, outside)
    });
    assert_eq!(
        cases,
        [(0, 0); 2],
        "uniform list hit bounds differ from paint"
    );
}

#[test]
fn round5_drag_over_outside_unmirrored() {
    check_drag_over(false);
}

#[test]
fn round5_drag_over_inside_unmirrored() {
    check_drag_over(true);
}

fn check_drag_over(zone_inside: bool) {
    let cases = [0.8, 1.25].map(|scale| {
        let hits = Rc::new(Cell::new(0));
        let clicks = hits.clone();
        let mut harness = Harness::new(300., 200., move |window, _| {
            window.set_layout_mirrored(true);
            let target = green_target(clicks.clone());
            let zone = if zone_inside {
                at(10., 0., 120., 100.)
                    .border_8()
                    .border_color(rgb(BLUE))
                    .child(at(-40., 8., 180., 50.).child(target))
            } else {
                at(40., 30., 120., 100.)
                    .border_2()
                    .border_color(transparent_black())
                    .child(
                        at(-60., 20., 160., 40.)
                            .child(unmirrored_child(target.into_any_element())),
                    )
            }
            .id("zone")
            .overflow_hidden()
            .drag_over::<u8>(|style, _, _, _| style.border_4().border_color(rgb(0x0000ff)))
            .on_drop::<u8>(|_, _, _| ());
            let body = if zone_inside {
                at(30., 30., 180., 100.)
                    .child(unmirrored_child(div().size_full().child(zone).into_any_element()))
                    .into_any_element()
            } else {
                zone.into_any_element()
            };
            white_root()
                .child(scaled(scale, div().size_full().child(body)))
                .into_any_element()
        });
        let x = if zone_inside { 160. } else { 200. };
        harness.move_pointer(x * scale, 80. * scale, false);
        harness.window(|_, cx| {
            let ghost = cx.new(|_| EmptyView);
            cx.start_drag(1u8, ghost, Point::default(), None);
        });
        harness.draw();
        let image = harness.screenshot();
        assert!(
            first_pixel(&image, 0x0000ff).is_some(),
            "drag-over border must paint"
        );
        let (green, missed, outside) =
            sweep_green_hits(&mut harness, &hits, &image, dispatch_drag_press);
        harness.window(|window, cx| assert!(window.cancel_drag(cx)));
        println!(
            "Drag-over zone inside {zone_inside} at {scale}: {green} painted, {missed} missed, {outside} outside"
        );
        assert!(green > 1_000, "drag-over target must paint");
        (missed, outside)
    });
    assert_eq!(cases, [(0, 0); 2], "drag-over hit bounds differ from paint");
}

fn dispatch_drag_press(harness: &mut Harness, x: f32, y: f32) {
    // Keep the drag active and use the same painted frame throughout the sweep.
    harness.window(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: point(px(x), px(y)),
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    });
}

fn assert_green_rect(image: &RgbaImage, green_x: &Range<u32>, green_y: &Range<u32>) {
    for (x, y, pixel) in image.enumerate_pixels() {
        assert_eq!(
            pixel.0[..3] == [0, 255, 0],
            green_x.contains(&x) && green_y.contains(&y),
            "unexpected paint at ({x}, {y})"
        );
    }
}

fn sweep_green_hits(
    harness: &mut Harness,
    hits: &Cell<usize>,
    image: &RgbaImage,
    mut press: impl FnMut(&mut Harness, f32, f32),
) -> (usize, usize, usize) {
    let (mut painted, mut missed, mut outside) = (0, 0, 0);
    for (x, y, pixel) in image.enumerate_pixels() {
        let green = pixel.0[..3] == [0, 255, 0];
        let before = hits.get();
        press(harness, x as f32 + 0.5, y as f32 + 0.5);
        let clicked = hits.get() != before;
        painted += usize::from(green);
        missed += usize::from(green && !clicked);
        outside += usize::from(!green && clicked);
    }
    (painted, missed, outside)
}

fn dispatch_click(harness: &mut Harness, x: f32, y: f32) {
    harness.window(|window, cx| {
        let position = point(px(x), px(y));
        let button = MouseButton::Left;
        let modifiers = Modifiers::default();
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: 1,
            }),
            cx,
        );
    });
}
