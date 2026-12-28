//! What a window reports about the frame it drew last, over the whole scene catalog, that it
//! reports the same without a graphics driver, and that a failed capture leaves no window open.

use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use gpui::{FrameCacheStats, point, px};
use gpui_visual_tests::{
    Backdrop, FrameSummary, RenderOptions, ScaleFactor, SceneRenderer, Variant, ViewCaching,
    catalog,
};

const VARIANT: Variant = Variant {
    scale: ScaleFactor(2.),
    backdrop: Backdrop::Light,
};

/// Set in the child process that has no graphics driver.
const CHILD: &str = "GPUI_VISUAL_TESTS_CHILD";
/// Starts each line of the child's output that describes a frame.
const MARK: &str = "FRAME ";

fn summaries() -> Result<Vec<(String, FrameSummary)>> {
    let mut renderer = SceneRenderer::new()?;
    let mut summaries = Vec::new();
    for scene in catalog() {
        let frames = renderer.summarize(&scene, VARIANT, RenderOptions::default())?;
        for (frame, summary) in scene.frames.iter().zip(frames) {
            summaries.push((VARIANT.file_stem(&scene, frame), summary));
        }
    }
    Ok(summaries)
}

fn describe(summaries: &[(String, FrameSummary)]) -> Vec<String> {
    summaries
        .iter()
        .map(|(name, summary)| format!("{MARK}{name} {summary:?}"))
        .collect()
}

/// Runs `test` in a child process on the `noop` backend and returns its output.
#[allow(
    clippy::disallowed_methods,
    reason = "the test thread has nothing else to do while the child runs"
)]
fn run_without_a_graphics_driver(test: &str) -> Result<String> {
    let output = Command::new(std::env::current_exe().context("current test executable")?)
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .env("GPUI_HEADLESS_BACKEND", "noop")
        // Neither Vulkan nor EGL finds a driver here, so loading one would fail.
        .env("VK_DRIVER_FILES", "/nonexistent")
        .env("__EGL_VENDOR_LIBRARY_FILENAMES", "/nonexistent")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    ensure!(
        output.status.success() && stdout.contains("1 passed"),
        "the child failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(stdout)
}

#[test]
fn frames_are_the_same_without_a_graphics_driver() -> Result<()> {
    if std::env::var_os(CHILD).is_some() {
        ensure!(
            !SceneRenderer::new()?.draws_pixels(),
            "the noop backend made a renderer"
        );
        for line in describe(&summaries()?) {
            println!("\n{line}");
        }
        return Ok(());
    }

    let stdout = run_without_a_graphics_driver("frames_are_the_same_without_a_graphics_driver")?;
    let without_driver: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with(MARK))
        .collect();
    let expected = describe(&summaries()?);
    ensure!(!expected.is_empty(), "the catalog has no scenes");
    assert_eq!(without_driver, expected);
    Ok(())
}

#[test]
fn a_failed_capture_closes_its_window() -> Result<()> {
    if std::env::var_os(CHILD).is_none() {
        return run_without_a_graphics_driver("a_failed_capture_closes_its_window").map(drop);
    }

    let mut renderer = SceneRenderer::new()?;
    let catalog = catalog();
    let scene = catalog.first().context("the catalog has no scenes")?;
    for _ in 0..2 {
        ensure!(renderer.render_in_sequence(&[scene], VARIANT).is_err());
        assert_eq!(renderer.open_windows(), 0);
        ensure!(renderer.render(scene, VARIANT).is_err());
        assert_eq!(renderer.open_windows(), 0);
    }
    let frames = renderer.summarize(scene, VARIANT, RenderOptions::default())?;
    assert_eq!(frames.len(), scene.frames.len());
    assert_eq!(renderer.open_windows(), 0);
    Ok(())
}

#[test]
fn every_scene_reports_what_it_drew() -> Result<()> {
    for (name, summary) in summaries()? {
        let FrameSummary {
            frame: _,
            primitives,
            hitboxes,
            accessibility_nodes,
            cache,
        } = summary;
        ensure!(
            primitives.quads > 0 && primitives.monochrome_sprites + primitives.subpixel_sprites > 0,
            "{name} drew no quads or no text: {primitives:?}"
        );
        // The root, and the one element with a role in `rtl_mirror`.
        let expected_nodes = if name.starts_with("rtl_mirror") { 2 } else { 1 };
        ensure!(
            accessibility_nodes == expected_nodes,
            "{name} has {accessibility_nodes} accessibility nodes instead of {expected_nodes}"
        );
        ensure!(
            cache.hits == 0,
            "{name} was drawn anew, but reports {cache:?}"
        );
        if name.starts_with("states") || name.starts_with("rtl_mirror") {
            ensure!(hitboxes > 0, "{name} has a hoverable button but no hitbox");
        }
        let subpixel = name.starts_with("text_antialiasing.subpixel");
        ensure!(
            (primitives.subpixel_sprites > 0) == subpixel,
            "{name} drew {} subpixel sprites",
            primitives.subpixel_sprites
        );
    }
    Ok(())
}

#[test]
fn a_cached_scene_is_a_cache_hit() -> Result<()> {
    let mut renderer = SceneRenderer::new()?;
    for scene in catalog() {
        let frames = renderer.summarize(
            &scene,
            VARIANT,
            RenderOptions {
                offset: point(px(0.), px(0.)),
                caching: ViewCaching::Cached,
            },
        )?;
        for FrameSummary { frame, cache, .. } in frames {
            assert_eq!(
                cache,
                FrameCacheStats { hits: 1, misses: 0 },
                "{} of {}",
                frame,
                scene.name
            );
        }
    }
    Ok(())
}
