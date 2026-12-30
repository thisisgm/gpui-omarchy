#![cfg(feature = "test-support")]

use core::prelude::v1::test;
use gpui::{prelude::*, *};
use gpui_motion::Presence;
use image::RgbaImage;
use std::{cell::RefCell, rc::Rc, time::Duration};

const EXIT: Duration = Duration::from_millis(200);
const BACKGROUND: [u8; 4] = [0, 0, 255, 255];

struct Root {
    live: bool,
    clipped: bool,
    hits: Rc<RefCell<usize>>,
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let hits = self.hits.clone();
        let (scale, offset) = if self.clipped { (1., 80.) } else { (0.5, 12.) };
        let mut leaving = Presence::new("presence")
            .duration(EXIT)
            .exit_transform(scale, point(px(offset), px(0.)));
        if self.live {
            leaving = leaving.child(
                div()
                    .id("leaving")
                    .role(Role::Button)
                    .aria_label("Leaving card")
                    .absolute()
                    .left(px(20.))
                    .top(px(20.))
                    .w(px(100.))
                    .h(px(60.))
                    .bg(rgb(0xff0000))
                    .block_mouse_except_scroll()
                    .text_color(rgb(0xffffff))
                    .child("Leaving")
                    .child(
                        canvas(
                            |_, _, _| (),
                            |bounds, (), window, _| {
                                let mut path = PathBuilder::fill();
                                let left = bounds.left() + px(34.);
                                let top = bounds.top() + px(8.);
                                path.move_to(point(left, top));
                                path.line_to(point(left + px(14.), top));
                                path.line_to(point(left + px(14.), top + px(14.)));
                                path.line_to(point(left, top + px(14.)));
                                path.close();
                                window.paint_path(path.build().unwrap(), rgb(0x00ff00));
                            },
                        )
                        .absolute()
                        .left(px(0.))
                        .top(px(20.))
                        .w(px(90.))
                        .h(px(35.)),
                    ),
            );
        }
        let root = div().size_full().bg(rgb(0x0000ff)).child(
            div()
                .id("underlying")
                .size_full()
                .role(Role::Button)
                .on_click(move |_, _, _| *hits.borrow_mut() += 1),
        );
        if self.clipped {
            root.child(
                div()
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .w(px(100.))
                    .h(px(100.))
                    .overflow_hidden()
                    .child(leaving),
            )
        } else {
            root.child(leaving)
        }
    }
}

struct Harness {
    app: TestAppContext,
    handle: WindowHandle<Root>,
    atlas: Rc<dyn PlatformAtlas>,
    hits: Rc<RefCell<usize>>,
}

impl Harness {
    fn new() -> Self {
        Self::with_clip(false)
    }

    fn with_clip(clipped: bool) -> Self {
        let atlas = Rc::new(RefCell::new(None));
        let capture_atlas = atlas.clone();
        let app = TestAppContext::builder()
            .with_text_system(gpui_visual_tests::text_system().unwrap())
            .with_renderer_factory(move || {
                let renderer = gpui_platform::current_headless_renderer()?;
                *capture_atlas.borrow_mut() =
                    renderer.as_ref().map(|renderer| renderer.sprite_atlas());
                Ok(renderer)
            })
            .build();
        let hits = Rc::new(RefCell::new(0));
        let handle = app
            .open_headless_window(size(px(160.), px(120.)), |window, cx| {
                window.set_a11y_inspected(true);
                cx.new(|_| Root {
                    live: true,
                    clipped,
                    hits: hits.clone(),
                })
            })
            .unwrap();
        let atlas = atlas.borrow_mut().take().expect("real renderer atlas");
        app.platform()
            .window(handle.into())
            .expect("open simulated window")
            .simulate_scale_factor_change(1.);
        let mut harness = Self {
            app,
            handle,
            atlas,
            hits,
        };
        harness.draw();
        // The first glyph upload can request a follow-up draw for the font epoch.
        harness.callbacks();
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

    fn set_live(&mut self, live: bool) {
        let handle = self.handle;
        handle
            .update(&mut self.app, |root, _, cx| {
                root.live = live;
                cx.notify();
            })
            .unwrap();
        self.window(|window, cx| window.draw(cx));
    }

    fn callbacks(&mut self) -> usize {
        self.window(|window, cx| window.run_next_frame_callbacks(cx))
    }

    fn advance(&mut self, age: Duration) {
        self.app.advance_clock(age);
        assert_eq!(self.callbacks(), 1, "active ghost must request one frame");
        self.app.run_until_parked_with_frame();
    }

    fn image(&mut self) -> RgbaImage {
        self.window(|window, _| window.render_to_image())
            .unwrap()
            .into_rgba()
    }

    fn has_leaving_node(&mut self) -> bool {
        self.window(|window, _| {
            let update = window.last_a11y_update().unwrap();
            update
                .tree
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Leaving card"))
        })
    }

    fn click_ghost(&mut self) {
        self.window(|window, cx| {
            let position = point(px(75.), px(51.));
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            );
        });
    }

    fn assert_gone(&mut self) {
        assert!(self.image().pixels().all(|pixel| pixel.0 == BACKGROUND));
        assert_eq!(self.callbacks(), 0, "inactive ghost requested a frame");
    }

    fn start_exit(&mut self) {
        self.set_live(false);
    }
}

#[test]
fn ghost_fades_scales_and_allows_click_through_until_settled() {
    let mut harness = Harness::new();
    let live = harness.image();
    assert_eq!(live.get_pixel(25, 51).0, [255, 0, 0, 255]);
    assert_eq!(live.get_pixel(60, 50).0, [0, 255, 0, 255], "test path");
    assert!(harness.has_leaving_node());
    assert_eq!(harness.callbacks(), 0);
    harness.click_ghost();
    assert_eq!(*harness.hits.borrow(), 0, "live card must block clicks");

    harness.start_exit();
    assert_eq!(harness.image(), live);
    assert!(
        !harness.has_leaving_node(),
        "ghost left an accessibility node"
    );
    harness.advance(EXIT / 2);
    let half = harness.image();
    assert_eq!(half.get_pixel(25, 51).0, BACKGROUND, "scale moved the edge");
    let [red, green, blue, _] = half.get_pixel(85, 51).0;
    assert!(
        red > 32 && red < 245 && green == 0 && blue > 32,
        "fade pixel"
    );
    let [path_red, path_green, path_blue, _] = half.get_pixel(69, 53).0;
    assert!(
        path_red < red && path_green > 32 && path_blue > 32,
        "scaled path must fade, got {:?}",
        [path_red, path_green, path_blue]
    );
    harness.click_ghost();
    assert_eq!(*harness.hits.borrow(), 1, "ghost must pass clicks through");

    harness.advance(EXIT / 2);
    harness.assert_gone();
    harness.app.advance_clock(Duration::from_secs(1));
    let frame = harness.window(|window, _| window.rendered_frame_id());
    harness.assert_gone();
    assert_eq!(
        harness.window(|window, _| window.rendered_frame_id()),
        frame
    );
}

#[test]
fn ghost_drops_on_reduce_motion() {
    let mut harness = Harness::new();
    harness.start_exit();
    harness.app.update(|cx| cx.set_reduce_motion(true));
    harness.advance(EXIT / 4);
    harness.assert_gone();
    harness.app.update(|cx| cx.set_reduce_motion(false));
    harness.draw();
    harness.assert_gone();
}

#[test]
fn ghost_drops_on_resize_or_scale_change() {
    let mut harness = Harness::new();
    harness.start_exit();
    harness
        .app
        .platform()
        .window(harness.handle.into())
        .expect("open simulated window")
        .simulate_resize(size(px(180.), px(130.)));
    harness.advance(Duration::ZERO);
    assert_eq!(harness.image().dimensions(), (180, 130));
    harness.assert_gone();

    harness.set_live(true);
    harness.start_exit();
    harness
        .app
        .platform()
        .window(harness.handle.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.5);
    harness.advance(Duration::ZERO);
    harness.assert_gone();
}

#[test]
fn ghost_drops_on_atlas_generation_change() {
    let mut harness = Harness::new();
    harness.start_exit();
    let generation = harness.atlas.generation();
    harness
        .atlas
        .remove_where(&mut |key| matches!(key, AtlasKey::Glyph(_)));
    assert_ne!(
        harness.atlas.generation(),
        generation,
        "fixture must invalidate atlas"
    );
    harness.advance(EXIT / 4);
    harness.assert_gone();
}

#[test]
fn revived_child_replaces_the_ghost() {
    let mut harness = Harness::new();
    let live = harness.image();
    harness.start_exit();
    harness.advance(EXIT / 2);
    harness.set_live(true);
    harness.advance(Duration::ZERO);
    assert_eq!(harness.image(), live);
    assert!(harness.has_leaving_node());
    assert_eq!(harness.callbacks(), 0);
}

#[test]
fn sliding_ghost_stays_inside_its_container() {
    let mut harness = Harness::with_clip(true);
    let live = harness.image();
    assert_eq!(live.get_pixel(90, 51).0, [255, 0, 0, 255]);
    assert_eq!(live.get_pixel(110, 51).0, BACKGROUND);
    harness.start_exit();
    assert_eq!(harness.image(), live);
    harness.advance(EXIT / 2);
    let half = harness.image();
    assert_ne!(half.get_pixel(90, 51).0, BACKGROUND);
    let outside = half
        .enumerate_pixels()
        .filter(|&(x, y, pixel)| (x >= 100 || y >= 100) && pixel.0 != BACKGROUND)
        .count();
    println!("Ghost clip: {outside} pixels outside its container");
    assert_eq!(outside, 0, "ghost painted outside its container");
    harness.advance(EXIT / 2);
    harness.assert_gone();
}

#[test]
fn reentry_coalesces_pending_frame_callbacks() {
    let mut harness = Harness::new();
    for _ in 0..3 {
        harness.set_live(false);
        harness.draw();
        harness.set_live(true);
        harness.draw();
    }
    harness.set_live(false);
    harness.draw();
    assert_eq!(harness.callbacks(), 1, "re-entry queued extra callbacks");
    harness.draw();
    harness.advance(EXIT);
    harness.assert_gone();

    harness.set_live(true);
    harness.draw();
    harness.set_live(false);
    harness.draw();
    harness.set_live(true);
    harness.draw();
    let frame = harness.window(|window, _| window.rendered_frame_id());
    assert_eq!(harness.callbacks(), 1);
    assert!(harness.has_leaving_node());
    assert_eq!(harness.callbacks(), 0);
    assert_eq!(
        harness.window(|window, _| window.rendered_frame_id()),
        frame
    );
}
