//! What each method does.

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use accesskit::{ActionData, ActionRequest, NodeId, TreeId};
use anyhow::Result;
use base64::{Engine as _, prelude::BASE64_STANDARD};
use gpui::{AnyWindowHandle, App};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    MAX_BATCH, MAX_REQUEST,
    protocol::{RpcError, parse_params},
};
use crate::{
    Host, InputEvent, LintScope, Selector, TreeSnapshot,
    cli::{Appearance, check_scale, window_size},
    lint::LintConfig,
    output::{encode_png, write_png},
    semantics,
};

/// Every method.
pub const METHODS: [&str; 15] = [
    "hello",
    "windows",
    "tree",
    "tree.diff",
    "a11y.audit",
    "find",
    "action",
    "snap",
    "input",
    "wait",
    "clock",
    "window.resize",
    "window.appearance",
    "debug_state",
    "quit",
];

/// How many trees of each window can be compared with the current one.
const HISTORY: usize = 16;
/// The farthest one request may move the clock.
const MAX_ADVANCE: u64 = 60_000;
/// How far the clock moves between two looks at a condition.
const POLL: Duration = Duration::from_millis(16);

type Answer = Result<Value, RpcError>;

/// Runs requests on a host. Trees are numbered for as long as the session lasts.
pub struct Session<'a> {
    host: &'a mut Host,
    lint: LintConfig,
    debug_state: Option<Rc<dyn Fn(&App) -> Value>>,
    trees: HashMap<u64, History>,
    has_quit: bool,
}

/// The trees a window had, each with its revision, oldest first.
#[derive(Default)]
struct History(VecDeque<(u64, TreeSnapshot)>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowParams {
    window: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffParams {
    window: Option<String>,
    since: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditParams {
    window: Option<String>,
    #[serde(default)]
    scope: LintScope,
    config: Option<LintConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindParams {
    window: Option<String>,
    selector: Selector,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionParams {
    window: Option<String>,
    revision: u64,
    node: String,
    action: String,
    value: Option<String>,
    numeric_value: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapParams {
    window: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputParams {
    window: Option<String>,
    events: Vec<InputEvent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitParams {
    window: Option<String>,
    #[serde(rename = "for")]
    selector: Selector,
    #[serde(default)]
    state: Presence,
    #[serde(default = "WaitParams::default_timeout")]
    timeout_ms: u64,
}

impl WaitParams {
    fn default_timeout() -> u64 {
        1000
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Presence {
    #[default]
    Present,
    Absent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockParams {
    #[serde(default)]
    advance_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResizeParams {
    window: Option<String>,
    width: f32,
    height: f32,
    scale: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppearanceParams {
    window: Option<String>,
    appearance: Option<Appearance>,
    mirrored: Option<bool>,
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::INVALID_PARAMS, message)
}

/// Turns a refusal of a value into an error about the parameters.
fn valid<T>(value: Result<T>) -> Result<T, RpcError> {
    value.map_err(|error| invalid(format!("{error:#}")))
}

fn window_name(window: AnyWindowHandle) -> String {
    window.window_id().as_u64().to_string()
}

impl<'a> Session<'a> {
    /// Starts a session on a host.
    pub fn new(host: &'a mut Host) -> Self {
        Self {
            host,
            lint: LintConfig::default(),
            debug_state: None,
            trees: HashMap::new(),
            has_quit: false,
        }
    }

    /// Audits with `config`, unless a request brings its own.
    pub fn lint(mut self, config: LintConfig) -> Self {
        self.lint = config;
        self
    }

    /// Answers `debug_state` with what `state` returns.
    pub fn debug_state(mut self, state: Rc<dyn Fn(&App) -> Value>) -> Self {
        self.debug_state = Some(state);
        self
    }

    /// Whether `quit` was called.
    pub fn has_quit(&self) -> bool {
        self.has_quit
    }

    /// Runs a method.
    pub fn call(&mut self, method: &str, params: Option<Value>) -> Answer {
        let answer = self.run(method, params);
        // The app may have closed windows, whose trees nobody can ask for anymore.
        let windows = self.host.windows();
        self.trees.retain(|id, _| {
            windows
                .iter()
                .any(|window| window.window_id().as_u64() == *id)
        });
        answer
    }

    fn run(&mut self, method: &str, params: Option<Value>) -> Answer {
        match method {
            "hello" => self.hello(parse_params(params)?),
            "windows" => self.windows(parse_params(params)?),
            "tree" => self.tree(parse_params(params)?),
            "tree.diff" => self.tree_diff(parse_params(params)?),
            "a11y.audit" => self.audit(parse_params(params)?),
            "find" => self.find(parse_params(params)?),
            "action" => self.action(parse_params(params)?),
            "snap" => self.snap(parse_params(params)?),
            "input" => self.input(parse_params(params)?),
            "wait" => self.wait(parse_params(params)?),
            "clock" => self.clock(parse_params(params)?),
            "window.resize" => self.resize(parse_params(params)?),
            "window.appearance" => self.appearance(parse_params(params)?),
            "debug_state" => self.state(parse_params(params)?),
            "quit" => self.quit(parse_params(params)?),
            _ => Err(RpcError::new(
                RpcError::METHOD_NOT_FOUND,
                format!("there is no method {method:?}"),
            )),
        }
    }

    /// The window with this name, or the only one if none is given.
    fn window(&mut self, name: Option<&str>) -> Result<AnyWindowHandle, RpcError> {
        let windows = self.host.windows();
        match (name, windows.as_slice()) {
            (Some(name), windows) => windows
                .iter()
                .find(|window| window_name(**window) == name)
                .copied()
                .ok_or_else(|| {
                    RpcError::new(RpcError::NOT_FOUND, format!("no window {name:?} is open"))
                }),
            (None, [window]) => Ok(*window),
            (None, []) => Err(RpcError::new(RpcError::NOT_FOUND, "no window is open")),
            (None, _) => Err(invalid("several windows are open, so window must be given")),
        }
    }

    /// The current tree of a window, with its revision.
    fn current(&mut self, window: AnyWindowHandle) -> Result<(u64, &TreeSnapshot), RpcError> {
        let tree = self.host.tree(window)?;
        let History(trees) = self.trees.entry(window.window_id().as_u64()).or_default();
        if trees.back().is_none_or(|(_, last)| *last != tree) {
            let revision = trees.back().map_or(1, |(revision, _)| revision + 1);
            if trees.len() == HISTORY {
                trees.pop_front();
            }
            trees.push_back((revision, tree));
        }
        match trees.back() {
            Some((revision, tree)) => Ok((*revision, tree)),
            None => Err(RpcError::new(RpcError::INTERNAL, "the window has no tree")),
        }
    }

    fn revision(&mut self, window: AnyWindowHandle) -> Answer {
        let (revision, _) = self.current(window)?;
        Ok(json!({ "revision": revision }))
    }

    /// The revision after something that may have closed the window, which is null then.
    fn revision_if_open(&mut self, window: AnyWindowHandle) -> Answer {
        if self.host.windows().contains(&window) {
            self.revision(window)
        } else {
            Ok(json!({ "revision": null }))
        }
    }

    fn hello(&mut self, NoParams {}: NoParams) -> Answer {
        Ok(json!({
            "name": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": 1,
            "methods": METHODS,
            "draws_pixels": self.host.draws_pixels(),
            "max_request_bytes": MAX_REQUEST,
            "max_batch": MAX_BATCH,
        }))
    }

    fn windows(&mut self, NoParams {}: NoParams) -> Answer {
        let mut windows = Vec::new();
        for window in self.host.windows() {
            let (revision, _) = self.current(window)?;
            windows.push(self.host.update_window(window, |handle, _| {
                let size = handle.viewport_size();
                json!({
                    "window": window_name(window),
                    "title": handle.window_title(),
                    "width": size.width.as_f32(),
                    "height": size.height.as_f32(),
                    "scale": handle.scale_factor(),
                    "appearance": format!("{:?}", handle.appearance()).to_lowercase(),
                    "mirrored": handle.layout_mirrored(),
                    "revision": revision,
                })
            })?);
        }
        Ok(json!({ "windows": windows }))
    }

    fn tree(&mut self, params: WindowParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        let (revision, tree) = self.current(window)?;
        Ok(json!({ "window": window_name(window), "revision": revision, "tree": tree }))
    }

    fn tree_diff(&mut self, params: DiffParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        let (revision, _) = self.current(window)?;
        let trees = self
            .trees
            .get(&window.window_id().as_u64())
            .map(|History(trees)| trees);
        let find = |wanted| {
            trees
                .into_iter()
                .flatten()
                .find(|(revision, _)| *revision == wanted)
                .map(|(_, tree)| tree)
        };
        let (Some(earlier), Some(current)) = (find(params.since), find(revision)) else {
            return Err(RpcError::new(
                RpcError::UNKNOWN_REVISION,
                format!("revision {} isn't kept", params.since),
            )
            .with_data(json!({ "revision": revision })));
        };
        Ok(json!({
            "since": params.since,
            "revision": revision,
            "diff": current.diff(earlier),
        }))
    }

    fn audit(&mut self, params: AuditParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        let config = params.config.as_ref().unwrap_or(&self.lint);
        let report = self.host.lint(window, config, params.scope)?;
        let (revision, _) = self.current(window)?;
        Ok(json!({ "revision": revision, "report": report }))
    }

    fn find(&mut self, params: FindParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        let (revision, tree) = self.current(window)?;
        Ok(json!({ "revision": revision, "nodes": tree.find(&params.selector) }))
    }

    fn action(&mut self, params: ActionParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        let data = match (params.value, params.numeric_value) {
            (Some(_), Some(_)) => {
                return Err(invalid("value and numeric_value can't both be given"));
            }
            (Some(value), None) => Some(ActionData::Value(value.into())),
            (None, Some(value)) => Some(ActionData::NumericValue(value)),
            (None, None) => None,
        };
        let id: u64 = params
            .node
            .parse()
            .map_err(|_| invalid(format!("{:?} isn't the id of a node", params.node)))?;
        let (revision, tree) = self.current(window)?;
        if revision != params.revision {
            return Err(RpcError::new(
                RpcError::STALE_REVISION,
                format!(
                    "the tree is at revision {revision}, not {}",
                    params.revision
                ),
            )
            .with_data(json!({ "revision": revision })));
        }
        let Some(node) = tree.nodes.iter().find(|node| node.id == params.node) else {
            return Err(RpcError::new(
                RpcError::NOT_FOUND,
                format!("there is no node {}", params.node),
            ));
        };
        let action = semantics::action_named(&params.action)
            .filter(|_| node.actions.contains(&params.action))
            .ok_or_else(|| {
                RpcError::new(
                    RpcError::UNSUPPORTED_ACTION,
                    format!("the node doesn't support {:?}", params.action),
                )
                .with_data(json!({ "actions": node.actions }))
            })?;
        self.host.action(
            window,
            ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: NodeId(id),
                data,
            },
        )?;
        self.revision_if_open(window)
    }

    fn snap(&mut self, params: SnapParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        if !self.host.draws_pixels() {
            return Err(RpcError::new(
                RpcError::NO_PIXELS,
                "the noop backend draws no pixels",
            ));
        }
        if params.path.as_ref().is_some_and(|path| !path.is_absolute()) {
            return Err(invalid("the path must be absolute"));
        }
        let image = self.host.pixels(window)?;
        let width = u32::from(image.size().width);
        let height = u32::from(image.size().height);
        Ok(match params.path {
            Some(path) => {
                write_png(&path, image)?;
                json!({ "width": width, "height": height, "path": path })
            }
            None => json!({
                "width": width,
                "height": height,
                "png_base64": BASE64_STANDARD.encode(encode_png(image)?),
            }),
        })
    }

    fn input(&mut self, params: InputParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        valid(self.host.check_input(&params.events))?;
        self.host.input(window, &params.events)?;
        self.revision_if_open(window)
    }

    fn wait(&mut self, params: WaitParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        if params.selector.is_empty() {
            return Err(invalid("for must choose nodes by at least one property"));
        }
        check_advance(params.timeout_ms)?;
        let timeout = Duration::from_millis(params.timeout_ms);
        let start = self.host.elapsed();
        loop {
            let (revision, tree) = self.current(window)?;
            let nodes = tree.find(&params.selector);
            if nodes.is_empty() == (params.state == Presence::Absent) {
                let nodes = json!(nodes);
                let waited = self.host.elapsed() - start;
                return Ok(json!({
                    "revision": revision,
                    "nodes": nodes,
                    "waited_ms": waited.as_millis() as u64,
                }));
            }
            let left = timeout.saturating_sub(self.host.elapsed() - start);
            if left.is_zero() {
                let state = match params.state {
                    Presence::Present => "present",
                    Presence::Absent => "absent",
                };
                return Err(RpcError::new(
                    RpcError::TIMEOUT,
                    format!("no node became {state} in {} ms", params.timeout_ms),
                ));
            }
            self.host.advance(left.min(POLL))?;
        }
    }

    fn clock(&mut self, params: ClockParams) -> Answer {
        check_advance(params.advance_ms)?;
        if params.advance_ms > 0 {
            self.host
                .advance(Duration::from_millis(params.advance_ms))?;
        }
        Ok(json!({ "elapsed_ms": self.host.elapsed().as_millis() as u64 }))
    }

    fn resize(&mut self, params: ResizeParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        let size = valid(window_size(params.width, params.height))?;
        let scale = valid(params.scale.map(check_scale).transpose())?;
        if let Some(scale) = scale {
            self.host.set_scale_factor(window, scale)?;
        }
        self.host.resize(window, size)?;
        self.revision(window)
    }

    fn appearance(&mut self, params: AppearanceParams) -> Answer {
        let window = self.window(params.window.as_deref())?;
        if params.appearance.is_none() && params.mirrored.is_none() {
            return Err(invalid("appearance or mirrored must be given"));
        }
        if let Some(appearance) = params.appearance {
            self.host.set_appearance(window, appearance.into())?;
        }
        if let Some(mirrored) = params.mirrored {
            self.host.set_mirrored(window, mirrored)?;
        }
        self.revision(window)
    }

    fn state(&mut self, NoParams {}: NoParams) -> Answer {
        let state = match self.debug_state.clone() {
            Some(state) => self.host.update(|cx| state(cx))?,
            None => Value::Null,
        };
        Ok(json!({ "state": state }))
    }

    fn quit(&mut self, NoParams {}: NoParams) -> Answer {
        self.has_quit = true;
        Ok(json!({}))
    }
}

fn check_advance(milliseconds: u64) -> Result<(), RpcError> {
    if milliseconds > MAX_ADVANCE {
        return Err(invalid(format!(
            "the clock can't move farther than {MAX_ADVANCE} ms at once"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{AppContext as _, Context, IntoElement, Render, Window, div, px, size};

    use super::*;
    use crate::{FractionalTextSystem, HeadlessBackend, HostOptions};

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[test]
    fn only_open_windows_keep_their_trees() -> Result<()> {
        let mut host = Host::new(HostOptions {
            text_system: Arc::new(FractionalTextSystem::new(8., 20.)),
            assets: Arc::new(()),
            backend: HeadlessBackend::Noop,
        });
        let main = host.open(size(px(100.), px(100.)), |_, cx| cx.new(|_| Empty))?;
        let mut session = Session::new(&mut host);
        for cycle in 1..=5 {
            let dialog = session
                .host
                .open(size(px(50.), px(50.)), |_, cx| cx.new(|_| Empty))?;
            session.call("windows", None)?;
            assert_eq!(session.trees.len(), 2);

            // The app closes the dialog itself, and the main window changes.
            session
                .host
                .update(|cx| dialog.update(cx, |_, window, _| window.remove_window()))??;
            session
                .host
                .resize(main, size(px(100. + cycle as f32), px(100.)))?;
            session.call("windows", None)?;
            let windows: Vec<u64> = session.trees.keys().copied().collect();
            assert_eq!(windows, [main.window_id().as_u64()], "cycle {cycle}");
        }
        let diff = session.call("tree.diff", Some(json!({ "since": 1 })))?;
        assert_eq!(diff["revision"], 6);
        Ok(())
    }
}
