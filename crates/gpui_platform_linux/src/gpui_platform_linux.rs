#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{
    current_platform, linux_platform, match_fontconfig_family, prewarm_gpu,
    take_startup_environment,
};
