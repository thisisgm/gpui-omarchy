use std::{collections::HashSet, sync::Arc, time::Duration};

use accesskit::ActionRequest;
use anyhow::{Context as _, Result, bail, ensure};
use gpui::BgraImage;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AssetSource, Entity, Pixels, PlatformHeadlessRenderer,
    PlatformTextSystem, Point, Render, Size, TestAppContext, Window, WindowAppearance, WindowId,
    WindowVisibility, point, px,
};
use gpui_platform::ReadbackRenderer;
use gpui_renderer_wgpu::{HeadlessBackend, WgpuHeadlessRenderer};
use serde::{Deserialize, Serialize};

use crate::{
    FrameStep, FrameTape, InputEvent, Rect, Selector, TreeSnapshot, count_allocs,
    input::{self, Step},
    lint::{
        FrameLinter, HoverProbe, LayoutSnapshot, LintConfig, LintInput, LintReport, Rule,
        SkippedRule, hover_targets,
    },
};

/// The time between two frames at 60 Hz.
const FRAME: Duration = Duration::from_nanos(16_666_667);
/// How many frames in a row a window may ask for before it counts as animated.
const SETTLING_FRAMES: usize = 4;

/// What a [`Host`] runs an app with.
pub struct HostOptions {
    /// Shapes and rasterizes text. The platform's own by default.
    pub text_system: Arc<dyn PlatformTextSystem>,
    /// Loads the app's assets. None by default.
    pub assets: Arc<dyn AssetSource>,
    /// What draws pixels.
    pub backend: HeadlessBackend,
}

impl HostOptions {
    /// The platform's text system, no assets, and the backend `GPUI_HEADLESS_BACKEND` names, or
    /// the best adapter if it names none.
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            text_system: gpui_platform::current_text_system(),
            assets: Arc::new(()),
            backend: HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto),
        })
    }
}

/// How much of a window [`Host::lint`] checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintScope {
    /// The rules of [`Rule::ACCESSIBILITY`], on the frame it drew last.
    #[default]
    Accessibility,
    /// Every rule that needs only that frame.
    Frame,
    /// Also what each control does when the pointer hovers it. The app sees that pointer.
    FrameAndHover,
}

/// Runs an app without a display, on a clock that only moves when asked to.
///
/// Everything happens on the calling thread. Dropping a host closes its windows.
pub struct Host {
    cx: TestAppContext,
    backend: HeadlessBackend,
    /// The windows that build accessibility trees, or `None` to let them draw as they would for
    /// a user without assistive technology.
    inspected: Option<HashSet<WindowId>>,
    elapsed: Duration,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.cx.shutdown();
    }
}

impl Host {
    /// Makes a host without any windows.
    pub fn new(options: HostOptions) -> Self {
        let backend = options.backend;
        Self {
            cx: TestAppContext::builder()
                .with_text_system(options.text_system)
                .with_assets(options.assets)
                .with_renderer_factory(move || {
                    Ok(match backend {
                        HeadlessBackend::Noop => None,
                        backend => Some(Box::new(ReadbackRenderer(Box::new(
                            WgpuHeadlessRenderer::with_backend(backend)?,
                        )))
                            as Box<dyn PlatformHeadlessRenderer>),
                    })
                })
                .build(),
            backend,
            inspected: Some(HashSet::new()),
            elapsed: Duration::ZERO,
        }
    }

    /// Reads application state without flushing effects or drawing.
    pub fn read<R>(&self, read: impl FnOnce(&App) -> R) -> R {
        self.cx.read(read)
    }

    /// Changes the app, as its `main` would before its first window, and draws until nothing is
    /// left to do.
    pub fn update<R>(&mut self, change: impl FnOnce(&mut App) -> R) -> Result<R> {
        let result = self.cx.update(change);
        self.settle()?;
        Ok(result)
    }

    /// Changes the app through a window, and draws until nothing is left to do.
    pub fn update_window<R>(
        &mut self,
        window: AnyWindowHandle,
        change: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Result<R> {
        let result = self.read_window(window, change)?;
        self.settle()?;
        Ok(result)
    }

    /// Opens a window on an entity that `build` makes, with `size` in logical pixels.
    pub fn open<V: Render>(
        &mut self,
        size: Size<Pixels>,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
    ) -> Result<AnyWindowHandle> {
        let window = self.cx.open_headless_window(size, build)?;
        self.settle()?;
        Ok(window.into())
    }

    /// The open windows.
    pub fn windows(&mut self) -> Vec<AnyWindowHandle> {
        self.cx.update(|cx| cx.windows())
    }

    /// Whether windows are rasterized, which they aren't on [`HeadlessBackend::Noop`].
    pub fn draws_pixels(&self) -> bool {
        self.backend != HeadlessBackend::Noop
    }

    /// How far the clock has moved.
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// Chooses whether windows build accessibility trees, which they do by default.
    ///
    /// GPUI caches no views meanwhile. Without trees, only [`Self::pixels`], input, the clock and
    /// [`Self::record`] work.
    pub fn set_inspected(&mut self, inspected: bool) -> Result<()> {
        if inspected == self.inspected.is_some() {
            return Ok(());
        }
        self.inspected = inspected.then(HashSet::new);
        if !inspected {
            for window in self.windows() {
                self.read_window(window, |window, _| window.set_a11y_inspected(false))?;
            }
        }
        self.settle()
    }

    /// Runs tasks and draws until nothing is left to do that doesn't wait for the clock.
    pub fn settle(&mut self) -> Result<()> {
        self.cx.run_until_parked();
        for _ in 0..SETTLING_FRAMES {
            self.inspect_new_windows()?;
            if !self.next_frame() {
                break;
            }
        }
        Ok(())
    }

    fn inspect_new_windows(&mut self) -> Result<()> {
        let windows = self.windows();
        let Some(inspected) = &mut self.inspected else {
            return Ok(());
        };
        inspected.retain(|id| windows.iter().any(|window| window.window_id() == *id));
        let new: Vec<AnyWindowHandle> = windows
            .into_iter()
            .filter(|window| inspected.insert(window.window_id()))
            .collect();
        for window in new {
            self.read_window(window, |window, _| window.set_a11y_inspected(true))?;
            self.cx.run_until_parked();
        }
        Ok(())
    }

    /// Delivers one tick to each scheduled window and drains the work it starts.
    fn next_frame(&mut self) -> bool {
        let ran = self.cx.run_frame();
        if ran {
            self.cx.run_until_parked();
        }
        ran
    }

    /// Advances virtual time and drains ready tasks without drawing any frames.
    pub fn advance_clock(&mut self, duration: Duration) {
        self.cx.advance_clock(duration);
        self.elapsed += duration;
    }

    /// Moves the clock, drawing 60 frames a second, so that timers fire and animations run.
    pub fn advance(&mut self, duration: Duration) -> Result<()> {
        let mut left = duration;
        while !left.is_zero() {
            let step = left.min(FRAME);
            left -= step;
            self.advance_clock(step);
            self.cx.run_until_parked();
            self.next_frame();
        }
        // Animated sprites move without a redraw, so the last frame shows them where they were.
        self.cx.update(|cx| cx.refresh_windows());
        self.settle()
    }

    /// The accessibility tree of the frame that `window` drew last. Fails if that frame has none.
    pub fn tree(&mut self, window: AnyWindowHandle) -> Result<TreeSnapshot> {
        self.read_window(window, |window, _| {
            let update = window
                .last_a11y_update()
                // An older frame's tree is kept after windows stop building them.
                .filter(|_| window.is_a11y_active())
                .context("the window drew no accessibility tree")?;
            Ok(TreeSnapshot::new(
                update.tree,
                |id| update.node_info(id),
                window.scale_factor(),
            ))
        })?
    }

    /// Where the only node that matches `selector` is.
    pub fn locate(&mut self, window: AnyWindowHandle, selector: &Selector) -> Result<Rect> {
        let tree = self.tree(window)?;
        match tree.find(selector).as_slice() {
            [node] => node.bounds.context("the node has no bounds"),
            nodes => bail!("{} nodes match {selector:?} instead of one", nodes.len()),
        }
    }

    /// Rasterizes the frame that `window` drew last, in device pixels.
    pub fn pixels(&mut self, window: AnyWindowHandle) -> Result<BgraImage> {
        ensure!(self.draws_pixels(), "the noop backend draws no pixels");
        self.read_window(window, |window, _| window.render_to_image())?
    }

    /// Checks the frame that `window` drew last.
    pub fn lint(
        &mut self,
        window: AnyWindowHandle,
        config: &LintConfig,
        scope: LintScope,
    ) -> Result<LintReport> {
        let mut config = config.clone();
        if scope == LintScope::Accessibility {
            config = config.only(Rule::ACCESSIBILITY);
        } else if scope == LintScope::Frame {
            config.disabled.insert(Rule::HoverLayoutShift);
        }
        let (probes, left_out) =
            if scope == LintScope::FrameAndHover && config.is_enabled(Rule::HoverLayoutShift) {
                self.probe_hover(window, config.max_hovered)?
            } else {
                (Vec::new(), 0)
            };
        let pixels = if self.draws_pixels() && config.is_enabled(Rule::LowContrast) {
            Some(self.pixels(window)?)
        } else {
            None
        };
        let mut report = self.read_window(window, |window, _| {
            let input = LintInput::from_window(window, pixels.as_ref())?;
            anyhow::Ok(FrameLinter::new(config).lint(&input, &probes))
        })??;
        if left_out > 0 {
            report.skipped.push(SkippedRule {
                rule: Rule::HoverLayoutShift,
                reason: format!("{left_out} controls weren't hovered, see max_hovered"),
            });
        }
        Ok(report)
    }

    /// Hovers up to `limit` controls and returns the layouts, and how many controls are left.
    fn probe_hover(
        &mut self,
        window: AnyWindowHandle,
        limit: usize,
    ) -> Result<(Vec<HoverProbe>, usize)> {
        let outside = point(px(-1.), px(-1.));
        let earlier = self.read_window(window, |window, _| window.mouse_position())?;
        self.move_pointer(window, outside)?;
        let targets = self.read_window(window, |window, _| {
            anyhow::Ok(hover_targets(&LintInput::from_window(window, None)?))
        })??;
        let mut probes = Vec::new();
        for (node, bounds) in targets.iter().take(limit) {
            let before = self.layout(window)?;
            let (x, y) = bounds.center();
            self.move_pointer(window, point(px(x), px(y)))?;
            let after = self.layout(window)?;
            self.move_pointer(window, outside)?;
            probes.push(HoverProbe {
                node: *node,
                before,
                after,
            });
        }
        self.move_pointer(window, earlier)?;
        Ok((probes, targets.len().saturating_sub(limit)))
    }

    fn layout(&mut self, window: AnyWindowHandle) -> Result<LayoutSnapshot> {
        self.read_window(window, |window, _| LayoutSnapshot::from_window(window))?
    }

    fn move_pointer(&mut self, window: AnyWindowHandle, position: Point<Pixels>) -> Result<()> {
        self.dispatch(window, input::move_to(position))
    }

    /// Gives input to a window, drawing after each event.
    pub fn input(&mut self, window: AnyWindowHandle, events: &[InputEvent]) -> Result<()> {
        // All of them are checked first, so that a mistake leaves the app alone.
        for step in self.input_steps(events)? {
            self.dispatch(window, step)?;
        }
        Ok(())
    }

    /// Fails if [`Self::input`] wouldn't accept the events.
    pub(crate) fn check_input(&mut self, events: &[InputEvent]) -> Result<()> {
        self.input_steps(events).map(drop)
    }

    fn input_steps(&mut self, events: &[InputEvent]) -> Result<Vec<Step>> {
        self.cx.update(|cx| {
            let steps: Vec<Vec<Step>> = events
                .iter()
                .map(|event| event.steps(cx))
                .collect::<Result<_>>()?;
            Ok(steps.into_iter().flatten().collect())
        })
    }

    fn dispatch(&mut self, window: AnyWindowHandle, step: Step) -> Result<()> {
        self.update_window(window, |window, cx| step.dispatch(window, cx))
    }

    /// Acts on a node of the accessibility tree, as assistive technology would.
    pub fn action(&mut self, window: AnyWindowHandle, request: ActionRequest) -> Result<()> {
        self.update_window(window, |window, cx| window.perform_a11y_action(request, cx))
    }

    /// Resizes a window, as the user would. `size` is in logical pixels.
    pub fn resize(&mut self, window: AnyWindowHandle, size: Size<Pixels>) -> Result<()> {
        self.ensure_open(window)?;
        self.cx
            .platform()
            .window(window)
            .expect("open simulated window")
            .simulate_resize(size);
        self.settle()
    }

    /// Moves a window to a display with another scale factor. Its logical size stays.
    pub fn set_scale_factor(&mut self, window: AnyWindowHandle, scale_factor: f32) -> Result<()> {
        self.ensure_open(window)?;
        self.cx
            .platform()
            .window(window)
            .expect("open simulated window")
            .simulate_scale_factor_change(scale_factor);
        self.settle()
    }

    /// Changes the system's appearance, as a window sees it.
    pub fn set_appearance(
        &mut self,
        window: AnyWindowHandle,
        appearance: WindowAppearance,
    ) -> Result<()> {
        self.ensure_open(window)?;
        self.cx
            .platform()
            .window(window)
            .expect("open simulated window")
            .simulate_appearance_change(appearance);
        self.settle()
    }

    /// Hides a window from the user or shows it again, as a change of workspace does.
    pub fn set_visibility(
        &mut self,
        window: AnyWindowHandle,
        visibility: WindowVisibility,
    ) -> Result<()> {
        self.ensure_open(window)?;
        self.cx
            .platform()
            .window(window)
            .expect("open simulated window")
            .simulate_visibility_change(visibility);
        self.settle()
    }

    /// Mirrors a window, as for a locale written from right to left.
    pub fn set_mirrored(&mut self, window: AnyWindowHandle, mirrored: bool) -> Result<()> {
        self.update_window(window, |window, _| window.set_layout_mirrored(mirrored))
    }

    /// Runs `step` on a window with all work it causes, and records on `tape` what that drew and
    /// allocated on this thread. Rasterizing isn't part of a step.
    ///
    /// How long a draw takes doesn't change what it allocates, up to an hour, in the windows that
    /// are open when the step begins. A window that the step opens has no such guarantee.
    pub fn record(
        &mut self,
        window: AnyWindowHandle,
        tape: &mut FrameTape,
        step: impl FnOnce(&mut Window, &mut App),
    ) -> Result<()> {
        // A step can draw every window. Reserve their statistics in the same
        // update that reads the previous frame ID.
        let before = self.cx.update(|cx| {
            cx.reserve_all_window_frame_statistics();
            window.update(cx, |_, window, _| window.rendered_frame_id())
        })?;
        let (outcome, allocated) = count_allocs(|| {
            self.read_window(window, step)?;
            self.cx.run_until_parked_with_frame();
            anyhow::Ok(())
        });
        outcome?;
        let step = self.read_window(window, |window, _| {
            let scene = window.rendered_scene();
            let cache = window.frame_cache_stats();
            FrameStep {
                drew: window.rendered_frame_id() != before,
                cached_hits: cache.hits,
                cached_misses: cache.misses,
                allocs: allocated.allocs,
                alloc_bytes: allocated.bytes,
                a11y_nodes: window
                    .last_a11y_update()
                    .filter(|_| window.is_a11y_active())
                    .map_or(0, |update| update.tree.nodes.len()),
                quads: scene.quads.len(),
                sprites: scene.monochrome_sprites.len()
                    + scene.subpixel_sprites.len()
                    + scene.polychrome_sprites.len(),
            }
        })?;
        tape.record(step)?;
        Ok(())
    }

    /// Closes a window.
    pub fn close(&mut self, window: AnyWindowHandle) -> Result<()> {
        self.update_window(window, |window, _| window.remove_window())
    }

    /// Closes every window. Fails if the app keeps opening new ones.
    pub fn close_all(&mut self) -> Result<()> {
        for _ in 0..SETTLING_FRAMES {
            let windows = self.windows();
            if windows.is_empty() {
                return Ok(());
            }
            for window in windows {
                // Closing another window may have closed this one.
                let _ = self.read_window(window, |window, _| window.remove_window());
                self.cx.run_until_parked();
            }
        }
        ensure!(
            self.windows().is_empty(),
            "the app opens new windows when its windows close"
        );
        Ok(())
    }

    fn ensure_open(&mut self, window: AnyWindowHandle) -> Result<()> {
        self.read_window(window, |_, _| ())
    }

    fn read_window<R>(
        &mut self,
        window: AnyWindowHandle,
        read: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> Result<R> {
        self.cx
            .update_window(window, |_, window, cx| read(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        panic::{AssertUnwindSafe, catch_unwind},
        rc::Rc,
    };

    use gpui::{
        Context, InteractiveElement as _, IntoElement, Role, SharedString,
        StatefulInteractiveElement as _, div, size,
    };

    use super::*;
    use crate::{FractionalTextSystem, inspect::Session};

    struct Label(SharedString);

    impl Render for Label {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("label")
                .role(Role::Label)
                .aria_label(self.0.clone())
        }
    }

    fn host() -> Host {
        Host::new(HostOptions {
            text_system: Arc::new(FractionalTextSystem::new(8., 20.)),
            assets: Arc::new(()),
            backend: HeadlessBackend::Noop,
        })
    }

    #[test]
    fn dropping_the_host_awaits_app_shutdown_once() -> Result<()> {
        let mut completions = Vec::new();
        for (close_all, quit_first) in [(false, false), (true, false), (false, true)] {
            let mut host = host();
            host.open(size(px(100.), px(100.)), |_, cx| {
                cx.new(|_| Label("Main".into()))
            })?;
            let finished = Rc::new(Cell::new(0));
            host.update(|cx| {
                let finished = finished.clone();
                cx.on_app_quit(move |cx| {
                    let timer = cx.background_executor().timer(Duration::from_millis(1));
                    let finished = finished.clone();
                    async move {
                        timer.await;
                        finished.set(finished.get() + 1);
                    }
                })
                .detach();
            })?;
            if close_all {
                host.close_all()?;
            }
            if quit_first {
                host.update(|cx| cx.quit())?;
                assert_eq!(finished.get(), 1);
                // A second shutdown would also close windows opened since the first.
                let reopened = host
                    .cx
                    .open_headless_window(size(px(100.), px(100.)), |_, cx| {
                        cx.new(|_| Label("Reopened".into()))
                    })?;
                let clone = host.cx.clone();
                drop(host);
                assert!(clone.platform().window(reopened.into()).is_some());
            } else {
                drop(host);
            }
            completions.push(finished.get());
        }
        assert_eq!(
            completions,
            [1, 1, 1],
            "direct, after close_all, after quit"
        );
        Ok(())
    }

    fn observe_host_shutdown(host: &mut Host) -> Result<Rc<Cell<(usize, usize)>>> {
        let calls = Rc::new(Cell::new((0, 0)));
        host.update(|cx| {
            let calls = calls.clone();
            cx.on_app_quit(move |cx| {
                let (started, finished) = calls.get();
                calls.set((started + 1, finished));
                let calls = calls.clone();
                let timer = cx.background_executor().timer(Duration::from_millis(1));
                async move {
                    timer.await;
                    let (started, finished) = calls.get();
                    calls.set((started, finished + 1));
                }
            })
            .detach();
        })?;
        Ok(calls)
    }

    #[test]
    fn dropping_the_host_during_read_defers_shutdown() -> Result<()> {
        let mut host = host();
        let calls = observe_host_shutdown(&mut host)?;
        let app = host.read(App::to_async);
        app.try_read(|_| {
            app.try_read(|_| {
                drop(host);
                assert_eq!(calls.get(), (0, 0));
            })
            .unwrap();
            assert_eq!(calls.get(), (0, 0));
        })?;
        assert_eq!(calls.get(), (1, 1));
        Ok(())
    }

    #[test]
    fn dropping_the_host_during_update_defers_shutdown() -> Result<()> {
        let mut host = host();
        let calls = observe_host_shutdown(&mut host)?;
        let app = host.read(App::to_async);
        app.try_update(|_| {
            drop(host);
            assert_eq!(calls.get(), (0, 0));
        })?;
        assert_eq!(calls.get(), (1, 1));
        Ok(())
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "the test thread waits for a child process proving an unwind cannot abort"
    )]
    fn is_shutdown_unwind_child(test: &str, marker: &str) -> Result<bool> {
        const CHILD: &str = "GPUI_DEVTOOLS_SHUTDOWN_UNWIND_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return Ok(true);
        }

        // A double panic in Drop would abort the test binary.
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(0),
            "shutdown child exited with {}\n{}\n{}",
            output.status,
            stdout,
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(stdout.contains(marker));
        print!("{stdout}");
        Ok(false)
    }

    #[test]
    fn deferred_shutdown_preserves_the_original_panic() -> Result<()> {
        if !is_shutdown_unwind_child(
            "host::tests::deferred_shutdown_preserves_the_original_panic",
            "primary preserved",
        )? {
            return Ok(());
        }

        let mut h = host();
        let scheduler = Arc::downgrade(h.cx.scheduler());
        let handle = h.cx.application_handle().clone();
        let snapshot = h.read(App::leak_detector_snapshot);
        let observed = Rc::new(Cell::new(None));
        let entity = h.update(|cx| {
            let observed = observed.clone();
            cx.new(|cx| {
                cx.on_app_quit(move |value, _| {
                    observed.set(Some(*value));
                    async {}
                })
                .detach();
                0
            })
        })?;
        let calls = observe_host_shutdown(&mut h)?;
        let app = h.read(App::to_async);
        let retained = &entity;
        let panic = catch_unwind(AssertUnwindSafe(|| {
            app.try_update(|cx| {
                retained.update(cx, |value, _| {
                    *value = 7;
                    drop(h);
                    panic!("primary");
                });
            })
        }))
        .expect_err("the entity update panicked");
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"primary"));
        assert_eq!(observed.get(), Some(7));
        assert_eq!(calls.get(), (1, 1));
        drop(entity);
        handle.read(|app| app.assert_no_new_leaks(&snapshot));
        drop(app);
        drop(handle);
        assert!(scheduler.upgrade().is_none());
        println!("primary preserved; entity restored; cleanup completed once; runtime released");

        let mut h = host();
        h.update(|cx| {
            cx.on_app_quit(|_| async { panic!("secondary") }).detach();
        })?;
        let app = h.read(App::to_async);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            app.try_update(|_| {
                drop(h);
                panic!("primary");
            })
        }))
        .expect_err("the app update panicked");
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"primary"));
        println!("primary preserved after a quit observer panicked");
        Ok(())
    }

    #[test]
    fn deferred_shutdown_propagates_observer_panic_on_normal_return() -> Result<()> {
        let mut h = host();
        h.update(|cx| {
            cx.on_app_quit(|_| async { panic!("observer") }).detach();
        })?;
        let app = h.read(App::to_async);
        let panic = catch_unwind(AssertUnwindSafe(|| app.try_update(|_| drop(h))))
            .expect_err("the quit observer panic must propagate");
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"observer"));
        Ok(())
    }

    fn host_with_panicking_quit_observer() -> Result<(Host, Rc<Cell<bool>>)> {
        let mut host = host();
        let called = Rc::new(Cell::new(false));
        let observed = called.clone();
        host.update(|cx| {
            cx.on_app_quit(move |_| -> std::future::Ready<()> {
                observed.set(true);
                panic!("secondary");
            })
            .detach();
        })?;
        Ok((host, called))
    }

    #[test]
    fn immediate_shutdown_preserves_the_original_panic() -> Result<()> {
        let marker = "primary preserved after immediate shutdown observer panicked";
        if !is_shutdown_unwind_child(
            "host::tests::immediate_shutdown_preserves_the_original_panic",
            marker,
        )? {
            return Ok(());
        }

        let (host, observer_called) = host_with_panicking_quit_observer()?;
        let scheduler = Arc::downgrade(host.cx.scheduler());
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _host = host;
            panic!("primary");
        }))
        .expect_err("the host scope panicked");
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"primary"));
        assert!(observer_called.get());
        assert!(scheduler.upgrade().is_none());
        println!("{marker}");
        Ok(())
    }

    #[test]
    fn immediate_shutdown_propagates_observer_panic_on_normal_return() -> Result<()> {
        let (host, observer_called) = host_with_panicking_quit_observer()?;
        let panic = catch_unwind(AssertUnwindSafe(|| drop(host)))
            .expect_err("the quit observer panic must propagate");
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"secondary"));
        assert!(observer_called.get());
        Ok(())
    }

    #[test]
    fn dropping_the_host_after_direct_shutdown_preserves_reopened_windows() -> Result<()> {
        let mut host = host();
        host.open(size(px(100.), px(100.)), |_, cx| {
            cx.new(|_| Label("Main".into()))
        })?;
        let calls = observe_host_shutdown(&mut host)?;
        host.update(App::shutdown)?;
        assert_eq!(calls.get(), (1, 1));

        let reopened = host
            .cx
            .open_headless_window(size(px(100.), px(100.)), |_, cx| {
                cx.new(|_| Label("Reopened".into()))
            })?;
        let clone = host.cx.clone();
        drop(host);
        assert!(clone.platform().window(reopened.into()).is_some());

        clone.update(|cx| cx.quit());
        clone.run_until_parked();
        assert!(clone.platform().window(reopened.into()).is_some());
        assert_eq!(calls.get(), (1, 1));
        Ok(())
    }

    #[test]
    fn only_open_windows_count_as_inspected() -> Result<()> {
        let mut host = host();
        let size = size(px(100.), px(100.));
        let main = host.open(size, |_, cx| cx.new(|_| Label("Main".into())))?;
        for _ in 0..5 {
            let dialog = host.open(size, |_, cx| cx.new(|_| Label("Dialog".into())))?;
            assert_eq!(host.inspected.as_ref().map(HashSet::len), Some(2));
            // The app closes the dialog itself.
            host.update(|cx| dialog.update(cx, |_, window, _| window.remove_window()))??;
            assert_eq!(host.inspected, Some(HashSet::from([main.window_id()])));
        }
        host.tree(main)?;
        Ok(())
    }

    #[test]
    fn a_tree_from_before_the_last_frame_is_never_returned() -> Result<()> {
        let mut host = host();
        let mut label = None;
        let window = host.open(size(px(100.), px(100.)), |_, cx| {
            let entity = cx.new(|_| Label("Old".into()));
            label = Some(entity.clone());
            entity
        })?;
        let label = label.context("the window was built")?;
        let named = |name: &str| Selector {
            name: Some(name.into()),
            ..Selector::default()
        };
        host.locate(window, &named("Old"))?;

        host.set_inspected(false)?;
        host.update(|cx| {
            label.update(cx, |label, cx| {
                label.0 = "New".into();
                cx.notify();
            })
        })?;
        assert!(host.tree(window).is_err());
        assert!(host.locate(window, &named("Old")).is_err());
        assert!(Session::new(&mut host).call("tree", None).is_err());

        host.set_inspected(true)?;
        host.locate(window, &named("New"))?;
        assert!(host.tree(window)?.find(&named("Old")).is_empty());
        Ok(())
    }
}
