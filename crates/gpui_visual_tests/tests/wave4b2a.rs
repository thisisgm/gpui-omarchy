#![cfg(feature = "test-support")]

use std::{cell::Cell, rc::Rc};

use anyhow::Result;
use gpui::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, PlatformInput,
    PresentTransform, Render, Role, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    TextRenderingMode, Window, div, point, present_transform, px, rgb, size,
};
use image::RgbaImage;

fn fade_font() -> gpui::Font {
    let mut font = gpui::font("Lilex");
    font.fallbacks = Some(gpui_visual_tests::fallback_fonts(&[]));
    font
}

fn app() -> Result<TestAppContext> {
    Ok(TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build())
}

#[derive(Clone, Copy)]
struct FadeLabel {
    mirrored: bool,
    rtl: bool,
    short: bool,
    centered: bool,
    width: f32,
}

const FADE_TEXT: &str = "MMMMMMMMMMMMMMMMMM";
const RTL_TEXT: &str = "\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}\u{05dd}";

impl Render for FadeLabel {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        window.set_layout_mirrored(self.mirrored);
        let text = if self.short {
            "M"
        } else if self.rtl {
            RTL_TEXT
        } else {
            FADE_TEXT
        };
        let label = div()
            .absolute()
            .left(px(40.))
            .top(px(10.))
            .w(px(96.))
            .h(px(40.))
            .font(fade_font())
            .text_size(px(24.))
            .line_height(px(40.))
            .whitespace_nowrap()
            .text_overflow_fade(px(self.width))
            .text_color(rgb(0))
            .child(gpui::text!(id = "fade-label", text));
        div().size_full().bg(rgb(0xffffff)).child(if self.centered {
            label.text_center()
        } else {
            label
        })
    }
}

fn fade_image(label: FadeLabel, mode: TextRenderingMode) -> Result<RgbaImage> {
    let mut cx = app()?;
    let window = cx.open_headless_window(size(px(176.), px(60.)), |window, cx| {
        window.set_a11y_inspected(true);
        cx.set_text_rendering_mode(mode);
        cx.new(|_| label)
    })?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_subpixel_rendering_support(true);
    cx.update_window(window.into(), |_, window, cx| window.draw(cx))?;
    let image = cx.capture_screenshot(window.into())?.into_rgba();
    cx.update_window(window.into(), |_, window, _| {
        let expected = if label.short {
            "M"
        } else if label.rtl {
            RTL_TEXT
        } else {
            FADE_TEXT
        };
        assert!(
            window
                .rendered_texts()
                .iter()
                .any(|text| text.text == expected)
        );
        let update = window.last_a11y_update().unwrap();
        assert!(
            update.tree.nodes.iter().any(|(_, node)| {
                node.label() == Some(expected) || node.value() == Some(expected)
            }),
            "the complete label is accessible"
        );
        window.remove_window();
    })?;
    Ok(image)
}

fn band_contrast(plain: &RgbaImage, faded: &RgbaImage, left: u32, right: u32) -> f64 {
    let contrast = |image: &RgbaImage| {
        (left..right)
            .flat_map(|x| (10..50).map(move |y| image.get_pixel(x, y)))
            .flat_map(|pixel| pixel.0.into_iter().take(3))
            .map(|channel| u32::from(255 - channel))
            .sum::<u32>()
    };
    let control = contrast(plain);
    assert!(control > 0, "control band {left}..{right} contains ink");
    f64::from(contrast(faded)) / f64::from(control)
}

#[test]
fn wave4b2a_fade_edges_keep_full_text_and_modulate_coverage() -> Result<()> {
    for mode in [TextRenderingMode::Grayscale, TextRenderingMode::Subpixel] {
        for (rtl, mirrored) in [(false, false), (true, false), (false, true)] {
            let label = FadeLabel {
                mirrored,
                rtl,
                short: false,
                centered: false,
                width: 0.,
            };
            let capture = |width| fade_image(FadeLabel { width, ..label }, mode);
            let plain = capture(0.)?;
            let faded = capture(24.)?;
            let colored_edge = |pixel: &image::Rgba<u8>| {
                pixel.0[0].abs_diff(pixel.0[1]) > 4 || pixel.0[1].abs_diff(pixel.0[2]) > 4
            };
            assert_eq!(
                faded.pixels().any(colored_edge),
                mode == TextRenderingMode::Subpixel
            );
            let left = rtl || mirrored;
            let (edge, middle, interior) = if left {
                ((40, 48), (48, 56), (56, 64))
            } else {
                ((128, 136), (120, 128), (112, 120))
            };
            let a = band_contrast(&plain, &faded, edge.0, edge.1);
            let b = band_contrast(&plain, &faded, middle.0, middle.1);
            let c = band_contrast(&plain, &faded, interior.0, interior.1);
            assert!(a < b && b < c && c < 1., "{rtl} {mirrored}: {a}, {b}, {c}");
            assert_eq!(band_contrast(&plain, &faded, 74, 102), 1.);
            for (x, _, pixel) in faded.enumerate_pixels() {
                if !(40..136).contains(&x) {
                    assert_eq!(pixel.0, [255; 4], "mask at x={x}");
                }
            }
            if !rtl && !mirrored {
                for width in [-1., f32::NAN] {
                    assert_eq!(capture(width)?, plain);
                }
                assert_eq!(capture(200.)?, capture(96.)?);
                let fitting = FadeLabel {
                    short: true,
                    ..label
                };
                assert_eq!(
                    fade_image(
                        FadeLabel {
                            width: 24.,
                            ..fitting
                        },
                        mode,
                    )?,
                    fade_image(fitting, mode)?
                );
                let center = FadeLabel {
                    centered: true,
                    ..label
                };
                let both = fade_image(
                    FadeLabel {
                        width: 24.,
                        ..center
                    },
                    mode,
                )?;
                let control = fade_image(center, mode)?;
                assert!(band_contrast(&control, &both, 40, 48) < 0.5);
                assert!(band_contrast(&control, &both, 128, 136) < 0.5);
                assert_eq!(band_contrast(&control, &both, 74, 102), 1.);
            }
        }
    }
    Ok(())
}

struct Pill;

impl Render for Pill {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let label = || {
            div()
                .h(px(40.))
                .font_family("IBM Plex Sans")
                .text_size(px(24.))
                .line_height(px(40.))
                .text_color(rgb(0))
                .text_center()
                .child("HHEE")
        };
        div()
            .size_full()
            .bg(rgb(0xffffff))
            .flex()
            .child(div().w(px(90.)).child(label()))
            .child(div().w(px(90.)).child(label().text_trim_cap()))
    }
}

#[test]
fn wave4b2a_cap_height_centers_capitals_in_a_fixed_line() -> Result<()> {
    let mut cx = app()?;
    let window = cx.open_headless_window(size(px(180.), px(40.)), |_, cx| cx.new(|_| Pill))?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    cx.update_window(window.into(), |_, window, cx| window.draw(cx))?;
    let image = cx.capture_screenshot(window.into())?.into_rgba();
    let center = |x| {
        let rows: Vec<_> = (0..40)
            .filter(|&y| (x..x + 90).any(|x| image.get_pixel(x, y).0[0] < 100))
            .collect();
        assert!(!rows.is_empty());
        (rows[0] + rows[rows.len() - 1]) as f32 / 2.
    };
    assert!(
        (center(90) - 19.5).abs() <= 1.,
        "default {}, trimmed {}",
        center(0),
        center(90)
    );
    assert!(center(90) < center(0), "trimmed capitals move up");
    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    Ok(())
}

struct PresentedBox {
    scales: Rc<Cell<(f32, f32)>>,
    mirrored: bool,
    last_click: Rc<Cell<Option<gpui::Point<gpui::Pixels>>>>,
    last_move: Rc<Cell<Option<gpui::Point<gpui::Pixels>>>>,
}

impl Render for PresentedBox {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        window.set_layout_mirrored(self.mirrored);
        let origin = point(px(80.), px(20.));
        let last_click = self.last_click.clone();
        let last_move = self.last_move.clone();
        let (outer, inner) = self.scales.get();
        div().size_full().bg(rgb(0xffffff)).child(present_transform(
            PresentTransform {
                scale: outer,
                origin,
            },
            present_transform(
                PresentTransform {
                    scale: inner,
                    origin,
                },
                div()
                    .absolute()
                    .left(px(40.))
                    .top(px(20.))
                    .w(px(80.))
                    .h(px(40.))
                    .bg(rgb(0x3080c0))
                    .text_color(rgb(0))
                    .child("TEXT")
                    .id("present-box")
                    .role(Role::Button)
                    .aria_label("Scaled control")
                    .on_mouse_down(MouseButton::Left, move |event, window, _| {
                        assert_eq!(event.position, window.mouse_position());
                        last_click.set(Some(event.position));
                    })
                    .on_mouse_move(move |event, window, _| {
                        assert_eq!(event.position, window.mouse_position());
                        last_move.set(Some(event.position));
                    }),
            ),
        ))
    }
}

#[test]
fn wave4b2a_present_pixels_pointer_and_accesskit_share_bounds() -> Result<()> {
    for mirrored in [false, true] {
        let mut cx = app()?;
        let scales = Rc::new(Cell::new((0.25, 2.)));
        let last_click = Rc::new(Cell::new(None));
        let last_move = Rc::new(Cell::new(None));
        let window = cx.open_headless_window(size(px(160.), px(80.)), |window, cx| {
            window.set_a11y_inspected(true);
            cx.new(|_| PresentedBox {
                scales: scales.clone(),
                mirrored,
                last_click: last_click.clone(),
                last_move: last_move.clone(),
            })
        })?;
        cx.platform()
            .window(window.into())
            .expect("open simulated window")
            .simulate_scale_factor_change(1.);
        cx.update_window(window.into(), |_, window, cx| window.draw(cx))?;
        let image = cx.capture_screenshot(window.into())?.into_rgba();
        let blue = |x, y| image.get_pixel(x, y).0 == [0x30, 0x80, 0xc0, 255];
        assert!(
            blue(60, 20) && blue(99, 39),
            "{mirrored}: {:?} {:?}",
            image.get_pixel(60, 20),
            image.get_pixel(99, 39)
        );
        assert!(!blue(59, 30) && !blue(100, 30) && !blue(90, 40));
        assert!(
            (60..100).any(|x| (20..40).any(|y| image.get_pixel(x, y).0[0] < 24)),
            "text painted within the scaled group"
        );
        for x in [45., 90.] {
            cx.update_window(window.into(), |_, window, cx| {
                let position = point(px(x), px(36.));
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
                assert_eq!(
                    last_click.get(),
                    (x == 90.).then(|| point(px(if mirrored { 60. } else { 100. }), px(52.)))
                );
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(x), px(37.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                assert_eq!(
                    last_move.get(),
                    (x == 90.).then(|| point(px(if mirrored { 60. } else { 100. }), px(54.)))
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
            })?;
        }
        cx.update_window(window.into(), |_, window, _| {
            let tree = window.last_a11y_update().unwrap();
            let (_, button) = tree
                .tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some("Scaled control"))
                .unwrap();
            let bounds = button.bounds().unwrap();
            assert_eq!(
                [bounds.x0, bounds.y0, bounds.x1, bounds.y1],
                [60., 20., 100., 40.]
            );
        })?;

        let mut identity = None;
        for scale in [1., 0., f32::NAN] {
            scales.set((scale, 1.));
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx);
            })?;
            let image = cx.capture_screenshot(window.into())?.into_rgba();
            if let Some(control) = &identity {
                assert_eq!(&image, control);
            } else {
                assert_eq!(image.get_pixel(43, 55).0, [0x30, 0x80, 0xc0, 255]);
                identity = Some(image);
            }
        }
        cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    }
    Ok(())
}

struct CachedFill;

impl Render for CachedFill {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0x3080c0))
    }
}

struct CachedPresentation {
    scale: Rc<Cell<f32>>,
    fill: gpui::Entity<CachedFill>,
}

impl Render for CachedPresentation {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bounds = div().w(px(80.)).h(px(40.)).style().clone();
        present_transform(
            PresentTransform {
                scale: self.scale.get(),
                origin: point(px(0.), px(0.)),
            },
            self.fill.clone().cached(bounds),
        )
    }
}

#[test]
fn wave4b2a_cached_subtrees_rebuild_when_the_presentation_changes() -> Result<()> {
    struct Host(gpui::Entity<CachedPresentation>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let bounds = div().w(px(80.)).h(px(40.)).style().clone();
            div()
                .size_full()
                .bg(rgb(0xffffff))
                .child(self.0.clone().cached(bounds))
        }
    }

    let mut cx = app()?;
    let scale = Rc::new(Cell::new(0.5));
    let window = cx.open_headless_window(size(px(100.), px(60.)), |_, cx| {
        let fill = cx.new(|_| CachedFill);
        let presentation = cx.new(|_| CachedPresentation {
            scale: scale.clone(),
            fill,
        });
        cx.new(|_| Host(presentation))
    })?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    let sample = |scale_factor, expected, cx: &mut TestAppContext| -> Result<()> {
        scale.set(scale_factor);
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx);
            let count = window.frame_cache_stats();
            assert_eq!(count.hits, 0);
            assert_eq!(count.misses, 2);
        })?;
        let image = cx.capture_screenshot(window.into())?.into_rgba();
        assert_eq!(image.get_pixel(50, 12).0, expected);
        Ok(())
    };
    sample(0.5, [255; 4], &mut cx)?;
    sample(0.75, [0x30, 0x80, 0xc0, 255], &mut cx)?;
    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    Ok(())
}
