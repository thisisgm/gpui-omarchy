//! Properties of the scene catalog's rendering that hold without a reference image: rendering is
//! repeatable, translating a scene translates its pixels, cached views paint like uncached ones,
//! filling the sprite atlas doesn't change what is drawn after it, a mirrored window reflects its
//! shapes, and content painted in two equivalent ways gives the same pixels.
//!
//! On a mismatch, the two images and a difference image are written to the test's temporary
//! directory, which the failure message names.

use std::path::PathBuf;

use anyhow::Result;
use gpui::{point, px};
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
