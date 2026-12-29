//! Apps and tests that draw offscreen, without a display server.
//!
//! Each test runs its scenario in a child process, since `GPUI_HEADLESS_BACKEND` and the display
//! variables belong to a whole process.

#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

use std::{borrow::Cow, cell::Cell, process::Command, rc::Rc, time::Duration};

use gpui::{
    AnyWindowHandle, AppContext as _, AsyncApp, Context, InteractiveElement as _, IntoElement,
    Modifiers, ParentElement as _, QuitMode, Render, Rgba, StatefulInteractiveElement as _,
    Styled as _, TextRun, VisualTestAppContext, Window, WindowBounds, WindowHandle, WindowOptions,
    black, div, font, point, px, rgb, size,
};

/// Set in the child process that runs a scenario.
const CHILD: &str = "GPUI_HEADLESS_TEST_CHILD";
const BACKEND: &str = "GPUI_HEADLESS_BACKEND";
const IBM_PLEX: &[u8] =
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");

const DELAY: Duration = Duration::from_secs(3600);
const RED: u32 = 0xff0000;
const GREEN: u32 = 0x00ff00;
const BLUE: u32 = 0x0000ff;

/// Turns green when clicked, and blue `DELAY` later.
struct Swatch {
    color: Rgba,
}

impl Render for Swatch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("swatch")
            .size_full()
            .bg(self.color)
            .font_family("IBM Plex Sans")
            .text_color(black())
            .text_size(px(40.))
            .child("MMMM")
            .on_click(cx.listener(|this, _, _, cx| {
                this.color = rgb(GREEN);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DELAY).await;
                    this.update(cx, |this, cx| {
                        this.color = rgb(BLUE);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }))
    }
}

/// Runs `scenario` in a child process without a display, whose environment names `backend`.
#[allow(
    clippy::disallowed_methods,
    reason = "the test thread has nothing else to do while the child runs"
)]
fn run_child(test: &str, backend: Option<&str>, scenario: fn()) {
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return scenario();
    }
    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    command
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, test)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove(BACKEND);
    if let Some(backend) = backend {
        command.env(BACKEND, backend);
    }
    let output = command
        .output()
        .expect("run the scenario in a child process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{test} failed with {BACKEND}={backend:?}\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
}

/// Runs `scenario` in an app started with [`gpui_platform::headless`].
fn run_app(scenario: impl AsyncFnOnce(&mut AsyncApp) + 'static) {
    let completed = Rc::new(Cell::new(false));
    gpui_platform::headless()
        .with_quit_mode(QuitMode::Explicit)
        .run({
            let completed = completed.clone();
            move |cx| {
                cx.text_system()
                    .add_fonts(vec![Cow::Borrowed(IBM_PLEX)])
                    .expect("the bundled font loads");
                cx.spawn(async move |cx| {
                    scenario(cx).await;
                    completed.set(true);
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
    assert!(completed.get(), "the scenario did not complete");
}

async fn open_swatch(cx: &mut AsyncApp) -> anyhow::Result<WindowHandle<Swatch>> {
    let bounds = gpui::Bounds::new(point(px(0.), px(0.)), size(px(320.), px(240.)));
    cx.update(|cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        cx.open_window(options, |_, cx| cx.new(|_| Swatch { color: rgb(RED) }))
    })
    .await
}

/// Waits until the window has run a frame of its own, after a change that needs one.
async fn next_frame(window: WindowHandle<Swatch>, cx: &mut AsyncApp) {
    let drawn = Rc::new(Cell::new(false));
    window
        .update(cx, |_, window, _| {
            let drawn = drawn.clone();
            // Callbacks run before their frame draws, so the second one follows a whole frame.
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, _| drawn.set(true));
            });
        })
        .expect("the window is open");
    for _ in 0..1000 {
        if drawn.get() {
            return;
        }
        cx.background_executor()
            .timer(Duration::from_millis(5))
            .await;
    }
    panic!("the headless window runs no frames");
}

fn pixels(bgra: &[u8]) -> impl Iterator<Item = u32> {
    bgra.chunks_exact(4)
        .map(|pixel| u32::from_be_bytes([0, pixel[2], pixel[1], pixel[0]]))
}

/// The bottom right pixel, away from the text and in the last row and column read back.
fn corner(rgba: &[u8]) -> u32 {
    pixels(rgba).last().expect("the image has pixels")
}

/// The graphics drivers and loaders mapped into this process.
fn graphics_libraries() -> Vec<String> {
    let maps = std::fs::read_to_string("/proc/self/maps").expect("read this process's mappings");
    maps.lines()
        .filter(|line| {
            ["libvulkan", "libEGL", "libGL", "libgallium"]
                .iter()
                .any(|library| line.contains(library))
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_headless_app_draws_offscreen_on_the_software_backend() {
    run_child(
        "a_headless_app_draws_offscreen_on_the_software_backend",
        Some("software"),
        || {
            run_app(async |cx| {
                let window = open_swatch(cx).await.expect("open an offscreen window");
                next_frame(window, cx).await;
                let image = window
                    .update(cx, |_, window, _| window.render_to_image())
                    .expect("the window is open")
                    .expect("draw offscreen");
                assert_eq!(
                    (
                        u32::from(image.size().width),
                        u32::from(image.size().height)
                    ),
                    (320, 240)
                );
                assert_eq!(corner(image.as_bytes()), RED);
                assert!(
                    pixels(image.as_bytes()).any(|pixel| pixel == 0),
                    "the platform's text system draws no text"
                );
                assert!(
                    !graphics_libraries().is_empty(),
                    "the tests without a renderer look for the wrong libraries"
                );

                window
                    .update(cx, |swatch, window, cx| {
                        swatch.color = rgb(BLUE);
                        cx.notify();
                        window.resize(size(px(100.), px(50.)));
                    })
                    .expect("the window is open");
                next_frame(window, cx).await;
                let image = window
                    .update(cx, |_, window, _| window.render_to_image())
                    .expect("the window is open")
                    .expect("draw offscreen");
                assert_eq!(
                    (
                        u32::from(image.size().width),
                        u32::from(image.size().height)
                    ),
                    (100, 50)
                );
                assert_eq!(corner(image.as_bytes()), BLUE);
            });
        },
    );
}

fn app_without_a_renderer() {
    run_app(async |cx| {
        let window = open_swatch(cx)
            .await
            .expect("open a window that draws nothing");
        next_frame(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .expect("the window is open");
        let error = image.expect_err("nothing can draw").to_string();
        assert!(error.contains("no renderer"), "{error}");
        assert_eq!(graphics_libraries(), [""; 0]);
    });
}

#[test]
fn a_headless_app_loads_no_graphics_driver_by_default() {
    run_child(
        "a_headless_app_loads_no_graphics_driver_by_default",
        None,
        app_without_a_renderer,
    );
}

#[test]
fn a_headless_app_loads_no_graphics_driver_on_the_noop_backend() {
    run_child(
        "a_headless_app_loads_no_graphics_driver_on_the_noop_backend",
        Some("noop"),
        app_without_a_renderer,
    );
}

#[test]
fn a_headless_app_rejects_an_unknown_backend() {
    run_child(
        "a_headless_app_rejects_an_unknown_backend",
        Some("lavapipe"),
        || {
            run_app(async |cx| {
                let error = open_swatch(cx).await.err().expect("no such backend");
                let error = format!("{error:#}");
                assert!(
                    error.contains(BACKEND) && error.contains("lavapipe"),
                    "{error}"
                );
            });
        },
    );
}

#[test]
fn visual_tests_capture_input_and_virtual_time_without_a_display() {
    run_child(
        "visual_tests_capture_input_and_virtual_time_without_a_display",
        Some("software"),
        || {
            let mut cx = VisualTestAppContext::new(gpui_platform::visual_test_platform());
            assert_eq!(cx.read(|cx| cx.compositor_name()), "headless");
            let window: AnyWindowHandle = cx
                .open_offscreen_window(size(px(320.), px(240.)), |_, cx| {
                    cx.new(|_| Swatch { color: rgb(RED) })
                })
                .expect("open an offscreen window")
                .into();

            let capture = |cx: &mut VisualTestAppContext| {
                cx.capture_screenshot(window).expect("draw offscreen")
            };
            let image = capture(&mut cx);
            assert_eq!(
                (
                    u32::from(image.size().width),
                    u32::from(image.size().height)
                ),
                (320, 240)
            );
            assert_eq!(corner(image.as_bytes()), RED);

            cx.simulate_click(window, point(px(100.), px(100.)), Modifiers::none());
            assert_eq!(corner(capture(&mut cx).as_bytes()), GREEN);

            cx.advance_clock(DELAY);
            assert_eq!(corner(capture(&mut cx).as_bytes()), BLUE);
        },
    );
}

#[test]
fn visual_tests_run_without_a_renderer_on_the_noop_backend() {
    run_child(
        "visual_tests_run_without_a_renderer_on_the_noop_backend",
        Some("noop"),
        || {
            let mut cx = VisualTestAppContext::new(gpui_platform::visual_test_platform());
            let window = cx
                .open_offscreen_window(size(px(320.), px(240.)), |_, cx| {
                    cx.new(|_| Swatch { color: rgb(RED) })
                })
                .expect("open a window that draws nothing");
            cx.simulate_click(window.into(), point(px(100.), px(100.)), Modifiers::none());
            let color = cx
                .read_window(&window, |swatch, cx| swatch.read(cx).color)
                .expect("the window is open");
            assert_eq!(color, rgb(GREEN), "hitboxes work without a renderer");
            assert!(cx.capture_screenshot(window.into()).is_err());
            assert_eq!(graphics_libraries(), [""; 0]);
        },
    );
}

#[test]
fn the_platform_text_system_shapes_without_a_platform() {
    let text_system = gpui_platform::current_text_system();
    text_system
        .add_fonts(vec![Cow::Borrowed(IBM_PLEX)])
        .expect("the bundled font loads");
    let text_system = gpui::TextSystem::new(text_system);
    let text_system = gpui::WindowTextSystem::new(std::sync::Arc::new(text_system));
    let width = |text: &'static str| {
        let run = TextRun {
            len: text.len(),
            font: font("IBM Plex Sans"),
            color: black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        text_system
            .shape_line(text.into(), px(16.), &[run], None)
            .width
    };
    // The no-op text system gives every character the same width.
    assert!(width("iiii") < width("WWWW"));
}
