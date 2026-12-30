//! Windows for platforms that run without a display server or GPU.
//!
//! Layout, text shaping and entity plumbing run normally, `draw` discards the scene, and the
//! sprite atlas hands out tiles without uploading pixels. With a renderer, the atlas holds real
//! pixels and [`Window::render_to_image`](crate::Window::render_to_image) draws the scene. A timer stands in for the compositor's
//! frame callbacks. This lets command-line tools drive real `Window`-based code paths.

use crate::{
    BackgroundExecutor, Bounds, Capslock, DispatchEventResult, ForegroundExecutor,
    FrameRequestSource, GpuSpecs, HeadlessAtlas, Modifiers, Pixels, PlatformAtlas, PlatformDisplay,
    PlatformInput, PlatformInputHandler, PlatformWindow, Point, PromptButton, PromptLevel,
    RequestFrameOptions, Scene, Size, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowParams, WindowVisibility,
};
#[cfg(any(test, feature = "headless-renderer"))]
use crate::{DevicePixels, HeadlessRendererFactory, PlatformHeadlessRenderer, TrimLevel};
use futures::channel::oneshot;
use gpui_scheduler::Instant;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    time::Duration,
};

/// The time between frames of a window that keeps requesting them.
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Opens windows that lay out and draw on a timer, without showing anything.
///
/// Platforms use this to open windows while they have no display server or GPU.
pub struct HeadlessWindows {
    #[cfg(any(test, feature = "headless-renderer"))]
    renderer_factory: Option<HeadlessRendererFactory>,
    foreground_executor: ForegroundExecutor,
    background_executor: BackgroundExecutor,
    /// Cloned into every open window, so its count tells whether windows are open.
    lease: Rc<()>,
}

impl HeadlessWindows {
    /// Creates an opener whose windows run their callbacks on `foreground_executor` and take
    /// their frame timers from `background_executor`.
    pub fn new(
        foreground_executor: ForegroundExecutor,
        background_executor: BackgroundExecutor,
    ) -> Self {
        Self {
            #[cfg(any(test, feature = "headless-renderer"))]
            renderer_factory: None,
            foreground_executor,
            background_executor,
            lease: Rc::new(()),
        }
    }

    /// Asks `renderer_factory` for a renderer for each window opened from now on. It draws only
    /// when the window is rendered to an image.
    #[cfg(any(test, feature = "headless-renderer"))]
    pub fn with_renderer(mut self, renderer_factory: HeadlessRendererFactory) -> Self {
        self.renderer_factory = Some(renderer_factory);
        self
    }

    /// Whether no window opened here is still open.
    pub fn is_empty(&self) -> bool {
        Rc::strong_count(&self.lease) == 1
    }

    /// Opens a window that keeps `appearance` for its lifetime. Fails if its renderer can't be
    /// created.
    pub fn open(
        &self,
        params: WindowParams,
        appearance: WindowAppearance,
    ) -> anyhow::Result<Box<dyn PlatformWindow>> {
        #[cfg(any(test, feature = "headless-renderer"))]
        let renderer = match &self.renderer_factory {
            Some(create_renderer) => create_renderer()?,
            None => None,
        };
        let sprite_atlas: Rc<dyn PlatformAtlas> = cfg_select! {
            any(test, feature = "headless-renderer") => match &renderer {
                Some(renderer) => renderer.sprite_atlas(),
                None => Rc::new(HeadlessAtlas::default()),
            },
            _ => Rc::new(HeadlessAtlas::default()),
        };
        Ok(Box::new(HeadlessWindow {
            #[cfg(any(test, feature = "headless-renderer"))]
            renderer: RefCell::new(renderer),
            foreground_executor: self.foreground_executor.clone(),
            background_executor: self.background_executor.clone(),
            appearance,
            sprite_atlas,
            state: Rc::new(RefCell::new(HeadlessWindowState {
                window_bounds: params.window_bounds,
                title: params
                    .titlebar
                    .and_then(|titlebar| titlebar.title)
                    .map(|title| title.to_string())
                    .unwrap_or_default(),
                input_handler: None,
                frame_scheduled: false,
                last_frame: None,
                on_request_frame: None,
                on_resize: None,
                on_moved: None,
            })),
            _lease: self.lease.clone(),
        }))
    }
}

struct HeadlessWindow {
    #[cfg(any(test, feature = "headless-renderer"))]
    renderer: RefCell<Option<Box<dyn PlatformHeadlessRenderer>>>,
    foreground_executor: ForegroundExecutor,
    background_executor: BackgroundExecutor,
    appearance: WindowAppearance,
    sprite_atlas: Rc<dyn PlatformAtlas>,
    state: Rc<RefCell<HeadlessWindowState>>,
    _lease: Rc<()>,
}

struct HeadlessWindowState {
    window_bounds: WindowBounds,
    title: String,
    input_handler: Option<PlatformInputHandler>,
    frame_scheduled: bool,
    last_frame: Option<Instant>,
    on_request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    on_resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    on_moved: Option<Box<dyn FnMut()>>,
}

type CallbackSlot<F> = fn(&mut HeadlessWindowState) -> &mut Option<Box<F>>;

/// Runs a callback without borrowing the state, since it can call back into the window.
fn with_callback<F: ?Sized>(
    state: &RefCell<HeadlessWindowState>,
    slot: CallbackSlot<F>,
    call: impl FnOnce(&mut F),
) {
    let callback = slot(&mut state.borrow_mut()).take();
    if let Some(mut callback) = callback {
        call(&mut callback);
        slot(&mut state.borrow_mut()).get_or_insert(callback);
    }
}

/// Delivers one frame, no sooner than [`FRAME_INTERVAL`] after the last. Does nothing if a frame
/// is already on its way, so an idle window costs nothing.
fn schedule_frame(
    foreground: &ForegroundExecutor,
    background: &BackgroundExecutor,
    window: &Weak<RefCell<HeadlessWindowState>>,
) {
    let Some(state) = window.upgrade() else {
        return;
    };
    let last_frame = {
        let mut state = state.borrow_mut();
        if std::mem::replace(&mut state.frame_scheduled, true) {
            return;
        }
        state.last_frame
    };
    let background = background.clone();
    let window = window.clone();
    foreground
        .spawn(async move {
            if let Some(last_frame) = last_frame {
                let elapsed = background.now().saturating_duration_since(last_frame);
                background
                    .timer(FRAME_INTERVAL.saturating_sub(elapsed))
                    .await;
            }
            let Some(state) = window.upgrade() else {
                return;
            };
            {
                let mut state = state.borrow_mut();
                state.frame_scheduled = false;
                state.last_frame = Some(background.now());
            }
            with_callback(
                &state,
                |state| &mut state.on_request_frame,
                |callback| {
                    callback(RequestFrameOptions {
                        signal_source: FrameRequestSource::LocalSchedule,
                        ..Default::default()
                    })
                },
            );
        })
        .detach();
}

impl HeadlessWindow {
    /// Applies new bounds and reports the resize or move outside the current update.
    fn change_bounds(&self, bounds: Bounds<Pixels>) {
        let previous = {
            let mut state = self.state.borrow_mut();
            let current = match &mut state.window_bounds {
                WindowBounds::Windowed(bounds)
                | WindowBounds::Maximized(bounds)
                | WindowBounds::Fullscreen(bounds) => bounds,
            };
            std::mem::replace(current, bounds)
        };
        if previous.size != bounds.size {
            self.report_resize();
        } else if previous.origin != bounds.origin {
            let state = Rc::downgrade(&self.state);
            self.foreground_executor
                .spawn(async move {
                    if let Some(state) = state.upgrade() {
                        with_callback(&state, |state| &mut state.on_moved, |callback| callback());
                    }
                })
                .detach();
        }
    }

    fn report_resize(&self) {
        let state = Rc::downgrade(&self.state);
        let scale_factor = self.scale_factor();
        self.foreground_executor
            .spawn(async move {
                if let Some(state) = state.upgrade() {
                    let size = state.borrow().window_bounds.get_bounds().size;
                    with_callback(
                        &state,
                        |state| &mut state.on_resize,
                        |callback| callback(size, scale_factor),
                    );
                }
            })
            .detach();
    }

    /// Switches between modes, all of which keep the same bounds without a display to fill.
    fn change_mode(&self, change: fn(WindowBounds) -> WindowBounds) {
        {
            let mut state = self.state.borrow_mut();
            state.window_bounds = change(state.window_bounds);
        }
        self.report_resize();
    }
}

// Headless windows are not backed by a native window.
impl HasWindowHandle for HeadlessWindow {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, HandleError> {
        Err(HandleError::NotSupported)
    }
}

impl HasDisplayHandle for HeadlessWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::NotSupported)
    }
}

impl PlatformWindow for HeadlessWindow {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn request_decorations(&self, _decorations: crate::WindowDecorations) {}

    crate::if_x11! {
        fn map_window(&mut self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    crate::if_wayland! {
        fn set_exclusive_zone(&self, _zone: Pixels) {}
        fn set_exclusive_edge(&self, _edge: crate::layer_shell::Anchor) {}
        fn set_client_corner_radii(&self, _radii: crate::Corners<Pixels>) {}
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.window_bounds().get_bounds()
    }

    fn is_maximized(&self) -> bool {
        match self.window_bounds() {
            WindowBounds::Maximized(_) => true,
            WindowBounds::Windowed(_) | WindowBounds::Fullscreen(_) => false,
        }
    }

    fn window_bounds(&self) -> WindowBounds {
        self.state.borrow().window_bounds
    }

    fn content_size(&self) -> Size<Pixels> {
        self.bounds().size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        self.change_bounds(Bounds::new(self.bounds().origin, size));
    }

    fn set_bounds(&mut self, bounds: Bounds<Pixels>, _display_id: Option<crate::DisplayId>) {
        if !self.is_fullscreen() {
            self.change_bounds(bounds);
        }
    }

    fn scale_factor(&self) -> f32 {
        1.0
    }

    fn appearance(&self) -> WindowAppearance {
        self.appearance
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn mouse_position(&self) -> Point<Pixels> {
        Point::default()
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }

    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.state.borrow_mut().input_handler.take()
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        // Fall back to GPUI's rendered prompts.
        None
    }

    fn activate(&self) {}

    fn is_active(&self) -> bool {
        false
    }

    fn visibility(&self) -> WindowVisibility {
        // `draw` discards every scene.
        WindowVisibility::Hidden
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn set_background_appearance(&self, _background: WindowBackgroundAppearance) {}

    fn get_title(&self) -> String {
        self.state.borrow().title.clone()
    }

    fn set_title(&mut self, title: &str) {
        self.state.borrow_mut().title = title.to_owned();
    }

    fn minimize(&self) {}

    fn zoom(&self) {
        self.change_mode(|bounds| match bounds {
            WindowBounds::Windowed(bounds) => WindowBounds::Maximized(bounds),
            WindowBounds::Maximized(bounds) => WindowBounds::Windowed(bounds),
            WindowBounds::Fullscreen(bounds) => WindowBounds::Fullscreen(bounds),
        });
    }

    fn toggle_fullscreen(&self) {
        self.change_mode(|bounds| match bounds {
            WindowBounds::Windowed(bounds) | WindowBounds::Maximized(bounds) => {
                WindowBounds::Fullscreen(bounds)
            }
            WindowBounds::Fullscreen(bounds) => WindowBounds::Windowed(bounds),
        });
    }

    fn applies_initial_window_bounds(&self) -> bool {
        true
    }

    fn is_fullscreen(&self) -> bool {
        match self.window_bounds() {
            WindowBounds::Fullscreen(_) => true,
            WindowBounds::Windowed(_) | WindowBounds::Maximized(_) => false,
        }
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let foreground = self.foreground_executor.clone();
        let background = self.background_executor.clone();
        let window = Rc::downgrade(&self.state);
        Some(Rc::new(move || {
            schedule_frame(&foreground, &background, &window)
        }))
    }

    fn schedule_frame(&self) {
        schedule_frame(
            &self.foreground_executor,
            &self.background_executor,
            &Rc::downgrade(&self.state),
        );
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.state.borrow_mut().on_request_frame = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.state.borrow_mut().on_resize = Some(callback);
    }

    // No user or window manager acts on a headless window, so nothing drives these callbacks.
    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.state.borrow_mut().on_moved = Some(callback);
    }

    fn on_input(&self, _callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {}

    fn on_active_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}

    fn on_visibility_change(&self, _callback: Box<dyn FnMut(WindowVisibility)>) {}

    fn on_hover_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}

    fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn on_should_close(&self, _callback: Box<dyn FnMut() -> bool>) {}

    fn on_close(&self, _callback: Box<dyn FnOnce()>) {}

    #[cfg(target_os = "windows")]
    fn on_hit_test_window_control(
        &self,
        _callback: Box<dyn FnMut() -> Option<crate::WindowControlArea>>,
    ) {
    }

    fn on_appearance_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn draw(&self, _scene: &Scene) -> crate::DrawOutcome {
        crate::DrawOutcome::Presented
    }

    #[cfg(any(test, feature = "headless-renderer"))]
    fn trim_memory(&self, level: TrimLevel) {
        if let Some(renderer) = self.renderer.borrow_mut().as_mut() {
            renderer.trim_memory(level);
        }
    }

    #[cfg(any(test, feature = "headless-renderer"))]
    fn render_to_image(&self, scene: &Scene) -> anyhow::Result<crate::BgraImage> {
        let size: Size<DevicePixels> = self.content_size().to_device_pixels(self.scale_factor());
        match self.renderer.borrow_mut().as_mut() {
            Some(renderer) => renderer.render_scene_to_image(scene, size),
            None => anyhow::bail!("this headless window has no renderer"),
        }
    }

    fn sprite_atlas(&self) -> Rc<dyn PlatformAtlas> {
        self.sprite_atlas.clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TestAppContext, TitlebarOptions, WindowDecorations, WindowKind, point, px, size};
    use std::cell::Cell;

    fn headless_windows(cx: &TestAppContext) -> HeadlessWindows {
        HeadlessWindows::new(cx.foreground_executor().clone(), cx.executor())
    }

    fn open(windows: &HeadlessWindows, window_bounds: WindowBounds) -> Box<dyn PlatformWindow> {
        windows
            .open(
                WindowParams {
                    window_bounds,
                    window_background: WindowBackgroundAppearance::Opaque,
                    window_decorations: WindowDecorations::Server,
                    titlebar: Some(TitlebarOptions {
                        title: Some("initial".into()),
                        ..Default::default()
                    }),
                    kind: WindowKind::Normal,
                    is_movable: true,
                    app_owns_titlebar_drag: false,
                    is_resizable: true,
                    is_minimizable: true,
                    focus: false,
                    show: false,
                    display_id: None,
                    window_min_size: None,
                    app_id: None,
                    icon: None,
                    #[cfg(target_os = "macos")]
                    tabbing_identifier: None,
                    #[cfg(target_os = "macos")]
                    use_display_p3: false,
                },
                WindowAppearance::Light,
            )
            .expect("no renderer can fail")
    }

    #[crate::test]
    fn frames_are_coalesced_paced_and_stop_when_idle(cx: &mut TestAppContext) {
        let window = open(
            &headless_windows(cx),
            WindowBounds::Windowed(Bounds::default()),
        );
        let frames = Rc::new(Cell::new(0));
        window.on_request_frame(Box::new({
            let frames = frames.clone();
            move |_| frames.set(frames.get() + 1)
        }));
        let wake = window.frame_waker().unwrap();

        cx.advance_clock(FRAME_INTERVAL * 3);
        assert_eq!(frames.get(), 0, "nothing requested a frame");

        window.schedule_frame();
        wake();
        cx.run_until_parked();
        assert_eq!(frames.get(), 1);

        wake();
        cx.run_until_parked();
        assert_eq!(frames.get(), 1, "the next frame waits for the interval");
        cx.advance_clock(FRAME_INTERVAL);
        assert_eq!(frames.get(), 2);

        cx.advance_clock(FRAME_INTERVAL * 3);
        assert_eq!(frames.get(), 2, "an idle window gets no frames");

        window.schedule_frame();
        drop(window);
        cx.advance_clock(FRAME_INTERVAL);
        assert_eq!(frames.get(), 2, "a closed window gets no frames");
    }

    #[crate::test]
    fn sizes_and_modes_are_kept_and_reported(cx: &mut TestAppContext) {
        let bounds = Bounds::new(point(px(1.), px(2.)), size(px(30.), px(40.)));
        let mut window = open(&headless_windows(cx), WindowBounds::Fullscreen(bounds));
        let sizes = Rc::new(RefCell::new(Vec::new()));
        window.on_resize(Box::new({
            let sizes = sizes.clone();
            move |size, scale_factor| sizes.borrow_mut().push((size, scale_factor))
        }));
        assert!(window.is_fullscreen());
        assert!(window.applies_initial_window_bounds());

        window.toggle_fullscreen();
        assert_eq!(window.window_bounds(), WindowBounds::Windowed(bounds));
        window.zoom();
        assert!(window.is_maximized());
        window.zoom();
        assert_eq!(window.window_bounds(), WindowBounds::Windowed(bounds));
        cx.run_until_parked();
        sizes.borrow_mut().clear();

        let resized = size(px(70.), px(80.));
        window.resize(resized);
        assert_eq!(sizes.borrow().len(), 0, "reported outside the update");
        cx.run_until_parked();
        assert_eq!(*sizes.borrow(), [(resized, 1.)]);
        assert_eq!(window.content_size(), resized);

        window.resize(resized);
        cx.run_until_parked();
        assert_eq!(sizes.borrow().len(), 1, "an unchanged size is not reported");
    }

    #[crate::test]
    fn windows_keep_the_title_and_appearance_they_opened_with(cx: &mut TestAppContext) {
        let bounds = WindowBounds::Windowed(Bounds::default());
        let mut window = open(&headless_windows(cx), bounds);
        assert_eq!(window.appearance(), WindowAppearance::Light);
        assert_eq!(window.get_title(), "initial");
        window.set_title("");
        assert_eq!(window.get_title(), "");
    }

    #[crate::test]
    fn open_windows_are_tracked(cx: &mut TestAppContext) {
        let windows = headless_windows(cx);
        assert!(windows.is_empty());
        let window = open(&windows, WindowBounds::Windowed(Bounds::default()));
        assert!(!windows.is_empty());
        drop(window);
        assert!(windows.is_empty());
    }
}
