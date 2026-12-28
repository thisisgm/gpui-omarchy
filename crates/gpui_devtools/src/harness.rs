use std::{path::Path, process::ExitCode, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result, ensure};
use gpui::{App, AssetSource, PlatformTextSystem};
use gpui_renderer_wgpu::HeadlessBackend;
use serde_json::Value;

use crate::{
    CliOptions, Host, HostOptions, LintScope, Story, StoryMatrix, USAGE,
    inspect::{Server, Session, read_script},
    lint::LintConfig,
    output::{write_json, write_png},
    run_stories,
};

/// Whether an audit passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Everything ran, and no audit found an error.
    Passed,
    /// Everything ran, and an audit found an error.
    Failed,
}

/// Runs an app without a display if its command line has `--gpui-*` flags.
///
/// ```ignore
/// fn main() -> ExitCode {
///     #[cfg(feature = "devtools")]
///     if let Some(code) = gpui_devtools::Harness::new().assets(Assets).run_from_env(start) {
///         return code;
///     }
///     gpui_platform::application().with_assets(Assets).run(start);
///     ExitCode::SUCCESS
/// }
/// ```
#[derive(Default)]
pub struct Harness {
    text_system: Option<Arc<dyn PlatformTextSystem>>,
    assets: Option<Arc<dyn AssetSource>>,
    backend: Option<HeadlessBackend>,
    lint: LintConfig,
    setup: Option<Box<dyn FnOnce(&mut App)>>,
    debug_state: Option<Rc<dyn Fn(&App) -> Value>>,
    stories: Vec<Story>,
    matrix: StoryMatrix,
}

impl Harness {
    /// Makes a harness with the platform's text system and no assets or stories.
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads assets from `assets`.
    pub fn assets(mut self, assets: impl AssetSource) -> Self {
        self.assets = Some(Arc::new(assets));
        self
    }

    /// Shapes text with `text_system`, such as one with only the app's own fonts, so that every
    /// machine draws the same.
    pub fn text_system(mut self, text_system: Arc<dyn PlatformTextSystem>) -> Self {
        self.text_system = Some(text_system);
        self
    }

    /// Draws with `backend`, whatever the environment names.
    pub fn backend(mut self, backend: HeadlessBackend) -> Self {
        self.backend = Some(backend);
        self
    }

    /// Audits with `config`.
    pub fn lint(mut self, config: LintConfig) -> Self {
        self.lint = config;
        self
    }

    /// Prepares the app before it starts or draws stories, such as by registering its themes.
    pub fn setup(mut self, setup: impl FnOnce(&mut App) + 'static) -> Self {
        self.setup = Some(Box::new(setup));
        self
    }

    /// Answers the inspector's `debug_state` with what `state` returns.
    pub fn debug_state(mut self, state: impl Fn(&App) -> Value + 'static) -> Self {
        self.debug_state = Some(Rc::new(state));
        self
    }

    /// Draws `stories` in the variants of `matrix` for `--gpui-stories`.
    pub fn stories(
        mut self,
        stories: impl IntoIterator<Item = Story>,
        matrix: StoryMatrix,
    ) -> Self {
        self.stories = stories.into_iter().collect();
        self.matrix = matrix;
        self
    }

    /// Does what the flags of this process ask for, or returns `None` if it has none.
    ///
    /// `start` opens the app's windows, as the callback of `Application::run` does. The code is 0
    /// if all went well, 1 if an audit found an error, and 2 if something failed.
    pub fn run_from_env(self, start: impl FnOnce(&mut App)) -> Option<ExitCode> {
        let options = match CliOptions::split(std::env::args_os().skip(1)) {
            Ok((options, _)) => options?,
            Err(error) => {
                eprintln!("error: {error:#}\n\n{USAGE}");
                return Some(ExitCode::from(2));
            }
        };
        Some(match self.run(&options, start) {
            Ok(Outcome::Passed) => ExitCode::SUCCESS,
            Ok(Outcome::Failed) => ExitCode::from(1),
            Err(error) => {
                eprintln!("error: {error:#}");
                ExitCode::from(2)
            }
        })
    }

    /// Does what `options` ask for, and closes every window, even if something fails.
    pub fn run(mut self, options: &CliOptions, start: impl FnOnce(&mut App)) -> Result<Outcome> {
        // Before the app starts, so that a client can connect meanwhile and a bad path fails early.
        let server = options.inspect.as_ref().map(Server::bind).transpose()?;
        let backend = match self.backend {
            Some(backend) => backend,
            None => HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto),
        };
        let mut host = Host::new(HostOptions {
            text_system: match &self.text_system {
                Some(text_system) => text_system.clone(),
                None => gpui_platform::current_text_system(),
            },
            assets: self.assets.clone().unwrap_or_else(|| Arc::new(())),
            backend,
        });
        let setup = self.setup.take();
        let outcome = host
            .update(|cx| setup.into_iter().for_each(|setup| setup(cx)))
            .and_then(|()| match &options.stories {
                Some(out) => self.draw_stories(&mut host, out),
                None => self.drive(&mut host, options, server, start),
            });
        let closed = host.close_all();
        let outcome = outcome?;
        closed?;
        Ok(outcome)
    }

    fn draw_stories(&self, host: &mut Host, out: &Path) -> Result<Outcome> {
        let cells = run_stories(host, &self.stories, &self.matrix, &self.lint, out)?;
        let errors: usize = cells.iter().map(|cell| cell.errors).sum();
        eprintln!(
            "{} variants, {errors} errors: {}",
            cells.len(),
            out.display()
        );
        Ok(if errors == 0 {
            Outcome::Passed
        } else {
            Outcome::Failed
        })
    }

    fn drive(
        &self,
        host: &mut Host,
        options: &CliOptions,
        server: Option<Server>,
        start: impl FnOnce(&mut App),
    ) -> Result<Outcome> {
        host.update(start)?;
        let windows = host.windows();
        ensure!(!windows.is_empty(), "the app opened no window");
        for window in windows {
            host.set_scale_factor(window, options.scale.unwrap_or(1.))?;
            if let Some(appearance) = options.appearance {
                host.set_appearance(window, appearance.into())?;
            }
            if let Some(size) = options.size {
                host.resize(window, size)?;
            }
        }
        if let Some(script) = &options.script {
            let requests = read_script(script)?;
            let mut session = self.session(host);
            for (index, request) in requests.into_iter().enumerate() {
                session
                    .call(&request.method, request.params)
                    .with_context(|| {
                        format!(
                            "{} request {}, {}",
                            script.display(),
                            index + 1,
                            request.method
                        )
                    })?;
            }
        }
        let mut outcome = Outcome::Passed;
        if options.snap.is_some() || options.tree.is_some() || options.a11y {
            let window = *host
                .windows()
                .first()
                .context("the script closed every window")?;
            if let Some(path) = &options.snap {
                write_png(path, &host.pixels(window)?)?;
            }
            if let Some(path) = &options.tree {
                write_json(path, &host.tree(window)?)?;
            }
            if options.a11y {
                let report = host.lint(window, &self.lint, LintScope::Accessibility)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                if !report.passed {
                    outcome = Outcome::Failed;
                }
            }
        }
        if let Some(server) = server {
            server.serve(&mut self.session(host))?;
        }
        Ok(outcome)
    }

    fn session<'a>(&self, host: &'a mut Host) -> Session<'a> {
        let session = Session::new(host).lint(self.lint.clone());
        match &self.debug_state {
            Some(state) => session.debug_state(state.clone()),
            None => session,
        }
    }
}
