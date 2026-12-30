//! Properties of the scene catalog's rendering that hold without a reference image: rendering is
//! repeatable, translating a scene translates its pixels, cached views paint like uncached ones,
//! filling the sprite atlas doesn't change what is drawn after it, a mirrored window reflects its
//! shapes, and content painted in two equivalent ways gives the same pixels.
//!
//! On a mismatch, the two images and a difference image are written to the test's temporary
//! directory, which the failure message names.

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use anyhow::Result;
use gpui::{
    AppContext as _, Context, Corners, Entity, FrameFeedbackEvent, ImageFrame, IntoElement,
    ParentElement as _, Render, RenderImage, RequestFrameOptions, StyleRefinement, Styled as _,
    TestAppContext, Window, WindowHandle, canvas, div, point, px, size,
};
use gpui_visual_tests::{
    Backdrop, HALF_WIDTH, RenderOptions, ScaleFactor, SceneRenderer, SceneSpec, Variant,
    ViewCaching, atlas_filler, catalog,
    compare::{ChannelTolerance, Comparison, PixelDifference, compare_images},
};
use image::RgbaImage;

/// How much a channel may differ between a scene and the same scene translated. The dithering of
/// gradients and shadows depends on a pixel's position in the window, and adds up where shadows
/// overlap. Path rasterization depends on the precision of the path's coordinates.
const TRANSLATION_TOLERANCE: u8 = 4;

/// The first sample of `text_antialiasing`, as x, y, width and height in logical pixels.
const BODY_SAMPLE: [f32; 4] = [144., 44., 130., 20.];
/// The light palette's text color.
const TEXT_COLOR: [u8; 3] = [0x11, 0x18, 0x27];

const VARIANT: Variant = Variant {
    scale: ScaleFactor(1.5),
    backdrop: Backdrop::Light,
};

#[test]
fn rendering_a_scene_twice_gives_identical_images() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for scene in catalog() {
        let first = renderer.render(&scene, VARIANT)?;
        let second = renderer.render(&scene, VARIANT)?;
        for (first, second) in first.iter().zip(&second) {
            mismatches.extend(compare(
                &first.file_stem,
                "again",
                &first.image,
                &second.image,
                0,
            ));
        }
    }
    report(mismatches)
}

#[test]
fn translating_a_scene_translates_its_pixels() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    // Four logical pixels are a whole number of device pixels at every scale factor, so the
    // translation doesn't change how anything is snapped to the pixel grid.
    const OFFSET: f32 = 4.;
    let offset = point(px(OFFSET), px(OFFSET));
    for scale in [
        ScaleFactor(1.),
        ScaleFactor(1.25),
        ScaleFactor(1.5),
        ScaleFactor(2.),
    ] {
        let variant = Variant {
            scale,
            backdrop: Backdrop::Light,
        };
        let device_offset = (OFFSET * scale.0) as u32;
        for scene in catalog() {
            let placed = renderer.render(&scene, variant)?;
            let translated = renderer.render_with(
                &scene,
                variant,
                RenderOptions {
                    offset,
                    caching: ViewCaching::Uncached,
                },
            )?;
            for (placed, translated) in placed.iter().zip(&translated) {
                let (width, height) = placed.image.dimensions();
                let translated = image::imageops::crop_imm(
                    &translated.image,
                    device_offset,
                    device_offset,
                    width,
                    height,
                )
                .to_image();
                mismatches.extend(compare(
                    &placed.file_stem,
                    "translated",
                    &placed.image,
                    &translated,
                    TRANSLATION_TOLERANCE,
                ));
            }
        }
    }
    report(mismatches)
}

#[test]
fn cached_views_paint_like_uncached_views() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    for scene in catalog() {
        let uncached = renderer.render(&scene, VARIANT)?;
        let cached = renderer.render_with(
            &scene,
            VARIANT,
            RenderOptions {
                offset: point(px(0.), px(0.)),
                caching: ViewCaching::Cached,
            },
        )?;
        for (uncached, cached) in uncached.iter().zip(&cached) {
            mismatches.extend(compare(
                &uncached.file_stem,
                "cached",
                &uncached.image,
                &cached.image,
                0,
            ));
        }
    }
    report(mismatches)
}

#[test]
fn filling_the_atlas_does_not_change_later_frames() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    let scenes = catalog();
    let fillers = [atlas_filler(0), atlas_filler(1), atlas_filler(2)];
    for name in ["sprites", "text_shaping", "kitchen_sink"] {
        let scene = find(&scenes, name);
        let sequence = [scene, &fillers[0], &fillers[1], &fillers[2], scene];
        let images = renderer.render_in_sequence(&sequence, VARIANT)?;
        let (Some(before), Some(after)) = (images.first(), images.last()) else {
            anyhow::bail!("render_in_sequence returned no images for {name}");
        };
        mismatches.extend(compare(name, "after_filling_atlas", before, after, 0));
    }
    report(mismatches)
}

/// `text_hanging_spaces` and `glyph_run_reuse` draw the same content in two ways side by side.
#[test]
fn equivalent_halves_are_identical() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    let scenes = catalog();
    for name in ["text_hanging_spaces", "glyph_run_reuse"] {
        let scene = find(&scenes, name);
        for variant in scene.variants.iter() {
            let half = (HALF_WIDTH.as_f32() * variant.scale.0) as u32;
            for rendered in renderer.render(scene, variant)? {
                let height = rendered.image.height();
                let crop =
                    |x| image::imageops::crop_imm(&rendered.image, x, 0, half, height).to_image();
                let (left, right) = (crop(0), crop(half));
                anyhow::ensure!(
                    left.pixels().any(|pixel| pixel != left.get_pixel(0, 0)),
                    "{} is blank",
                    rendered.file_stem
                );
                mismatches.extend(compare(&rendered.file_stem, "right_half", &left, &right, 0));
            }
        }
    }
    report(mismatches)
}

/// The mirrored window shows the accent bar of `rtl_mirror`'s sidebar reflected, and moves the
/// triangles, which are paths, whole.
#[test]
fn a_mirrored_window_reflects_its_shapes() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let mut mismatches = Vec::new();
    let scenes = catalog();
    let scene = find(&scenes, "rtl_mirror");
    for scale in [ScaleFactor(1.), ScaleFactor(2.)] {
        let variant = Variant {
            scale,
            backdrop: Backdrop::Light,
        };
        let frames = renderer.render(scene, variant)?;
        let [plain, mirrored, hovered] = &frames[..] else {
            anyhow::bail!("rtl_mirror has {} frames", frames.len());
        };
        let (width, height) = plain.image.dimensions();
        // The bar and the padding beside it are 12 px wide, then come 10 px of triangles.
        let device = |value: f32| (value * scale.0) as u32;
        let (bar, triangles) = (device(12.), device(10.));
        let crop = |image: &RgbaImage, x, width| {
            image::imageops::crop_imm(image, x, 0, width, height).to_image()
        };
        mismatches.extend(compare(
            &mirrored.file_stem,
            "reflected_bar",
            &image::imageops::flip_horizontal(&crop(&plain.image, 0, bar)),
            &crop(&mirrored.image, width - bar, bar),
            0,
        ));
        mismatches.extend(compare(
            &mirrored.file_stem,
            "moved_triangles",
            &crop(&plain.image, bar, triangles),
            &crop(&mirrored.image, width - bar - triangles, triangles),
            TRANSLATION_TOLERANCE,
        ));
        anyhow::ensure!(
            plain.image.get_pixel(0, 0) != plain.image.get_pixel(width - 1, 0),
            "the sidebar's bar is on neither side"
        );
        anyhow::ensure!(
            mirrored.image != hovered.image,
            "the pointer hovered nothing at the button's mirrored place"
        );
    }
    report(mismatches)
}

/// The color channels of grayscale text are covered alike; those of subpixel text are not.
#[test]
fn only_subpixel_text_has_colored_edges() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    let scenes = catalog();
    let scene = find(&scenes, "text_antialiasing");
    for scale in [ScaleFactor(1.), ScaleFactor(2.)] {
        let frames = renderer.render(
            scene,
            Variant {
                scale,
                backdrop: Backdrop::Light,
            },
        )?;
        let [grayscale, subpixel] = &frames[..] else {
            anyhow::bail!("text_antialiasing has {} frames", frames.len());
        };
        let fringe = |image: &RgbaImage| {
            let device = |value: f32| (value * scale.0) as u32;
            // The first row's sample: dark text on the white backdrop.
            let [x, y, width, height] = BODY_SAMPLE.map(device);
            let sample = image::imageops::crop_imm(image, x, y, width, height).to_image();
            let coverage = |channel: usize, value: u8| {
                (255. - f32::from(value)) / (255. - f32::from(TEXT_COLOR[channel]))
            };
            sample
                .pixels()
                .map(|pixel| (coverage(0, pixel.0[0]) - coverage(2, pixel.0[2])).abs())
                .fold(0., f32::max)
        };
        let (gray, colored) = (fringe(&grayscale.image), fringe(&subpixel.image));
        anyhow::ensure!(
            gray < 0.05,
            "grayscale text has fringes of {gray} at {scale}"
        );
        anyhow::ensure!(
            colored > 0.2,
            "subpixel text has fringes of only {colored} at {scale}"
        );
    }
    Ok(())
}

#[test]
fn shifted_cache_matches_fresh_pixels_even_at_the_viewport_edge() -> Result<()> {
    use gpui::{AppContext as _, TestAppContext, Window, size};
    use std::{cell::Cell, rc::Rc};

    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let x = Rc::new(Cell::new(px(24.)));
    let window = cx.open_headless_window(size(px(184.), px(144.)), |_, cx| {
        let child = cx.new(|_| ShiftedPaint);
        cx.new(|_| ShiftedHost {
            child,
            x: x.clone(),
        })
    })?;
    let mut mismatches = Vec::new();
    for scale in [1., 1.25, 1.5, 2.] {
        cx.platform()
            .window(window.into())
            .expect("open simulated window")
            .simulate_scale_factor_change(scale);
        x.set(px(24.));
        cx.update_window(window.into(), |_, window, cx| {
            window.set_a11y_inspected(true);
            window.draw(cx);
        })?;

        // The view starts inside the scroll clip, and moves partly outside it.
        x.set(px(80.));
        let shifted = cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx);
            assert_eq!(window.frame_cache_stats().hits, 1, "scale {scale}");
            let actual = window.render_to_image()?.into_rgba();
            window.refresh();
            window.draw(cx);
            assert_eq!(window.frame_cache_stats().misses, 1);
            let fresh = window.render_to_image()?.into_rgba();
            Ok::<_, anyhow::Error>((actual, fresh))
        })??;
        mismatches.extend(compare(
            &format!("shifted_cache_{scale}"),
            "replayed",
            &shifted.1,
            &shifted.0,
            0,
        ));
        // Replaying from the clipped position would lose paint that becomes visible.
        x.set(px(24.));
        cx.update_window(window.into(), |_, window: &mut Window, cx| {
            window.draw(cx);
            assert_eq!(window.frame_cache_stats().misses, 1);
        })?;
    }
    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    report(mismatches)
}

struct ImageTile {
    image: Arc<RenderImage>,
    visible: Rc<Cell<bool>>,
}

impl Render for ImageTile {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        image_tile(self.visible.get().then(|| self.image.clone()))
    }
}

fn image_tile(image: Option<Arc<RenderImage>>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            if let Some(image) = image {
                window
                    .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                    .unwrap();
            }
        },
    )
    .size(px(24.))
}

struct EvictionScene {
    red: Entity<ImageTile>,
    blue: Option<Arc<RenderImage>>,
}

impl Render for EvictionScene {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(gpui::white())
            // Paint the uncached sibling first so it takes the freed texture slot.
            .child(
                div()
                    .absolute()
                    .left(px(24.))
                    .top_0()
                    .child(image_tile(self.blue.clone())),
            )
            .child(
                gpui::AnyView::from(self.red.clone())
                    .cached(StyleRefinement::default().w(px(24.)).h(px(24.))),
            )
    }
}

fn dedicated_image(bgra: [u8; 4]) -> Arc<RenderImage> {
    Arc::new(RenderImage::from_frames([ImageFrame::from_bgra(
        600,
        600,
        bgra.repeat(600 * 600),
        Duration::ZERO,
    )
    .unwrap()]))
}

#[test]
fn cached_image_after_eviction_cannot_sample_reused_texture() -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let red = dedicated_image([0, 0, 255, 255]);
    let window = cx.open_headless_window(size(px(48.), px(24.)), |_, cx| {
        let child = cx.new(|_| ImageTile {
            image: red.clone(),
            visible: Rc::new(Cell::new(true)),
        });
        cx.new(|_| EvictionScene {
            red: child,
            blue: None,
        })
    })?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (submitted, _subscription) = observe_submitted_draw(&mut cx, window)?;
    let request = RequestFrameOptions {
        require_presentation: true,
        ..Default::default()
    };
    cx.run_until_parked_with_frame();
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx);
        assert_eq!(window.frame_cache_stats().hits, 1);
    })?;
    native.simulate_frame_request(request);
    let original_draw = submitted.get().expect("red frame presented");
    let original_tile = window.update(&mut cx, |_, window, _| {
        window.rendered_scene().polychrome_sprites[0].tile
    })?;
    let pixels = cx.capture_screenshot(window.into())?.into_rgba();
    assert_eq!(pixels.get_pixel(12, 12).0, [255, 0, 0, 255]);
    assert_eq!(pixels.get_pixel(36, 12).0, [255, 255, 255, 255]);

    window.update(&mut cx, |root, window, _| {
        window.drop_image(red.clone()).unwrap();
        root.blue = Some(dedicated_image([255, 0, 0, 255]));
    })?;
    cx.update_window(window.into(), |_, window, cx| window.draw(cx))?;
    native.skip_next_present();
    native.simulate_frame_request(request);
    let deferred_draw = window.update(&mut cx, |_, window, _| {
        let blue_tile = window
            .rendered_scene()
            .polychrome_sprites
            .iter()
            .find(|sprite| sprite.bounds.origin.x.0 == 24.)
            .expect("blue sibling painted")
            .tile;
        assert_eq!(blue_tile.texture_id, original_tile.texture_id);
        assert_eq!(blue_tile.bounds, original_tile.bounds);
        window.rendered_frame_id()
    })?;
    assert_ne!(deferred_draw, original_draw);
    assert_eq!(submitted.get(), Some(original_draw));
    native.simulate_frame_request(request);
    assert_eq!(submitted.get(), Some(deferred_draw));
    let pixels = cx.capture_screenshot(window.into())?.into_rgba();
    assert_eq!(pixels.get_pixel(36, 12).0, [0, 0, 255, 255]);
    assert_eq!(
        pixels.get_pixel(12, 12).0,
        [255, 0, 0, 255],
        "cached red image sampled the reused blue tile"
    );
    window.update(&mut cx, |_, window, _| window.remove_window())?;
    Ok(())
}

#[test]
fn dropping_image_from_deferred_scene_rebuilds_before_retry() -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let red = dedicated_image([0, 0, 255, 255]);
    let visible = Rc::new(Cell::new(true));
    let window = cx.open_headless_window(size(px(48.), px(24.)), |_, cx| {
        let child = cx.new(|_| ImageTile {
            image: red.clone(),
            visible: visible.clone(),
        });
        cx.new(|_| EvictionScene {
            red: child,
            blue: None,
        })
    })?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (submitted, _subscription) = observe_submitted_draw(&mut cx, window)?;
    let request = RequestFrameOptions {
        require_presentation: true,
        ..Default::default()
    };
    native.skip_next_present();
    native.simulate_frame_request(request);
    assert!(submitted.get().is_none());
    let deferred_draw = window.update(&mut cx, |_, window, _| {
        assert_eq!(window.rendered_scene().polychrome_sprites.len(), 1);
        window.rendered_frame_id()
    })?;

    window.update(&mut cx, |root, window, _| {
        visible.set(false);
        root.blue = Some(dedicated_image([255, 0, 0, 255]));
        window.drop_image(red.clone()).unwrap();
    })?;
    native.simulate_frame_request(request);
    let retried_draw = submitted.get().expect("retry presented");
    assert_ne!(
        retried_draw, deferred_draw,
        "retry must rebuild after eviction"
    );
    let pixels = cx.capture_screenshot(window.into())?.into_rgba();
    assert_eq!(pixels.get_pixel(12, 12).0, [255, 255, 255, 255]);
    assert_eq!(pixels.get_pixel(36, 12).0, [0, 0, 255, 255]);
    window.update(&mut cx, |_, window, _| window.remove_window())?;
    Ok(())
}

struct ReplacingImage {
    current: Arc<RenderImage>,
    retired: Option<Arc<RenderImage>>,
    drop_first: bool,
    reinsert: Option<Arc<RenderImage>>,
}

impl Render for ReplacingImage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let current = self.current.clone();
        let retired = self.retired.take();
        let drop_first = self.drop_first;
        let reinsert = self.reinsert.take();
        let (retired, sibling_drop) = if reinsert.is_some() {
            (None, retired)
        } else {
            (retired, None)
        };
        div()
            .size_full()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        if drop_first && let Some(retired) = &retired {
                            window.drop_image(retired.clone()).unwrap();
                        }
                        window
                            .paint_image(bounds, bounds, Corners::default(), current, 0, false)
                            .unwrap();
                        if !drop_first && let Some(retired) = retired {
                            window.drop_image(retired).unwrap();
                        }
                    },
                )
                .size(px(24.)),
            )
            .child(
                div().absolute().left(px(24.)).top_0().child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            if let Some(image) = sibling_drop {
                                window.drop_image(image).unwrap();
                            }
                            if let Some(image) = reinsert {
                                window
                                    .paint_image(
                                        bounds,
                                        bounds,
                                        Corners::default(),
                                        image,
                                        0,
                                        false,
                                    )
                                    .unwrap();
                            }
                        },
                    )
                    .size(px(24.)),
                ),
            )
    }
}

fn replacement_window(
    cx: &mut TestAppContext,
    current: Arc<RenderImage>,
    drop_first: bool,
) -> Result<WindowHandle<ReplacingImage>> {
    let window = cx.open_headless_window(size(px(48.), px(24.)), |_, cx| {
        cx.new(|_| ReplacingImage {
            current,
            retired: None,
            drop_first,
            reinsert: None,
        })
    })?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    Ok(window)
}

#[test]
fn eviction_during_paint_submits_all_ten_video_frames() -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let window = replacement_window(&mut cx, dedicated_image([0, 0, 255, 255]), true)?;
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (submitted, _subscription) = observe_submitted_draw(&mut cx, window)?;
    let request = RequestFrameOptions {
        require_presentation: true,
        ..Default::default()
    };
    native.simulate_frame_request(request);
    let mut previous_draw = submitted.get().expect("initial video frame presented");
    let mut accepted = 0;
    for _ in 0..10 {
        window.update(&mut cx, |root, _, cx| {
            root.retired = Some(std::mem::replace(
                &mut root.current,
                dedicated_image([255, 0, 0, 255]),
            ));
            cx.notify();
        })?;
        native.simulate_frame_request(request);
        let draw = window.update(&mut cx, |_, window, _| window.rendered_frame_id())?;
        assert_ne!(draw, previous_draw);
        accepted += usize::from(submitted.get() == Some(draw));
        previous_draw = draw;
    }
    assert_eq!(
        accepted, 10,
        "all ten video frames must submit on the first request"
    );
    window.update(&mut cx, |_, window, _| window.remove_window())?;
    Ok(())
}

#[test]
fn eviction_during_paint_keeps_alternating_canvas_pixels() -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let red = dedicated_image([0, 0, 255, 255]);
    let blue = dedicated_image([255, 0, 0, 255]);
    let window = replacement_window(&mut cx, red.clone(), false)?;
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (submitted, _subscription) = observe_submitted_draw(&mut cx, window)?;
    let request = RequestFrameOptions {
        require_presentation: true,
        ..Default::default()
    };
    native.simulate_frame_request(request);
    let mut previous_draw = submitted.get().expect("initial canvas presented");
    for (image, expected) in [(blue, [0, 0, 255, 255]), (red, [255, 0, 0, 255])] {
        window.update(&mut cx, |root, _, _| {
            root.retired = Some(std::mem::replace(&mut root.current, image));
        })?;
        let (draw, pixels) = cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx);
            (window.rendered_frame_id(), window.render_to_image())
        })?;
        native.simulate_frame_request(request);
        let pixels = pixels
            .expect("readback must accept the first replacement draw")
            .into_rgba();
        assert_eq!(pixels.get_pixel(12, 12).0, expected);
        assert_ne!(draw, previous_draw);
        assert_eq!(submitted.get(), Some(draw));
        native.simulate_frame_request(request);
        assert_eq!(
            submitted.get(),
            Some(draw),
            "retiring the old canvas image must leave no dirty demand"
        );
        previous_draw = draw;
    }
    window.update(&mut cx, |_, window, _| window.remove_window())?;
    Ok(())
}

#[test]
fn eviction_during_paint_rejects_a_reinserted_tile_and_recovers() -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let green = dedicated_image([0, 255, 0, 255]);
    let red = dedicated_image([0, 0, 255, 255]);
    let mut blue = dedicated_image([255, 0, 0, 255]);
    Arc::get_mut(&mut blue).unwrap().id = red.id;
    let window = replacement_window(&mut cx, green.clone(), false)?;
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (submitted, _subscription) = observe_submitted_draw(&mut cx, window)?;
    let request = RequestFrameOptions {
        require_presentation: true,
        ..Default::default()
    };
    native.simulate_frame_request(request);
    let original_draw = submitted.get().expect("green frame presented");

    window.update(&mut cx, |root, _, _| {
        root.current = red.clone();
        root.retired = Some(red);
        root.reinsert = Some(blue.clone());
    })?;
    let stale_draw = cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx);
        let sprites = &window.rendered_scene().polychrome_sprites;
        assert_eq!(sprites.len(), 2);
        assert_eq!(sprites[0].tile.texture_id, sprites[1].tile.texture_id);
        assert_eq!(sprites[0].tile.bounds, sprites[1].tile.bounds);
        window.rendered_frame_id()
    })?;
    assert_ne!(stale_draw, original_draw);
    assert_eq!(submitted.get(), Some(original_draw));
    assert_eq!(
        window
            .update(&mut cx, |_, window, _| window.render_to_image())?
            .expect_err("stale tile must require a redraw")
            .to_string(),
        "redraw required after image eviction"
    );

    // The scheduled rebuild uses the new tile and retires the last presented image.
    window.update(&mut cx, |root, _, _| {
        root.current = blue;
        root.retired = Some(green);
    })?;
    native.simulate_frame_request(request);
    let repaired_draw = window.update(&mut cx, |_, window, _| window.rendered_frame_id())?;
    assert_ne!(repaired_draw, stale_draw);
    assert_eq!(
        submitted.get(),
        Some(repaired_draw),
        "rebuild must submit while retiring the last presented image"
    );
    let pixels = cx.capture_screenshot(window.into())?.into_rgba();
    assert_eq!(pixels.get_pixel(12, 12).0, [0, 0, 255, 255]);
    window.update(&mut cx, |_, window, _| window.remove_window())?;
    Ok(())
}

#[test]
fn offscreen_eviction_retains_cached_views() -> Result<()> {
    check_offscreen_eviction(false)
}

#[test]
fn offscreen_eviction_keeps_a_deferred_scene() -> Result<()> {
    check_offscreen_eviction(true)
}

fn check_offscreen_eviction(defer: bool) -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(gpui_visual_tests::text_system()?)
        .with_renderer_factory(gpui_platform::current_headless_renderer)
        .build();
    let red = dedicated_image([0, 0, 255, 255]);
    let blue = dedicated_image([255, 0, 0, 255]);
    let window = cx.open_headless_window(size(px(48.), px(24.)), |_, cx| {
        let child = cx.new(|_| ImageTile {
            image: red,
            visible: Rc::new(Cell::new(true)),
        });
        cx.new(|_| EvictionScene {
            red: child,
            blue: Some(blue.clone()),
        })
    })?;
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .simulate_scale_factor_change(1.);
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (submitted, _subscription) = observe_submitted_draw(&mut cx, window)?;
    let request = RequestFrameOptions {
        require_presentation: true,
        ..Default::default()
    };
    native.simulate_frame_request(request);
    let original_draw = submitted.get().expect("red and blue frame presented");
    window.update(&mut cx, |root, _, _| root.blue = None)?;
    let red_draw = cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx);
        assert_eq!(window.frame_cache_stats().hits, 1);
        window.rendered_frame_id()
    })?;
    if defer {
        native.skip_next_present();
    }
    native.simulate_frame_request(request);
    assert_eq!(
        submitted.get(),
        Some(if defer { original_draw } else { red_draw })
    );

    window.update(&mut cx, |_, window, _| window.drop_image(blue))??;
    if defer {
        native.simulate_frame_request(request);
        assert_eq!(
            submitted.get(),
            Some(red_draw),
            "off-screen drop must preserve the pending draw"
        );
    }
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx);
        assert_eq!(
            window.frame_cache_stats().hits,
            1,
            "off-screen drop must preserve cached paint"
        );
        window.remove_window();
    })?;
    Ok(())
}

fn observe_submitted_draw<V: Render>(
    cx: &mut TestAppContext,
    window: WindowHandle<V>,
) -> Result<(Rc<Cell<Option<u64>>>, gpui::Subscription)> {
    cx.platform()
        .window(window.into())
        .expect("open simulated window")
        .enable_frame_feedback();
    let submitted = Rc::new(Cell::new(None));
    let subscription = window.update(cx, |_, window, cx| {
        let submitted = submitted.clone();
        window
            .observe_frame_feedback(cx, move |event, _, _| {
                if let FrameFeedbackEvent::Submitted { draw_id, .. } = event {
                    submitted.set(Some(draw_id));
                }
            })
            .expect("frame feedback enabled")
    })?;
    Ok((submitted, subscription))
}

struct ShiftedHost {
    child: gpui::Entity<ShiftedPaint>,
    x: std::rc::Rc<std::cell::Cell<gpui::Pixels>>,
}

impl gpui::Render for ShiftedHost {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{
            InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
            Styled as _, div, rgb,
        };

        let style = div()
            .absolute()
            .left(self.x.get())
            .top(px(24.))
            .w(px(64.))
            .h(px(70.))
            .style()
            .clone();
        div().size_full().bg(rgb(0x283238)).child(
            div()
                .id("scroll-clip")
                .relative()
                .w(px(128.))
                .h(px(128.))
                .overflow_scroll()
                .child(
                    div()
                        .absolute()
                        .left(px(30.))
                        .w(px(52.))
                        .h_full()
                        .bg(rgb(0x573612)),
                )
                .child(self.child.clone().cached(style)),
        )
    }
}

struct ShiftedPaint;

impl gpui::Render for ShiftedPaint {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement as _, Styled as _, div, hsla, rgb};

        div()
            .relative()
            .size_full()
            .text_size(px(13.))
            .font_family("IBM Plex Sans")
            .bg(hsla(0.58, 0.4, 0.35, 0.6))
            .text_color(rgb(0xe4edf9))
            .border_1()
            .border_color(rgb(0x8594a3))
            .rounded_md()
            .shadow_md()
            .backdrop_blur(px(4.))
            .child(div().pl(px(4.)).pt(px(1.)).child("Shifted text"))
            .child(ShiftedPrimitives)
    }
}

struct ShiftedPrimitives;

impl gpui::Element for ShiftedPrimitives {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn is_translation_safe(&self) -> bool {
        true
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        let full = gpui::relative(1.);
        let style = gpui::Style {
            position: gpui::Position::Absolute,
            size: gpui::size(full.into(), full.into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut gpui::Window,
        _: &mut gpui::App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut gpui::Window,
        _: &mut gpui::App,
    ) {
        use gpui::{Bounds, Corners, PathBuilder, RenderImage, UnderlineStyle, rgb, size};

        let image = std::sync::Arc::new(
            RenderImage::from_bgra(4, 4, [220, 115, 20, 255].repeat(16)).unwrap(),
        );
        window.paint_underline(
            bounds.origin + point(px(6.), px(18.)),
            px(45.),
            &UnderlineStyle {
                thickness: px(1.),
                color: Some(rgb(0xcedbfa).into()),
                wavy: false,
            },
        );
        let mut path = PathBuilder::fill();
        path.move_to(bounds.origin + point(px(8.), px(53.)));
        path.line_to(bounds.origin + point(px(38.), px(41.)));
        path.line_to(bounds.origin + point(px(52.), px(59.)));
        path.close();
        window.paint_path(path.build().unwrap(), rgb(0x8dea44));
        let image_bounds = Bounds::new(
            bounds.origin + point(px(35.), px(23.)),
            size(px(20.), px(17.)),
        );
        window
            .paint_image(
                image_bounds,
                image_bounds,
                Corners::default(),
                image,
                0,
                false,
            )
            .unwrap();
    }
}

fn find<'a>(scenes: &'a [SceneSpec], name: &str) -> &'a SceneSpec {
    scenes
        .iter()
        .find(|scene| scene.name.as_ref() == name)
        .unwrap_or_else(|| panic!("the catalog has no scene named {name}"))
}

/// How two images that should be identical differ.
struct Mismatch {
    name: String,
    differing_pixels: u64,
    max_channel_difference: u8,
    saved_to: PathBuf,
}

/// Compares `expected` with `actual`, allowing each channel to differ by `tolerance`, and on a
/// larger difference saves both and a difference image.
fn compare(
    name: &str,
    actual_label: &str,
    expected: &RgbaImage,
    actual: &RgbaImage,
    tolerance: u8,
) -> Option<Mismatch> {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("visual_invariants");
    let saved_to = directory.join(format!("{name}.{actual_label}"));
    if expected.dimensions() != actual.dimensions() {
        save(&saved_to, expected, actual, None);
        return Some(Mismatch {
            name: format!(
                "{name} ({actual_label}): size {:?} instead of {:?}",
                actual.dimensions(),
                expected.dimensions()
            ),
            differing_pixels: u64::MAX,
            max_channel_difference: u8::MAX,
            saved_to,
        });
    }
    if expected
        .as_raw()
        .iter()
        .zip(actual.as_raw())
        .all(|(&a, &b)| a.abs_diff(b) <= tolerance)
    {
        return None;
    }
    let difference = match compare_images(expected, actual, ChannelTolerance(tolerance)) {
        Comparison::DifferentSizes { .. } => unreachable!("the sizes were compared above"),
        Comparison::SameSize(difference) => difference,
    };
    let PixelDifference {
        differing_pixels,
        total_pixels: _,
        max_channel_difference,
        image: difference,
    } = difference;
    debug_assert_ne!(differing_pixels, 0);
    save(&saved_to, expected, actual, Some(&difference));
    Some(Mismatch {
        name: format!("{name} ({actual_label})"),
        differing_pixels,
        max_channel_difference,
        saved_to,
    })
}

fn save(
    stem: &std::path::Path,
    expected: &RgbaImage,
    actual: &RgbaImage,
    difference: Option<&RgbaImage>,
) {
    if let Some(directory) = stem.parent() {
        std::fs::create_dir_all(directory).ok();
    }
    let path = |suffix: &str| {
        let mut path = stem.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    };
    expected.save(path(".expected.png")).ok();
    actual.save(path(".actual.png")).ok();
    if let Some(difference) = difference {
        difference.save(path(".difference.png")).ok();
    }
}

fn report(mismatches: Vec<Mismatch>) -> Result<()> {
    if mismatches.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> = mismatches
        .iter()
        .map(
            |Mismatch {
                 name,
                 differing_pixels,
                 max_channel_difference,
                 saved_to,
             }| {
                format!(
                    "{name}: {differing_pixels} pixels differ, by up to {max_channel_difference}; \
                     see {}.*.png",
                    saved_to.display()
                )
            },
        )
        .collect();
    anyhow::bail!("{} images differ:\n{}", mismatches.len(), lines.join("\n"))
}
