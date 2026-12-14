use crate::{CompositorGpuHint, DeviceErrorState, WgpuAtlas, WgpuContext};
use anyhow::{Context as _, Result};
use bytemuck::{NoUninit, Pod, Zeroable};
use collections::FxHashMap;
use gpui::{
    AtlasTextureId, BackdropBlur, Background, Bounds, DevicePixels, GpuSpecs, Path, Point,
    PrimitiveBatch, ScaledPixels, Scene, Size, get_gamma_correction_ratios,
};
use log::warn;
#[cfg(not(target_family = "wasm"))]
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

const MAX_INSTANCE_BUFFER_SIZE: u64 = 256 * 1024 * 1024;

const INSTANCE_TEXTURE_TEXEL_SIZE: u64 = 16;

/// Shader variant for backends with storage buffer support: the shared shader
/// logic plus the storage-buffer instance transport.
const STORAGE_BUFFER_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
);

/// Shader variant for WebGL2, which has no storage buffers: the shared shader
/// logic plus the texture-based instance transport.
const WEBGL_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_webgl.wgsl"),
);

/// Subpixel text rendering requires dual-source blending, which WebGL2 lacks, so
/// this variant only ever runs with the storage-buffer transport. The `enable`
/// directive must precede all declarations.
const SUBPIXEL_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
    include_str!("shaders_subpixel.wgsl"),
);

/// Reopens the main pass over the frame drawn so far, after paths or a backdrop blur left it.
fn begin_continued_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    frame_view: &wgpu::TextureView,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("main_pass_continued"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: frame_view,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: None,
        ..Default::default()
    })
}

fn least_common_multiple(left: u64, right: u64) -> u64 {
    let mut first = left;
    let mut second = right;
    while second != 0 {
        let remainder = first % second;
        first = second;
        second = remainder;
    }
    left / first * right
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Pod, Zeroable)]
struct GlobalParams {
    viewport_size: [f32; 2],
    premultiplied_alpha: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PodBounds {
    origin: [f32; 2],
    size: [f32; 2],
}

impl From<Bounds<ScaledPixels>> for PodBounds {
    fn from(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            origin: [bounds.origin.x.0, bounds.origin.y.0],
            size: [bounds.size.width.0, bounds.size.height.0],
        }
    }
}

impl PodBounds {
    fn to_vec4(self) -> [f32; 4] {
        [self.origin[0], self.origin[1], self.size[0], self.size[1]]
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SurfaceParams {
    bounds: PodBounds,
    content_mask: PodBounds,
}

/// One backdrop blur pass; see `BackdropParams` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct BackdropParams {
    target_rect: [f32; 4],
    source_clamp: [f32; 4],
    region: [f32; 4],
    bounds: [f32; 4],
    corner_radii: [f32; 4],
    content_mask: [f32; 4],
    target_size: [f32; 2],
    scale: f32,
    sigma: f32,
    opacity: f32,
    pad: [f32; 3],
}

/// A whole-pixel rect in a texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PixelRect {
    /// The pixels `bounds` touches within a texture of `size`, or `None` when it touches none.
    fn covering(bounds: Bounds<ScaledPixels>, size: (u32, u32)) -> Option<Self> {
        let left = bounds.origin.x.0.floor().max(0.) as u32;
        let top = bounds.origin.y.0.floor().max(0.) as u32;
        let right = (bounds.origin.x.0 + bounds.size.width.0)
            .ceil()
            .clamp(0., size.0 as f32) as u32;
        let bottom = (bounds.origin.y.0 + bounds.size.height.0)
            .ceil()
            .clamp(0., size.1 as f32) as u32;
        (left < right && top < bottom).then(|| Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }

    fn to_vec4(self) -> [f32; 4] {
        [
            self.x as f32,
            self.y as f32,
            self.width as f32,
            self.height as f32,
        ]
    }

    /// The rect samples stay inside: from the first pixel's centre to the last's.
    fn sample_clamp(self) -> [f32; 4] {
        [
            self.x as f32 + 0.5,
            self.y as f32 + 0.5,
            (self.x + self.width) as f32 - 0.5,
            (self.y + self.height) as f32 - 0.5,
        ]
    }
}

/// Widest gaussian a pass samples, in shrunk pixels, so a wide blur costs no more taps.
const BACKDROP_MAX_SHRUNK_SIGMA: f32 = 4.;

/// Returns the bounded radius and frame pixels per shrunk pixel, a power of two.
fn backdrop_downscale(sigma: ScaledPixels) -> Option<(ScaledPixels, u32)> {
    let sigma = BackdropBlur::clamp_radius(sigma)?;
    let mut scale = 1;
    while sigma.0 >= BACKDROP_MAX_SHRUNK_SIGMA * scale as f32 {
        scale *= 2;
    }
    Some((sigma, scale))
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Pod, Zeroable)]
struct GammaParams {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    _pad: u32,
}

#[derive(Clone, Copy, Debug, NoUninit)]
#[repr(C)]
struct PathSprite {
    bounds: Bounds<ScaledPixels>,
}

#[derive(Clone, Copy, Debug, NoUninit)]
#[repr(C)]
struct PathRasterizationVertex {
    xy_position: Point<ScaledPixels>,
    st_position: Point<f32>,
    color: Background,
    bounds: Bounds<ScaledPixels>,
}

fn instance_byte_range<T>(cursor: u64, count: usize, alignment: u64) -> (u64, u64) {
    if count == 0 {
        return (cursor, cursor);
    }
    let stride = std::mem::size_of::<T>() as u64;
    let offset = cursor.next_multiple_of(least_common_multiple(alignment, stride.max(1)));
    let size = (count as u64 * stride).next_multiple_of(alignment);
    (offset, offset + size)
}

fn ensure_instance_capacity(required: u64, capacity: u64) -> Result<()> {
    anyhow::ensure!(
        required <= capacity,
        "instance buffer capacity underestimated: {required} bytes required, {capacity} allocated"
    );
    Ok(())
}

fn paths_share_order(paths: &[Path<ScaledPixels>]) -> bool {
    paths.first().map(|path| path.order) == paths.last().map(|path| path.order)
}

fn frame_instance_bytes(scene: &Scene, alignment: u64) -> u64 {
    let mut cursor = 0;
    macro_rules! reserve {
        ($ty:ty, $count:expr) => {
            cursor = instance_byte_range::<$ty>(cursor, $count, alignment).1
        };
    }
    reserve!(gpui::Quad, scene.quads.len());
    reserve!(gpui::Shadow, scene.shadows.len());
    reserve!(gpui::Underline, scene.underlines.len());
    reserve!(gpui::MonochromeSprite, scene.monochrome_sprites.len());
    reserve!(gpui::SubpixelSprite, scene.subpixel_sprites.len());
    reserve!(gpui::PolychromeSprite, scene.polychrome_sprites.len());
    if !scene.paths.is_empty() {
        for batch in scene.batches() {
            if let PrimitiveBatch::Paths(range) = batch {
                let paths = &scene.paths[range];
                let vertex_count = paths.iter().map(|path| path.vertices.len()).sum();
                if vertex_count > 0 {
                    reserve!(PathRasterizationVertex, vertex_count);
                    reserve!(
                        PathSprite,
                        if paths_share_order(paths) {
                            paths.len()
                        } else {
                            1
                        }
                    );
                }
            }
        }
    }
    cursor
}

pub struct WgpuSurfaceConfig {
    pub size: Size<DevicePixels>,
    pub transparent: bool,
    /// Preferred presentation mode. When `Some`, the renderer will use this
    /// mode if supported by the surface, falling back to `Fifo`.
    /// When `None`, defaults to `Fifo` (VSync).
    ///
    /// Mobile platforms may prefer `Mailbox` (triple-buffering) to avoid
    /// blocking in `get_current_texture()` during lifecycle transitions.
    pub preferred_present_mode: Option<wgpu::PresentMode>,
}

struct WgpuPipelines {
    quads: wgpu::RenderPipeline,
    shadows: wgpu::RenderPipeline,
    path_rasterization: wgpu::RenderPipeline,
    paths: wgpu::RenderPipeline,
    underlines: wgpu::RenderPipeline,
    mono_sprites: wgpu::RenderPipeline,
    /// Built by the first frame that draws subpixel text.
    subpixel_sprites: Option<wgpu::RenderPipeline>,
    poly_sprites: wgpu::RenderPipeline,
    #[allow(dead_code)]
    surfaces: wgpu::RenderPipeline,
    backdrop_downsample: wgpu::RenderPipeline,
    backdrop_blur: wgpu::RenderPipeline,
    backdrop_composite: wgpu::RenderPipeline,
}

/// One frame allocation of instance data within the shared instance buffer or texture.
#[derive(Clone, Copy, Default)]
struct InstanceBinding {
    first_instance: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MainPipeline {
    Quads,
    Shadows,
    Underlines,
    MonoSprites,
    SubpixelSprites,
    PolySprites,
}

#[derive(Default)]
struct MainPassState {
    bound_shared: bool,
    pipeline: Option<MainPipeline>,
    texture: Option<AtlasTextureId>,
}

impl MainPassState {
    fn reset(&mut self) {
        self.bound_shared = false;
        self.pipeline = None;
        self.texture = None;
    }

    fn ensure_shared(&mut self, resources: &WgpuResources, pass: &mut wgpu::RenderPass<'_>) {
        if !self.bound_shared {
            pass.set_bind_group(0, &resources.globals_bind_group, &[]);
            pass.set_bind_group(1, &resources.instance_bind_group, &[]);
            self.bound_shared = true;
        }
    }

    fn set_pipeline(
        &mut self,
        kind: MainPipeline,
        pipeline: &wgpu::RenderPipeline,
        pass: &mut wgpu::RenderPass<'_>,
    ) {
        if self.pipeline != Some(kind) {
            pass.set_pipeline(pipeline);
            self.pipeline = Some(kind);
        }
    }

    fn set_texture(
        &mut self,
        texture_id: AtlasTextureId,
        bind_group: &wgpu::BindGroup,
        pass: &mut wgpu::RenderPass<'_>,
    ) {
        if self.texture != Some(texture_id) {
            pass.set_bind_group(2, bind_group, &[]);
            self.texture = Some(texture_id);
        }
    }
}

struct InstanceBindings {
    quads: InstanceBinding,
    shadows: InstanceBinding,
    underlines: InstanceBinding,
    monochrome_sprites: InstanceBinding,
    subpixel_sprites: InstanceBinding,
    polychrome_sprites: InstanceBinding,
}

struct WgpuBindGroupLayouts {
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    surfaces: wgpu::BindGroupLayout,
    backdrop: wgpu::BindGroupLayout,
}

/// Shared GPU context reference, used to coordinate device recovery across multiple windows.
pub type GpuContext = Rc<RefCell<Option<WgpuContext>>>;

enum InstanceData {
    Storage(wgpu::Buffer),
    // WebGL2 has no storage buffers. A uint texture keeps the records available to both shader
    // stages while preserving integer and floating-point bit patterns exactly.
    Texture {
        texture: wgpu::Texture,
        view: wgpu::TextureView,
        width: u32,
        height: u32,
    },
}

/// GPU resources that must be dropped together during device recovery.
struct WgpuResources {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pipelines: WgpuPipelines,
    bind_group_layouts: WgpuBindGroupLayouts,
    atlas_sampler: wgpu::Sampler,
    atlas_texture_bind_groups: FxHashMap<AtlasTextureId, CachedTextureBindGroup>,
    globals_buffer: wgpu::Buffer,
    globals_bind_group: wgpu::BindGroup,
    path_globals_bind_group: wgpu::BindGroup,
    instance_data: InstanceData,
    instance_bind_group: wgpu::BindGroup,
    path_intermediate_texture: Option<wgpu::Texture>,
    path_intermediate_view: Option<wgpu::TextureView>,
    path_intermediate_bind_group: Option<wgpu::BindGroup>,
    path_msaa_texture: Option<wgpu::Texture>,
    path_msaa_view: Option<wgpu::TextureView>,
    backdrop_textures: Option<BackdropTextures>,
}

/// Frame-sized textures and per-blur parameter slots; views keep their textures alive.
struct BackdropTextures {
    copy: wgpu::Texture,
    first_view: wgpu::TextureView,
    second_view: wgpu::TextureView,
    params: wgpu::Buffer,
    params_stride: u64,
    params_slots: u64,
    bind_groups: [wgpu::BindGroup; BACKDROP_PASSES],
}

/// Downsample, blur along x, blur along y, composite.
const BACKDROP_PASSES: usize = 4;

struct CachedTextureBindGroup {
    texture_generation: u64,
    bind_group: wgpu::BindGroup,
}

impl WgpuResources {
    fn invalidate_intermediate_textures(&mut self) {
        self.path_intermediate_texture = None;
        self.path_intermediate_view = None;
        self.path_intermediate_bind_group = None;
        self.path_msaa_texture = None;
        self.path_msaa_view = None;
        self.backdrop_textures = None;
    }
}

struct WgpuRendererCore {
    resources: WgpuResources,
    atlas: Arc<WgpuAtlas>,
    path_globals_offset: u64,
    gamma_offset: u64,
    instance_data_capacity: u64,
    max_instance_data_size: u64,
    uses_webgl_instance_data: bool,
    rendering_params: RenderingParameters,
    is_bgr: bool,
    dual_source_blending: bool,
    adapter_info: wgpu::AdapterInfo,
    target_format: wgpu::TextureFormat,
    max_texture_size: u32,
    last_globals: Option<GlobalParams>,
    last_gamma: Option<GammaParams>,
    instance_staging: Vec<u8>,
    path_vertices_scratch: Vec<PathRasterizationVertex>,
    path_sprites_scratch: Vec<PathSprite>,
}

/// GPU resources of a windowed renderer. A surface is only ever configured against the
/// device that owns `core`, so it cannot outlive it: there is no surface-only state.
enum RendererState {
    /// Frames can be drawn.
    Ready {
        surface: wgpu::Surface<'static>,
        core: WgpuRendererCore,
    },
    /// The native surface is gone (Android `TerminateWindow`, browser context loss) but
    /// the device, pipelines, and atlas remain so `replace_surface` can resume without
    /// re-uploading cached textures.
    Unconfigured { core: WgpuRendererCore },
    /// Released by `destroy`, or dropped for a device recovery that has not succeeded yet.
    Released,
}

pub struct WgpuRenderer {
    /// Shared GPU context for device recovery coordination (unused on WASM).
    #[allow(dead_code)]
    context: Option<GpuContext>,
    /// Compositor GPU hint for adapter selection (unused on WASM).
    #[allow(dead_code)]
    compositor_gpu: Option<CompositorGpuHint>,
    state: RendererState,
    surface_config: wgpu::SurfaceConfiguration,
    atlas: Arc<WgpuAtlas>,
    transparent_alpha_mode: wgpu::CompositeAlphaMode,
    opaque_alpha_mode: wgpu::CompositeAlphaMode,
    max_texture_size: u32,
    is_bgr: bool,
    failed_frame_count: u32,
    device_errors: Arc<DeviceErrorState>,
    observed_error_generation: u64,
    last_surface_error: Option<String>,
    needs_redraw: bool,
    suboptimal: SuboptimalRebuild,
    /// The device's shared fence watcher, taken on first use and again after device recovery.
    #[cfg(not(target_family = "wasm"))]
    gpu_fence: Option<(Arc<crate::gpu_fence::GpuFence>, Arc<wgpu::Device>)>,
    /// This window's GPU completions, which outlive any one device's watcher and survive [`Self::recover`].
    #[cfg(not(target_family = "wasm"))]
    gpu_completions: Arc<crate::GpuCompletionSink>,
}

impl WgpuRenderer {
    fn core(&self) -> Option<&WgpuRendererCore> {
        match &self.state {
            RendererState::Ready { core, .. } | RendererState::Unconfigured { core } => Some(core),
            RendererState::Released => None,
        }
    }

    fn core_mut(&mut self) -> Option<&mut WgpuRendererCore> {
        match &mut self.state {
            RendererState::Ready { core, .. } | RendererState::Unconfigured { core } => Some(core),
            RendererState::Released => None,
        }
    }

    /// Creates a new WgpuRenderer from raw window handles.
    ///
    /// The `gpu_context` is a shared reference that coordinates GPU context across
    /// multiple windows. The first window to create a renderer will initialize the
    /// context; subsequent windows will share it.
    ///
    /// # Safety
    /// The caller must ensure that the window handle remains valid for the lifetime
    /// of the returned renderer.
    #[cfg(not(target_family = "wasm"))]
    pub fn new<W>(
        gpu_context: GpuContext,
        window: &W,
        config: WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<Self>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let raw_window_handle = window_handle.as_raw();
        // Named on every surface: a prewarmed instance was created without a display.
        let raw_display_handle = window
            .display_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get display handle: {e}"))?
            .as_raw();

        // Use the existing context's instance if available, otherwise create a new one.
        // The surface must be created with the same instance that will be used for
        // adapter selection, otherwise wgpu will panic.
        let existing_instance = gpu_context
            .borrow()
            .as_ref()
            .map(|ctx| ctx.instance.clone());

        let mut ctx_ref = gpu_context.borrow_mut();
        let surface = match existing_instance {
            Some(instance) => {
                let surface = create_surface(&instance, raw_display_handle, raw_window_handle)?;
                ctx_ref
                    .as_ref()
                    .context("GPU context vanished while its instance was in use")?
                    .check_compatible_with_surface(&surface)?;
                surface
            }
            None => {
                let (context, surface) = Self::new_context_vulkan_first(
                    window,
                    raw_display_handle,
                    raw_window_handle,
                    compositor_gpu,
                )?;
                *ctx_ref = Some(context);
                surface
            }
        };
        let context = ctx_ref
            .as_mut()
            .context("GPU context missing right after creation")?;

        let atlas = Arc::new(WgpuAtlas::from_context(context));

        Self::new_internal(
            Some(Rc::clone(&gpu_context)),
            context,
            surface,
            config,
            compositor_gpu,
            atlas,
        )
    }

    /// Tries Vulkan alone before GL: an instance listing both brings up EGL on every launch even when Vulkan wins.
    #[cfg(not(target_family = "wasm"))]
    fn new_context_vulkan_first<W>(
        window: &W,
        raw_display_handle: raw_window_handle::RawDisplayHandle,
        raw_window_handle: raw_window_handle::RawWindowHandle,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<(WgpuContext, wgpu::Surface<'static>)>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let mut last_error = None;
        for backends in [wgpu::Backends::VULKAN, wgpu::Backends::GL] {
            let instance = if backends == wgpu::Backends::VULKAN {
                WgpuContext::take_prewarmed_vulkan_instance()
            } else {
                None
            }
            .unwrap_or_else(|| {
                WgpuContext::instance_with_backends(Some(Box::new(window.clone())), backends)
            });
            let attempt = create_surface(&instance, raw_display_handle, raw_window_handle)
                .and_then(|surface| {
                    WgpuContext::new(instance, &surface, compositor_gpu)
                        .map(|context| (context, surface))
                });
            match attempt {
                Ok(created) => return Ok(created),
                Err(error) => {
                    warn!("No usable {backends:?} adapter for this window: {error:#}");
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no GPU backend was tried")))
    }

    #[cfg(target_family = "wasm")]
    pub fn new_from_canvas(
        context: &WgpuContext,
        canvas: &web_sys::HtmlCanvasElement,
        config: WgpuSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let surface = context
            .instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .map_err(|e| anyhow::anyhow!("Failed to create surface: {e}"))?;
        Self::new_from_surface(context, surface, config)
    }

    #[cfg(target_family = "wasm")]
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new_from_surface(
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let atlas = Arc::new(WgpuAtlas::from_context(context));
        Self::new_internal(None, context, surface, config, None, atlas)
    }

    fn new_internal(
        gpu_context: Option<GpuContext>,
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
        atlas: Arc<WgpuAtlas>,
    ) -> anyhow::Result<Self> {
        let surface_caps = surface.get_capabilities(&context.adapter);
        let preferred_formats = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ];
        let surface_format = preferred_formats
            .iter()
            .find(|f| surface_caps.formats.contains(f))
            .copied()
            .or_else(|| surface_caps.formats.iter().find(|f| !f.is_srgb()).copied())
            .or_else(|| surface_caps.formats.first().copied())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Surface reports no supported texture formats for adapter {:?}",
                    context.adapter.get_info().name
                )
            })?;

        let pick_alpha_mode =
            |preferences: &[wgpu::CompositeAlphaMode]| -> anyhow::Result<wgpu::CompositeAlphaMode> {
                preferences
                    .iter()
                    .find(|p| surface_caps.alpha_modes.contains(p))
                    .copied()
                    .or_else(|| surface_caps.alpha_modes.first().copied())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Surface reports no supported alpha modes for adapter {:?}",
                            context.adapter.get_info().name
                        )
                    })
            };

        let transparent_alpha_mode = pick_alpha_mode(&[
            wgpu::CompositeAlphaMode::PreMultiplied,
            wgpu::CompositeAlphaMode::Inherit,
        ])?;

        let opaque_alpha_mode = pick_alpha_mode(&[
            wgpu::CompositeAlphaMode::Opaque,
            wgpu::CompositeAlphaMode::Inherit,
        ])?;

        let alpha_mode = if config.transparent {
            transparent_alpha_mode
        } else {
            opaque_alpha_mode
        };

        let device = Arc::clone(&context.device);
        let max_texture_size = device.limits().max_texture_dimension_2d;

        let requested_width = config.size.width.0 as u32;
        let requested_height = config.size.height.0 as u32;
        let clamped_width = requested_width.min(max_texture_size);
        let clamped_height = requested_height.min(max_texture_size);

        if clamped_width != requested_width || clamped_height != requested_height {
            warn!(
                "Requested surface size ({}, {}) exceeds maximum texture dimension {}. \
                 Clamping to ({}, {}). Window content may not fill the entire window.",
                requested_width, requested_height, max_texture_size, clamped_width, clamped_height
            );
        }

        // A backdrop blur copies the frame drawn so far, so without COPY_SRC it draws no blur.
        if !surface_caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
            warn!("The surface cannot be copied from, so backdrop blurs are not drawn");
        }
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | (surface_caps.usages & wgpu::TextureUsages::COPY_SRC),
            format: surface_format,
            width: clamped_width.max(1),
            height: clamped_height.max(1),
            present_mode: config
                .preferred_present_mode
                .filter(|mode| surface_caps.present_modes.contains(mode))
                .unwrap_or(wgpu::PresentMode::Fifo),
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        // Configure the surface immediately. The adapter selection process already validated
        // that this adapter can successfully configure this surface.
        surface.configure(&context.device, &surface_config);

        let core = WgpuRendererCore::new(context, atlas.clone(), surface_format, alpha_mode);

        Ok(Self {
            context: gpu_context,
            compositor_gpu,
            state: RendererState::Ready { surface, core },
            surface_config,
            atlas,
            transparent_alpha_mode,
            opaque_alpha_mode,
            max_texture_size,
            is_bgr: false,
            failed_frame_count: 0,
            device_errors: Arc::clone(context.errors()),
            observed_error_generation: 0,
            last_surface_error: None,
            needs_redraw: false,
            suboptimal: SuboptimalRebuild::default(),
            #[cfg(not(target_family = "wasm"))]
            gpu_fence: None,
            #[cfg(not(target_family = "wasm"))]
            gpu_completions: Arc::default(),
        })
    }
}

impl WgpuRendererCore {
    fn create_bind_group_layouts(
        device: &wgpu::Device,
        uses_webgl_instance_data: bool,
    ) -> WgpuBindGroupLayouts {
        let globals =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("globals_layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<GlobalParams>() as u64
                            ),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<GammaParams>() as u64
                            ),
                        },
                        count: None,
                    },
                ],
            });

        let instance_data_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: if uses_webgl_instance_data {
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                }
            } else {
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                }
            },
            count: None,
        };

        let instances = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("instances_layout"),
            entries: &[instance_data_entry],
        });

        let texture = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let surfaces = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surfaces_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<SurfaceParams>() as u64
                        ),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let backdrop_texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let backdrop = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<BackdropParams>() as u64
                        ),
                    },
                    count: None,
                },
                backdrop_texture_entry(1),
                backdrop_texture_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        WgpuBindGroupLayouts {
            globals,
            instances,
            texture,
            surfaces,
            backdrop,
        }
    }

    fn create_instance_texture(
        device: &wgpu::Device,
        requested_capacity: u64,
        max_texture_dimension: u32,
    ) -> (InstanceData, u64) {
        let texel_count = requested_capacity.div_ceil(INSTANCE_TEXTURE_TEXEL_SIZE);
        let width = texel_count.min(u64::from(max_texture_dimension)).max(1) as u32;
        let height = texel_count
            .div_ceil(u64::from(width))
            .min(u64::from(max_texture_dimension))
            .max(1) as u32;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("instance_texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let capacity = u64::from(width) * u64::from(height) * INSTANCE_TEXTURE_TEXEL_SIZE;
        (
            InstanceData::Texture {
                texture,
                view,
                width,
                height,
            },
            capacity,
        )
    }

    /// Every pipeline except subpixel text, which `ensure_subpixel_pipeline` builds on first use.
    fn create_pipelines(
        device: &wgpu::Device,
        layouts: &WgpuBindGroupLayouts,
        surface_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
        path_sample_count: u32,
        uses_webgl_instance_data: bool,
    ) -> WgpuPipelines {
        let shader_source = if uses_webgl_instance_data {
            WEBGL_SHADERS
        } else {
            STORAGE_BUFFER_SHADERS
        };
        let shader_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_shaders"),
            source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });

        let blend_mode = match alpha_mode {
            wgpu::CompositeAlphaMode::PreMultiplied => {
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
            }
            _ => wgpu::BlendState::ALPHA_BLENDING,
        };

        let color_target = wgpu::ColorTargetState {
            format: surface_format,
            blend: Some(blend_mode),
            write_mask: wgpu::ColorWrites::ALL,
        };

        let paths_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };
        // Pipelines compile independently, and a cold shader cache costs tens of milliseconds each.
        let shader_module = &shader_module;
        let color_target = &color_target;
        let paths_blend = &paths_blend;
        // Backdrop passes replace pixels; the composite blends sharp and blurred itself.
        let backdrop_pipeline = move |name, fs_entry| {
            create_render_pipeline(
                device,
                name,
                "vs_backdrop",
                fs_entry,
                &layouts.globals,
                &layouts.backdrop,
                None,
                wgpu::PrimitiveTopology::TriangleStrip,
                &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                1,
                shader_module,
            )
        };
        let jobs: Vec<Box<dyn FnOnce() -> wgpu::RenderPipeline + Send + '_>> = vec![
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "quads",
                    "vs_quad",
                    "fs_quad",
                    &layouts.globals,
                    &layouts.instances,
                    None,
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "shadows",
                    "vs_shadow",
                    "fs_shadow",
                    &layouts.globals,
                    &layouts.instances,
                    None,
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "path_rasterization",
                    "vs_path_rasterization",
                    "fs_path_rasterization",
                    &layouts.globals,
                    &layouts.instances,
                    None,
                    wgpu::PrimitiveTopology::TriangleList,
                    &[Some(wgpu::ColorTargetState {
                        format: surface_format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    path_sample_count,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "paths",
                    "vs_path",
                    "fs_path",
                    &layouts.globals,
                    &layouts.instances,
                    Some(&layouts.texture),
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(wgpu::ColorTargetState {
                        format: surface_format,
                        blend: Some(*paths_blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "underlines",
                    "vs_underline",
                    "fs_underline",
                    &layouts.globals,
                    &layouts.instances,
                    None,
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "mono_sprites",
                    "vs_mono_sprite",
                    "fs_mono_sprite",
                    &layouts.globals,
                    &layouts.instances,
                    Some(&layouts.texture),
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "poly_sprites",
                    "vs_poly_sprite",
                    "fs_poly_sprite",
                    &layouts.globals,
                    &layouts.instances,
                    Some(&layouts.texture),
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "surfaces",
                    "vs_surface",
                    "fs_surface",
                    &layouts.globals,
                    &layouts.surfaces,
                    None,
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    1,
                    shader_module,
                )
            }),
            Box::new(move || backdrop_pipeline("backdrop_downsample", "fs_backdrop_downsample")),
            Box::new(move || backdrop_pipeline("backdrop_blur", "fs_backdrop_blur")),
            Box::new(move || backdrop_pipeline("backdrop_composite", "fs_backdrop_composite")),
        ];
        let mut pipelines = build_in_parallel(jobs).into_iter();
        let mut next = || pipelines.next().expect("one pipeline per job");
        let quads = next();
        let shadows = next();
        let path_rasterization = next();
        let paths = next();
        let underlines = next();
        let mono_sprites = next();
        let poly_sprites = next();
        let surfaces = next();
        let backdrop_downsample = next();
        let backdrop_blur = next();
        let backdrop_composite = next();

        WgpuPipelines {
            quads,
            shadows,
            path_rasterization,
            paths,
            underlines,
            mono_sprites,
            subpixel_sprites: None,
            poly_sprites,
            surfaces,
            backdrop_downsample,
            backdrop_blur,
            backdrop_composite,
        }
    }

    fn create_path_intermediate(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("path_intermediate"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn create_msaa_if_needed(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        sample_count: u32,
    ) -> Option<(wgpu::Texture, wgpu::TextureView)> {
        if sample_count <= 1 {
            return None;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("path_msaa"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Some((texture, view))
    }
}

/// Builds one render pipeline with its own layout.
fn create_render_pipeline(
    device: &wgpu::Device,
    name: &str,
    vs_entry: &str,
    fs_entry: &str,
    globals_layout: &wgpu::BindGroupLayout,
    data_layout: &wgpu::BindGroupLayout,
    texture_layout: Option<&wgpu::BindGroupLayout>,
    topology: wgpu::PrimitiveTopology,
    color_targets: &[Option<wgpu::ColorTargetState>],
    sample_count: u32,
    module: &wgpu::ShaderModule,
) -> wgpu::RenderPipeline {
    let mut bind_group_layouts = vec![Some(globals_layout), Some(data_layout)];
    bind_group_layouts.extend(texture_layout.map(Some));
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&format!("{name}_layout")),
        bind_group_layouts: &bind_group_layouts,
        immediate_size: 0,
    });

    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(name),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vs_entry),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs_entry),
            targets: color_targets,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState {
            count: sample_count,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    })
}

/// Runs independent jobs on a few scoped threads and returns their results in job order.
fn build_in_parallel<'a, T: Send>(jobs: Vec<Box<dyn FnOnce() -> T + Send + 'a>>) -> Vec<T> {
    // The slowest shader bounds wall time; each extra thread keeps a malloc arena of driver memory.
    const MAX_WORKERS: usize = 4;
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_WORKERS);
    run_on_threads(workers, jobs)
}

/// Runs the jobs on the calling thread and up to `workers - 1` scoped threads, in job order.
fn run_on_threads<'a, T: Send>(
    workers: usize,
    jobs: Vec<Box<dyn FnOnce() -> T + Send + 'a>>,
) -> Vec<T> {
    let workers = workers.min(jobs.len());
    let queue = std::sync::Mutex::new(jobs.into_iter().enumerate());
    let drain = || {
        let mut done = Vec::new();
        loop {
            let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some((index, job)) = next else { break };
            done.push((index, job()));
        }
        done
    };
    let mut results = std::thread::scope(|scope| {
        // A worker that fails to spawn only means the others drain more of the queue.
        let handles: Vec<_> = (1..workers)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .name("gpu-pipeline".into())
                    .spawn_scoped(scope, &drain)
                    .ok()
            })
            .collect();
        // The calling thread works the queue too instead of idling until the others finish.
        let mut results = drain();
        for handle in handles {
            results.extend(
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        results
    });
    // Cold shader compiles leave freed memory resident in the exited workers' malloc arenas.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: malloc_trim only releases free heap pages and is safe to call at any time.
        unsafe { malloc_trim(0) };
    }
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

impl WgpuRenderer {
    /// Records the new drawable size and reconfigures the surface when one is present.
    /// The size is kept even without GPU resources so that recovery restores it.
    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;

        if width == self.surface_config.width && height == self.surface_config.height {
            return;
        }

        let clamped_width = width.min(self.max_texture_size);
        let clamped_height = height.min(self.max_texture_size);
        if clamped_width != width || clamped_height != height {
            warn!(
                "Requested surface size ({}, {}) exceeds maximum texture dimension {}. \
                 Clamping to ({}, {}). Window content may not fill the entire window.",
                width, height, self.max_texture_size, clamped_width, clamped_height
            );
        }
        self.surface_config.width = clamped_width.max(1);
        self.surface_config.height = clamped_height.max(1);

        let Some(core) = self.core_mut() else {
            return;
        };
        let resources = &mut core.resources;

        // Wait for any in-flight GPU work to complete before destroying textures
        if let Err(e) = resources.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        }) {
            warn!("Failed to poll device during resize: {e:?}");
        }

        // Destroy old textures before allocating new ones to avoid GPU memory spikes
        if let Some(ref texture) = resources.path_intermediate_texture {
            texture.destroy();
        }
        if let Some(ref texture) = resources.path_msaa_texture {
            texture.destroy();
        }

        // Invalidate intermediate textures - they will be lazily recreated
        // in draw() after we confirm the surface is healthy. This avoids
        // panics when the device/surface is in an invalid state during resize.
        resources.invalidate_intermediate_textures();

        self.suboptimal.swapchain_replaced();
        if let RendererState::Ready { surface, core } = &self.state {
            surface.configure(&core.resources.device, &self.surface_config);
        }
    }

    pub fn set_subpixel_layout(&mut self, is_bgr: bool) {
        self.is_bgr = is_bgr;
        if let Some(core) = self.core_mut() {
            core.is_bgr = is_bgr;
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        let new_alpha_mode = if transparent {
            self.transparent_alpha_mode
        } else {
            self.opaque_alpha_mode
        };
        if new_alpha_mode == self.surface_config.alpha_mode {
            return;
        }
        self.surface_config.alpha_mode = new_alpha_mode;
        let format = self.surface_config.format;

        let Some(core) = self.core_mut() else {
            return;
        };
        let resources = &mut core.resources;
        // Subpixel text blends without the alpha mode, so a pipeline built already stays.
        let subpixel_sprites = resources.pipelines.subpixel_sprites.take();
        resources.pipelines = WgpuRendererCore::create_pipelines(
            &resources.device,
            &resources.bind_group_layouts,
            format,
            new_alpha_mode,
            core.rendering_params.path_sample_count,
            core.uses_webgl_instance_data,
        );
        resources.pipelines.subpixel_sprites = subpixel_sprites;

        self.suboptimal.swapchain_replaced();
        if let RendererState::Ready { surface, core } = &self.state {
            surface.configure(&core.resources.device, &self.surface_config);
        }
    }

    #[allow(dead_code)]
    pub fn viewport_size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.surface_config.width as i32),
            height: DevicePixels(self.surface_config.height as i32),
        }
    }

    pub fn sprite_atlas(&self) -> &Arc<WgpuAtlas> {
        &self.atlas
    }

    pub fn supports_dual_source_blending(&self) -> bool {
        self.core().is_some_and(|core| core.dual_source_blending)
    }

    /// Returns `None` once GPU resources have been released by `destroy` or a pending
    /// device recovery.
    pub fn gpu_specs(&self) -> Option<GpuSpecs> {
        let adapter_info = &self.core()?.adapter_info;
        Some(GpuSpecs {
            is_software_emulated: adapter_info.device_type == wgpu::DeviceType::Cpu,
            device_name: adapter_info.name.clone(),
            driver_name: adapter_info.driver.clone(),
            driver_info: adapter_info.driver_info.clone(),
        })
    }

    pub fn max_texture_size(&self) -> u32 {
        self.max_texture_size
    }

    pub fn draw(&mut self, scene: &Scene) -> bool {
        #[cfg(target_family = "wasm")]
        if self.device_lost() {
            if matches!(self.state, RendererState::Ready { .. }) {
                log::error!(
                    "Browser graphics context was lost; rendering has stopped. Reload the page to recover."
                );
                self.unconfigure_surface();
            }
            return false;
        }

        // Bail out early if the surface has been unconfigured (e.g. during
        // Android background/rotation transitions).  Attempting to acquire
        // a texture from an unconfigured surface can block indefinitely on
        // some drivers (Adreno).
        let RendererState::Ready { surface, core } = &mut self.state else {
            return false;
        };

        if let Some(error) = self.last_surface_error.take().or_else(|| {
            self.device_errors
                .observe_error(&mut self.observed_error_generation)
        }) {
            self.failed_frame_count += 1;
            log::error!(
                "GPU error during frame (failure {} of 10): {error}",
                self.failed_frame_count
            );

            // TBD. Does retrying more actually help?
            if self.failed_frame_count > 10 {
                panic!("Too many consecutive GPU errors. Last error: {error}");
            } else if self.failed_frame_count > 5 {
                core.resources.invalidate_intermediate_textures();
                self.atlas.clear();
                self.needs_redraw = true;
                self.failed_frame_count = 0;
                return false;
            }
        } else {
            self.failed_frame_count = 0;
        }

        let (acquired, frame) = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => (Acquired::Clean, Some(frame)),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => (Acquired::Suboptimal, Some(frame)),
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                (Acquired::Unusable, None)
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return false;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                self.last_surface_error = Some("Surface texture validation error".to_string());
                return false;
            }
        };
        if self.suboptimal.rebuilds(acquired) {
            // Textures must be destroyed before the surface can be reconfigured.
            drop(frame);
            surface.configure(&core.resources.device, &self.surface_config);
            return false;
        }
        let Some(frame) = frame else {
            return false;
        };

        // The acquired texture is the authority on frame dimensions; the surface
        // configuration is only a request.
        let size = Size {
            width: DevicePixels(frame.texture.width() as i32),
            height: DevicePixels(frame.texture.height() as i32),
        };
        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let premultiplied_alpha =
            self.surface_config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
        let rendered = core.render_frame(
            scene,
            &frame.texture,
            &frame_view,
            size,
            premultiplied_alpha,
            wgpu::Color::TRANSPARENT,
        );
        if let Err(error) = &rendered {
            log::error!("{error:#}");
        }
        finish_frame(frame, rendered.is_ok(), || self.device_errors.device_lost())
    }
}

/// A swapchain image acquired for the frame being drawn.
trait AcquiredFrame {
    /// A handle to the image that outlives the frame.
    type Image;
    fn image(&self) -> Self::Image;
    /// Hands the frame to the surface, which takes the image unless its device is lost.
    fn present(self);
    /// Takes out an image a refused present left in the surface, which cannot be dropped while it owns one.
    fn take_image(image: Self::Image);
}

impl AcquiredFrame for wgpu::SurfaceTexture {
    type Image = wgpu::Texture;

    fn image(&self) -> wgpu::Texture {
        self.texture.clone()
    }

    fn present(self) {
        wgpu::SurfaceTexture::present(self);
    }

    fn take_image(image: wgpu::Texture) {
        image.destroy();
    }
}

/// What an acquire handed back, as far as the swapchain is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Acquired {
    Clean,
    Suboptimal,
    /// Lost or outdated: no image, and the swapchain has to be rebuilt.
    Unusable,
}

/// Whether the current swapchain was already rebuilt for a suboptimal acquire.
#[derive(Debug, Default)]
struct SuboptimalRebuild(bool);

impl SuboptimalRebuild {
    /// Whether this acquire rebuilds the swapchain and fails the frame; one that stays suboptimal is rebuilt once.
    fn rebuilds(&mut self, acquired: Acquired) -> bool {
        match acquired {
            Acquired::Clean => {
                self.0 = false;
                false
            }
            Acquired::Suboptimal => !std::mem::replace(&mut self.0, true),
            // The mark stays: cleared here, a driver that alternates outdated and suboptimal would never present.
            Acquired::Unusable => true,
        }
    }

    /// A swapchain built for another reason (size, alpha mode, surface) earns its own rebuild.
    fn swapchain_replaced(&mut self) {
        self.0 = false;
    }
}

/// Ends a frame; false when nothing reached the compositor, so no frame callback is waited for.
fn finish_frame<F: AcquiredFrame>(
    frame: F,
    rendered: bool,
    device_lost: impl Fn() -> bool,
) -> bool {
    if !rendered && !device_lost() {
        // Dropping the frame discards its image, which only a working device accepts.
        return false;
    }
    let image = frame.image();
    frame.present();
    // A device lost on any thread refuses the present and keeps the image, so it is taken out after every present.
    F::take_image(image);
    // A loss on another thread between wgpu's two stores reads as presented; a Wayland window then stalls until a commit.
    !device_lost()
}

impl WgpuRendererCore {
    fn new(
        context: &WgpuContext,
        atlas: Arc<WgpuAtlas>,
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) -> Self {
        let device = Arc::clone(&context.device);
        let queue = Arc::clone(&context.queue);
        let rendering_params = RenderingParameters::new(&context.adapter, target_format);
        let uses_webgl_instance_data = context.uses_webgl_instance_data();
        let dual_source_blending =
            context.supports_dual_source_blending() && !uses_webgl_instance_data;
        let bind_group_layouts = Self::create_bind_group_layouts(&device, uses_webgl_instance_data);
        let pipelines = Self::create_pipelines(
            &device,
            &bind_group_layouts,
            target_format,
            alpha_mode,
            rendering_params.path_sample_count,
            uses_webgl_instance_data,
        );
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform_alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
        let globals_size = std::mem::size_of::<GlobalParams>() as u64;
        let gamma_size = std::mem::size_of::<GammaParams>() as u64;
        let path_globals_offset = globals_size.next_multiple_of(uniform_alignment);
        let gamma_offset = (path_globals_offset + globals_size).next_multiple_of(uniform_alignment);
        let globals_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals_buffer"),
            size: gamma_offset + gamma_size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (instance_data, instance_data_capacity, max_instance_data_size) =
            if uses_webgl_instance_data {
                let max_texture_dimension = device.limits().max_texture_dimension_2d;
                let max_instance_data_size = (u64::from(max_texture_dimension).pow(2)
                    * INSTANCE_TEXTURE_TEXEL_SIZE)
                    .min(MAX_INSTANCE_BUFFER_SIZE);
                let initial_capacity = (2 * 1024 * 1024).min(max_instance_data_size);
                let (instance_data, capacity) =
                    Self::create_instance_texture(&device, initial_capacity, max_texture_dimension);
                (instance_data, capacity, max_instance_data_size)
            } else {
                let max_buffer_size = device
                    .limits()
                    .max_buffer_size
                    .min(device.limits().max_storage_buffer_binding_size)
                    .min(MAX_INSTANCE_BUFFER_SIZE);
                let initial_capacity = (2 * 1024 * 1024).min(max_buffer_size);
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instance_buffer"),
                    size: initial_capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                (
                    InstanceData::Storage(buffer),
                    initial_capacity,
                    max_buffer_size,
                )
            };
        let globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals_bind_group"),
            layout: &bind_group_layouts.globals,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: 0,
                        size: NonZeroU64::new(globals_size),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: gamma_offset,
                        size: NonZeroU64::new(gamma_size),
                    }),
                },
            ],
        });
        let path_globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("path_globals_bind_group"),
            layout: &bind_group_layouts.globals,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: path_globals_offset,
                        size: NonZeroU64::new(globals_size),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: gamma_offset,
                        size: NonZeroU64::new(gamma_size),
                    }),
                },
            ],
        });
        let instance_bind_group = Self::create_instance_bind_group(
            &device,
            &bind_group_layouts.instances,
            &instance_data,
        );
        let max_texture_size = device.limits().max_texture_dimension_2d;

        Self {
            resources: WgpuResources {
                device,
                queue,
                pipelines,
                bind_group_layouts,
                atlas_sampler,
                atlas_texture_bind_groups: FxHashMap::default(),
                globals_buffer,
                globals_bind_group,
                path_globals_bind_group,
                instance_data,
                instance_bind_group,
                path_intermediate_texture: None,
                path_intermediate_view: None,
                path_intermediate_bind_group: None,
                path_msaa_texture: None,
                path_msaa_view: None,
                backdrop_textures: None,
            },
            atlas,
            path_globals_offset,
            gamma_offset,
            instance_data_capacity,
            max_instance_data_size,
            uses_webgl_instance_data,
            rendering_params,
            is_bgr: false,
            dual_source_blending,
            adapter_info: context.adapter.get_info(),
            target_format,
            max_texture_size,
            last_globals: None,
            last_gamma: None,
            instance_staging: Vec::new(),
            path_vertices_scratch: Vec::new(),
            path_sprites_scratch: Vec::new(),
        }
    }

    fn resources(&self) -> &WgpuResources {
        &self.resources
    }

    fn resources_mut(&mut self) -> &mut WgpuResources {
        &mut self.resources
    }

    /// Without dual-source blending, subpixel sprites keep drawing through the mono pipeline.
    fn ensure_subpixel_pipeline(&mut self) {
        if !self.dual_source_blending || self.resources.pipelines.subpixel_sprites.is_some() {
            return;
        }
        let device = &self.resources.device;
        // ZED-5G1 guard: a flag and device feature mismatch aborted wgpu-hal, root cause unknown.
        if !device
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING)
        {
            log::error!(
                "BUG: dual_source_blending flag is true but device does not \
                 have DUAL_SOURCE_BLENDING enabled (device features: {:?}). \
                 Falling back to mono text rendering. Please report this at \
                 https://github.com/zed-industries/zed/issues",
                device.features(),
            );
            // Logged once: later frames take the mono pipeline without asking again.
            self.dual_source_blending = false;
            return;
        }
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_subpixel_shaders"),
            source: wgpu::ShaderSource::Wgsl(SUBPIXEL_SHADERS.into()),
        });
        let subpixel_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Src1,
                dst_factor: wgpu::BlendFactor::OneMinusSrc1,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let layouts = &self.resources.bind_group_layouts;
        let pipeline = create_render_pipeline(
            device,
            "subpixel_sprites",
            "vs_subpixel_sprite",
            "fs_subpixel_sprite",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::ColorTargetState {
                format: self.target_format,
                blend: Some(subpixel_blend),
                write_mask: wgpu::ColorWrites::COLOR,
            })],
            1,
            &module,
        );
        self.resources.pipelines.subpixel_sprites = Some(pipeline);
    }

    /// Path rendering goes through an intermediate texture that must match the frame
    /// target's dimensions, so the textures are keyed by size and rebuilt on mismatch.
    fn ensure_intermediate_textures(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;
        if self
            .resources
            .path_intermediate_texture
            .as_ref()
            .is_some_and(|texture| texture.width() == width && texture.height() == height)
        {
            return;
        }

        let format = self.target_format;
        let path_sample_count = self.rendering_params.path_sample_count;
        let resources = &mut self.resources;

        let (texture, view) =
            Self::create_path_intermediate(&resources.device, format, width, height);
        let bind_group = resources
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("path_intermediate_texture_bind_group"),
                layout: &resources.bind_group_layouts.texture,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&resources.atlas_sampler),
                    },
                ],
            });
        resources.path_intermediate_texture = Some(texture);
        resources.path_intermediate_view = Some(view);
        resources.path_intermediate_bind_group = Some(bind_group);

        let (path_msaa_texture, path_msaa_view) = Self::create_msaa_if_needed(
            &resources.device,
            format,
            width,
            height,
            path_sample_count,
        )
        .map(|(texture, view)| (Some(texture), Some(view)))
        .unwrap_or((None, None));
        resources.path_msaa_texture = path_msaa_texture;
        resources.path_msaa_view = path_msaa_view;
    }

    fn render_frame(
        &mut self,
        scene: &Scene,
        target: &wgpu::Texture,
        target_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        premultiplied_alpha: bool,
        clear_color: wgpu::Color,
    ) -> Result<wgpu::SubmissionIndex> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid render target size: {size:?}"
        );
        anyhow::ensure!(
            size.width.0 as u32 <= self.max_texture_size
                && size.height.0 as u32 <= self.max_texture_size,
            "render target size {size:?} exceeds maximum texture dimension {}",
            self.max_texture_size
        );

        self.atlas.before_frame();
        // A full-window intermediate plus its MSAA copy is ~70 MB at 1440p; only frames that draw paths need it.
        if !scene.paths.is_empty() {
            self.ensure_intermediate_textures(size);
        }
        // Three more frame-sized textures, kept only while something blurs.
        if scene.backdrop_blurs.is_empty() {
            self.resources.backdrop_textures = None;
        } else {
            self.ensure_backdrop_textures(size, scene.backdrop_blurs.len());
        }
        if !scene.subpixel_sprites.is_empty() {
            self.ensure_subpixel_pipeline();
        }

        let gamma_params = GammaParams {
            gamma_ratios: self.rendering_params.gamma_ratios,
            grayscale_enhanced_contrast: self.rendering_params.grayscale_enhanced_contrast,
            subpixel_enhanced_contrast: self.rendering_params.subpixel_enhanced_contrast,
            is_bgr: self.is_bgr as u32,
            _pad: 0,
        };
        let globals = GlobalParams {
            viewport_size: [size.width.0 as f32, size.height.0 as f32],
            premultiplied_alpha: premultiplied_alpha as u32,
            pad: 0,
        };
        let path_globals = GlobalParams {
            premultiplied_alpha: 0,
            ..globals
        };
        if self.last_globals != Some(globals) {
            self.resources.queue.write_buffer(
                &self.resources.globals_buffer,
                0,
                bytemuck::bytes_of(&globals),
            );
            self.resources.queue.write_buffer(
                &self.resources.globals_buffer,
                self.path_globals_offset,
                bytemuck::bytes_of(&path_globals),
            );
            self.last_globals = Some(globals);
        }
        if self.last_gamma != Some(gamma_params) {
            self.resources.queue.write_buffer(
                &self.resources.globals_buffer,
                self.gamma_offset,
                bytemuck::bytes_of(&gamma_params),
            );
            self.last_gamma = Some(gamma_params);
        }

        self.record_frame(scene, target, target_view, clear_color)
            .inspect_err(|_| {
                // Queue writes are staged before encoding; flush them even if the frame fails.
                self.resources.queue.submit(std::iter::empty());
            })
    }

    fn record_frame(
        &mut self,
        scene: &Scene,
        frame: &wgpu::Texture,
        frame_view: &wgpu::TextureView,
        clear_color: wgpu::Color,
    ) -> Result<wgpu::SubmissionIndex> {
        self.ensure_frame_instance_capacity(scene).with_context(|| {
            format!(
                "scene too large: {} paths, {} shadows, {} quads, {} underlines, {} monochrome sprites, {} subpixel sprites, {} polychrome sprites",
                scene.paths.len(),
                scene.shadows.len(),
                scene.quads.len(),
                scene.underlines.len(),
                scene.monochrome_sprites.len(),
                scene.subpixel_sprites.len(),
                scene.polychrome_sprites.len(),
            )
        })?;
        let mut instance_offset = 0;
        let instance_bindings = self
            .write_instances(scene, &mut instance_offset)
            .with_context(|| {
                format!(
                    "scene too large: {} paths, {} shadows, {} quads, {} underlines, {} monochrome sprites, {} subpixel sprites, {} polychrome sprites",
                    scene.paths.len(),
                    scene.shadows.len(),
                    scene.quads.len(),
                    scene.underlines.len(),
                    scene.monochrome_sprites.len(),
                    scene.subpixel_sprites.len(),
                    scene.polychrome_sprites.len(),
                )
            })?;
        self.prepare_texture_bind_groups(scene);

        let mut encoder =
            self.resources()
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("main_encoder"),
                });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: frame_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            let mut pass_state = MainPassState::default();

            for batch in scene.batches() {
                match batch {
                    PrimitiveBatch::Quads(range) => self.draw_instances(
                        &instance_bindings.quads,
                        MainPipeline::Quads,
                        &self.resources().pipelines.quads,
                        instance_range(range),
                        &mut pass,
                        &mut pass_state,
                    ),
                    PrimitiveBatch::Shadows(range) => self.draw_instances(
                        &instance_bindings.shadows,
                        MainPipeline::Shadows,
                        &self.resources().pipelines.shadows,
                        instance_range(range),
                        &mut pass,
                        &mut pass_state,
                    ),
                    PrimitiveBatch::Paths(range) => {
                        let paths = &scene.paths[range];
                        if paths.is_empty() {
                            continue;
                        }

                        drop(pass);
                        let rasterized = self.draw_paths_to_intermediate(
                            &mut encoder,
                            paths,
                            &mut instance_offset,
                        )?;

                        pass = begin_continued_pass(&mut encoder, frame_view);
                        pass_state.reset();

                        if rasterized {
                            self.draw_paths_from_intermediate(
                                paths,
                                &mut instance_offset,
                                &mut pass,
                                &mut pass_state,
                            )?;
                        }
                    }
                    PrimitiveBatch::Underlines(range) => self.draw_instances(
                        &instance_bindings.underlines,
                        MainPipeline::Underlines,
                        &self.resources().pipelines.underlines,
                        instance_range(range),
                        &mut pass,
                        &mut pass_state,
                    ),
                    PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                        self.draw_sprites(
                            &instance_bindings.monochrome_sprites,
                            texture_id,
                            MainPipeline::MonoSprites,
                            &self.resources().pipelines.mono_sprites,
                            instance_range(range),
                            &mut pass,
                            &mut pass_state,
                        )?;
                    }
                    PrimitiveBatch::SubpixelSprites { texture_id, range } => {
                        let resources = self.resources();
                        let (kind, pipeline) = match resources.pipelines.subpixel_sprites.as_ref() {
                            Some(pipeline) => (MainPipeline::SubpixelSprites, pipeline),
                            None => (MainPipeline::MonoSprites, &resources.pipelines.mono_sprites),
                        };
                        self.draw_sprites(
                            &instance_bindings.subpixel_sprites,
                            texture_id,
                            kind,
                            pipeline,
                            instance_range(range),
                            &mut pass,
                            &mut pass_state,
                        )?;
                    }
                    PrimitiveBatch::PolychromeSprites { texture_id, range } => {
                        self.draw_sprites(
                            &instance_bindings.polychrome_sprites,
                            texture_id,
                            MainPipeline::PolySprites,
                            &self.resources().pipelines.poly_sprites,
                            instance_range(range),
                            &mut pass,
                            &mut pass_state,
                        )?;
                    }
                    // Surfaces are macOS-only for video playback and are not
                    // implemented by the WGPU renderer.
                    PrimitiveBatch::Surfaces(_surfaces) => {}
                    PrimitiveBatch::BackdropBlur(index) => {
                        drop(pass);
                        self.draw_backdrop_blur(
                            &mut encoder,
                            index,
                            &scene.backdrop_blurs[index],
                            frame,
                            frame_view,
                        );
                        pass = begin_continued_pass(&mut encoder, frame_view);
                        pass_state.reset();
                    }
                }
            }
        }

        let submission = self
            .resources()
            .queue
            .submit(std::iter::once(encoder.finish()));
        Ok(submission)
    }

    fn create_instance_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        instance_data: &InstanceData,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("instance_data_bind_group"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: match instance_data {
                    InstanceData::Storage(buffer) => buffer.as_entire_binding(),
                    InstanceData::Texture { view, .. } => wgpu::BindingResource::TextureView(view),
                },
            }],
        })
    }

    fn ensure_frame_instance_capacity(&mut self, scene: &Scene) -> Result<()> {
        let required = frame_instance_bytes(scene, self.instance_byte_alignment());
        if required > self.instance_data_capacity {
            self.grow_instance_data(required)?;
        }
        Ok(())
    }

    fn instance_byte_alignment(&self) -> u64 {
        if self.uses_webgl_instance_data {
            INSTANCE_TEXTURE_TEXEL_SIZE
        } else {
            wgpu::COPY_BUFFER_ALIGNMENT
        }
    }

    fn stage_instances<T: NoUninit>(
        staging: &mut Vec<u8>,
        instances: &[T],
    ) -> Result<InstanceBinding> {
        if instances.is_empty() {
            return Ok(InstanceBinding { first_instance: 0 });
        }
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        let (offset, end) = instance_byte_range::<T>(
            staging.len() as u64,
            instances.len(),
            wgpu::COPY_BUFFER_ALIGNMENT,
        );
        staging.resize(offset as usize, 0);
        staging.extend_from_slice(bytemuck::cast_slice(instances));
        staging.resize(end as usize, 0);
        let first_instance =
            u32::try_from(offset / stride).context("instance index exceeds u32 range")?;
        Ok(InstanceBinding { first_instance })
    }

    fn write_instances(
        &mut self,
        scene: &Scene,
        instance_offset: &mut u64,
    ) -> Result<InstanceBindings> {
        if !self.uses_webgl_instance_data {
            self.instance_staging.clear();
            let bindings = InstanceBindings {
                quads: Self::stage_instances(&mut self.instance_staging, &scene.quads)?,
                shadows: Self::stage_instances(&mut self.instance_staging, &scene.shadows)?,
                underlines: Self::stage_instances(&mut self.instance_staging, &scene.underlines)?,
                monochrome_sprites: Self::stage_instances(
                    &mut self.instance_staging,
                    &scene.monochrome_sprites,
                )?,
                subpixel_sprites: Self::stage_instances(
                    &mut self.instance_staging,
                    &scene.subpixel_sprites,
                )?,
                polychrome_sprites: Self::stage_instances(
                    &mut self.instance_staging,
                    &scene.polychrome_sprites,
                )?,
            };
            ensure_instance_capacity(
                self.instance_staging.len() as u64,
                self.instance_data_capacity,
            )?;
            if !self.instance_staging.is_empty() {
                if let InstanceData::Storage(buffer) = &self.resources.instance_data {
                    self.resources
                        .queue
                        .write_buffer(buffer, 0, &self.instance_staging);
                }
            }
            *instance_offset = self.instance_staging.len() as u64;
            return Ok(bindings);
        }
        Ok(InstanceBindings {
            quads: self.write_instance_binding(instance_offset, &scene.quads)?,
            shadows: self.write_instance_binding(instance_offset, &scene.shadows)?,
            underlines: self.write_instance_binding(instance_offset, &scene.underlines)?,
            monochrome_sprites: self
                .write_instance_binding(instance_offset, &scene.monochrome_sprites)?,
            subpixel_sprites: self
                .write_instance_binding(instance_offset, &scene.subpixel_sprites)?,
            polychrome_sprites: self
                .write_instance_binding(instance_offset, &scene.polychrome_sprites)?,
        })
    }

    fn create_texture_bind_group(
        &self,
        label: &str,
        texture_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let resources = self.resources();
        resources
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &resources.bind_group_layouts.texture,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(texture_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&resources.atlas_sampler),
                    },
                ],
            })
    }

    fn prepare_texture_bind_groups(&mut self, scene: &Scene) {
        let mut texture_ids = SmallVec::<[AtlasTextureId; 8]>::new();
        for batch in scene.batches() {
            let texture_id = match batch {
                PrimitiveBatch::MonochromeSprites { texture_id, .. }
                | PrimitiveBatch::SubpixelSprites { texture_id, .. }
                | PrimitiveBatch::PolychromeSprites { texture_id, .. } => texture_id,
                _ => continue,
            };
            if !texture_ids.contains(&texture_id) {
                texture_ids.push(texture_id);
            }
        }

        self.resources_mut()
            .atlas_texture_bind_groups
            .retain(|texture_id, _| texture_ids.contains(texture_id));

        for texture_id in texture_ids {
            let Some(texture_info) = self.atlas.get_texture_info(texture_id) else {
                self.resources_mut()
                    .atlas_texture_bind_groups
                    .remove(&texture_id);
                continue;
            };
            let is_current = self
                .resources()
                .atlas_texture_bind_groups
                .get(&texture_id)
                .is_some_and(|cached| cached.texture_generation == texture_info.generation);
            if is_current {
                continue;
            }

            let bind_group =
                self.create_texture_bind_group("atlas_texture_bind_group", &texture_info.view);
            self.resources_mut().atlas_texture_bind_groups.insert(
                texture_id,
                CachedTextureBindGroup {
                    texture_generation: texture_info.generation,
                    bind_group,
                },
            );
        }
    }

    fn draw_instances(
        &self,
        instances: &InstanceBinding,
        pipeline_kind: MainPipeline,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
        pass_state: &mut MainPassState,
    ) {
        if range.is_empty() {
            return;
        }
        let resources = self.resources();
        pass_state.set_pipeline(pipeline_kind, pipeline, pass);
        pass_state.ensure_shared(resources, pass);
        pass.draw(
            0..4,
            instances.first_instance + range.start..instances.first_instance + range.end,
        );
    }

    fn draw_sprites(
        &self,
        sprite_instances: &InstanceBinding,
        texture_id: AtlasTextureId,
        pipeline_kind: MainPipeline,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
        pass_state: &mut MainPassState,
    ) -> Result<()> {
        if range.is_empty() {
            return Ok(());
        }
        let resources = self.resources();
        // The atlas has released this texture; the batch belongs to a stale
        // paint that will be replaced once its view re-renders.
        let Some(texture) = resources.atlas_texture_bind_groups.get(&texture_id) else {
            return Ok(());
        };
        pass_state.set_pipeline(pipeline_kind, pipeline, pass);
        pass_state.ensure_shared(resources, pass);
        pass_state.set_texture(texture_id, &texture.bind_group, pass);
        pass.draw(
            0..4,
            sprite_instances.first_instance + range.start
                ..sprite_instances.first_instance + range.end,
        );
        Ok(())
    }

    fn draw_paths_from_intermediate(
        &mut self,
        paths: &[Path<ScaledPixels>],
        instance_offset: &mut u64,
        pass: &mut wgpu::RenderPass<'_>,
        pass_state: &mut MainPassState,
    ) -> Result<()> {
        self.path_sprites_scratch.clear();
        let first_path = &paths[0];
        if paths_share_order(paths) {
            self.path_sprites_scratch
                .extend(paths.iter().map(|p| PathSprite {
                    bounds: p.clipped_bounds(),
                }));
        } else {
            let mut bounds = first_path.clipped_bounds();
            for path in paths.iter().skip(1) {
                bounds = bounds.union(&path.clipped_bounds());
            }
            self.path_sprites_scratch.push(PathSprite { bounds });
        }
        if self.resources().path_intermediate_bind_group.is_none() {
            return Ok(());
        }
        let sprite_count = self.path_sprites_scratch.len() as u32;
        let sprites = std::mem::take(&mut self.path_sprites_scratch);
        let instances = self.write_instance_binding(instance_offset, &sprites);
        self.path_sprites_scratch = sprites;
        let instances = instances?;
        let resources = self.resources();
        let Some(texture) = resources.path_intermediate_bind_group.as_ref() else {
            return Ok(());
        };
        pass.set_pipeline(&resources.pipelines.paths);
        pass_state.ensure_shared(resources, pass);
        pass.set_bind_group(2, texture, &[]);
        pass_state.pipeline = None;
        pass_state.texture = None;
        pass.draw(
            0..4,
            instances.first_instance..instances.first_instance + sprite_count,
        );
        Ok(())
    }

    /// Makes textures for a `size` frame and parameter slots for `blurs` blurs, keeping what fits.
    fn ensure_backdrop_textures(&mut self, size: Size<DevicePixels>, blurs: usize) {
        let (width, height) = (size.width.0 as u32, size.height.0 as u32);
        let slots = (blurs * BACKDROP_PASSES) as u64;
        if self
            .resources
            .backdrop_textures
            .as_ref()
            .is_some_and(|textures| {
                textures.copy.width() == width
                    && textures.copy.height() == height
                    && textures.params_slots >= slots
            })
        {
            return;
        }
        let device = &self.resources.device;
        let create = |label, usage| {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.target_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (texture, view)
        };
        let (copy, copy_view) = create("backdrop_copy", wgpu::TextureUsages::COPY_DST);
        let (_, first_view) = create("backdrop_first", wgpu::TextureUsages::RENDER_ATTACHMENT);
        let (_, second_view) = create("backdrop_second", wgpu::TextureUsages::RENDER_ATTACHMENT);

        // Room to grow, so a frame with one more blur does not rebuild it all.
        let params_slots = slots.next_power_of_two().max(BACKDROP_PASSES as u64);
        let params_stride = (std::mem::size_of::<BackdropParams>() as u64)
            .next_multiple_of(device.limits().min_uniform_buffer_offset_alignment as u64);
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop_params"),
            size: params_stride * params_slots,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = |source: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("backdrop_bind_group"),
                layout: &self.resources.bind_group_layouts.backdrop,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &params,
                            offset: 0,
                            size: NonZeroU64::new(std::mem::size_of::<BackdropParams>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(source),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&copy_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.resources.atlas_sampler),
                    },
                ],
            })
        };
        // What each pass reads: the copy, the shrunk copy, its x blur, its blur.
        let bind_groups = [
            bind_group(&copy_view),
            bind_group(&first_view),
            bind_group(&second_view),
            bind_group(&first_view),
        ];
        self.resources.backdrop_textures = Some(BackdropTextures {
            copy,
            first_view,
            second_view,
            params,
            params_stride,
            params_slots,
            bind_groups,
        });
    }

    /// Copies, shrinks, blurs and draws back the frame under `blur`, the scene's `index`th.
    fn draw_backdrop_blur(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        index: usize,
        blur: &BackdropBlur,
        frame: &wgpu::Texture,
        frame_view: &wgpu::TextureView,
    ) {
        // The surface was set up without copying; that was logged then.
        if !frame.usage().contains(wgpu::TextureUsages::COPY_SRC) {
            return;
        }
        let Some((radius, scale)) = backdrop_downscale(blur.radius) else {
            return;
        };
        let blur = BackdropBlur { radius, ..*blur };
        let frame_size = (frame.width(), frame.height());
        let drawn = blur.bounds.intersect(&blur.content_mask.bounds);
        let (Some(target), Some(region)) = (
            PixelRect::covering(drawn, frame_size),
            PixelRect::covering(blur.sampled_bounds(), frame_size),
        ) else {
            return;
        };
        let Some(textures) = self.resources.backdrop_textures.as_ref() else {
            return;
        };
        let shrunk = PixelRect {
            x: 0,
            y: 0,
            width: region.width.div_ceil(scale),
            height: region.height.div_ceil(scale),
        };

        let origin = wgpu::Origin3d {
            x: region.x,
            y: region.y,
            z: 0,
        };
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: frame,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &textures.copy,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: region.width,
                height: region.height,
                depth_or_array_layers: 1,
            },
        );

        let shrunk_params = BackdropParams {
            target_rect: shrunk.to_vec4(),
            source_clamp: shrunk.sample_clamp(),
            target_size: [frame_size.0 as f32, frame_size.1 as f32],
            scale: scale as f32,
            sigma: blur.radius.0 / scale as f32,
            ..Default::default()
        };
        let pipelines = &self.resources.pipelines;
        let passes = [
            (
                &pipelines.backdrop_downsample,
                &textures.first_view,
                BackdropParams {
                    source_clamp: region.sample_clamp(),
                    region: [region.x as f32, region.y as f32, 0., 0.],
                    ..shrunk_params
                },
            ),
            (
                &pipelines.backdrop_blur,
                &textures.second_view,
                BackdropParams {
                    region: [0., 0., 1., 0.],
                    ..shrunk_params
                },
            ),
            (
                &pipelines.backdrop_blur,
                &textures.first_view,
                BackdropParams {
                    region: [0., 0., 0., 1.],
                    ..shrunk_params
                },
            ),
            (
                &pipelines.backdrop_composite,
                frame_view,
                BackdropParams {
                    target_rect: target.to_vec4(),
                    region: [region.x as f32, region.y as f32, 0., 0.],
                    bounds: PodBounds::from(blur.bounds).to_vec4(),
                    corner_radii: [
                        blur.corner_radii.top_left.0,
                        blur.corner_radii.top_right.0,
                        blur.corner_radii.bottom_right.0,
                        blur.corner_radii.bottom_left.0,
                    ],
                    content_mask: PodBounds::from(blur.content_mask.bounds).to_vec4(),
                    opacity: blur.opacity,
                    ..shrunk_params
                },
            ),
        ];
        for (pass_index, ((pipeline, target_view, params), bind_group)) in
            passes.into_iter().zip(&textures.bind_groups).enumerate()
        {
            let offset = (index * BACKDROP_PASSES + pass_index) as u64 * textures.params_stride;
            self.resources.queue.write_buffer(
                &textures.params,
                offset,
                bytemuck::bytes_of(&params),
            );
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.resources.globals_bind_group, &[]);
            pass.set_bind_group(1, bind_group, &[offset as u32]);
            pass.draw(0..4, 0..1);
        }
    }

    fn draw_paths_to_intermediate(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        paths: &[Path<ScaledPixels>],
        instance_offset: &mut u64,
    ) -> Result<bool> {
        self.path_vertices_scratch.clear();
        for path in paths {
            let bounds = path.clipped_bounds();
            self.path_vertices_scratch
                .extend(path.vertices.iter().map(|v| PathRasterizationVertex {
                    xy_position: v.xy_position,
                    st_position: v.st_position,
                    color: path.color,
                    bounds,
                }));
        }

        if self.path_vertices_scratch.is_empty() {
            return Ok(false);
        }

        let vertex_count = self.path_vertices_scratch.len() as u32;
        let vertices = std::mem::take(&mut self.path_vertices_scratch);
        let vertex_binding = self.write_instance_binding(instance_offset, &vertices);
        self.path_vertices_scratch = vertices;
        let vertex_binding = vertex_binding?;

        let resources = self.resources();
        let Some(path_intermediate_view) = resources.path_intermediate_view.as_ref() else {
            return Ok(false);
        };

        let (target_view, resolve_target) = if let Some(ref msaa_view) = resources.path_msaa_view {
            (msaa_view, Some(path_intermediate_view))
        } else {
            (path_intermediate_view, None)
        };

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("path_rasterization_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });

            pass.set_pipeline(&resources.pipelines.path_rasterization);
            pass.set_bind_group(0, &resources.path_globals_bind_group, &[]);
            pass.set_bind_group(1, &resources.instance_bind_group, &[]);
            // The path rasterization shader loads records by vertex index
            // rather than instance index, so the allocation's base shifts the
            // vertex range here.
            pass.draw(
                vertex_binding.first_instance..vertex_binding.first_instance + vertex_count,
                0..1,
            );
        }

        Ok(true)
    }

    fn write_instance_binding<T: NoUninit>(
        &mut self,
        instance_offset: &mut u64,
        instances: &[T],
    ) -> Result<InstanceBinding> {
        if instances.is_empty() {
            return Ok(InstanceBinding { first_instance: 0 });
        }
        let data = bytemuck::cast_slice(instances);
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        let (offset, end) = instance_byte_range::<T>(
            *instance_offset,
            instances.len(),
            self.instance_byte_alignment(),
        );
        ensure_instance_capacity(end, self.instance_data_capacity)?;
        *instance_offset = end;

        let first_instance =
            u32::try_from(offset / stride).context("instance index exceeds u32 range")?;

        let resources = self.resources();
        match &resources.instance_data {
            InstanceData::Storage(buffer) => resources.queue.write_buffer(buffer, offset, data),
            InstanceData::Texture { .. } => Self::write_instance_texture(resources, offset, data),
        }
        Ok(InstanceBinding { first_instance })
    }

    fn write_instance_texture(resources: &WgpuResources, offset: u64, data: &[u8]) {
        let InstanceData::Texture {
            texture,
            width,
            height,
            ..
        } = &resources.instance_data
        else {
            return;
        };
        let mut byte_offset = 0usize;
        let mut texel_offset = offset / INSTANCE_TEXTURE_TEXEL_SIZE;
        while byte_offset < data.len() {
            let x = (texel_offset % u64::from(*width)) as u32;
            let y = (texel_offset / u64::from(*width)) as u32;
            if y >= *height {
                // The capacity check in write_instance_binding should make this
                // unreachable. Truncating silently would leave stale bytes in the
                // texture and draw garbage for the remaining instances.
                debug_assert!(
                    false,
                    "instance texture write out of bounds: row {y} >= height {}",
                    *height
                );
                log::error!(
                    "instance texture write out of bounds; dropping {} bytes of instance data",
                    data.len() - byte_offset
                );
                return;
            }
            let available_texels = u64::from(*width - x);
            let remaining_bytes = data.len() - byte_offset;
            let complete_texels = remaining_bytes as u64 / INSTANCE_TEXTURE_TEXEL_SIZE;
            let texels = complete_texels.min(available_texels);
            if texels > 0 {
                let byte_count = (texels * INSTANCE_TEXTURE_TEXEL_SIZE) as usize;
                resources.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x, y, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data[byte_offset..byte_offset + byte_count],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(byte_count as u32),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d {
                        width: texels as u32,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
                byte_offset += byte_count;
                texel_offset += texels;
                continue;
            }

            let mut final_texel = [0; INSTANCE_TEXTURE_TEXEL_SIZE as usize];
            final_texel[..remaining_bytes].copy_from_slice(&data[byte_offset..]);
            resources.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &final_texel,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(INSTANCE_TEXTURE_TEXEL_SIZE as u32),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            break;
        }
    }

    fn grow_instance_data(&mut self, required: u64) -> Result<()> {
        let capacity = (self.instance_data_capacity * 2)
            .max(required.next_power_of_two())
            .min(self.max_instance_data_size);
        anyhow::ensure!(
            capacity >= required,
            "instance data needs {required} bytes, above the maximum of {}",
            self.max_instance_data_size
        );
        anyhow::ensure!(
            capacity > self.instance_data_capacity,
            "frame instance data exceeds the {}-byte maximum",
            self.max_instance_data_size
        );
        log::debug!(
            "instance data grown from {} to {capacity}",
            self.instance_data_capacity
        );
        // Grow before staging any frame data so every draw uses the same backing allocation.
        let uses_webgl_instance_data = self.uses_webgl_instance_data;
        let resources = self.resources_mut();
        if uses_webgl_instance_data {
            let max_texture_dimension = resources.device.limits().max_texture_dimension_2d;
            let (instance_data, actual_capacity) =
                Self::create_instance_texture(&resources.device, capacity, max_texture_dimension);
            resources.instance_data = instance_data;
            self.instance_data_capacity = actual_capacity;
        } else {
            resources.instance_data =
                InstanceData::Storage(resources.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instance_buffer"),
                    size: capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            self.instance_data_capacity = capacity;
        }
        let resources = self.resources_mut();
        resources.instance_bind_group = Self::create_instance_bind_group(
            &resources.device,
            &resources.bind_group_layouts.instances,
            &resources.instance_data,
        );
        Ok(())
    }
}

impl WgpuRenderer {
    /// Mark the surface as unconfigured so rendering is skipped until a new
    /// surface is provided via [`replace_surface`](Self::replace_surface).
    ///
    /// This does **not** drop the renderer — the device, queue, atlas, and
    /// pipelines stay alive.  Use this when the native window is destroyed
    /// (e.g. Android `TerminateWindow`) but you intend to re-create the
    /// surface later without losing cached atlas textures.
    pub fn unconfigure_surface(&mut self) {
        self.state = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready { core, surface } => {
                drop(surface);
                RendererState::Unconfigured { core }
            }
            state @ (RendererState::Unconfigured { .. } | RendererState::Released) => state,
        };
        // Drop intermediate textures since they reference the old surface size.
        if let Some(core) = self.core_mut() {
            core.resources.invalidate_intermediate_textures();
        }
    }

    /// Replace the wgpu surface with a new one (e.g. after Android destroys
    /// and recreates the native window).  Keeps the device, queue, atlas, and
    /// all pipelines intact so cached `AtlasTextureId`s remain valid.
    ///
    /// The `instance` **must** be the same [`wgpu::Instance`] that was used to
    /// create the adapter and device (i.e. from the [`WgpuContext`]).  Using a
    /// different instance will cause a "Device does not exist" panic because
    /// the wgpu device is bound to its originating instance.
    #[cfg(not(target_family = "wasm"))]
    pub fn replace_surface<W: HasWindowHandle + HasDisplayHandle>(
        &mut self,
        window: &W,
        config: WgpuSurfaceConfig,
        instance: &wgpu::Instance,
    ) -> anyhow::Result<()> {
        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;
        let raw_display_handle = window
            .display_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get display handle: {e}"))?
            .as_raw();

        let surface = create_surface(instance, raw_display_handle, window_handle.as_raw())?;

        let width = (config.size.width.0 as u32).max(1);
        let height = (config.size.height.0 as u32).max(1);

        let alpha_mode = if config.transparent {
            self.transparent_alpha_mode
        } else {
            self.opaque_alpha_mode
        };

        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface_config.alpha_mode = alpha_mode;
        if let Some(mode) = config.preferred_present_mode {
            self.surface_config.present_mode = mode;
        }

        let mut core = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready {
                core,
                surface: old_surface,
            } => {
                drop(old_surface);
                core
            }
            RendererState::Unconfigured { core } => core,
            RendererState::Released => {
                anyhow::bail!("Cannot replace the surface: GPU resources have been released")
            }
        };
        surface.configure(&core.resources.device, &self.surface_config);
        self.suboptimal.swapchain_replaced();
        core.resources.invalidate_intermediate_textures();
        self.state = RendererState::Ready { surface, core };

        Ok(())
    }

    pub fn destroy(&mut self) {
        // Release surface-bound GPU resources eagerly so the underlying native
        // window can be destroyed before the renderer itself is dropped.
        self.state = RendererState::Released;
    }

    /// Returns true if the GPU device was lost and recovery is needed.
    pub fn device_lost(&self) -> bool {
        self.device_errors.device_lost()
    }

    /// Watches the GPU work submitted so far, which includes a frame [`Self::draw`] just presented.
    #[cfg(not(target_family = "wasm"))]
    pub fn track_gpu_completion(
        &mut self,
        frame_id: u64,
        submitted_at: std::time::Duration,
        clock: crate::FenceClock,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) {
        let Some(core) = self.core() else {
            return;
        };
        let device = Arc::clone(&core.resources().device);
        let queue = Arc::clone(&core.resources().queue);
        if !matches!(&self.gpu_fence, Some((_, watched)) if Arc::ptr_eq(watched, &device)) {
            // Frames an old watcher still holds resolve, go stale or are reported unobserved when it drops.
            let started = crate::gpu_fence::fence_for(&device, &self.device_errors, clock);
            self.gpu_fence = match started {
                Ok(fence) => Some((fence, device)),
                Err(error) => {
                    warn!("GPU completion watcher could not start: {error}");
                    None
                }
            };
        }
        if let Some((fence, _)) = &self.gpu_fence {
            fence.track(&queue, frame_id, submitted_at, &self.gpu_completions, wake);
        }
    }

    /// GPU completions observed since the last drain, and how many were dropped unretained.
    #[cfg(not(target_family = "wasm"))]
    pub fn drain_gpu_completions(&self) -> (Vec<gpui::GpuCompletion>, usize) {
        self.gpu_completions.drain()
    }

    /// Returns true if a redraw is needed because GPU state was cleared.
    /// Calling this method clears the flag.
    pub fn needs_redraw(&mut self) -> bool {
        std::mem::take(&mut self.needs_redraw)
    }

    /// Recovers from a lost GPU device by recreating the renderer with a new context.
    ///
    /// Call this after detecting `device_lost()` returns true.
    ///
    /// This method coordinates recovery across multiple windows:
    /// - The first window to call this will recreate the shared context
    /// - Subsequent windows will adopt the already-recovered context
    #[cfg(not(target_family = "wasm"))]
    pub fn recover<W>(&mut self, window: &W) -> anyhow::Result<()>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let gpu_context = self.context.as_ref().expect("recover requires gpu_context");

        // Check if another window already recovered the context
        let needs_new_context = gpu_context
            .borrow()
            .as_ref()
            .is_none_or(|ctx| ctx.device_lost());

        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;
        let raw_display_handle = window
            .display_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get display handle: {e}"))?
            .as_raw();

        let surface = if needs_new_context {
            log::warn!("GPU device lost, recreating context...");

            // Drop old resources to release Arc<Device>/Arc<Queue> and GPU resources
            self.state = RendererState::Released;
            self.gpu_fence = None;
            *gpu_context.borrow_mut() = None;

            // Wait briefly for the GPU driver to stabilize, then try to
            // recreate the context without software renderers. If this fails
            // the caller should request another frame and retry — the real GPU
            // may need more time to come back (e.g. after suspend/resume).
            std::thread::sleep(std::time::Duration::from_millis(350));

            let instance = WgpuContext::instance(Some(Box::new(window.clone())));
            let surface = create_surface(&instance, raw_display_handle, window_handle.as_raw())?;
            let new_context =
                WgpuContext::new_rejecting_software(instance, &surface, self.compositor_gpu)?;
            *gpu_context.borrow_mut() = Some(new_context);
            surface
        } else {
            let ctx_ref = gpu_context.borrow();
            let instance = &ctx_ref.as_ref().unwrap().instance;
            create_surface(instance, raw_display_handle, window_handle.as_raw())?
        };

        let config = WgpuSurfaceConfig {
            size: gpui::Size {
                width: gpui::DevicePixels(self.surface_config.width as i32),
                height: gpui::DevicePixels(self.surface_config.height as i32),
            },
            transparent: self.surface_config.alpha_mode != wgpu::CompositeAlphaMode::Opaque,
            preferred_present_mode: Some(self.surface_config.present_mode),
        };
        let gpu_context = Rc::clone(gpu_context);
        let ctx_ref = gpu_context.borrow();
        let context = ctx_ref.as_ref().expect("context should exist");

        self.state = RendererState::Released;
        self.atlas.handle_device_lost(context);

        let is_bgr = self.is_bgr;
        let gpu_completions = Arc::clone(&self.gpu_completions);
        *self = Self::new_internal(
            Some(gpu_context.clone()),
            context,
            surface,
            config,
            self.compositor_gpu,
            self.atlas.clone(),
        )?;
        self.set_subpixel_layout(is_bgr);
        self.gpu_completions = gpu_completions;

        log::info!("GPU recovery complete");
        Ok(())
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
struct HeadlessRenderTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl HeadlessRenderTarget {
    fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.texture.width() as i32),
            height: DevicePixels(self.texture.height() as i32),
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub struct WgpuHeadlessRenderer {
    context: WgpuContext,
    core: WgpuRendererCore,
    render_target: Option<HeadlessRenderTarget>,
    observed_error_generation: u64,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl WgpuHeadlessRenderer {
    pub fn new() -> anyhow::Result<Self> {
        let (context, target_format) = WgpuContext::new_headless()?;
        // The device may be shared with earlier renderers; observe only errors raised from
        // here on, including any while this renderer builds its pipelines.
        let observed_error_generation = context.errors().current_generation();
        let atlas = Arc::new(WgpuAtlas::from_context(&context));
        let core = WgpuRendererCore::new(
            &context,
            atlas,
            target_format,
            wgpu::CompositeAlphaMode::Opaque,
        );

        Ok(Self {
            context,
            core,
            render_target: None,
            observed_error_generation,
        })
    }

    fn ensure_render_target(&mut self, size: Size<DevicePixels>) -> anyhow::Result<()> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid headless render target size: {size:?}"
        );
        anyhow::ensure!(
            size.width.0 as u32 <= self.core.max_texture_size
                && size.height.0 as u32 <= self.core.max_texture_size,
            "headless render target size {size:?} exceeds maximum texture dimension {}",
            self.core.max_texture_size
        );
        if self
            .render_target
            .as_ref()
            .is_some_and(|target| target.size() == size)
        {
            return Ok(());
        }

        let texture = self
            .core
            .resources
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("headless_render_target"),
                size: wgpu::Extent3d {
                    width: size.width.0 as u32,
                    height: size.height.0 as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.core.target_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.render_target = Some(HeadlessRenderTarget { texture, view });
        Ok(())
    }

    fn check_gpu_errors(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.context.device_lost(),
            "GPU device was lost during headless rendering"
        );
        if let Some(error) = self
            .context
            .errors()
            .observe_error(&mut self.observed_error_generation)
        {
            anyhow::bail!("GPU error during headless rendering: {error}");
        }
        Ok(())
    }

    fn render(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.check_gpu_errors()?;
        self.ensure_render_target(size)?;
        let target = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?;
        let (texture, view) = (target.texture.clone(), target.view.clone());
        self.core
            .render_frame(scene, &texture, &view, size, false, wgpu::Color::BLACK)?;
        Ok(())
    }

    /// Copies the current render target back to the CPU. Dimensions come from the
    /// target texture itself, so the copy can never disagree with what was rendered.
    fn read_image(&mut self) -> anyhow::Result<image::RgbaImage> {
        let target = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?;
        let width = target.texture.width();
        let height = target.texture.height();
        let bytes_per_row = width
            .checked_mul(4)
            .ok_or_else(|| anyhow::anyhow!("Headless render target row size overflowed"))?;
        let padded_bytes_per_row = bytes_per_row
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .ok_or_else(|| anyhow::anyhow!("Headless padded row size overflowed"))?;
        let buffer_size = u64::from(padded_bytes_per_row)
            .checked_mul(u64::from(height))
            .ok_or_else(|| anyhow::anyhow!("Headless readback buffer size overflowed"))?;
        anyhow::ensure!(
            buffer_size <= self.core.resources.device.limits().max_buffer_size,
            "Headless readback buffer size {buffer_size} exceeds maximum buffer size {}",
            self.core.resources.device.limits().max_buffer_size
        );
        let readback_buffer = self
            .core
            .resources
            .device
            .create_buffer(&wgpu::BufferDescriptor {
                label: Some("headless_readback_buffer"),
                size: buffer_size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
        let mut encoder =
            self.core
                .resources
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("headless_readback_encoder"),
                });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self
            .core
            .resources
            .queue
            .submit(std::iter::once(encoder.finish()));
        let (sender, receiver) = std::sync::mpsc::channel();
        readback_buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                if sender.send(result).is_err() {
                    log::error!("Headless readback receiver was dropped before mapping completed");
                }
            });
        self.core
            .resources
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .map_err(|error| anyhow::anyhow!("Failed to wait for headless rendering: {error}"))?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|error| anyhow::anyhow!("Failed to receive headless mapping result: {error}"))?
            .map_err(|error| anyhow::anyhow!("Failed to map headless readback buffer: {error}"))?;
        self.check_gpu_errors()?;

        let mapped_data = readback_buffer.slice(..).get_mapped_range();
        let pixel_capacity = usize::try_from(u64::from(bytes_per_row) * u64::from(height))
            .map_err(|_| anyhow::anyhow!("Headless image size exceeds addressable memory"))?;
        let mut pixels = Vec::with_capacity(pixel_capacity);
        for row in mapped_data
            .chunks_exact(padded_bytes_per_row as usize)
            .take(height as usize)
        {
            pixels.extend_from_slice(&row[..bytes_per_row as usize]);
        }
        drop(mapped_data);
        readback_buffer.unmap();

        if self.core.target_format == wgpu::TextureFormat::Bgra8Unorm {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }

        image::RgbaImage::from_raw(width, height, pixels)
            .ok_or_else(|| anyhow::anyhow!("Failed to create image from headless pixel data"))
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl gpui::PlatformHeadlessRenderer for WgpuHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<image::RgbaImage> {
        self.render(scene, size)?;
        self.read_image()
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.render(scene, size)
    }

    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        self.core.atlas.clone()
    }
}

fn instance_range(range: Range<usize>) -> Range<u32> {
    range.start as u32..range.end as u32
}

/// Names the window's display explicitly, since a prewarmed Vulkan instance was created without one.
#[cfg(not(target_family = "wasm"))]
fn create_surface(
    instance: &wgpu::Instance,
    raw_display_handle: raw_window_handle::RawDisplayHandle,
    raw_window_handle: raw_window_handle::RawWindowHandle,
) -> anyhow::Result<wgpu::Surface<'static>> {
    // Safety: the caller keeps the window alive until the surface is dropped.
    unsafe {
        instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display_handle),
                raw_window_handle,
            })
            .map_err(|e| anyhow::anyhow!("Failed to create surface: {e}"))
    }
}

struct RenderingParameters {
    path_sample_count: u32,
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
}

impl RenderingParameters {
    fn new(adapter: &wgpu::Adapter, surface_format: wgpu::TextureFormat) -> Self {
        use std::env;

        let format_features = adapter.get_texture_format_features(surface_format);
        let path_sample_count = [4, 2, 1]
            .into_iter()
            .find(|&n| format_features.flags.sample_count_supported(n))
            .unwrap_or(1);

        let gamma = env::var("ZED_FONTS_GAMMA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.8_f32)
            .clamp(1.0, 2.2);
        let gamma_ratios = get_gamma_correction_ratios(gamma);

        let grayscale_enhanced_contrast = env::var("ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0_f32)
            .max(0.0);

        let subpixel_enhanced_contrast = env::var("ZED_FONTS_SUBPIXEL_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.5_f32)
            .max(0.0);

        Self {
            path_sample_count,
            gamma_ratios,
            grayscale_enhanced_contrast,
            subpixel_enhanced_contrast,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        BorderStyle, ColorSpace, ContentMask, Corners, Edges, Hsla, MonochromeSprite,
        PolychromeSprite, Quad, Shadow, Size, SubpixelSprite, Underline, linear_color_stop,
        linear_gradient,
    };
    #[cfg(target_os = "linux")]
    use gpui::{DevicePixels, PlatformHeadlessRenderer, Scene};

    #[test]
    fn frame_instance_capacity_includes_empty_paths_before_vertices() -> Result<()> {
        let origin = gpui::point(gpui::px(0.), gpui::px(0.));
        let empty = Path::new(origin).scale(1.);
        let mut triangle = Path::new(origin);
        triangle.push_triangle(
            (
                origin,
                gpui::point(gpui::px(1.), gpui::px(0.)),
                gpui::point(gpui::px(0.), gpui::px(1.)),
            ),
            (
                gpui::point(0., 0.),
                gpui::point(1., 0.),
                gpui::point(0., 1.),
            ),
        );
        let mut scene = Scene::default();
        scene.quads.push(Quad::default());
        scene
            .paths
            .extend([empty.clone(), empty, triangle.scale(1.)]);
        assert!(
            matches!(scene.batches().nth(1), Some(PrimitiveBatch::Paths(range)) if range == (0..3))
        );

        let path = &scene.paths[2];
        let vertices: Vec<_> = path
            .vertices
            .iter()
            .map(|vertex| PathRasterizationVertex {
                xy_position: vertex.xy_position,
                st_position: vertex.st_position,
                color: path.color,
                bounds: path.clipped_bounds(),
            })
            .collect();
        let sprites: Vec<_> = scene
            .paths
            .iter()
            .map(|path| PathSprite {
                bounds: path.clipped_bounds(),
            })
            .collect();

        let mut storage = Vec::new();
        WgpuRendererCore::stage_instances(&mut storage, &scene.quads)?;
        WgpuRendererCore::stage_instances(&mut storage, &vertices)?;
        WgpuRendererCore::stage_instances(&mut storage, &sprites)?;
        let storage_capacity = frame_instance_bytes(&scene, wgpu::COPY_BUFFER_ALIGNMENT);
        assert_eq!(storage_capacity, storage.len() as u64);

        let webgl_alignment = INSTANCE_TEXTURE_TEXEL_SIZE;
        let mut webgl_cursor = 0;
        for (stride, len) in [
            (
                std::mem::size_of::<Quad>(),
                bytemuck::cast_slice::<_, u8>(&scene.quads).len(),
            ),
            (
                std::mem::size_of::<PathRasterizationVertex>(),
                bytemuck::cast_slice::<_, u8>(&vertices).len(),
            ),
            (
                std::mem::size_of::<PathSprite>(),
                bytemuck::cast_slice::<_, u8>(&sprites).len(),
            ),
        ] {
            webgl_cursor = (webgl_cursor..)
                .find(|offset| offset % webgl_alignment == 0 && offset % stride as u64 == 0)
                .context("aligned WebGL offset")?
                + (len as u64).next_multiple_of(webgl_alignment);
        }
        let webgl_capacity = frame_instance_bytes(&scene, webgl_alignment);
        assert_eq!(webgl_capacity, webgl_cursor);
        assert!(ensure_instance_capacity(webgl_cursor, webgl_capacity - 1).is_err());

        #[cfg(target_os = "linux")]
        {
            use gpui::{AtlasKey, PlatformAtlas, RenderGlyphParams, TransformationMatrix};

            let mut renderer = WgpuHeadlessRenderer::new()?;
            let key = AtlasKey::Glyph(RenderGlyphParams {
                font_id: gpui::FontId(1),
                glyph_id: gpui::GlyphId(1),
                font_size: gpui::px(14.),
                subpixel_variant: Point::default(),
                scale_factor: 1.,
                is_emoji: false,
                subpixel_rendering: false,
                dilation: 0,
            });
            let tile = renderer
                .core
                .atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((
                        device_size(4, 4),
                        std::borrow::Cow::Borrowed(&[255; 16]),
                    )))
                })?
                .context("the builder always returns a tile")?;
            let bounds = solid_quad(4., 4., 4., 4., gpui::white()).bounds;
            scene.monochrome_sprites.push(MonochromeSprite {
                order: 1,
                pad: 0,
                bounds,
                content_mask: ContentMask { bounds },
                color: gpui::white(),
                tile,
                transformation: TransformationMatrix::unit(),
            });

            let capacity = frame_instance_bytes(&scene, renderer.core.instance_byte_alignment());
            // Limit real uploads to the estimate even though the backing buffer is larger.
            renderer.core.instance_data_capacity = capacity;
            let image = renderer.render_scene_to_image(&scene, device_size(16, 16))?;
            assert_pixel(&image, 5, 5, [255; 4]);
            assert_eq!(renderer.core.path_vertices_scratch.len(), vertices.len());
            assert_eq!(renderer.core.path_sprites_scratch.len(), sprites.len());
            assert_eq!(renderer.core.instance_data_capacity, capacity);
        }
        Ok(())
    }

    #[test]
    fn a_swapchain_that_stays_suboptimal_is_rebuilt_once() {
        let mut mark = SuboptimalRebuild::default();
        let rebuilds = (0..10_000)
            .filter(|_| mark.rebuilds(Acquired::Suboptimal))
            .count();
        assert_eq!(rebuilds, 1);
    }

    /// Whether a swapchain that spent its one rebuild is rebuilt again for a suboptimal acquire after `event`.
    fn rebuilds_after(event: impl FnOnce(&mut SuboptimalRebuild)) -> bool {
        let mut mark = SuboptimalRebuild::default();
        assert!(mark.rebuilds(Acquired::Suboptimal));
        assert!(!mark.rebuilds(Acquired::Suboptimal));
        event(&mut mark);
        mark.rebuilds(Acquired::Suboptimal)
    }

    #[test]
    fn a_new_swapchain_earns_its_own_suboptimal_rebuild() {
        assert!(rebuilds_after(|mark| {
            assert!(!mark.rebuilds(Acquired::Clean));
        }));
        assert!(rebuilds_after(SuboptimalRebuild::swapchain_replaced));
        assert!(!rebuilds_after(|mark| {
            assert!(mark.rebuilds(Acquired::Unusable));
        }));
        assert!(!rebuilds_after(|_| {}));
    }

    #[test]
    fn suboptimal_and_outdated_in_turn_present_every_suboptimal_frame() {
        let mut mark = SuboptimalRebuild::default();
        let rebuilt = [Acquired::Suboptimal, Acquired::Unusable]
            .into_iter()
            .cycle()
            .take(10_000)
            .map(|acquired| (acquired, mark.rebuilds(acquired)))
            .filter(|&(_, rebuilds)| rebuilds)
            .collect::<Vec<_>>();
        // The first suboptimal acquire and every outdated one rebuild; the other 4,999 suboptimal frames present.
        assert_eq!(rebuilt.len(), 5_001);
        assert_eq!(rebuilt[0].0, Acquired::Suboptimal);
        assert!(
            rebuilt[1..]
                .iter()
                .all(|&(acquired, _)| acquired == Acquired::Unusable)
        );
    }

    /// Records what `finish_frame` does with the image; a present may lose the device.
    struct FakeFrame<'a> {
        calls: &'a std::cell::RefCell<Vec<&'static str>>,
        lost: &'a std::cell::Cell<bool>,
        present_loses_device: bool,
    }

    impl<'a> AcquiredFrame for FakeFrame<'a> {
        type Image = &'a std::cell::RefCell<Vec<&'static str>>;

        fn image(&self) -> Self::Image {
            self.calls
        }

        fn present(self) {
            self.calls.borrow_mut().push("present");
            if self.present_loses_device {
                self.lost.set(true);
            }
        }

        fn take_image(image: Self::Image) {
            image.borrow_mut().push("take_image");
        }
    }

    /// (what happened to the image, whether the frame counts as presented)
    fn finished(
        lost_before: bool,
        present_loses_device: bool,
        rendered: bool,
    ) -> (Vec<&'static str>, bool) {
        let calls = std::cell::RefCell::new(Vec::new());
        let lost = std::cell::Cell::new(lost_before);
        let frame = FakeFrame {
            calls: &calls,
            lost: &lost,
            present_loses_device,
        };
        let presented = finish_frame(frame, rendered, || lost.get());
        (calls.into_inner(), presented)
    }

    #[test]
    fn a_frame_on_a_lost_device_is_released_and_never_counts_as_presented() {
        // The image is taken out after the present, never before: taken first, a working device presents nothing.
        let presented_then_taken = vec!["present", "take_image"];
        assert_eq!(
            finished(true, false, true),
            (presented_then_taken.clone(), false),
            "a lost device keeps an image it was asked to present, and reports a frame no commit carried"
        );
        // A frame that failed to encode is not dropped on a lost device, where the discard is fatal.
        assert_eq!(
            finished(true, false, false),
            (presented_then_taken.clone(), false)
        );
        assert_eq!(
            finished(false, true, true),
            (presented_then_taken.clone(), false),
            "a present that loses the device reached no compositor"
        );
        assert_eq!(finished(false, false, true), (presented_then_taken, true));
        // A frame that failed to encode on a working device is dropped, which discards its image.
        assert_eq!(finished(false, false, false), (vec![], false));
    }

    #[cfg(target_os = "linux")]
    fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(width),
            height: DevicePixels(height),
        }
    }

    #[cfg(target_os = "linux")]
    fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
        let bounds = Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            border_color: color,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        }
    }

    /// Channels are compared with a small tolerance so the assertions hold across
    /// drivers without pinning exact rasterizer output.
    #[cfg(target_os = "linux")]
    fn assert_pixel(image: &image::RgbaImage, x: u32, y: u32, expected: [u8; 4]) {
        let actual = image.get_pixel(x, y).0;
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 3),
            "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
        );
    }

    #[test]
    fn build_in_parallel_returns_results_in_job_order() {
        // More jobs than workers, and jobs that finish out of order.
        let jobs: Vec<Box<dyn FnOnce() -> usize + Send>> = (0..9_usize)
            .map(|index| {
                Box::new(move || {
                    std::thread::sleep(std::time::Duration::from_millis((9 - index) as u64));
                    index * 10
                }) as Box<dyn FnOnce() -> usize + Send>
            })
            .collect();
        assert_eq!(
            build_in_parallel(jobs),
            (0..9).map(|index| index * 10).collect::<Vec<_>>()
        );
        assert!(build_in_parallel::<usize>(Vec::new()).is_empty());
    }

    #[test]
    #[should_panic(expected = "pipeline job failed")]
    fn run_on_threads_propagates_a_worker_panic() {
        // Only the worker panics, so the message can reach the caller only through join.
        let worker_ran = std::sync::atomic::AtomicBool::new(false);
        let worker_ran = &worker_ran;
        let jobs: Vec<Box<dyn FnOnce() -> usize + Send + '_>> = (0..2_usize)
            .map(|index| {
                Box::new(move || {
                    if std::thread::current().name() == Some("gpu-pipeline") {
                        worker_ran.store(true, std::sync::atomic::Ordering::SeqCst);
                        panic!("pipeline job failed");
                    }
                    // Leave the other job to the worker; give up if it never spawned.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while !worker_ran.load(std::sync::atomic::Ordering::SeqCst)
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    index
                }) as Box<dyn FnOnce() -> usize + Send + '_>
            })
            .collect();
        run_on_threads(2, jobs);
    }

    #[cfg(target_os = "linux")]
    const RED: [u8; 4] = [255, 0, 0, 255];
    #[cfg(target_os = "linux")]
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    #[cfg(target_os = "linux")]
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_draws_quads_with_distinct_colors() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        scene.insert_primitive(solid_quad(32.0, 0.0, 32.0, 32.0, gpui::blue()));
        scene.finish();

        let image = renderer.render_scene_to_image(&scene, device_size(64, 32))?;
        assert_eq!(image.dimensions(), (64, 32));
        assert_pixel(&image, 8, 16, RED);
        assert_pixel(&image, 24, 16, RED);
        assert_pixel(&image, 40, 16, BLUE);
        assert_pixel(&image, 56, 16, BLUE);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_captures_each_requested_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(2.0, 2.0, 4.0, 3.0, gpui::red()));
        scene.finish();

        // 13 px rows are 52 bytes, forcing readback to strip copy-row padding.
        let image = renderer.render_scene_to_image(&scene, device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert_pixel(&image, 0, 0, BLACK);
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 12, 6, BLACK);

        let image = renderer.render_scene_to_image(&scene, device_size(17, 9))?;
        assert_eq!(image.dimensions(), (17, 9));
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 16, 8, BLACK);

        let image = renderer.render_scene_to_image(&Scene::default(), device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert!(image.pixels().all(|pixel| pixel.0 == BLACK));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn backdrop_blur(x: f32, y: f32, width: f32, height: f32, radius: f32) -> BackdropBlur {
        let bounds = Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        BackdropBlur {
            order: 0,
            radius: radius.into(),
            bounds,
            corner_radii: Corners::default(),
            content_mask: ContentMask { bounds },
            opacity: 1.,
        }
    }

    /// Red left half, blue right half, `blur` over them, and a green quad painted after it.
    #[cfg(target_os = "linux")]
    fn render_blurred_edge(blur: BackdropBlur) -> anyhow::Result<image::RgbaImage> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 64.0, 64.0, gpui::red()));
        scene.insert_primitive(solid_quad(64.0, 0.0, 64.0, 64.0, gpui::blue()));
        scene.insert_primitive(blur);
        scene.insert_primitive(solid_quad(16.0, 16.0, 4.0, 4.0, gpui::green()));
        scene.finish();
        renderer.render_scene_to_image(&scene, device_size(128, 64))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn backdrop_blur_softens_what_is_under_it_and_nothing_else() -> anyhow::Result<()> {
        for radius in [2.0, 6.0, 12.0] {
            let image = render_blurred_edge(backdrop_blur(8.0, 8.0, 112.0, 48.0, radius))?;
            // Either side of the edge mixes red and blue, more red on the left.
            let [left_red, _, left_blue, _] = image.get_pixel(63, 32).0;
            let [right_red, _, right_blue, _] = image.get_pixel(64, 32).0;
            assert!(
                left_red > left_blue && left_blue > 20,
                "radius {radius}: left of the edge {left_red} red, {left_blue} blue"
            );
            assert!(
                right_blue > right_red && right_red > 20,
                "radius {radius}: right of the edge {right_red} red, {right_blue} blue"
            );
            // Far from the edge the colours stay pure, outside the blur too.
            assert_pixel(&image, 12, 50, RED);
            assert_pixel(&image, 116, 50, BLUE);
            assert_pixel(&image, 2, 2, RED);
            // Just above the blur, where its gaussian reads, the edge stays sharp.
            assert_pixel(&image, 63, 4, RED);
            assert_pixel(&image, 64, 4, BLUE);
            // What is painted after the blur stays sharp over it.
            assert_pixel(&image, 17, 17, [0, 128, 0, 255]);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn backdrop_blur_stays_inside_its_corners_and_content_mask() -> anyhow::Result<()> {
        // The blur's left side sits on the red and blue edge, so a corner it leaks into mixes.
        let mut blur = backdrop_blur(64.0, 0.0, 32.0, 64.0, 8.0);
        blur.corner_radii = Corners {
            top_left: 16.0.into(),
            top_right: 16.0.into(),
            bottom_right: 16.0.into(),
            bottom_left: 16.0.into(),
        };
        // The render target rounds the mask out to pixel 31, whose center is outside it.
        blur.content_mask.bounds.size.height = 31.25.into();
        let image = render_blurred_edge(blur)?;
        // Inside: the edge is soft.
        let [red, _, blue, _] = image.get_pixel(64, 24).0;
        assert!(
            red > 20 && blue > 20,
            "inside the blur the edge mixes, {red} red, {blue} blue"
        );
        // In the rounded corner, and below the content mask, it stays sharp.
        assert_pixel(&image, 64, 0, BLUE);
        assert_pixel(&image, 64, 31, BLUE);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn backdrop_blur_fades_with_its_element() -> anyhow::Result<()> {
        let blue_at_edge = |opacity| -> anyhow::Result<u8> {
            let mut blur = backdrop_blur(8.0, 8.0, 112.0, 48.0, 6.0);
            blur.opacity = opacity;
            Ok(render_blurred_edge(blur)?.get_pixel(63, 32).0[2])
        };
        let (none, half, full) = (blue_at_edge(0.0)?, blue_at_edge(0.5)?, blue_at_edge(1.0)?);
        assert!(
            none <= 3,
            "an invisible blur leaves the edge sharp, {none} blue"
        );
        assert!(
            half > none + 10 && half + 10 < full,
            "half a blur is between none and all: {none}, {half}, {full}"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn backdrop_blurs_in_one_frame_each_keep_their_own_parameters() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 64.0, 64.0, gpui::red()));
        scene.insert_primitive(solid_quad(64.0, 0.0, 64.0, 64.0, gpui::blue()));
        // A wide blur on top, a none-at-all one below.
        scene.insert_primitive(backdrop_blur(32.0, 0.0, 64.0, 24.0, 8.0));
        let mut faint = backdrop_blur(32.0, 40.0, 64.0, 24.0, 8.0);
        faint.opacity = 0.0;
        scene.insert_primitive(faint);
        scene.finish();
        let image = renderer.render_scene_to_image(&scene, device_size(128, 64))?;
        let [_, _, blue, _] = image.get_pixel(63, 12).0;
        assert!(blue > 20, "the first blur mixes the edge, {blue} blue");
        assert_pixel(&image, 63, 52, RED);
        Ok(())
    }

    #[test]
    fn backdrop_downscale_keeps_the_shrunk_gaussian_narrow() {
        let max = gpui::MAX_BACKDROP_BLUR_RADIUS;
        for (radius, scale) in [(1.0, 1), (4.0, 2), (8.0, 4), (40.0, 16), (max, 128)] {
            assert_eq!(
                backdrop_downscale(radius.into()),
                Some((radius.into(), scale))
            );
        }
    }

    #[test]
    fn backdrop_downscale_rejects_invalid_radii_and_clamps_large_ones() {
        for radius in [0.0, -4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(backdrop_downscale(radius.into()), None, "{radius}");
        }
        let max = gpui::MAX_BACKDROP_BLUR_RADIUS;
        for radius in [max + 1.0, f32::MAX] {
            assert_eq!(backdrop_downscale(radius.into()), Some((max.into(), 128)));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_reuses_target_for_same_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let target_texture = |renderer: &WgpuHeadlessRenderer| {
            renderer
                .render_target
                .as_ref()
                .map(|target| target.texture.clone())
        };

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        let first = target_texture(&renderer);
        assert!(first.is_some());

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        assert_eq!(target_texture(&renderer), first);

        renderer.render_scene(&Scene::default(), device_size(16, 17))?;
        assert_ne!(target_texture(&renderer), first);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_rejects_invalid_sizes() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let too_large = renderer.core.max_texture_size as i32 + 1;

        for size in [
            device_size(0, 8),
            device_size(8, 0),
            device_size(-1, 8),
            device_size(too_large, 8),
        ] {
            assert!(
                renderer.render_scene(&Scene::default(), size).is_err(),
                "{size:?} should be rejected"
            );
            assert!(
                renderer
                    .render_scene_to_image(&Scene::default(), size)
                    .is_err(),
                "{size:?} should be rejected"
            );
        }

        // Rejection must leave the renderer usable.
        let image = renderer.render_scene_to_image(&Scene::default(), device_size(4, 4))?;
        assert_eq!(image.dimensions(), (4, 4));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_builds_the_subpixel_pipeline_on_first_use() -> anyhow::Result<()> {
        use gpui::{AtlasKey, PlatformAtlas, RenderGlyphParams, TransformationMatrix};

        let mut renderer = WgpuHeadlessRenderer::new()?;
        let built = |renderer: &WgpuHeadlessRenderer| {
            renderer.core.resources.pipelines.subpixel_sprites.is_some()
        };
        assert!(
            !built(&renderer),
            "a new renderer has drawn no subpixel text"
        );

        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 8.0, 8.0, gpui::red()));
        scene.finish();
        renderer.render_scene(&scene, device_size(16, 16))?;
        assert!(
            !built(&renderer),
            "a frame without subpixel text builds nothing"
        );

        let key = AtlasKey::Glyph(RenderGlyphParams {
            font_id: gpui::FontId(1),
            glyph_id: gpui::GlyphId(1),
            font_size: gpui::px(14.),
            subpixel_variant: Point::default(),
            scale_factor: 1.,
            is_emoji: false,
            subpixel_rendering: true,
            dilation: 0,
        });
        let tile = renderer
            .core
            .atlas
            .get_or_insert_with(key, &mut || {
                Ok(Some((
                    device_size(4, 4),
                    std::borrow::Cow::Owned(vec![255; 4 * 4 * 4]),
                )))
            })?
            .expect("the builder always returns a tile");
        let bounds = solid_quad(0.0, 0.0, 4.0, 4.0, gpui::red()).bounds;
        let mut scene = Scene::default();
        scene.insert_primitive(SubpixelSprite {
            order: 0,
            pad: 0,
            bounds,
            content_mask: ContentMask { bounds },
            color: gpui::white(),
            tile,
            transformation: TransformationMatrix::unit(),
        });
        scene.finish();
        assert!(
            renderer.core.dual_source_blending,
            "the test adapter needs dual-source blending to reach the subpixel pipeline"
        );
        renderer.render_scene(&scene, device_size(16, 16))?;
        assert!(
            built(&renderer),
            "the first subpixel frame builds the pipeline"
        );
        // A pipeline the device rejected would surface here as a GPU error.
        renderer.render_scene(&scene, device_size(16, 16))?;
        Ok(())
    }

    #[cfg(not(feature = "ci-exclude-naga-tests"))]
    #[test]
    fn webgl_shader_is_valid_wgsl_without_storage_buffers() {
        assert!(!WEBGL_SHADERS.contains("var<storage"));
        validate_wgsl(WEBGL_SHADERS, naga::valid::Capabilities::empty());
    }

    #[cfg(not(feature = "ci-exclude-naga-tests"))]
    #[test]
    fn storage_buffer_shader_is_valid_wgsl() {
        validate_wgsl(STORAGE_BUFFER_SHADERS, naga::valid::Capabilities::empty());
    }

    #[cfg(not(feature = "ci-exclude-naga-tests"))]
    #[test]
    fn subpixel_shader_is_valid_wgsl() {
        validate_wgsl(
            SUBPIXEL_SHADERS,
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }

    #[cfg(not(feature = "ci-exclude-naga-tests"))]
    fn validate_wgsl(source: &str, capabilities: naga::valid::Capabilities) {
        let module = naga::front::wgsl::parse_str(source).expect("shader should parse");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
            .validate(&module)
            .expect("shader should validate");
    }

    #[test]
    fn webgl_record_sizes_match_shader_word_strides() {
        assert_eq!(std::mem::size_of::<Quad>(), 40 * 4);
        assert_eq!(std::mem::size_of::<Shadow>(), 28 * 4);
        assert_eq!(std::mem::size_of::<PathRasterizationVertex>(), 26 * 4);
        assert_eq!(std::mem::size_of::<PathSprite>(), 4 * 4);
        assert_eq!(std::mem::size_of::<Underline>(), 16 * 4);
        assert_eq!(std::mem::size_of::<MonochromeSprite>(), 28 * 4);
        assert_eq!(std::mem::size_of::<SubpixelSprite>(), 28 * 4);
        assert_eq!(std::mem::size_of::<PolychromeSprite>(), 24 * 4);
    }

    #[test]
    fn webgl_quad_layout_matches_fixed_decoder() {
        let quad = Quad {
            order: 41,
            border_style: BorderStyle::Dashed,
            bounds: Bounds {
                origin: Point {
                    x: 1.0.into(),
                    y: 2.0.into(),
                },
                size: Size {
                    width: 3.0.into(),
                    height: 4.0.into(),
                },
            },
            content_mask: ContentMask {
                bounds: Bounds {
                    origin: Point {
                        x: 5.0.into(),
                        y: 6.0.into(),
                    },
                    size: Size {
                        width: 7.0.into(),
                        height: 8.0.into(),
                    },
                },
            },
            background: linear_gradient(
                11.0,
                linear_color_stop(
                    Hsla {
                        h: 12.0,
                        s: 13.0,
                        l: 14.0,
                        a: 15.0,
                    },
                    16.0,
                ),
                linear_color_stop(
                    Hsla {
                        h: 17.0,
                        s: 18.0,
                        l: 19.0,
                        a: 20.0,
                    },
                    21.0,
                ),
            )
            .color_space(ColorSpace::Oklab),
            border_color: Hsla {
                h: 22.0,
                s: 23.0,
                l: 24.0,
                a: 25.0,
            },
            corner_radii: Corners {
                top_left: 26.0.into(),
                top_right: 27.0.into(),
                bottom_right: 28.0.into(),
                bottom_left: 29.0.into(),
            },
            border_widths: Edges {
                top: 30.0.into(),
                right: 31.0.into(),
                bottom: 32.0.into(),
                left: 33.0.into(),
            },
        };

        let words = bytemuck::cast_slice::<_, u32>(std::slice::from_ref(&quad));
        assert_eq!(
            words,
            &[
                41,
                1,
                1.0_f32.to_bits(),
                2.0_f32.to_bits(),
                3.0_f32.to_bits(),
                4.0_f32.to_bits(),
                5.0_f32.to_bits(),
                6.0_f32.to_bits(),
                7.0_f32.to_bits(),
                8.0_f32.to_bits(),
                1,
                1,
                0,
                0,
                0,
                0,
                11.0_f32.to_bits(),
                12.0_f32.to_bits(),
                13.0_f32.to_bits(),
                14.0_f32.to_bits(),
                15.0_f32.to_bits(),
                16.0_f32.to_bits(),
                17.0_f32.to_bits(),
                18.0_f32.to_bits(),
                19.0_f32.to_bits(),
                20.0_f32.to_bits(),
                21.0_f32.to_bits(),
                0,
                22.0_f32.to_bits(),
                23.0_f32.to_bits(),
                24.0_f32.to_bits(),
                25.0_f32.to_bits(),
                26.0_f32.to_bits(),
                27.0_f32.to_bits(),
                28.0_f32.to_bits(),
                29.0_f32.to_bits(),
                30.0_f32.to_bits(),
                31.0_f32.to_bits(),
                32.0_f32.to_bits(),
                33.0_f32.to_bits(),
            ]
        );
    }
}
