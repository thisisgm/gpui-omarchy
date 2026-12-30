//! The command line flags and the stories of the gallery, without a display.
#![allow(
    clippy::disallowed_methods,
    reason = "a test thread has nothing else to do while it waits for a process"
)]

use std::{
    cell::Cell,
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
    rc::Rc,
};

use crate::common::{Fixture, even_text, host};
use anyhow::{Context as _, Result, bail};
use gpui::{AnyView, App, AppContext as _, ParentElement as _, WindowOptions, div};
use gpui_devtools::{
    CliOptions, Harness, HeadlessBackend, Story, StoryMatrix, StoryState, lint::LintConfig,
    run_stories,
};
use serde_json::Value;

fn gallery(backend: &str, directory: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_devtools_gallery"))
        .args(args)
        .current_dir(directory)
        .env("GPUI_HEADLESS_BACKEND", backend)
        // Neither a display server nor, for `noop`, a graphics driver is needed.
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()?)
}

fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_slice(&fs::read(path)?).with_context(|| path.display().to_string())
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_window_is_written_as_image_tree_and_audit() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = |name: &str| directory.path().join(name);
    let mut images = Vec::new();
    for (scale, appearance) in [("1", "light"), ("2", "dark"), ("2", "dark")] {
        let output = gallery(
            "software",
            directory.path(),
            &[
                "--gpui-size=400x300",
                "--gpui-scale",
                scale,
                "--gpui-appearance",
                appearance,
                "--gpui-snap",
                "window.png",
                "--gpui-tree",
                "tree.json",
                "--gpui-a11y",
            ],
        )?;
        assert!(output.status.success(), "{}", stderr(&output));
        let audit: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(audit["passed"], true);
        assert_eq!(audit["checked"].as_array().map(Vec::len), Some(8));
        let tree = read_json(&path("tree.json"))?;
        assert!(
            tree["nodes"].as_array().is_some_and(|nodes| nodes
                .iter()
                .any(|node| node["name"] == "Save" && node["focused"] == true)),
            "{tree}"
        );
        images.push(fs::read(path("window.png"))?);
    }
    let sizes: Vec<(u32, u32)> = images
        .iter()
        .map(|png| Ok(image::load_from_memory(png)?.to_rgba8().dimensions()))
        .collect::<Result<_>>()?;
    assert_eq!(sizes, [(400, 300), (800, 600), (800, 600)]);
    assert_ne!(images[0], images[1]);
    assert!(images[1] == images[2], "two runs differ");
    Ok(())
}

#[test]
fn an_audit_that_fails_exits_with_1() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let output = gallery("software", directory.path(), &["--broken", "--gpui-a11y"])?;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let audit: Value = serde_json::from_slice(&output.stdout)?;
    let rules: Vec<&str> = audit["findings"]
        .as_array()
        .context("no findings")?
        .iter()
        .filter_map(|finding| finding["rule"].as_str())
        .collect();
    assert_eq!(rules, ["UnnamedControl", "LowContrast"], "{audit}");
    Ok(())
}

#[test]
fn a_script_runs_before_the_window_is_written() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let script = directory.path().join("steps");
    // The Save button has the focus.
    let steps = [
        r#"{ "method": "input", "params": { "events": [{ "key": "enter" }] } }"#,
        r#"{ "method": "wait", "params": { "for": { "name": "Saved" } } }"#,
    ];
    let args = ["--gpui-script", "steps", "--gpui-tree", "tree.json"];
    for text in [steps.join("\n"), format!("[{}]", steps.join(","))] {
        fs::write(&script, text)?;
        let output = gallery("noop", directory.path(), &args)?;
        assert!(output.status.success(), "{}", stderr(&output));
        let tree = fs::read_to_string(directory.path().join("tree.json"))?;
        assert!(tree.contains("\"Saved\""), "{tree}");
        fs::remove_file(directory.path().join("tree.json"))?;
    }

    fs::write(
        &script,
        r#"[{ "method": "wait", "params": { "for": { "name": "x" } } }]"#,
    )?;
    let output = gallery("noop", directory.path(), &args)?;
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("steps request 1, wait"));
    assert!(!directory.path().join("tree.json").exists());
    Ok(())
}

#[test]
fn mistakes_exit_with_2() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let run = |backend: &str, args: &[&str]| -> Result<String> {
        let output = gallery(backend, directory.path(), args)?;
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        Ok(stderr(&output))
    };
    assert!(run("noop", &["--gpui-snapshot"])?.contains("unknown flag"));
    assert!(run("noop", &["--gpui-snap", "a.png"])?.contains("noop backend draws no pixels"));
    assert!(run("lavapipe", &["--gpui-a11y"])?.contains("GPUI_HEADLESS_BACKEND"));

    fs::write(directory.path().join("precious"), "keep")?;
    symlink("precious", directory.path().join("link"))?;
    assert!(run("noop", &["--gpui-tree", "link"])?.contains("link"));
    assert_eq!(
        fs::read_to_string(directory.path().join("precious"))?,
        "keep"
    );
    Ok(())
}

#[test]
fn stories_are_drawn_in_every_variant() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let output = gallery("software", directory.path(), &["--gpui-stories", "stories"])?;
    assert!(output.status.success(), "{}", stderr(&output));
    let stories = directory.path().join("stories");
    let manifest = read_json(&stories.join("manifest.json"))?;
    let cells = manifest.as_array().context("the manifest is no list")?;
    // Three states and one, in 2 themes, 2 widths, 2 scales and 2 locales.
    assert_eq!(cells.len(), (3 + 1) * 16);
    assert_eq!(fs::read_dir(&stories)?.count(), 3 * cells.len() + 1);
    let mut images = Vec::new();
    for cell in cells {
        let file = |key: &str| cell[key].as_str().map(|name| stories.join(name));
        let png = image::open(file("png").context("no image")?)?.to_rgba8();
        let (width, scale) = (cell["width"].as_f64(), cell["scale"].as_f64());
        let expected = width
            .zip(scale)
            .map(|(width, scale)| (width * scale) as u32);
        assert_eq!(Some(png.width()), expected);
        let tree = read_json(&file("tree").context("no tree")?)?;
        assert!(
            tree["nodes"]
                .as_array()
                .is_some_and(|nodes| nodes.len() > 2)
        );
        let audit = read_json(&file("audit").context("no audit")?)?;
        assert_eq!(audit["passed"], true, "{cell}: {audit}");
        assert_eq!(audit["checked"].as_array().map(Vec::len), Some(15));
        images.push(png.into_raw());
    }
    let count = images.len();
    images.sort();
    images.dedup();
    assert_eq!(images.len(), count, "two variants look the same");
    Ok(())
}

#[test]
fn stories_need_no_graphics_driver() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let output = Command::new(env!("CARGO_BIN_EXE_devtools_gallery"))
        .args(["--gpui-stories", "stories"])
        .current_dir(directory.path())
        .env("GPUI_HEADLESS_BACKEND", "noop")
        .env("VK_DRIVER_FILES", "/nonexistent")
        .env("__EGL_VENDOR_LIBRARY_FILENAMES", "/nonexistent")
        .output()?;
    assert!(output.status.success(), "{}", stderr(&output));
    let manifest = read_json(&directory.path().join("stories/manifest.json"))?;
    let cells = manifest.as_array().context("the manifest is no list")?;
    assert_eq!(cells.len(), 64);
    assert!(cells.iter().all(|cell| cell["png"].is_null()));
    Ok(())
}

fn story() -> Story {
    Story::new("empty", 100., |_, _, cx| {
        AnyView::from(cx.new(|_| Fixture::new(div)))
    })
}

#[test]
fn a_story_that_fails_closes_its_window() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let mut run = |story: Story, out: &Path| {
        let result = run_stories(
            &mut host,
            &[story],
            &StoryMatrix::default(),
            &LintConfig::default(),
            out,
        );
        assert!(host.windows().is_empty());
        result.map(|cells| cells.len())
    };
    assert_eq!(run(story(), directory.path())?, 4);

    let failing = story().states([StoryState::new("bad").prepare(|_, _| bail!("no such state"))]);
    let error = run(failing, directory.path()).expect_err("the state fails");
    assert_eq!(
        format!("{error:#}"),
        "drawing empty.bad@640w-1x-light-en: no such state"
    );
    // An output directory that can't be written to.
    let file = directory.path().join("file");
    fs::write(&file, "")?;
    assert!(run(story(), &file).is_err());
    // Names that would leave the directory, or collide.
    let escaping = story().states([StoryState::new("../up")]);
    assert!(run(escaping, directory.path()).is_err());
    let twice = story().states([StoryState::new("a"), StoryState::new("a")]);
    assert!(run(twice, directory.path()).is_err());
    Ok(())
}

#[test]
fn the_harness_closes_every_window() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let run = |options: CliOptions| {
        let closed = Rc::new(Cell::new(0));
        let quit = Rc::new(Cell::new(0));
        let count = closed.clone();
        let quit_count = quit.clone();
        let result = Harness::new()
            .text_system(even_text())
            .backend(HeadlessBackend::Noop)
            .run(&options, move |cx: &mut App| {
                cx.on_window_closed(move |_, _| count.set(count.get() + 1))
                    .detach();
                cx.on_app_quit(move |_| {
                    let quit = quit_count.clone();
                    async move { quit.set(quit.get() + 1) }
                })
                .detach();
                for _ in 0..2 {
                    cx.open_window(WindowOptions::default(), |_, cx| {
                        cx.new(|_| Fixture::new(|| div().child("Text")))
                    })
                    .detach();
                }
            });
        (result.is_ok(), closed.get(), quit.get())
    };
    let tree = Some(directory.path().join("tree.json"));
    let results = [
        run(CliOptions {
            tree: tree.clone(),
            ..CliOptions::default()
        }),
        // There are no pixels to write, and no such script.
        run(CliOptions {
            snap: tree,
            ..CliOptions::default()
        }),
        run(CliOptions {
            script: Some("/nonexistent".into()),
            ..CliOptions::default()
        }),
    ];
    assert_eq!(results, [(true, 2, 1), (false, 2, 1), (false, 2, 1)]);
    Ok(())
}
