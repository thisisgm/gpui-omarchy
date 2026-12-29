#![cfg(any(target_os = "linux", target_os = "freebsd", target_os = "illumos"))]

#[cfg(all(target_os = "illumos", any(feature = "wayland", feature = "x11")))]
compile_error!("GPUI supports only headless apps on illumos: disable wayland and x11");

mod linux;

#[cfg(feature = "test-support")]
pub use linux::visual_test_platform;
pub use linux::{
    current_platform, linux_platform, match_fontconfig_family, prewarm_gpu,
    take_startup_environment,
};
