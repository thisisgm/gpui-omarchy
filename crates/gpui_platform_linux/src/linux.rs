mod dispatcher;
mod display_connection;
mod keyboard;
#[cfg(target_os = "linux")]
mod memory_pressure;
mod platform;
#[cfg(all(feature = "xdg-portal", any(feature = "wayland", feature = "x11")))]
mod power;
mod system_notifications;
#[cfg(all(test, any(feature = "notifications", feature = "xdg-portal")))]
mod test_bus;
#[cfg(feature = "text-system")]
mod text_system;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod transfer;
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(feature = "x11")]
mod x11;

#[cfg(all(feature = "xdg-portal", any(feature = "wayland", feature = "x11")))]
mod xdg_desktop_portal;

pub use dispatcher::*;
pub(crate) use display_connection::{Backend, DisplayConnection, select_backend};
pub(crate) use keyboard::*;
pub(crate) use platform::*;
#[cfg(feature = "text-system")]
pub(crate) use text_system::*;
#[cfg(feature = "wayland")]
pub(crate) use wayland::*;
#[cfg(feature = "x11")]
pub(crate) use x11::*;

use std::rc::Rc;

use gpui::WindowingModes;

fn headless_env_set() -> bool {
    std::env::var_os("GPUI_HEADLESS").is_some() || std::env::var_os("ZED_HEADLESS").is_some()
}

/// Default platform; forces headless when `headless` or `GPUI_HEADLESS`/`ZED_HEADLESS` is set.
pub fn current_platform(headless: bool) -> Rc<dyn gpui::Platform> {
    if headless || headless_env_set() {
        linux_platform(WindowingModes::HEADLESS)
    } else {
        linux_platform(WindowingModes::all())
    }
}

/// Returns a platform for `gpui::VisualTestAppContext`, already able to open windows: on the
/// display server the process environment names, or offscreen if it names none or
/// `GPUI_HEADLESS_BACKEND` is set.
///
/// # Panics
///
/// Panics if the display server can't be reached.
#[cfg(feature = "test-support")]
pub fn visual_test_platform() -> Rc<dyn gpui::Platform> {
    Rc::new(LinuxPlatform::for_visual_test())
}

/// Returns a platform that may switch among `allowed_modes`.
///
/// It starts windowed in the process's own environment, or headless if that names no allowed
/// display server. Set another initial mode with [`gpui::Application::with_windowing`].
pub fn linux_platform(allowed_modes: WindowingModes) -> Rc<dyn gpui::Platform> {
    Rc::new(LinuxPlatform::new(allowed_modes))
}

/// Takes the variables a launcher hands to this process alone out of its environment, and keeps
/// them for the platform: `XDG_ACTIVATION_TOKEN` and `WAYLAND_SOCKET`. Does nothing when
/// `GPUI_HEADLESS` or `ZED_HEADLESS` is set; callers that construct a headless platform directly
/// via `current_platform(true)` without those variables should not call it.
///
/// Callers must uphold the thread-safety precondition: call this on the main thread before any
/// other thread exists, because editing the environment races every thread that reads it. Child
/// processes started afterwards don't inherit the variables. Later calls, [`prewarm_gpu`] and the
/// platform find the work done.
pub fn take_startup_environment() {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[cfg(any(feature = "wayland", feature = "x11"))]
    if !headless_env_set() {
        take_startup_environment_before_threads();
    }
}

/// Prewarms Vulkan, Wayland dmabuf GPU detection, and fontconfig off-thread on Wayland/X11 unless headless.
pub fn prewarm_gpu() {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[cfg(any(feature = "wayland", feature = "x11"))]
    if !headless_env_set() {
        // Both fontconfig and the Vulkan loader read the environment via C getenv, so the
        // platform's startup env edits must complete before any prewarm thread starts.
        take_startup_environment_before_threads();
        gpui_renderer_wgpu::prewarm_fontconfig();
        #[cfg(feature = "wayland")]
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
            self::wayland::prewarm_compositor_gpu();
        }
        gpui_renderer_wgpu::WgpuContext::prewarm_vulkan_instance();
    }
}

/// Resolves a fontconfig family query through the prewarmed process fontconfig, or returns `None`
/// without the `text-system` feature.
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "illumos"))]
pub fn match_fontconfig_family(query: &str) -> Option<String> {
    cfg_select! {
        feature = "text-system" => gpui_renderer_wgpu::match_fontconfig_family(query),
        _ => {
            _ = query;
            None
        }
    }
}
