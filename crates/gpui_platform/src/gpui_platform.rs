//! Convenience crate that re-exports GPUI's platform traits and the
//! `current_platform` constructor so consumers don't need `#[cfg]` gating.

pub use gpui::Platform;

#[cfg(target_family = "wasm")]
pub use gpui_platform_web::WebBackendPreference;

use std::rc::Rc;

/// Returns a background executor for the current platform.
pub fn background_executor() -> gpui::BackgroundExecutor {
    current_platform(true)
        .foreground_executor()
        .background_executor()
}

pub fn application() -> gpui::Application {
    gpui::Application::with_platform(current_platform(false))
}

/// Returns an app that runs without a display server.
///
/// Its windows lay out, shape text and run frames on a timer, but show nothing and receive no
/// input from the system. Send them input with [`gpui::Window::dispatch_event`].
///
/// Enable the `text-system`, `wayland` or `x11` feature to shape text. Without them, every
/// character has the same width.
///
/// With the `headless-renderer` feature on Linux, `GPUI_HEADLESS_BACKEND` lets
/// `gpui::Window::render_to_image` draw these windows offscreen: `software` on the CPU, `hardware`
/// on a GPU and `auto` on whichever works. If it is `noop` or unset, no graphics driver is loaded.
pub fn headless() -> gpui::Application {
    gpui::Application::with_platform(current_platform(true))
}

/// Returns a Linux app that may switch among `allowed_modes`.
///
/// It starts windowed in the process's own environment, or headless if that names no allowed
/// display server. Set another initial mode with [`gpui::Application::with_windowing`], and
/// switch later with [`gpui::App::request_windowing`].
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd", target_os = "illumos"),
    not(target_env = "ohos")
))]
pub fn linux(allowed_modes: gpui::WindowingModes) -> gpui::Application {
    gpui::Application::with_platform(gpui_platform_linux::linux_platform(allowed_modes))
}

#[cfg(target_family = "wasm")]
pub fn application_with_web_backend(backend_preference: WebBackendPreference) -> gpui::Application {
    let platform = Rc::new(gpui_platform_web::WebPlatform::new_with_backend(
        true,
        backend_preference,
    ));
    gpui::Application::with_platform(platform)
}

/// Unlike `application`, this function returns a single-threaded web application.
#[cfg(target_family = "wasm")]
pub fn single_threaded_web() -> gpui::Application {
    let platform = Rc::new(gpui_platform_web::WebPlatform::new(false));
    gpui::Application::with_platform(platform)
}

/// Initializes panic hooks and logging for the web platform.
/// Call this before running the application in a wasm_bindgen entrypoint.
#[cfg(target_family = "wasm")]
pub fn web_init() {
    console_error_panic_hook::set_once();
    gpui_platform_web::init_logging();
}

/// Takes `XDG_ACTIVATION_TOKEN` and `WAYLAND_SOCKET` out of the environment for the platform to use.
///
/// Callers must uphold the single-thread precondition: call on the main thread before starting any
/// thread. Skips work only when `GPUI_HEADLESS` or `ZED_HEADLESS` is set; callers that construct a
/// headless platform via `current_platform(true)` without those variables should not call it. An
/// app that starts threads before [`prewarm_gpu`] needs it; otherwise [`prewarm_gpu`] or the
/// platform does this work.
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd"),
    not(target_env = "ohos")
))]
pub fn take_startup_environment() {
    gpui_platform_linux::take_startup_environment();
}

/// Call at the top of `main` so Vulkan and fontconfig setup overlap the app's own startup work.
/// Call [`take_startup_environment`] first if the app starts threads before this.
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd"),
    not(target_env = "ohos")
))]
pub fn prewarm_gpu() {
    gpui_platform_linux::prewarm_gpu();
}

/// Resolves a fontconfig family query (such as `"monospace"`) via the prewarmed process fontconfig.
#[cfg(all(
    any(target_os = "linux", target_os = "freebsd"),
    not(target_env = "ohos")
))]
pub fn match_fontconfig_family(query: &str) -> Option<String> {
    gpui_platform_linux::match_fontconfig_family(query)
}

/// Returns the default [`Platform`] for the current OS.
pub fn current_platform(headless: bool) -> Rc<dyn Platform> {
    cfg_select! {
        target_os = "ios" => gpui_platform_ios::current_platform(headless),
        target_os = "macos" => Rc::new(gpui_platform_macos::MacPlatform::new(headless)),
        target_os = "windows" => Rc::new(
            gpui_platform_windows::WindowsPlatform::new(headless)
                .expect("failed to initialize Windows platform"),
        ),
        all(
            any(target_os = "linux", target_os = "freebsd", target_os = "illumos"),
            not(target_env = "ohos")
        ) => gpui_platform_linux::current_platform(headless),
        target_family = "wasm" => {
            let _ = headless;
            Rc::new(gpui_platform_web::WebPlatform::new_with_backend(
                true,
                gpui_platform_web::WebBackendPreference::Auto,
            ))
        },
    }
}

/// Returns a platform for `gpui::VisualTestAppContext`, which opens windows without running the
/// platform's event loop.
///
/// On Linux and FreeBSD, windows belong to the Wayland or X11 display the environment names.
/// Without one, or with `GPUI_HEADLESS_BACKEND` set, they are drawn offscreen. Unlike
/// [`current_platform`], this takes no variables out of the environment, so other threads may run.
///
/// # Panics
///
/// Panics if the display server can't be reached.
#[cfg(all(feature = "test-support", not(target_family = "wasm")))]
pub fn visual_test_platform() -> Rc<dyn Platform> {
    cfg_select! {
        all(
            any(target_os = "linux", target_os = "freebsd", target_os = "illumos"),
            not(target_env = "ohos")
        ) => gpui_platform_linux::visual_test_platform(),
        _ => current_platform(false),
    }
}

/// Returns a new instance of the current platform's real text system, built without a
/// [`Platform`].
#[cfg(feature = "text-system")]
pub fn current_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
    cfg_select! {
        target_os = "linux" => std::sync::Arc::new(
            gpui_renderer_wgpu::CosmicTextSystem::new_on_demand("IBM Plex Sans"),
        ),
        _ => current_platform(true).text_system(),
    }
}

/// Returns the current platform's text system for benchmark contexts, built once per
/// thread and shared by every context on it.
///
/// On Linux, builds [`gpui_renderer_wgpu::CosmicTextSystem`] directly so benchmarks get real text
/// shaping with `--features bench-support` alone, without requiring `x11`/`wayland` or
/// spawning a full platform dispatcher.
#[cfg(feature = "bench-support")]
pub fn bench_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
    thread_local! {
        static TEXT_SYSTEM: std::sync::Arc<dyn gpui::PlatformTextSystem> = {
            #[cfg(target_os = "linux")]
            {
                std::sync::Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("IBM Plex Sans"))
            }
            #[cfg(not(target_os = "linux"))]
            {
                current_platform(true).text_system()
            }
        };
    }
    TEXT_SYSTEM.with(|text_system| text_system.clone())
}

/// Returns a new [`gpui::PlatformHeadlessRenderer`] for the current platform, if available.
///
/// On Linux, `GPUI_HEADLESS_BACKEND` picks its adapter: `software`, `hardware` or `auto`, the
/// default. It returns `None` for `noop`, without loading a graphics driver.
#[cfg(feature = "headless-renderer")]
pub fn current_headless_renderer() -> anyhow::Result<Option<Box<dyn gpui::PlatformHeadlessRenderer>>>
{
    #[cfg(target_os = "macos")]
    {
        Ok(Some(Box::new(
            gpui_platform_macos::metal_renderer::MetalHeadlessRenderer::new()?,
        )))
    }

    #[cfg(target_os = "linux")]
    {
        let renderer = gpui_renderer_wgpu::WgpuHeadlessRenderer::from_env()?;
        Ok(renderer.map(|renderer| Box::new(renderer) as Box<dyn gpui::PlatformHeadlessRenderer>))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Ok(None)
    }
}

/// Lets display ticks build scenes while rasterizing only on pixel readback.
#[cfg(feature = "headless-renderer")]
pub struct ReadbackRenderer(pub Box<dyn gpui::PlatformHeadlessRenderer>);

#[cfg(feature = "headless-renderer")]
impl gpui::PlatformHeadlessRenderer for ReadbackRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &gpui::Scene,
        size: gpui::Size<gpui::DevicePixels>,
    ) -> anyhow::Result<gpui::BgraImage> {
        self.0.render_scene_to_image(scene, size)
    }

    fn render_scene(
        &mut self,
        _scene: &gpui::Scene,
        _size: gpui::Size<gpui::DevicePixels>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn sprite_atlas(&self) -> Rc<dyn gpui::PlatformAtlas> {
        self.0.sprite_atlas()
    }

    fn trim_memory(&mut self, level: gpui::TrimLevel) {
        self.0.trim_memory(level);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use gpui::{AppContext, Empty, VisualTestAppContext};
    use std::cell::RefCell;
    use std::time::Duration;

    // Note: All VisualTestAppContext tests are ignored by default because they require
    // the macOS main thread. Standard Rust tests run on worker threads, which causes
    // SIGABRT when interacting with macOS AppKit/Cocoa APIs.
    //
    // To run these tests, use:
    // cargo test -p gpui visual_test_context -- --ignored --test-threads=1

    #[test]
    #[ignore] // Requires macOS main thread
    fn test_foreground_tasks_run_with_run_until_parked() {
        let mut cx = VisualTestAppContext::new(current_platform(false));

        let task_ran = Rc::new(RefCell::new(false));

        // Spawn a foreground task via the App's spawn method
        // This should use the deterministic scheduler
        {
            let task_ran = task_ran.clone();
            cx.update(|cx| {
                cx.spawn(async move |_| {
                    *task_ran.borrow_mut() = true;
                })
                .detach();
            });
        }

        // The task should not have run yet
        assert!(!*task_ran.borrow());

        // Run until parked should execute the foreground task
        cx.run_until_parked();

        // Now the task should have run
        assert!(*task_ran.borrow());
    }

    #[test]
    #[ignore] // Requires macOS main thread
    fn test_advance_clock_triggers_delayed_tasks() {
        let mut cx = VisualTestAppContext::new(current_platform(false));

        let task_ran = Rc::new(RefCell::new(false));

        // Spawn a task that waits for a timer
        {
            let task_ran = task_ran.clone();
            let executor = cx.background_executor.clone();
            cx.update(|cx| {
                cx.spawn(async move |_| {
                    executor.timer(Duration::from_millis(500)).await;
                    *task_ran.borrow_mut() = true;
                })
                .detach();
            });
        }

        // Run until parked - the task should be waiting on the timer
        cx.run_until_parked();
        assert!(!*task_ran.borrow());

        // Advance clock past the timer duration
        cx.advance_clock(Duration::from_millis(600));

        // Now the task should have completed
        assert!(*task_ran.borrow());
    }

    #[test]
    #[ignore] // Requires macOS main thread - window creation fails on test threads
    fn test_window_spawn_uses_test_dispatcher() {
        let mut cx = VisualTestAppContext::new(current_platform(false));

        let task_ran = Rc::new(RefCell::new(false));

        let window = cx
            .open_offscreen_window_default(|_, cx| cx.new(|_| Empty))
            .expect("Failed to open window");

        // Spawn a task via window.spawn - this is the critical test case
        // for tooltip behavior, as tooltips use window.spawn for delayed show
        {
            let task_ran = task_ran.clone();
            cx.update_window(window.into(), |_, window, cx| {
                window
                    .spawn(cx, async move |_| {
                        *task_ran.borrow_mut() = true;
                    })
                    .detach();
            })
            .ok();
        }

        // The task should not have run yet
        assert!(!*task_ran.borrow());

        // Run until parked should execute the foreground task spawned via window
        cx.run_until_parked();

        // Now the task should have run
        assert!(*task_ran.borrow());
    }
}
