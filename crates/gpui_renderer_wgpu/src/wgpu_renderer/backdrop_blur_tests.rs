//! Backdrop blurs on a real driver: what they show, what they leave alone, and what they hold.

use super::backdrop_blur::{ENTRY_POINTS, SHADER};
use super::tests::{assert_pixel, device_size, renderer_with_own_pipelines, solid_quad};
use super::*;
use crate::test_allocator::{Allocated, allocated_by};
use gpui::{
    BackdropBlur, ContentMask, Corners, Hsla, PlatformHeadlessRenderer as _, Quad, black, hsla,
    white,
};

const SIZE: (i32, i32) = (160, 120);

fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    solid_quad(x, y, width, height, white()).bounds
}

fn blur(x: f32, y: f32, width: f32, height: f32, radius: f32) -> BackdropBlur {
    BackdropBlur {
        order: 0,
        radius: ScaledPixels(radius),
        bounds: bounds(x, y, width, height),
        corner_radii: Corners::default(),
        content_mask: ContentMask {
            bounds: bounds(0., 0., SIZE.0 as f32, SIZE.1 as f32),
        },
        opacity: 1.,
        pad: 0,
    }
}

/// A checkerboard of black and white squares that fills the window.
fn checkers(square: usize) -> Scene {
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(0., 0., SIZE.0 as f32, SIZE.1 as f32, black()));
    for y in (0..SIZE.1 as usize).step_by(square) {
        let shift = (y / square % 2) * square;
        for x in (shift..SIZE.0 as usize).step_by(2 * square) {
            let side = square as f32;
            scene.insert_primitive(solid_quad(x as f32, y as f32, side, side, white()));
        }
    }
    scene
}

/// What `paint` adds to a checkerboard of squares of 4 pixels.
fn over_checkers(
    renderer: &mut WgpuHeadlessRenderer,
    paint: impl FnOnce(&mut Scene),
) -> anyhow::Result<image::RgbaImage> {
    let mut scene = checkers(4);
    paint(&mut scene);
    draw(renderer, scene)
}

fn draw(renderer: &mut WgpuHeadlessRenderer, mut scene: Scene) -> anyhow::Result<image::RgbaImage> {
    scene.finish();
    renderer.render_rgba(&scene, device_size(SIZE.0, SIZE.1))
}

/// The pixels that differ between two images.
fn differences<'a>(
    left: &'a image::RgbaImage,
    right: &'a image::RgbaImage,
) -> impl Iterator<Item = (u32, u32)> + 'a {
    assert_eq!(left.dimensions(), right.dimensions());
    left.enumerate_pixels()
        .filter(|(x, y, pixel)| right.get_pixel(*x, *y) != *pixel)
        .map(|(x, y, _)| (x, y))
}

fn held_textures(renderer: &WgpuHeadlessRenderer) -> Vec<(u32, u32)> {
    let blurs = &renderer.core.backdrop_blurs;
    blurs
        .as_ref()
        .map_or_else(Vec::new, BackdropBlurs::texture_sizes)
}

fn built_pipelines(renderer: &WgpuHeadlessRenderer) -> usize {
    let resources = &renderer.core.resources;
    resources.shared_pipelines.built_backdrop_blurs()
}

#[test]
fn the_shader_is_valid_and_has_the_entry_points_of_its_spirv() {
    let module = naga::front::wgsl::parse_str(SHADER).expect("shader should parse");
    let flags = naga::valid::ValidationFlags::all();
    naga::valid::Validator::new(flags, naga::valid::Capabilities::empty())
        .validate(&module)
        .expect("shader should validate");
    let names = module.entry_points.iter().map(|entry| entry.name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ENTRY_POINTS);
}

#[test]
fn a_blur_smooths_what_is_behind_it_and_nothing_else() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    println!("{:?}", renderer.core.adapter_info.backend);
    let sharp = over_checkers(&mut renderer, |_| {})?;
    let blurred = over_checkers(&mut renderer, |scene| {
        scene.insert_primitive(blur(40., 30., 80., 60., 8.));
    })?;
    for (x, y, pixel) in blurred.enumerate_pixels() {
        if (40..120).contains(&x) && (30..90).contains(&y) {
            let [red, green, blue, alpha] = pixel.0;
            assert!(red.abs_diff(127) <= 12, "({x}, {y}) is {pixel:?}");
            assert_eq!((red, green, alpha), (green, blue, 255));
        } else {
            assert_eq!(pixel, sharp.get_pixel(x, y), "({x}, {y}) is outside");
        }
    }
    Ok(())
}

/// The share of a normal distribution below `x`, from a numerical integral.
fn normal_share_below(x: f32) -> f32 {
    let steps = 500;
    let width = (x + 8.).max(0.) / steps as f32;
    let density = |x: f32| (-x * x / 2.).exp() / std::f32::consts::TAU.sqrt();
    (0..steps)
        .map(|step| density(-8. + (step as f32 + 0.5) * width) * width)
        .sum()
}

#[test]
fn the_radius_is_the_standard_deviation_of_a_gaussian() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let (mut largest, mut largest_at) = (0_f32, 0.);
    for radius in (15..=240).map(|tenths| tenths as f32 / 10.) {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 160., 120., black()));
        scene.insert_primitive(solid_quad(80., 0., 80., 120., white()));
        scene.insert_primitive(blur(0., 0., 160., 120., radius));
        let image = draw(&mut renderer, scene)?;
        let mut worst = 0_f32;
        // The edge of the window is repeated, which a wide blur shows. Stay away from there.
        for x in 40..120 {
            let expected = normal_share_below((x as f32 + 0.5 - 80.) / radius);
            let actual = f32::from(image.get_pixel(x, 60).0[0]) / 255.;
            worst = worst.max((actual - expected).abs());
        }
        if [1.5, 2., 3., 5., 8., 12., 16., 24.].contains(&radius) {
            println!("radius {radius}: off by at most {worst}");
        }
        if worst > largest {
            (largest, largest_at) = (worst, radius);
        }
    }
    println!("radius 1.5 to 24 in steps of 0.1: off by at most {largest}, at {largest_at}");
    assert!(largest < 0.034, "radius {largest_at} is off by {largest}");
    Ok(())
}

/// Counts the render passes of a frame.
#[derive(Default)]
struct PassCounter {
    began: usize,
    ending: usize,
}

impl FrameQueries for PassCounter {
    fn timestamp_writes(&mut self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        None
    }

    fn pass_began(&mut self, _: &mut wgpu::RenderPass<'_>) {
        self.began += 1;
    }

    fn pass_ending(&mut self, _: &mut wgpu::RenderPass<'_>) {
        self.ending += 1;
    }
}

#[test]
fn a_blur_adds_two_passes_for_each_level_and_the_frame_one_copy() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for (radii, expected) in [
        (&[][..], 1),
        (&[8.], 1 + 1 + 2 * 3),
        (&[256.], 1 + 1 + 2 * 8),
        (&[256., 256.], 1 + 1 + 2 * 2 * 8),
    ] {
        let mut scene = checkers(4);
        for radius in radii {
            scene.insert_primitive(blur(40., 30., 80., 60., *radius));
        }
        scene.finish();
        let size = device_size(SIZE.0, SIZE.1);
        let target = renderer.core.create_render_target(size);
        let mut passes = PassCounter::default();
        let clear_color = wgpu::Color::BLACK;
        let queries = Some(&mut passes as &mut (dyn FrameQueries + 'static));
        renderer
            .core
            .render_frame(&scene, &target.view, size, clear_color, queries)?;
        println!("blurs with radii {radii:?}: {} passes", passes.began);
        assert_eq!((passes.began, passes.ending), (expected, expected));
    }
    Ok(())
}

#[test]
fn a_blur_keeps_within_its_rounded_corners_and_mask() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let sharp = over_checkers(&mut renderer, |_| {})?;
    let rounded = BackdropBlur {
        corner_radii: Corners {
            top_left: ScaledPixels(20.),
            top_right: ScaledPixels(4.),
            bottom_right: ScaledPixels(30.),
            bottom_left: ScaledPixels(0.),
        },
        // It ends left of the middle of a pixel, which is then outside.
        content_mask: ContentMask {
            bounds: bounds(0., 0., 105.4, 120.),
        },
        ..blur(40., 30., 80., 60., 6.)
    };
    let blurred = over_checkers(&mut renderer, |scene| scene.insert_primitive(rounded))?;
    // The same shape filled with a color tells which pixels belong to it.
    let mut scene = Scene::default();
    scene.insert_primitive(Quad {
        corner_radii: rounded.corner_radii,
        content_mask: rounded.content_mask,
        ..solid_quad(40., 30., 80., 60., white())
    });
    let shape = draw(&mut renderer, scene)?;
    let mut inside = 0;
    for (x, y, coverage) in shape.enumerate_pixels() {
        let (blurred, sharp) = (blurred.get_pixel(x, y), sharp.get_pixel(x, y));
        match coverage.0[0] {
            0 => assert_eq!(blurred, sharp, "({x}, {y}) is outside"),
            255 => {
                inside += 1;
                let red = blurred.0[0];
                assert!(red.abs_diff(127) <= 25, "({x}, {y}) is {blurred:?}");
            }
            share => {
                // An edge pixel is a mix of both.
                let share = f32::from(share) / 255.;
                let mixed = f32::from(sharp.0[0]) * (1. - share) + 127. * share;
                let off = (f32::from(blurred.0[0]) - mixed).abs();
                assert!(off <= 25., "({x}, {y}) is off by {off}");
            }
        }
    }
    assert!((3000..65 * 60).contains(&inside), "{inside}");
    Ok(())
}

#[test]
fn what_is_painted_after_a_blur_stays_sharp_and_out_of_it() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let panel = blur(40., 30., 80., 60., 6.);
    let label = |x: f32, y: f32| solid_quad(x, y, 7., 5., gpui::red());
    let plain = over_checkers(&mut renderer, |scene| scene.insert_primitive(panel))?;
    for in_layer in [false, true] {
        let labeled = over_checkers(&mut renderer, |scene| {
            if in_layer {
                scene.push_layer();
            }
            scene.insert_primitive(panel);
            scene.insert_primitive(label(70., 50.));
            // This is beside the panel, where the panel reads.
            scene.insert_primitive(label(122., 50.));
            if in_layer {
                scene.pop_layer();
            }
        })?;
        let changed = differences(&plain, &labeled).collect::<Vec<_>>();
        assert_eq!(changed.len(), 2 * 7 * 5, "in a layer: {in_layer}");
        for (x, y) in changed {
            assert_pixel(&labeled, x, y, [255, 0, 0, 255]);
        }
    }
    Ok(())
}

#[test]
fn a_blur_over_a_blur_shows_it() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let below = blur(20., 20., 60., 60., 3.);
    let tint = solid_quad(20., 20., 60., 60., hsla(0., 1., 0.5, 0.5));
    let above = blur(60., 20., 60., 60., 3.);
    let one = over_checkers(&mut renderer, |scene| {
        scene.insert_primitive(below);
        scene.insert_primitive(tint);
    })?;
    let both = over_checkers(&mut renderer, |scene| {
        scene.insert_primitive(below);
        scene.insert_primitive(tint);
        scene.insert_primitive(above);
    })?;
    assert!(differences(&one, &both).all(|(x, y)| (60..120).contains(&x) && (20..80).contains(&y)));
    // The edge of the tint at 80 is now soft.
    let redness = |x: u32| {
        let [red, green, ..] = both.get_pixel(x, 50).0;
        i32::from(red) - i32::from(green)
    };
    assert!(redness(70) > redness(80) && redness(80) > redness(90));
    assert!((30..100).contains(&redness(80)), "{}", redness(80));
    Ok(())
}

#[test]
fn a_blur_shows_what_is_just_outside_of_it() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for radius in [2., 6.5, 9.] {
        let mut draw_blur = |panel| {
            over_checkers(&mut renderer, |scene| {
                // Half of the window is white, so what a blur reads past its edge matters.
                scene.insert_primitive(solid_quad(80., 0., 80., 120., white()));
                scene.insert_primitive(panel);
            })
        };
        // The same content is seen through a small blur and through one that covers everything.
        let small = draw_blur(blur(70., 50., 10., 11., radius))?;
        let large = draw_blur(blur(0., 0., 160., 120., radius))?;
        for (x, y) in (50..61).flat_map(|y| (70..80).map(move |x| (x, y))) {
            let (small, large) = (small.get_pixel(x, y).0[0], large.get_pixel(x, y).0[0]);
            assert!(
                small.abs_diff(large) <= 1,
                "({x}, {y}), radius {radius}: {small} {large}"
            );
        }
        assert!(large.get_pixel(79, 55).0[0] > 150, "white shows through");
    }
    Ok(())
}

#[test]
fn nothing_past_the_reach_of_a_blur_changes_it() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for radius in [0.5, 2., 4., 6.5, 9.] {
        let panel = blur(70., 50., 13., 11., radius);
        let reach = panel.kernel().reach();
        let plain = over_checkers(&mut renderer, |scene| scene.insert_primitive(panel))?;
        // Frames the area that the blur reads, in a color that would show.
        let framed = over_checkers(&mut renderer, |scene| {
            let (left, top) = (70. - reach, 50. - reach);
            let (right, bottom) = (83. + reach, 61. + reach);
            for side in [
                solid_quad(0., 0., left, 120., gpui::red()),
                solid_quad(right, 0., 160. - right, 120., gpui::red()),
                solid_quad(0., 0., 160., top, gpui::red()),
                solid_quad(0., bottom, 160., 120. - bottom, gpui::red()),
            ] {
                scene.insert_primitive(side);
            }
            scene.insert_primitive(panel);
        })?;
        let changed = differences(&plain, &framed)
            .filter(|(x, y)| (70..83).contains(x) && (50..61).contains(y))
            .count();
        assert_eq!(changed, 0, "radius {radius} with a reach of {reach}");
        assert!(differences(&plain, &framed).count() > 0, "the frame shows");
    }
    Ok(())
}

#[test]
fn a_blur_looks_the_same_whatever_else_is_blurred() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let panel = blur(10., 10., 33., 27., 5.);
    let alone = over_checkers(&mut renderer, |scene| scene.insert_primitive(panel))?;
    let small = held_textures(&renderer);
    let crowded = over_checkers(&mut renderer, |scene| {
        scene.insert_primitive(panel);
        scene.insert_primitive(blur(75., 65., 80., 50., 12.));
    })?;
    let large = held_textures(&renderer);
    assert!(
        large.len() > small.len() || large[1] != small[1],
        "{large:?}"
    );
    assert!(differences(&alone, &crowded).all(|(x, y)| x >= 75 && y >= 65));
    // The larger textures are still there for the next frame.
    let again = over_checkers(&mut renderer, |scene| scene.insert_primitive(panel))?;
    assert_eq!(held_textures(&renderer), large);
    assert_eq!(differences(&alone, &again).count(), 0);
    Ok(())
}

#[test]
fn an_even_color_stays_the_same_up_to_the_edge_of_the_window() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    for radius in [1., 4., 20., 256.] {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 160., 120., hsla(0.58, 0.5, 0.4, 1.)));
        let plain = draw(&mut renderer, scene)?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 160., 120., hsla(0.58, 0.5, 0.4, 1.)));
        scene.insert_primitive(blur(-20., -10., 300., 300., radius));
        let blurred = draw(&mut renderer, scene)?;
        for (x, y, pixel) in blurred.enumerate_pixels() {
            assert_pixel(&plain, x, y, pixel.0);
        }
    }
    Ok(())
}

#[test]
fn opacity_mixes_the_blur_into_what_is_behind_it() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let sharp = over_checkers(&mut renderer, |_| {})?;
    let mut with_opacity = |opacity: f32| {
        over_checkers(&mut renderer, |scene| {
            scene.insert_primitive(BackdropBlur {
                opacity,
                ..blur(40., 30., 80., 60., 8.)
            });
        })
    };
    let (full, half) = (with_opacity(1.)?, with_opacity(0.5)?);
    for (x, y, pixel) in half.enumerate_pixels() {
        let mean = |channel: usize| {
            let (sharp, full) = (sharp.get_pixel(x, y).0, full.get_pixel(x, y).0);
            ((u16::from(sharp[channel]) + u16::from(full[channel])) / 2) as u8
        };
        assert_pixel(&half, x, y, [mean(0), mean(1), mean(2), 255]);
        assert_eq!(pixel.0[3], 255);
    }
    Ok(())
}

/// Draws into a target that starts out transparent, as a window does.
fn draw_translucent(
    renderer: &mut WgpuHeadlessRenderer,
    mut scene: Scene,
) -> anyhow::Result<image::RgbaImage> {
    scene.finish();
    let size = device_size(SIZE.0, SIZE.1);
    let core = &mut renderer.core;
    let target = core.create_render_target(size);
    let clear_color = wgpu::Color::TRANSPARENT;
    core.render_frame(&scene, &target.view, size, clear_color, None)?;
    core.read_render_target(&target, false)
        .map(super::test_rgba)
}

#[test]
fn a_translucent_window_is_blurred_with_its_alpha() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let half: Hsla = hsla(0., 0., 1., 0.5);
    let scene = |blurred: bool| {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(80., 0., 80., 120., half));
        if blurred {
            scene.insert_primitive(blur(40., 30., 80., 60., 6.));
        }
        scene
    };
    let sharp = draw_translucent(&mut renderer, scene(false))?;
    let blurred = draw_translucent(&mut renderer, scene(true))?;
    assert_pixel(&sharp, 79, 60, [0, 0, 0, 0]);
    assert_pixel(&sharp, 80, 60, [128, 128, 128, 128]);
    // Far from the edge nothing changes, and in between colors stay premultiplied.
    assert_pixel(&blurred, 45, 60, [0, 0, 0, 0]);
    assert_pixel(&blurred, 115, 60, [128, 128, 128, 128]);
    assert_pixel(&blurred, 79, 60, [61, 61, 61, 61]);
    assert_pixel(&blurred, 80, 60, [67, 67, 67, 67]);
    assert_eq!(blurred.get_pixel(80, 20), sharp.get_pixel(80, 20));
    Ok(())
}

#[test]
fn only_a_frame_with_a_visible_blur_creates_anything_for_it() -> anyhow::Result<()> {
    let mut renderer = renderer_with_own_pipelines()?;
    let sharp = over_checkers(&mut renderer, |_| {})?;
    let hidden = over_checkers(&mut renderer, |scene| {
        let panel = blur(40., 30., 80., 60., 8.);
        scene.insert_primitive(BackdropBlur {
            opacity: 0.,
            ..panel
        });
        scene.insert_primitive(BackdropBlur {
            bounds: bounds(400., 30., 80., 60.),
            content_mask: ContentMask {
                bounds: bounds(0., 0., 1000., 1000.),
            },
            ..panel
        });
        assert_eq!(scene.len(), checkers(4).len() + 2, "both are in the scene");
    })?;
    assert_eq!(differences(&sharp, &hidden).count(), 0);
    assert_eq!(held_textures(&renderer), []);
    assert_eq!(built_pipelines(&renderer), 0);

    let mut scene = checkers(4);
    scene.finish();
    let size = device_size(SIZE.0, SIZE.1);
    let allocated = allocated_by(|| {
        for _ in 0..50 {
            let blurs = renderer.core.prepare_backdrop_blurs(&scene, size);
            assert!(blurs.is_none());
        }
    });
    assert_eq!(allocated, Allocated::default());

    over_checkers(&mut renderer, |scene| {
        scene.insert_primitive(blur(40., 30., 80., 60., 8.));
    })?;
    let held = held_textures(&renderer);
    assert_eq!(held[0], (160, 120), "the frame");
    assert_eq!(held.len(), 1 + 3, "{held:?}");
    assert_eq!(built_pipelines(&renderer), 1);

    // The next frame without one lets go of the textures.
    let sharp_again = over_checkers(&mut renderer, |_| {})?;
    assert_eq!(held_textures(&renderer), []);
    assert_eq!(differences(&sharp, &sharp_again).count(), 0);
    Ok(())
}

#[test]
fn a_trim_lets_go_of_the_textures_and_the_next_frame_looks_the_same() -> anyhow::Result<()> {
    let mut renderer = renderer_with_own_pipelines()?;
    let panel = |scene: &mut Scene| scene.insert_primitive(blur(40., 30., 80., 60., 8.));
    let first = over_checkers(&mut renderer, panel)?;
    for level in [TrimLevel::Idle, TrimLevel::Full] {
        assert!(!held_textures(&renderer).is_empty());
        renderer.trim_memory(level);
        assert_eq!(held_textures(&renderer), [], "{level:?}");
        let again = over_checkers(&mut renderer, panel)?;
        assert_eq!(differences(&first, &again).count(), 0, "{level:?}");
    }
    assert_eq!(built_pipelines(&renderer), 1, "they are kept");
    Ok(())
}

#[test]
fn a_new_window_size_gets_a_frame_of_that_size() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let mut scene = checkers(4);
    scene.insert_primitive(blur(40., 30., 80., 60., 8.));
    scene.finish();
    for (width, height) in [(160, 120), (100, 90), (301, 77)] {
        renderer.render_scene(&scene, device_size(width, height))?;
        let frame = held_textures(&renderer)[0];
        assert_eq!(frame, (width as u32, height as u32));
    }
    Ok(())
}

#[test]
fn many_blurs_in_a_frame_each_get_their_own_parameters() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let panels = (0..12).map(|index| {
        let (column, row) = ((index % 4) as f32, (index / 4) as f32);
        blur(
            column * 40. + 6.,
            row * 40. + 6.,
            28.,
            28.,
            1. + index as f32,
        )
    });
    let sharp = over_checkers(&mut renderer, |_| {})?;
    let blurred = over_checkers(&mut renderer, |scene| {
        panels
            .clone()
            .for_each(|panel| scene.insert_primitive(panel));
    })?;
    for (index, panel) in panels.enumerate() {
        let (x, y) = (
            panel.bounds.origin.x.0 as u32,
            panel.bounds.origin.y.0 as u32,
        );
        // Sharp squares are 0 or 255. The wider the blur, the closer all pixels are to the middle.
        let spread = (x + 4..x + 24)
            .map(|x| blurred.get_pixel(x, y + 14).0[0].abs_diff(127))
            .max();
        let limit = [115, 80, 40, 30][index.min(3)];
        assert!(spread <= Some(limit), "blur {index} is off by {spread:?}");
    }
    let shown = differences(&sharp, &blurred);
    assert!(
        shown
            .into_iter()
            .all(|(x, y)| (6..34).contains(&(x % 40)) && (6..34).contains(&(y % 40)))
    );
    Ok(())
}

#[test]
fn a_blur_looks_the_same_with_the_depth_prepass() -> anyhow::Result<()> {
    let mut renderer = renderer_with_own_pipelines()?;
    let paint = |scene: &mut Scene| {
        scene.insert_primitive(blur(40., 30., 80., 60., 8.));
        scene.insert_primitive(solid_quad(60., 40., 20., 20., gpui::red()));
    };
    let expected = over_checkers(&mut renderer, paint)?;
    renderer.core.force_depth_prepass(true);
    let actual = over_checkers(&mut renderer, paint)?;
    assert_eq!(differences(&expected, &actual).count(), 0);
    assert!(renderer.core.depth_prepass, "the next frame has it again");
    assert!(renderer.core.resources.pipelines.opaque_quads.is_some());
    Ok(())
}
