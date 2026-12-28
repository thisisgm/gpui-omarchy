mod compact_sprites;
mod cosmic_text_system;
mod damage;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod fontconfig_on_demand;
#[cfg(not(target_family = "wasm"))]
mod gpu_fence;
#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
mod headless_backend;
#[cfg(not(target_family = "wasm"))]
mod pipeline_cache;
#[cfg(test)]
mod test_allocator;
mod wgpu_atlas;
mod wgpu_context;
mod wgpu_renderer;

pub use cosmic_text_system::*;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub use fontconfig_on_demand::{
    fontconfig_prewarm_started, match_fontconfig_family, prewarm_fontconfig,
};
#[cfg(not(target_family = "wasm"))]
pub use gpu_fence::{FenceClock, GpuCompletionSink};
#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
pub use headless_backend::HeadlessBackend;
/// The pixels `render_to_image` returns.
#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
pub use image::RgbaImage;
pub use wgpu;
pub use wgpu_atlas::*;
pub use wgpu_context::*;
#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
pub use wgpu_renderer::WgpuHeadlessRenderer;
pub use wgpu_renderer::{GpuContext, WgpuRenderer, WgpuSurfaceConfig};
