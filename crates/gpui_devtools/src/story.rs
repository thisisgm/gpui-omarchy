use std::{collections::HashSet, fs, path::Path, rc::Rc};

use anyhow::{Context as _, Result, ensure};
use gpui::{
    AnyView, AnyWindowHandle, App, AppContext as _, Context, IntoElement, ParentElement as _,
    Render, Styled as _, Window, div,
};
use serde::Serialize;

use crate::{
    Host, LintScope,
    cli::{Appearance, check_scale, window_size},
    lint::{LintConfig, Severity},
    output::{write_json, write_png},
};

/// A theme that stories are drawn in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StoryTheme {
    /// Names the theme in files, and for the story to look up.
    pub name: String,
    /// The system appearance the window sees.
    pub appearance: Appearance,
}

/// A locale that stories are drawn in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StoryLocale {
    /// A language tag, such as `en` or `ar`.
    pub tag: String,
    /// Whether the window is mirrored.
    pub right_to_left: bool,
}

impl StoryLocale {
    /// A locale written from left to right.
    pub fn left_to_right(tag: &str) -> Self {
        Self {
            tag: tag.into(),
            right_to_left: false,
        }
    }

    /// A locale written from right to left.
    pub fn right_to_left(tag: &str) -> Self {
        Self {
            tag: tag.into(),
            right_to_left: true,
        }
    }
}

/// The variants every state of every story is drawn in: each combination of these.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs, reason = "named after what they list")]
pub struct StoryMatrix {
    pub themes: Vec<StoryTheme>,
    /// Widths of the window in logical pixels.
    pub widths: Vec<f32>,
    /// Device pixels for each logical pixel.
    pub scales: Vec<f32>,
    pub locales: Vec<StoryLocale>,
}

impl Default for StoryMatrix {
    /// Light and dark, 640 pixels wide, at one and two device pixels, in English.
    fn default() -> Self {
        let theme = |name: &str, appearance| StoryTheme {
            name: name.into(),
            appearance,
        };
        Self {
            themes: vec![
                theme("light", Appearance::Light),
                theme("dark", Appearance::Dark),
            ],
            widths: vec![640.],
            scales: vec![1., 2.],
            locales: vec![StoryLocale::left_to_right("en")],
        }
    }
}

type Prepare = Rc<dyn Fn(&mut Host, AnyWindowHandle) -> Result<()>>;

/// A state to draw a story in.
#[derive(Clone)]
pub struct StoryState {
    name: String,
    prepare: Option<Prepare>,
}

impl StoryState {
    /// A state that the story shows on its own, by looking at [`StoryContext::state`].
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            prepare: None,
        }
    }

    /// Brings the story into the state after its first frame, such as by hovering a control.
    pub fn prepare(
        mut self,
        prepare: impl Fn(&mut Host, AnyWindowHandle) -> Result<()> + 'static,
    ) -> Self {
        self.prepare = Some(Rc::new(prepare));
        self
    }
}

/// The variant that a story is built for.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[allow(missing_docs, reason = "named after what they hold")]
pub struct StoryContext {
    pub story: String,
    pub state: String,
    pub theme: StoryTheme,
    pub width: f32,
    pub scale: f32,
    pub locale: StoryLocale,
}

impl StoryContext {
    /// The name of the variant's files, without an extension.
    pub fn file_stem(&self) -> String {
        format!(
            "{}.{}@{}w-{}x-{}-{}",
            self.story, self.state, self.width, self.scale, self.theme.name, self.locale.tag
        )
    }
}

type Build = Rc<dyn Fn(&StoryContext, &mut Window, &mut App) -> AnyView>;

/// A piece of an app's interface to draw on its own.
#[derive(Clone)]
pub struct Story {
    name: String,
    height: f32,
    states: Vec<StoryState>,
    build: Build,
}

impl Story {
    /// Makes a story in a window of `height` logical pixels, with a single state, `default`.
    pub fn new(
        name: &str,
        height: f32,
        build: impl Fn(&StoryContext, &mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            height,
            states: vec![StoryState::new("default")],
            build: Rc::new(build),
        }
    }

    /// Replaces the states.
    pub fn states(mut self, states: impl IntoIterator<Item = StoryState>) -> Self {
        self.states = states.into_iter().collect();
        self
    }
}

/// A variant that was drawn, with the files it wrote.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoryCell {
    /// The variant.
    #[serde(flatten)]
    pub context: StoryContext,
    /// The PNG, or `None` if the host draws no pixels.
    pub png: Option<String>,
    /// The accessibility tree.
    pub tree: String,
    /// What the linter reports.
    pub audit: String,
    /// How many errors it reports.
    pub errors: usize,
    /// How many warnings it reports.
    pub warnings: usize,
}

/// The root of a story's window.
struct Stage {
    view: Option<AnyView>,
}

impl Render for Stage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().children(self.view.clone())
    }
}

/// Draws every variant of `stories` into files in `out`, which is created if needed, and lists
/// them in `manifest.json` there.
///
/// Each variant gets a window of its own, which is closed even if the variant fails.
pub fn run_stories(
    host: &mut Host,
    stories: &[Story],
    matrix: &StoryMatrix,
    lint: &LintConfig,
    out: &Path,
) -> Result<Vec<StoryCell>> {
    let variants = variants(stories, matrix)?;
    fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    let mut cells = Vec::with_capacity(variants.len());
    for (story, state, context) in variants {
        let stem = context.file_stem();
        let cell = draw(host, story, state, context, lint, out)
            .with_context(|| format!("drawing {stem}"))?;
        cells.push(cell);
    }
    write_json(&out.join("manifest.json"), &cells)?;
    Ok(cells)
}

/// Every combination, checked so that no two write the same file.
fn variants<'a>(
    stories: &'a [Story],
    matrix: &StoryMatrix,
) -> Result<Vec<(&'a Story, &'a StoryState, StoryContext)>> {
    let mut variants = Vec::new();
    let mut stems = HashSet::new();
    for story in stories {
        for state in &story.states {
            for theme in &matrix.themes {
                for width in &matrix.widths {
                    for scale in &matrix.scales {
                        for locale in &matrix.locales {
                            let context = StoryContext {
                                story: story.name.clone(),
                                state: state.name.clone(),
                                theme: theme.clone(),
                                width: *width,
                                scale: *scale,
                                locale: locale.clone(),
                            };
                            let stem = context.file_stem();
                            ensure!(
                                [&story.name, &state.name, &theme.name, &locale.tag]
                                    .into_iter()
                                    .all(|name| is_file_name(name)),
                                "{stem:?} has a name that isn't letters, digits, '-' and '_'"
                            );
                            window_size(*width, story.height)?;
                            check_scale(*scale)?;
                            ensure!(stems.insert(stem.clone()), "two variants are named {stem}");
                            variants.push((story, state, context));
                        }
                    }
                }
            }
        }
    }
    ensure!(!variants.is_empty(), "there are no stories to draw");
    Ok(variants)
}

fn is_file_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn draw(
    host: &mut Host,
    story: &Story,
    state: &StoryState,
    context: StoryContext,
    lint: &LintConfig,
    out: &Path,
) -> Result<StoryCell> {
    let size = window_size(context.width, story.height)?;
    let mut stage = None;
    let window = host.open(size, |_, cx| {
        let entity = cx.new(|_| Stage { view: None });
        stage = Some(entity.clone());
        entity
    })?;
    let drawn = stage
        .context("the window has no root view")
        .and_then(|stage| {
            host.set_scale_factor(window, context.scale)?;
            host.set_appearance(window, context.theme.appearance.into())?;
            host.set_mirrored(window, context.locale.right_to_left)?;
            // Built last, so that the story sees the window as it will be drawn.
            host.update_window(window, |window, cx| {
                let view = (story.build)(&context, window, cx);
                stage.update(cx, |stage, cx| {
                    stage.view = Some(view);
                    cx.notify();
                });
            })?;
            if let Some(prepare) = &state.prepare {
                prepare(host, window)?;
            }
            write_cell(host, window, context, lint, out)
        });
    let closed = host.close(window);
    let cell = drawn?;
    closed?;
    Ok(cell)
}

fn write_cell(
    host: &mut Host,
    window: AnyWindowHandle,
    context: StoryContext,
    lint: &LintConfig,
    out: &Path,
) -> Result<StoryCell> {
    let stem = context.file_stem();
    let png = if host.draws_pixels() {
        let name = format!("{stem}.png");
        write_png(&out.join(&name), &host.pixels(window)?)?;
        Some(name)
    } else {
        None
    };
    let tree = format!("{stem}.tree.json");
    write_json(&out.join(&tree), &host.tree(window)?)?;
    let report = host.lint(window, lint, LintScope::FrameAndHover)?;
    let audit = format!("{stem}.a11y.json");
    write_json(&out.join(&audit), &report)?;
    let count = |severity| {
        report
            .findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    };
    Ok(StoryCell {
        errors: count(Severity::Error),
        warnings: count(Severity::Warning),
        context,
        png,
        tree,
        audit,
    })
}
