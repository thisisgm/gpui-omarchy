#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
use crate::HeadlessBackend;
use crate::compact_sprites::{CompactMonoSprite, CompactSprites, SpriteStyle};
use crate::damage::{DISABLE_PARTIAL_DAMAGE_VARIABLE, DamageTracker};
#[cfg(not(target_family = "wasm"))]
use crate::pipeline_cache::{DiskPipelineCache, PipelineKind, PipelineVariant};
#[cfg(not(target_family = "wasm"))]
use crate::wgpu_context::{
    BackendFailures, backend_attempts, opengl_forced, presents_nothing, vulkan_drivers_named,
};
use crate::{CompositorGpuHint, DeviceErrorState, WgpuAtlas, WgpuContext};
use anyhow::{Context as _, Result};
pub(crate) use backdrop_blur::shows_blur;
use backdrop_blur::{BackdropBlurPipelines, BackdropBlurs};
use bytemuck::{Pod, Zeroable};
use gpui::{
    AtlasTextureId, Bounds, DevicePixels, GpuSpecs, HighWater, MonochromeSprite, PaintedPath,
    PathCurve, PathPaint, PathTile, PrimitiveBatch, ScaledPixels, Scene, Size, TrimLevel,
    get_gamma_correction_ratios, quad_depth, quad_depth_scale, trim_buffer,
};
use gpui_util::collections::FxHashMap;
use log::warn;
use parking_lot::Mutex;
#[cfg(not(target_family = "wasm"))]
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

/// What the instance data starts with, and shrinks back to after a spike.
const INITIAL_INSTANCE_BUFFER_SIZE: u64 = 2 * 1024 * 1024;

const MAX_INSTANCE_BUFFER_SIZE: u64 = 256 * 1024 * 1024;

const INSTANCE_TEXTURE_TEXEL_SIZE: u64 = 16;

/// How large the instance data has to be to hold a whole frame. A frame that grows it halfway
/// starts over at the front of the new one, so the last offset only tells about the rest.
#[derive(Default)]
struct FrameInstances {
    /// Where the next allocation would go if the instance data had never been replaced.
    offset: u64,
    needed: u64,
}

impl FrameInstances {
    fn reserve(&mut self, size: u64) {
        self.needed = self.needed.max(self.offset + size);
    }

    fn allocate(&mut self, alignment: u64, size: u64) {
        self.offset = self.offset.next_multiple_of(alignment);
        self.reserve(size);
        self.offset += size;
    }
}

/// Shader variant for backends with storage buffer support.
const STORAGE_BUFFER_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
);

/// What the pipelines in the disk cache are compiled from, which names its file.
#[cfg(not(target_family = "wasm"))]
pub(crate) const CACHED_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
    include_str!("shaders_backdrop_blur.wgsl"),
);

fn create_storage_shader_module(device: &wgpu::Device) -> wgpu::ShaderModule {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if device
        .features()
        .contains(wgpu::Features::PASSTHROUGH_SHADERS)
    {
        use std::borrow::Cow;
        const ENTRY_POINTS: &[wgpu::PassthroughShaderEntryPoint<'static>] = &[
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_quad"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_quad"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_opaque_quad"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_opaque_quad"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_shadow"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_shadow"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_path_tile"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_path_tile"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_underline"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_underline"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_mono_sprite"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_mono_sprite"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_compact_mono_sprite"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_poly_sprite"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_poly_sprite"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("vs_surface"),
                workgroup_size: (0, 0, 0),
            },
            wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed("fs_surface"),
                workgroup_size: (0, 0, 0),
            },
        ];
        // SAFETY: storage_shaders.spv is compiled and validated at build time from
        // STORAGE_BUFFER_SHADERS by the workspace naga version for Vulkan SPIR-V 1.0.
        return unsafe {
            device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
                label: Some("gpui_shaders_spirv"),
                entry_points: Cow::Borrowed(ENTRY_POINTS),
                spirv: Some(Cow::Borrowed(wgpu::include_spirv_source!(concat!(
                    env!("OUT_DIR"),
                    "/storage_shaders.spv"
                )))),
                dxil: None,
                metallib: None,
                msl: None,
                hlsl: None,
                glsl: None,
                wgsl: None,
            })
        };
    }
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("gpui_shaders"),
        source: wgpu::ShaderSource::Wgsl(STORAGE_BUFFER_SHADERS.into()),
    })
}

/// Shader variant for adapters without storage buffers (WebGL2 and some OpenGL ES drivers).
const WEBGL_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_webgl.wgsl"),
);

/// Subpixel text rendering requires dual-source blending, so it gets its own variants.
const SUBPIXEL_STORAGE_BUFFER_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
    include_str!("shaders_subpixel.wgsl"),
);

const SUBPIXEL_WEBGL_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders.wgsl"),
    include_str!("shaders_webgl.wgsl"),
    include_str!("shaders_subpixel.wgsl"),
);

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
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalParams {
    viewport_size: [f32; 2],
    path_paint_base: u32,
    path_curve_base: u32,
    depth_scale: f32,
    quad_count: u32,
    premultiplied_alpha: u32,
    opaque_pass: u32,
}

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Tile-based GPUs keep a transient depth target on chip; elsewhere it costs a frame of memory.
const TILE_BASED_TARGET: bool = cfg!(any(
    target_os = "android",
    target_os = "ios",
    target_family = "wasm"
));

/// Whether this build can draw with the depth prepass; tests drive it on any target.
const DEPTH_PREPASS_BUILT: bool = TILE_BASED_TARGET || cfg!(test);

fn wants_depth_prepass(context: &WgpuContext) -> bool {
    TILE_BASED_TARGET && context.supports_transient_attachments()
}

struct DepthTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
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

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SurfaceParams {
    bounds: PodBounds,
    content_mask: PodBounds,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GammaParams {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    _pad: u32,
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
    /// Frames the swapchain may queue ahead of the display. Each one is another window-sized image,
    /// so a platform that paces its own draws asks for 1.
    pub desired_maximum_frame_latency: u32,
}

/// How many samples a pixel has. Shapes antialias themselves in the fragment shaders.
const SAMPLE_COUNT: u32 = 1;

/// What a set of pipelines is compiled for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PipelineKey {
    target_format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    sample_count: u32,
    depth_prepass: bool,
}

impl PipelineKey {
    pub(crate) fn new(
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
        depth_prepass: bool,
    ) -> Self {
        Self {
            target_format,
            alpha_mode,
            sample_count: SAMPLE_COUNT,
            depth_prepass,
        }
    }
}

struct WgpuPipelines {
    key: PipelineKey,
    quads: wgpu::RenderPipeline,
    /// Built only for the depth prepass.
    opaque_quads: Option<wgpu::RenderPipeline>,
    shadows: wgpu::RenderPipeline,
    path_tiles: wgpu::RenderPipeline,
    underlines: wgpu::RenderPipeline,
    mono_sprites: wgpu::RenderPipeline,
    /// Built only with storage buffers.
    compact_mono_sprites: Option<wgpu::RenderPipeline>,
    /// Built by the first frame that draws subpixel text. It blends without the alpha mode, so
    /// sets that differ only in that share it.
    subpixel_sprites: Arc<OnceLock<wgpu::RenderPipeline>>,
    poly_sprites: wgpu::RenderPipeline,
}

/// The pipelines of one device. Its windows share them, so only the first window of a kind
/// compiles any. A device that replaces a lost one starts with none.
pub(crate) struct SharedPipelines {
    device: Arc<wgpu::Device>,
    pub(crate) uses_texture_instance_data: bool,
    layouts: WgpuBindGroupLayouts,
    shader: OnceLock<wgpu::ShaderModule>,
    #[cfg(not(target_family = "wasm"))]
    disk_cache: Option<Arc<DiskPipelineCache>>,
    built: Mutex<Vec<Arc<WgpuPipelines>>>,
    /// Built by the first frame that draws a backdrop blur, for each target format.
    backdrop_blurs: Mutex<Vec<Arc<BackdropBlurPipelines>>>,
}

/// One frame allocation of instance data, ready to bind.
struct InstanceBinding {
    bind_group: wgpu::BindGroup,
    /// First instance index in the shared whole-buffer binding (zero for offset-bound path tiles).
    first_instance: u32,
}

/// What the main pass has bound, so consecutive draws skip state that is already set.
#[derive(Default)]
struct BoundPassState {
    pipeline: Option<wgpu::RenderPipeline>,
    instances: Option<wgpu::BindGroup>,
    texture: Option<AtlasTextureId>,
}

impl BoundPassState {
    fn set_pipeline(&mut self, pipeline: &wgpu::RenderPipeline, pass: &mut wgpu::RenderPass<'_>) {
        if self.pipeline.as_ref() != Some(pipeline) {
            pass.set_pipeline(pipeline);
            self.pipeline = Some(pipeline.clone());
        }
    }

    fn set_instances(&mut self, bind_group: &wgpu::BindGroup, pass: &mut wgpu::RenderPass<'_>) {
        if self.instances.as_ref() != Some(bind_group) {
            pass.set_bind_group(1, bind_group, &[]);
            self.instances = Some(bind_group.clone());
        }
    }
}

struct PathTileBinding {
    /// Absent when the scene has no paths.
    tiles: Option<InstanceBinding>,
    paint_base: u32,
    curve_base: u32,
}

/// Where one array of instance data was written this frame.
struct InstanceAllocation {
    offset: u64,
    size: u64,
    first_instance: u32,
}

struct InstanceBindings {
    quads: InstanceBinding,
    shadows: InstanceBinding,
    path_tiles: PathTileBinding,
    underlines: InstanceBinding,
    /// The runs of `CompactSprites` index the instance data absolutely.
    monochrome_sprites: InstanceBinding,
    compact_sprites: Option<InstanceBinding>,
    subpixel_sprites: InstanceBinding,
    polychrome_sprites: InstanceBinding,
}

struct WgpuBindGroupLayouts {
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    /// Absent without storage buffers.
    compact_sprites: Option<wgpu::BindGroupLayout>,
    path_tiles: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
}

/// Shared GPU context reference, used to coordinate device recovery across multiple windows.
pub type GpuContext = Rc<RefCell<Option<WgpuContext>>>;

enum InstanceData {
    Storage(wgpu::Buffer),
    // Used when storage buffers are unavailable. A uint texture keeps the records available to
    // both shader stages while preserving integer and floating-point bit patterns exactly.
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
    pipelines: Arc<WgpuPipelines>,
    shared_pipelines: Arc<SharedPipelines>,
    atlas_sampler: wgpu::Sampler,
    atlas_texture_bind_groups: FxHashMap<AtlasTextureId, CachedTextureBindGroup>,
    globals_buffer: wgpu::Buffer,
    globals_bind_group: wgpu::BindGroup,
    instance_data: InstanceData,
    /// Binds all of `instance_data`; rebuilt only when the instance data grows.
    instance_bind_group: wgpu::BindGroup,
    /// Binds all of `instance_data` as compact sprites and as their styles.
    compact_sprite_bind_group: Option<wgpu::BindGroup>,
    /// Uniforms last written, so unchanged frames skip the upload.
    written_globals: Option<GlobalParams>,
    written_gamma: Option<GammaParams>,
}

struct CachedTextureBindGroup {
    texture_generation: u64,
    bind_group: wgpu::BindGroup,
}

struct WgpuRendererCore {
    resources: WgpuResources,
    atlas: Rc<WgpuAtlas>,
    gamma_offset: u64,
    instance_data_capacity: u64,
    max_instance_data_size: u64,
    instance_data_alignment: u64,
    uses_texture_instance_data: bool,
    rendering_params: RenderingParameters,
    is_bgr: bool,
    dual_source_blending: bool,
    transient_attachments: bool,
    /// Draws opaque rectangles front to back first, so the depth test skips the pixels they cover.
    depth_prepass: bool,
    adapter_info: wgpu::AdapterInfo,
    depth_texture: Option<DepthTexture>,
    /// Held while the frames that are drawn have a backdrop blur.
    backdrop_blurs: Option<BackdropBlurs>,
    /// The format pipelines draw into: the headless render target, and lazily built pipelines.
    target_format: wgpu::TextureFormat,
    max_texture_size: u32,
    /// Storage-buffer instance bytes of this frame, uploaded in one write.
    instance_staging: Vec<u8>,
    /// The room that the instances of this frame take up.
    frame_instances: FrameInstances,
    /// The room that the instances of recent frames took up, in bytes.
    instance_bytes: HighWater,
    path_paints: Vec<PathPaint>,
    path_curves: Vec<PathCurve>,
    path_tiles: Vec<PathTile>,
    compact_sprites: CompactSprites,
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
    /// Whether the swapchain matches `surface_config`; if not, the next draw configures it once.
    surface_configured: bool,
    /// `surface_config` was guessed before the driver was asked what the surface supports.
    surface_config_provisional: bool,
    configure_refusals: ConfigureRefusals,
    /// The surface refuses this GPU, so [`Self::recover`] chooses one again as a first window would.
    select_gpu: bool,
    atlas: Rc<WgpuAtlas>,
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
    /// What changed since the last frame that was presented.
    damage: DamageTracker,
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
        let (context, surface, surface_configured, precomputed_surface_config) =
            match existing_instance {
                Some(instance) => {
                    let surface = create_surface(&instance, raw_display_handle, raw_window_handle)?;
                    let context = ctx_ref
                        .as_mut()
                        .context("GPU context vanished while its instance was in use")?;
                    context.check_compatible_with_surface(&surface)?;
                    (context, surface, false, None)
                }
                None => {
                    let (context, surface, configured_now, precomputed) =
                        Self::new_context_vulkan_first(
                            window,
                            raw_display_handle,
                            raw_window_handle,
                            &config,
                            compositor_gpu,
                        )?;
                    (
                        ctx_ref.insert(context),
                        surface,
                        configured_now,
                        precomputed,
                    )
                }
            };

        let atlas = Rc::new(WgpuAtlas::from_context(context));

        Self::new_internal(
            Some(Rc::clone(&gpu_context)),
            context,
            surface,
            config,
            surface_configured,
            precomputed_surface_config,
            compositor_gpu,
            atlas,
        )
    }

    /// Tries Vulkan alone before GL: an instance listing both brings up EGL on every launch even when Vulkan wins.
    /// Software renderers wait until no backend has a hardware GPU for this window.
    #[cfg(not(target_family = "wasm"))]
    fn new_context_vulkan_first<W>(
        window: &W,
        raw_display_handle: raw_window_handle::RawDisplayHandle,
        raw_window_handle: raw_window_handle::RawWindowHandle,
        config: &WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<(
        WgpuContext,
        wgpu::Surface<'static>,
        bool,
        Option<(
            wgpu::SurfaceConfiguration,
            wgpu::CompositeAlphaMode,
            wgpu::CompositeAlphaMode,
        )>,
    )>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let mut failures = BackendFailures::default();
        let is_x11 = matches!(
            raw_window_handle,
            raw_window_handle::RawWindowHandle::Xcb(_)
                | raw_window_handle::RawWindowHandle::Xlib(_)
        );
        let mut black_window_fallback = None;
        // Bringing up a backend loads its driver, so the software pass reuses the instances of the hardware pass.
        let mut instances: Vec<(wgpu::Backends, wgpu::Instance)> = Vec::new();
        for &(backends, reject_software) in
            backend_attempts(opengl_forced(), vulkan_drivers_named())
        {
            let select = |instance: wgpu::Instance, surface: &wgpu::Surface<'static>| {
                if reject_software {
                    WgpuContext::new_rejecting_software(instance, surface, config, compositor_gpu)
                } else {
                    WgpuContext::new(instance, surface, config, compositor_gpu)
                }
            };
            let attempt = if backends == wgpu::Backends::VULKAN
                && let Some(prewarmed) = WgpuContext::take_prewarmed_vulkan()
            {
                instances.push((backends, prewarmed.instance.clone()));
                create_surface(&prewarmed.instance, raw_display_handle, raw_window_handle).and_then(
                    |surface| match WgpuContext::try_from_prewarmed(
                        prewarmed,
                        &surface,
                        config,
                        compositor_gpu,
                    ) {
                        Ok((context, surface_cfg, configured_now)) => {
                            Ok((context, surface, configured_now, Some(surface_cfg)))
                        }
                        Err(instance) => {
                            select(instance, &surface).map(|context| (context, surface, true, None))
                        }
                    },
                )
            } else {
                let instance = match instances.iter().find(|(tried, _)| *tried == backends) {
                    Some((_, instance)) => instance.clone(),
                    None => {
                        let instance = WgpuContext::instance_with_backends(
                            Some(Box::new(window.clone())),
                            backends,
                        );
                        instances.push((backends, instance.clone()));
                        instance
                    }
                };
                create_surface(&instance, raw_display_handle, raw_window_handle).and_then(
                    |surface| {
                        select(instance, &surface).map(|context| (context, surface, true, None))
                    },
                )
            };
            match attempt {
                Ok(created) if is_x11 && presents_nothing(&created.0.adapter, &created.1) => {
                    black_window_fallback = Some(created);
                }
                Ok(created) => return Ok(created),
                Err(error) => {
                    let kind = if reject_software { "hardware " } else { "" };
                    warn!("No usable {kind}{backends:?} adapter for this window: {error:#}");
                    failures.record(backends, error);
                }
            }
        }
        if let Some(created) = black_window_fallback {
            warn!(
                "{} cannot draw into this X11 window. Install Mesa's OpenGL driver (libEGL), \
                 or Mesa 24.0.2 or later.",
                created.0.adapter.get_info().driver_info,
            );
            return Ok(created);
        }
        Err(failures.into_error())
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
        let atlas = Rc::new(WgpuAtlas::from_context(context));
        Self::new_internal(None, context, surface, config, false, None, None, atlas)
    }

    /// Returns the surface configuration for `config`, along with the transparent and
    /// opaque alpha modes that the surface supports.
    pub(crate) fn surface_configuration(
        surface: &wgpu::Surface<'_>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        config: &WgpuSurfaceConfig,
    ) -> anyhow::Result<(
        wgpu::SurfaceConfiguration,
        wgpu::CompositeAlphaMode,
        wgpu::CompositeAlphaMode,
    )> {
        let surface_caps = surface.get_capabilities(adapter);
        let preferred_formats = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ];
        let surface_format = preferred_formats
            .iter()
            .find(|f| surface_caps.formats.contains(f))
            .copied()
            .or_else(|| {
                surface_caps
                    .formats
                    .iter()
                    .find(|format| !format.has_srgb_suffix())
                    .copied()
            })
            .or_else(|| surface_caps.formats.first().copied())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Surface reports no supported texture formats for adapter {:?}",
                    adapter.get_info().name
                )
            })?;

        let supports_view_formats = adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS);
        let view_format = surface_view_format(surface_format, supports_view_formats);
        if view_format.has_srgb_suffix() {
            warn!("Drawing sRGB colors into an sRGB surface without a non-sRGB view");
        }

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
                            adapter.get_info().name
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

        let present_mode = config
            .preferred_present_mode
            .filter(|mode| surface_caps.present_modes.contains(mode))
            .unwrap_or(wgpu::PresentMode::Fifo);

        let mut surface_config = Self::surface_configuration_for(
            device,
            config,
            surface_format,
            present_mode,
            alpha_mode,
        );
        if view_format != surface_format {
            surface_config.view_formats.push(view_format);
        }
        Ok((surface_config, transparent_alpha_mode, opaque_alpha_mode))
    }

    /// The configuration nearly every Vulkan surface accepts, without asking the driver what it supports.
    /// [`Self::configure_swapchain`] asks when the surface refuses it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn provisional_surface_configuration(
        device: &wgpu::Device,
        config: &WgpuSurfaceConfig,
    ) -> (
        wgpu::SurfaceConfiguration,
        wgpu::CompositeAlphaMode,
        wgpu::CompositeAlphaMode,
    ) {
        let transparent_alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        let opaque_alpha_mode = wgpu::CompositeAlphaMode::Opaque;
        let surface_config = Self::surface_configuration_for(
            device,
            config,
            wgpu::TextureFormat::Bgra8Unorm,
            config
                .preferred_present_mode
                .unwrap_or(wgpu::PresentMode::Fifo),
            if config.transparent {
                transparent_alpha_mode
            } else {
                opaque_alpha_mode
            },
        );
        (surface_config, transparent_alpha_mode, opaque_alpha_mode)
    }

    fn surface_configuration_for(
        device: &wgpu::Device,
        config: &WgpuSurfaceConfig,
        format: wgpu::TextureFormat,
        present_mode: wgpu::PresentMode,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) -> wgpu::SurfaceConfiguration {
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

        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: clamped_width.max(1),
            height: clamped_height.max(1),
            present_mode,
            desired_maximum_frame_latency: config.desired_maximum_frame_latency,
            alpha_mode,
            view_formats: vec![],
        }
    }

    fn new_internal(
        gpu_context: Option<GpuContext>,
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
        surface_configured: bool,
        precomputed_surface_config: Option<(
            wgpu::SurfaceConfiguration,
            wgpu::CompositeAlphaMode,
            wgpu::CompositeAlphaMode,
        )>,
        compositor_gpu: Option<CompositorGpuHint>,
        atlas: Rc<WgpuAtlas>,
    ) -> anyhow::Result<Self> {
        // Adapter selection configures the surface with this same configuration when it creates the
        // context. Any other surface is configured by its first draw, at the size it has by then.
        let surface_config_provisional =
            !surface_configured && precomputed_surface_config.is_some();
        let (surface_config, transparent_alpha_mode, opaque_alpha_mode) =
            match precomputed_surface_config {
                Some(precomputed) => precomputed,
                None => Self::surface_configuration(
                    &surface,
                    &context.adapter,
                    &context.device,
                    &config,
                )?,
            };
        let surface_format = configured_view_format(&surface_config);
        let alpha_mode = surface_config.alpha_mode;
        let max_texture_size = context.device.limits().max_texture_dimension_2d;
        let core = WgpuRendererCore::new(context, atlas.clone(), surface_format, alpha_mode);

        Ok(Self {
            context: gpu_context,
            compositor_gpu,
            state: RendererState::Ready { surface, core },
            surface_config,
            surface_configured,
            surface_config_provisional,
            configure_refusals: ConfigureRefusals {
                accepted_once: surface_configured,
                in_a_row: 0,
            },
            select_gpu: false,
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
            damage: DamageTracker::new(
                context.supports_partial_present(),
                std::env::var_os(DISABLE_PARTIAL_DAMAGE_VARIABLE).as_deref(),
            ),
            #[cfg(not(target_family = "wasm"))]
            gpu_fence: None,
            #[cfg(not(target_family = "wasm"))]
            gpu_completions: Arc::default(),
        })
    }
}

// GPUI shaders write sRGB colors, so use a non-sRGB view even for sRGB-only surfaces.
fn surface_view_format(
    format: wgpu::TextureFormat,
    supports_view_formats: bool,
) -> wgpu::TextureFormat {
    if supports_view_formats {
        format.remove_srgb_suffix()
    } else {
        format
    }
}

fn configured_view_format(config: &wgpu::SurfaceConfiguration) -> wgpu::TextureFormat {
    config
        .view_formats
        .first()
        .copied()
        .unwrap_or(config.format)
}

/// Configures `surface`, so that a failed configure never marks the surface configured or falls
/// through into `get_current_texture()`, which panics on a surface that was never configured.
///
/// `errors` must already be installed on `device`: a lost device reaches only its callback.
pub(crate) fn configure_surface_checked(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    errors: &DeviceErrorState,
    config: &wgpu::SurfaceConfiguration,
) -> Result<(), String> {
    check_configure(device, errors, || surface.configure(device, config))
}

/// Runs `configure` and reports every way it can fail: validation, out of memory, and a lost device,
/// which wgpu hands to no error scope.
fn check_configure(
    device: &wgpu::Device,
    errors: &DeviceErrorState,
    configure: impl FnOnce(),
) -> Result<(), String> {
    #[cfg(not(target_family = "wasm"))]
    {
        let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        configure();
        let oom_err = gpui::block_on(oom_scope.pop());
        let val_err = gpui::block_on(validation_scope.pop());
        if let Some(err) = val_err.or(oom_err) {
            return Err(err.to_string());
        }
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = device;
        configure();
    }
    if errors.device_lost() {
        return Err("the GPU device was lost".to_string());
    }
    Ok(())
}

impl SharedPipelines {
    pub(crate) fn new(
        device: Arc<wgpu::Device>,
        uses_texture_instance_data: bool,
        #[cfg(not(target_family = "wasm"))] disk_cache: Option<Arc<DiskPipelineCache>>,
    ) -> Self {
        let layouts = Self::create_bind_group_layouts(&device, uses_texture_instance_data);
        Self {
            device,
            uses_texture_instance_data,
            layouts,
            shader: OnceLock::new(),
            #[cfg(not(target_family = "wasm"))]
            disk_cache,
            built: Mutex::default(),
            backdrop_blurs: Mutex::default(),
        }
    }

    /// Builds the pipelines most windows need, before the first one asks for them.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn prewarm(&self) {
        self.get(PipelineKey::new(
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::CompositeAlphaMode::PreMultiplied,
            false,
        ));
    }

    /// The pipelines for `key`, built on first use. Windows that ask meanwhile wait for them.
    fn get(&self, key: PipelineKey) -> Arc<WgpuPipelines> {
        let mut built = self.built.lock();
        if let Some(pipelines) = built.iter().find(|pipelines| pipelines.key == key) {
            return Arc::clone(pipelines);
        }
        let subpixel_sprites = built
            .iter()
            .find(|pipelines| {
                key == PipelineKey {
                    alpha_mode: key.alpha_mode,
                    ..pipelines.key
                }
            })
            .map(|pipelines| Arc::clone(&pipelines.subpixel_sprites))
            .unwrap_or_default();
        let pipelines = Arc::new(self.create_pipelines(key, subpixel_sprites));
        built.push(Arc::clone(&pipelines));
        pipelines
    }

    fn disk_cache(&self) -> Option<&wgpu::PipelineCache> {
        #[cfg(not(target_family = "wasm"))]
        return self.disk_cache.as_deref().map(DiskPipelineCache::raw);
        #[cfg(target_family = "wasm")]
        None
    }

    fn shader(&self) -> &wgpu::ShaderModule {
        self.shader.get_or_init(|| {
            if self.uses_texture_instance_data {
                self.device
                    .create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("gpui_shaders"),
                        source: wgpu::ShaderSource::Wgsl(WEBGL_SHADERS.into()),
                    })
            } else {
                create_storage_shader_module(&self.device)
            }
        })
    }

    fn create_bind_group_layouts(
        device: &wgpu::Device,
        uses_texture_instance_data: bool,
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
            ty: if uses_texture_instance_data {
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

        let compact_sprites = (!uses_texture_instance_data).then(|| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("compact_sprites_layout"),
                entries: &[
                    instance_data_entry,
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        ..instance_data_entry
                    },
                ],
            })
        });

        // Path tiles read their curves and paints too. The texture transport
        // reads all three from the one instance texture.
        let path_tiles = if uses_texture_instance_data {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("path_tiles_layout"),
                entries: &[instance_data_entry],
            })
        } else {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("path_tiles_layout"),
                entries: &[
                    instance_data_entry,
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        ..instance_data_entry
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        ..instance_data_entry
                    },
                ],
            })
        };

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

        WgpuBindGroupLayouts {
            globals,
            instances,
            compact_sprites,
            path_tiles,
            texture,
        }
    }

    fn create_pipelines(
        &self,
        key: PipelineKey,
        subpixel_sprites: Arc<OnceLock<wgpu::RenderPipeline>>,
    ) -> WgpuPipelines {
        let PipelineKey {
            target_format,
            alpha_mode,
            depth_prepass,
            ..
        } = key;
        let device = &*self.device;
        let layouts = &self.layouts;
        let shader_module = self.shader();
        let pipeline_cache = self.disk_cache();
        #[cfg(not(target_family = "wasm"))]
        let variant = PipelineVariant::base(target_format, alpha_mode, depth_prepass);
        #[cfg(not(target_family = "wasm"))]
        let workers = pipeline_workers(self.disk_cache.as_deref(), variant);
        #[cfg(target_family = "wasm")]
        let workers = MAX_PIPELINE_WORKERS;

        let blend_mode = if alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        } else {
            wgpu::BlendState::ALPHA_BLENDING
        };

        let color_target = wgpu::ColorTargetState {
            format: target_format,
            blend: Some(blend_mode),
            write_mask: wgpu::ColorWrites::ALL,
        };

        let color_target = &color_target;
        let depth = depth_prepass.then_some(false);
        let mut jobs: Vec<Box<dyn FnOnce() -> wgpu::RenderPipeline + Send + '_>> = vec![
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
                    depth,
                    shader_module,
                    pipeline_cache,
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
                    depth,
                    shader_module,
                    pipeline_cache,
                )
            }),
            Box::new(move || {
                create_render_pipeline(
                    device,
                    "path_tiles",
                    "vs_path_tile",
                    "fs_path_tile",
                    &layouts.globals,
                    &layouts.path_tiles,
                    None,
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    depth,
                    shader_module,
                    pipeline_cache,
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
                    depth,
                    shader_module,
                    pipeline_cache,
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
                    depth,
                    shader_module,
                    pipeline_cache,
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
                    depth,
                    shader_module,
                    pipeline_cache,
                )
            }),
        ];
        if let Some(compact_sprites) = &layouts.compact_sprites {
            jobs.push(Box::new(move || {
                create_render_pipeline(
                    device,
                    "compact_mono_sprites",
                    "vs_compact_mono_sprite",
                    "fs_mono_sprite",
                    &layouts.globals,
                    compact_sprites,
                    Some(&layouts.texture),
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(color_target.clone())],
                    depth,
                    shader_module,
                    pipeline_cache,
                )
            }));
        }
        if depth_prepass {
            jobs.push(Box::new(move || {
                create_render_pipeline(
                    device,
                    "opaque_quads",
                    "vs_opaque_quad",
                    "fs_opaque_quad",
                    &layouts.globals,
                    &layouts.instances,
                    None,
                    wgpu::PrimitiveTopology::TriangleStrip,
                    &[Some(wgpu::ColorTargetState {
                        format: target_format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    Some(true),
                    shader_module,
                    pipeline_cache,
                )
            }));
        }
        let mut pipelines = build_in_parallel(workers, jobs).into_iter();
        let mut next = || pipelines.next().expect("one pipeline per job");
        let quads = next();
        let shadows = next();
        let path_tiles = next();
        let underlines = next();
        let mono_sprites = next();
        let poly_sprites = next();
        let compact_mono_sprites = layouts.compact_sprites.is_some().then(&mut next);
        let opaque_quads = depth_prepass.then(next);
        #[cfg(not(target_family = "wasm"))]
        if let Some(cache) = &self.disk_cache {
            cache.record(variant);
        }

        WgpuPipelines {
            key,
            quads,
            opaque_quads,
            shadows,
            path_tiles,
            underlines,
            mono_sprites,
            compact_mono_sprites,
            subpixel_sprites,
            poly_sprites,
        }
    }

    /// Builds the pipeline for subpixel text into `pipelines`, unless a window already did.
    fn ensure_subpixel_pipeline(&self, pipelines: &WgpuPipelines) {
        pipelines
            .subpixel_sprites
            .get_or_init(|| self.create_subpixel_pipeline(pipelines.key));
    }

    fn create_subpixel_pipeline(&self, key: PipelineKey) -> wgpu::RenderPipeline {
        let source = if self.uses_texture_instance_data {
            SUBPIXEL_WEBGL_SHADERS
        } else {
            SUBPIXEL_STORAGE_BUFFER_SHADERS
        };
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpui_subpixel_shaders"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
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
        let layouts = &self.layouts;
        let pipeline = create_render_pipeline(
            &self.device,
            "subpixel_sprites",
            "vs_mono_sprite",
            "fs_subpixel_sprite",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::ColorTargetState {
                format: key.target_format,
                blend: Some(subpixel_blend),
                write_mask: wgpu::ColorWrites::COLOR,
            })],
            key.depth_prepass.then_some(false),
            &module,
            self.disk_cache(),
        );
        #[cfg(not(target_family = "wasm"))]
        if let Some(cache) = &self.disk_cache {
            cache.record(PipelineVariant {
                target_format: key.target_format,
                depth_prepass: key.depth_prepass,
                kind: PipelineKind::Subpixel,
            });
        }
        pipeline
    }
}

impl WgpuRendererCore {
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
            texture_binding_view_dimension: None,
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
}

impl WgpuRenderer {
    /// Records the new drawable size, which the next draw configures the surface to.
    ///
    /// A swapchain takes tens of milliseconds to build, so sizes and scales that arrive together
    /// cost one rebuild, and none runs inside the event handler that reported them.
    /// The size is kept even without GPU resources so that recovery restores it.
    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;

        if self.surface_configured
            && width == self.surface_config.width
            && height == self.surface_config.height
        {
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

        self.surface_configured = false;
        self.suboptimal.swapchain_replaced();
    }

    /// Builds a swapchain for `surface_config`; false when the surface refused, and what follows is decided.
    ///
    /// Leaves the suboptimal mark alone, or a driver that stays suboptimal would be rebuilt every frame.
    fn rebuild_swapchain(&mut self) -> bool {
        match self.configure_swapchain() {
            Ok(()) => true,
            Err(error) => {
                self.configure_refused(&error);
                false
            }
        }
    }

    /// Configures the surface to `surface_config`, asking the driver what it supports only when it refuses a guess.
    fn configure_swapchain(&mut self) -> Result<(), String> {
        let RendererState::Ready { surface, core } = &mut self.state else {
            return Err("the renderer has no surface".to_string());
        };
        self.damage.invalidate();
        #[allow(unused_mut)]
        let mut result = configure_surface_checked(
            surface,
            &core.resources.device,
            &self.device_errors,
            &self.surface_config,
        );
        #[cfg(not(target_family = "wasm"))]
        // A lost device refuses every configuration, so what the surface supports no longer matters.
        if let Err(refused) = &result
            && !self.device_errors.device_lost()
            && std::mem::take(&mut self.surface_config_provisional)
            && let Some(context) = &self.context
            && let Some(context) = context.borrow().as_ref()
            && Arc::ptr_eq(&context.device, &core.resources.device)
        {
            log::info!("Surface refused the default configuration, querying it: {refused}");
            let config = WgpuSurfaceConfig {
                size: Size {
                    width: DevicePixels(self.surface_config.width as i32),
                    height: DevicePixels(self.surface_config.height as i32),
                },
                transparent: self.surface_config.alpha_mode == self.transparent_alpha_mode,
                preferred_present_mode: Some(self.surface_config.present_mode),
                desired_maximum_frame_latency: self.surface_config.desired_maximum_frame_latency,
            };
            match Self::surface_configuration(surface, &context.adapter, &context.device, &config) {
                Ok((supported, transparent_alpha_mode, opaque_alpha_mode)) => {
                    let view_format = configured_view_format(&supported);
                    if view_format != core.target_format
                        || supported.alpha_mode != self.surface_config.alpha_mode
                    {
                        core.switch_pipelines(view_format, supported.alpha_mode);
                    }
                    self.surface_config = supported;
                    self.transparent_alpha_mode = transparent_alpha_mode;
                    self.opaque_alpha_mode = opaque_alpha_mode;
                    result = configure_surface_checked(
                        surface,
                        &core.resources.device,
                        &self.device_errors,
                        &self.surface_config,
                    );
                }
                Err(error) => result = Err(error.to_string()),
            }
        }
        self.surface_configured = result.is_ok();
        if self.surface_configured {
            self.configure_refusals.accepted();
        }
        result
    }

    /// Decides what follows a refused configuration, so a broken driver ends in another GPU or a crash
    /// report and never in a process that shows nothing.
    fn configure_refused(&mut self, error: &str) {
        self.needs_redraw = true;
        match self.configure_refusals.refused() {
            AfterRefusal::Retry => {
                log::error!("Surface configuration failed, retrying: {error}");
            }
            AfterRefusal::SelectGpu => {
                log::error!("Surface configuration failed, selecting a GPU again: {error}");
                self.select_gpu = true;
            }
            AfterRefusal::GiveUp => {
                panic!("No GPU can configure the surface of this window. Last error: {error}")
            }
        }
    }

    pub fn set_subpixel_layout(&mut self, is_bgr: bool) {
        self.is_bgr = is_bgr;
        self.damage.invalidate();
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
        let format = configured_view_format(&self.surface_config);

        let Some(core) = self.core_mut() else {
            return;
        };
        core.switch_pipelines(format, new_alpha_mode);
        self.surface_configured = false;
        self.suboptimal.swapchain_replaced();
    }

    #[allow(dead_code)]
    pub fn viewport_size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.surface_config.width as i32),
            height: DevicePixels(self.surface_config.height as i32),
        }
    }

    pub fn sprite_atlas(&self) -> &Rc<WgpuAtlas> {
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

    /// Renders `scene` at the window's drawable size into an offscreen texture and reads it
    /// back, without presenting anything.
    #[cfg(all(not(target_family = "wasm"), any(test, feature = "test-support")))]
    pub fn render_to_image(
        &mut self,
        scene: &Scene,
        background: gpui::WindowBackgroundAppearance,
    ) -> Result<gpui::BgraImage> {
        anyhow::ensure!(
            !self.device_lost(),
            "render_to_image unavailable while recovering from a lost device"
        );
        let opaque = background == gpui::WindowBackgroundAppearance::Opaque;
        let clear_color = if opaque {
            wgpu::Color::BLACK
        } else {
            wgpu::Color::TRANSPARENT
        };
        let size = self.viewport_size();
        // This uploads tiles that the next presented frame would otherwise count as changed.
        self.damage.invalidate();
        let core = self
            .core_mut()
            .context("render_to_image unavailable without GPU resources")?;
        let target = core.create_render_target(size);
        let image = core
            .render_frame(scene, &target.view, size, clear_color, None)
            .and_then(|()| core.read_render_target(&target, !opaque));
        // A GPU error explains a failed readback, so report it first.
        if let Some(error) = self
            .device_errors
            .observe_error(&mut self.observed_error_generation)
        {
            anyhow::bail!("GPU error while rendering to an image: {error}");
        }
        image
    }

    /// Presents the whole window next time, also if the scene stays the same. Call this when the
    /// display server may no longer have what the window showed.
    pub fn invalidate_damage(&mut self) {
        self.damage.invalidate();
    }

    /// Takes the error that an earlier frame ran into, if any. That frame counts as presented but
    /// may have shown anything, so the next one is presented whole.
    fn take_frame_error(&mut self) -> Option<String> {
        let error = self.last_surface_error.take().or_else(|| {
            self.device_errors
                .observe_error(&mut self.observed_error_generation)
        })?;
        self.damage.invalidate();
        Some(error)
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
        if !matches!(self.state, RendererState::Ready { .. }) {
            return false;
        }
        if !self.surface_configured && !self.rebuild_swapchain() {
            return false;
        }
        let frame_error = self.take_frame_error();
        let RendererState::Ready { surface, core } = &mut self.state else {
            return false;
        };

        if let Some(error) = frame_error {
            self.failed_frame_count += 1;
            log::error!(
                "GPU error during frame (failure {} of 10): {error}",
                self.failed_frame_count
            );

            // TBD. Does retrying more actually help?
            if self.failed_frame_count > 10 {
                panic!("Too many consecutive GPU errors. Last error: {error}");
            } else if self.failed_frame_count > 5 {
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
            self.rebuild_swapchain();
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
        let frame_view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(core.target_format),
            ..Default::default()
        });
        self.damage.record(scene, size, &core.atlas);
        let damage = self.damage.rects();
        let rendered = core.render_frame(scene, &frame_view, size, wgpu::Color::TRANSPARENT, None);
        if let Err(error) = &rendered {
            log::error!("{error:#}");
        }
        let device_errors = &self.device_errors;
        let queue = &core.resources.queue;
        let presented = finish_frame(
            frame,
            rendered.is_ok(),
            |frame| queue.present_with_damage(frame, &damage),
            || device_errors.device_lost(),
        );
        if presented {
            self.damage.presented();
        }
        #[cfg(not(target_family = "wasm"))]
        if presented && let Some(cache) = &core.resources.shared_pipelines.disk_cache {
            cache.save_if_grown_async();
        }
        #[cfg(not(target_family = "wasm"))]
        if core.atlas.take_dropped_textures() {
            core.atlas.schedule_reclaim_poll();
        }
        presented
    }
}

/// A swapchain image acquired for the frame being drawn.
trait AcquiredFrame {
    /// A handle to the image that outlives the frame.
    type Image;
    fn image(&self) -> Self::Image;
    /// Takes out an image a refused present left in the surface, which cannot be dropped while it owns one.
    fn take_image(image: Self::Image);
}

impl AcquiredFrame for wgpu::SurfaceTexture {
    type Image = wgpu::Texture;

    fn image(&self) -> wgpu::Texture {
        self.texture.clone()
    }

    fn take_image(image: wgpu::Texture) {
        image.destroy();
    }
}

/// Ends a frame; false when nothing reached the compositor, so no frame callback is waited for.
fn finish_frame<F: AcquiredFrame>(
    frame: F,
    rendered: bool,
    present: impl FnOnce(F),
    device_lost: impl Fn() -> bool,
) -> bool {
    if !rendered && !device_lost() {
        // Dropping the frame discards its image, which only a working device accepts.
        return false;
    }
    let image = frame.image();
    present(frame);
    // A device lost on any thread refuses the present and keeps the image, so it is taken out after every present.
    F::take_image(image);
    // A loss on another thread between wgpu's two stores reads as presented; a Wayland window then stalls until a commit.
    !device_lost()
}

/// Consecutive refusals to configure this window's surface.
#[derive(Debug, Default)]
struct ConfigureRefusals {
    /// Whether the current GPU ever configured the surface, so a refusal may be about this moment only.
    accepted_once: bool,
    in_a_row: u32,
}

/// What a refused surface configuration leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterRefusal {
    /// Configure again with the next frame.
    Retry,
    /// Choose a GPU and backend again, software renderers last.
    SelectGpu,
    /// Every GPU was offered the surface several times over.
    GiveUp,
}

impl ConfigureRefusals {
    const RETRIES_ON_A_WORKING_GPU: u32 = 2;
    const LIMIT: u32 = 8;

    fn accepted(&mut self) {
        self.accepted_once = true;
        self.in_a_row = 0;
    }

    fn refused(&mut self) -> AfterRefusal {
        self.in_a_row += 1;
        if self.in_a_row >= Self::LIMIT {
            AfterRefusal::GiveUp
        } else if self.accepted_once && self.in_a_row <= Self::RETRIES_ON_A_WORKING_GPU {
            AfterRefusal::Retry
        } else {
            AfterRefusal::SelectGpu
        }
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

/// A bind group over all of the instance data, which the shaders index absolutely.
fn create_instance_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    instance_data: &InstanceData,
) -> wgpu::BindGroup {
    let resource = match instance_data {
        InstanceData::Storage(buffer) => buffer.as_entire_binding(),
        InstanceData::Texture { view, .. } => wgpu::BindingResource::TextureView(view),
    };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("instances_bind_group"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource,
        }],
    })
}

/// Absent without storage buffers.
fn create_compact_sprite_bind_group(
    device: &wgpu::Device,
    layouts: &WgpuBindGroupLayouts,
    instance_data: &InstanceData,
) -> Option<wgpu::BindGroup> {
    let (Some(layout), InstanceData::Storage(buffer)) = (&layouts.compact_sprites, instance_data)
    else {
        return None;
    };
    let resource = buffer.as_entire_binding();
    Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("compact_sprites_bind_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: resource.clone(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource,
            },
        ],
    }))
}

/// Whether `value` is already in the uniform buffer, so its upload can be skipped.
fn uniform_written<T: Pod>(written: &Option<T>, value: &T) -> bool {
    written
        .as_ref()
        .is_some_and(|written| bytemuck::bytes_of(written) == bytemuck::bytes_of(value))
}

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
    depth_write: Option<bool>,
    module: &wgpu::ShaderModule,
    cache: Option<&wgpu::PipelineCache>,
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
        depth_stencil: depth_write.map(|depth_write_enabled| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_write_enabled),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: SAMPLE_COUNT,
            ..Default::default()
        },
        multiview_mask: None,
        cache,
    })
}

/// The slowest shader bounds wall time; each extra thread keeps a malloc arena of driver memory.
const MAX_PIPELINE_WORKERS: usize = 4;

/// How many threads build `variant`: one when the cache holds it, as reading compiled code back costs
/// less than starting a thread.
#[cfg(not(target_family = "wasm"))]
fn pipeline_workers(cache: Option<&DiskPipelineCache>, variant: PipelineVariant) -> usize {
    if cache.is_some_and(|cache| cache.holds(variant)) {
        1
    } else {
        MAX_PIPELINE_WORKERS
    }
}

/// Runs independent jobs on up to `max_workers` scoped threads and returns their results in job order.
fn build_in_parallel<'a, T: Send>(
    max_workers: usize,
    jobs: Vec<Box<dyn FnOnce() -> T + Send + 'a>>,
) -> Vec<T> {
    if max_workers <= 1 {
        return jobs.into_iter().map(|job| job()).collect();
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(max_workers);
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

impl WgpuRendererCore {
    fn new(
        context: &WgpuContext,
        atlas: Rc<WgpuAtlas>,
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) -> Self {
        let device = Arc::clone(&context.device);
        let queue = Arc::clone(&context.queue);
        let rendering_params = RenderingParameters::new();
        let uses_texture_instance_data = context.uses_texture_instance_data();
        let dual_source_blending = context.supports_dual_source_blending();
        let depth_prepass = wants_depth_prepass(context);
        let shared_pipelines = Arc::clone(context.pipelines());
        let pipelines =
            shared_pipelines.get(PipelineKey::new(target_format, alpha_mode, depth_prepass));
        let bind_group_layouts = &shared_pipelines.layouts;
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform_alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
        let globals_size = std::mem::size_of::<GlobalParams>() as u64;
        let gamma_size = std::mem::size_of::<GammaParams>() as u64;
        let gamma_offset = globals_size.next_multiple_of(uniform_alignment);
        let globals_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals_buffer"),
            size: gamma_offset + gamma_size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (
            instance_data,
            instance_data_capacity,
            max_instance_data_size,
            instance_data_alignment,
        ) = if uses_texture_instance_data {
            let max_texture_dimension = device.limits().max_texture_dimension_2d;
            let max_instance_data_size = (u64::from(max_texture_dimension).pow(2)
                * INSTANCE_TEXTURE_TEXEL_SIZE)
                .min(MAX_INSTANCE_BUFFER_SIZE);
            let initial_capacity = INITIAL_INSTANCE_BUFFER_SIZE.min(max_instance_data_size);
            let (instance_data, capacity) =
                Self::create_instance_texture(&device, initial_capacity, max_texture_dimension);
            (
                instance_data,
                capacity,
                max_instance_data_size,
                INSTANCE_TEXTURE_TEXEL_SIZE,
            )
        } else {
            let max_buffer_size = device
                .limits()
                .max_buffer_size
                .min(device.limits().max_storage_buffer_binding_size)
                .min(MAX_INSTANCE_BUFFER_SIZE);
            let initial_capacity = INITIAL_INSTANCE_BUFFER_SIZE.min(max_buffer_size);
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
                device.limits().min_storage_buffer_offset_alignment as u64,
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
        let max_texture_size = device.limits().max_texture_dimension_2d;
        let instance_bind_group =
            create_instance_bind_group(&device, &bind_group_layouts.instances, &instance_data);
        let compact_sprite_bind_group =
            create_compact_sprite_bind_group(&device, bind_group_layouts, &instance_data);

        Self {
            resources: WgpuResources {
                device,
                queue,
                pipelines,
                shared_pipelines,
                atlas_sampler,
                atlas_texture_bind_groups: FxHashMap::default(),
                globals_buffer,
                globals_bind_group,
                instance_bind_group,
                compact_sprite_bind_group,
                instance_data,
                written_globals: None,
                written_gamma: None,
            },
            atlas,
            gamma_offset,
            instance_data_capacity,
            max_instance_data_size,
            instance_data_alignment,
            uses_texture_instance_data,
            rendering_params,
            is_bgr: false,
            dual_source_blending,
            transient_attachments: context.supports_transient_attachments(),
            depth_prepass,
            adapter_info: context.adapter.get_info(),
            depth_texture: None,
            backdrop_blurs: None,
            target_format,
            max_texture_size,
            instance_staging: Vec::new(),
            frame_instances: FrameInstances::default(),
            instance_bytes: HighWater::default(),
            path_paints: Vec::new(),
            path_curves: Vec::new(),
            path_tiles: Vec::new(),
            compact_sprites: CompactSprites::new(!uses_texture_instance_data),
        }
    }

    fn resources(&self) -> &WgpuResources {
        &self.resources
    }

    /// Switches to the pipelines for another format or alpha mode.
    fn switch_pipelines(
        &mut self,
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) {
        self.target_format = target_format;
        let key = PipelineKey::new(target_format, alpha_mode, self.depth_prepass());
        self.resources.pipelines = self.resources.shared_pipelines.get(key);
    }

    /// Constant false where the prepass is not built, so its code compiles away.
    fn depth_prepass(&self) -> bool {
        DEPTH_PREPASS_BUILT && self.depth_prepass
    }

    #[cfg(test)]
    fn force_depth_prepass(&mut self, depth_prepass: bool) {
        self.depth_prepass = depth_prepass;
        self.depth_texture = None;
        self.switch_pipelines(self.target_format, wgpu::CompositeAlphaMode::Opaque);
    }

    /// Without dual-source blending, subpixel sprites keep drawing through the mono pipeline.
    fn ensure_subpixel_pipeline(&mut self) {
        if !self.dual_source_blending || self.resources.pipelines.subpixel_sprites.get().is_some() {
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
                 https://github.com/zed-industries/gpui/issues",
                device.features(),
            );
            // Logged once: later frames take the mono pipeline without asking again.
            self.dual_source_blending = false;
            return;
        }
        self.resources
            .shared_pipelines
            .ensure_subpixel_pipeline(&self.resources.pipelines);
    }

    fn resources_mut(&mut self) -> &mut WgpuResources {
        &mut self.resources
    }

    fn render_frame(
        &mut self,
        scene: &Scene,
        target_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        clear_color: wgpu::Color,
        queries: Option<&mut (dyn FrameQueries + 'static)>,
    ) -> Result<()> {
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

        let backdrop_blurs = self.prepare_backdrop_blurs(scene, size);
        // The depth target is not kept between passes, and each blur starts a new one.
        let depth_prepass = self.depth_prepass();
        if depth_prepass && backdrop_blurs.is_some() {
            self.set_depth_prepass(false);
        }
        let result = self.render_passes(
            scene,
            target_view,
            size,
            clear_color,
            backdrop_blurs.as_ref(),
            queries,
        );
        if depth_prepass && backdrop_blurs.is_some() {
            self.set_depth_prepass(true);
        }
        self.backdrop_blurs = backdrop_blurs;
        result
    }

    fn set_depth_prepass(&mut self, depth_prepass: bool) {
        self.depth_prepass = depth_prepass;
        let alpha_mode = self.resources.pipelines.key.alpha_mode;
        self.switch_pipelines(self.target_format, alpha_mode);
    }

    fn render_passes(
        &mut self,
        scene: &Scene,
        target_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        clear_color: wgpu::Color,
        backdrop_blurs: Option<&BackdropBlurs>,
        queries: Option<&mut (dyn FrameQueries + 'static)>,
    ) -> Result<()> {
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
        let resources = &mut self.resources;
        if !uniform_written(&resources.written_gamma, &gamma_params) {
            resources.queue.write_buffer(
                &resources.globals_buffer,
                self.gamma_offset,
                bytemuck::bytes_of(&gamma_params),
            );
            resources.written_gamma = Some(gamma_params);
        }

        self.record_frame(
            scene,
            target_view,
            size,
            clear_color,
            backdrop_blurs,
            queries,
        )
        .inspect_err(|_| {
            // Queue writes are staged before encoding; flush them even if the frame fails.
            self.resources.queue.submit(std::iter::empty());
        })
    }

    fn record_frame(
        &mut self,
        scene: &Scene,
        frame_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        clear_color: wgpu::Color,
        backdrop_blurs: Option<&BackdropBlurs>,
        mut queries: Option<&mut (dyn FrameQueries + 'static)>,
    ) -> Result<()> {
        let mut instance_offset = 0;
        self.frame_instances = FrameInstances::default();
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
        self.instance_bytes
            .record(self.frame_instances.needed as usize);
        let depth_scale = quad_depth_scale(scene.quads.len());
        let globals = GlobalParams {
            viewport_size: [size.width.0 as f32, size.height.0 as f32],
            path_paint_base: instance_bindings.path_tiles.paint_base,
            path_curve_base: instance_bindings.path_tiles.curve_base,
            depth_scale,
            quad_count: scene.quads.len() as u32,
            premultiplied_alpha: (self.resources().pipelines.key.alpha_mode
                == wgpu::CompositeAlphaMode::PreMultiplied) as u32,
            opaque_pass: self.depth_prepass() as u32,
        };
        let resources = self.resources_mut();
        if !uniform_written(&resources.written_globals, &globals) {
            resources.queue.write_buffer(
                &resources.globals_buffer,
                0,
                bytemuck::bytes_of(&globals),
            );
            resources.written_globals = Some(globals);
        }
        self.prepare_texture_bind_groups(scene);
        let depth_view = if self.depth_prepass() {
            self.ensure_depth_texture(size);
            Some(
                &self
                    .depth_texture
                    .as_ref()
                    .context("depth texture missing")?
                    .view,
            )
        } else {
            None
        };
        // Quads are written first, so their instance indices are their
        // indices in `scene.quads` on both transports, which the quad depths
        // rely on.
        debug_assert_eq!(instance_bindings.quads.first_instance, 0);

        let mut encoder =
            self.resources()
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("main_encoder"),
                });
        self.atlas.before_frame(&mut encoder);

        {
            // A pass can't read what it draws into, so blurs need the frame in a texture first.
            let main_view = backdrop_blurs.map_or(frame_view, BackdropBlurs::frame_view);
            let mut pass = begin_pass(
                &mut encoder,
                "main_pass",
                main_view,
                wgpu::LoadOp::Clear(clear_color),
                depth_view,
                &mut queries,
            );
            pass.set_bind_group(0, &self.resources().globals_bind_group, &[]);
            let mut bound = BoundPassState::default();

            if let Some(opaque_quads) = &self.resources().pipelines.opaque_quads {
                self.draw_instances(
                    &instance_bindings.quads,
                    opaque_quads,
                    instance_range(0..scene.quads.len()),
                    &mut pass,
                    &mut bound,
                );
            }

            let viewport_width = size.width.0 as f32;
            let viewport_height = size.height.0 as f32;
            let mut quad_cursor: u32 = 0;
            let mut path_tile_cursor = 0;
            for batch in scene.batches() {
                // Quad shaders assign each quad its own depth.
                // In every other batch type, the depth is fixed to the position of the quad cursor.
                if self.depth_prepass() {
                    let (minimum_depth, maximum_depth) =
                        if matches!(&batch, PrimitiveBatch::Quads(_)) {
                            (0.0, 1.0)
                        } else {
                            let depth = quad_depth(quad_cursor, depth_scale);
                            (depth, depth)
                        };
                    pass.set_viewport(
                        0.0,
                        0.0,
                        viewport_width,
                        viewport_height,
                        minimum_depth,
                        maximum_depth,
                    );
                }

                match batch {
                    PrimitiveBatch::Quads(range) => {
                        quad_cursor += range.len() as u32;
                        self.draw_instances(
                            &instance_bindings.quads,
                            &self.resources().pipelines.quads,
                            instance_range(range),
                            &mut pass,
                            &mut bound,
                        )
                    }
                    PrimitiveBatch::Shadows(range) => self.draw_instances(
                        &instance_bindings.shadows,
                        &self.resources().pipelines.shadows,
                        instance_range(range),
                        &mut pass,
                        &mut bound,
                    ),
                    PrimitiveBatch::Paths(range) => {
                        let tiles_start = path_tile_cursor;
                        path_tile_cursor += scene.paths[range]
                            .iter()
                            .map(PaintedPath::tile_count)
                            .sum::<usize>();
                        if let Some(tiles) = &instance_bindings.path_tiles.tiles {
                            self.draw_instances(
                                tiles,
                                &self.resources().pipelines.path_tiles,
                                instance_range(tiles_start..path_tile_cursor),
                                &mut pass,
                                &mut bound,
                            )
                        }
                    }
                    PrimitiveBatch::Underlines(range) => self.draw_instances(
                        &instance_bindings.underlines,
                        &self.resources().pipelines.underlines,
                        instance_range(range),
                        &mut pass,
                        &mut bound,
                    ),
                    PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                        let pipelines = &self.resources().pipelines;
                        let (instances, is_compact) = self.compact_sprites.instances(range);
                        let (binding, pipeline) = match (
                            &instance_bindings.compact_sprites,
                            &pipelines.compact_mono_sprites,
                        ) {
                            (Some(binding), Some(pipeline)) if is_compact => (binding, pipeline),
                            _ => (
                                &instance_bindings.monochrome_sprites,
                                &pipelines.mono_sprites,
                            ),
                        };
                        self.draw_sprites(
                            binding, texture_id, pipeline, instances, &mut pass, &mut bound,
                        )?;
                    }
                    PrimitiveBatch::SubpixelSprites { texture_id, range } => {
                        let resources = self.resources();
                        self.draw_sprites(
                            &instance_bindings.subpixel_sprites,
                            texture_id,
                            resources
                                .pipelines
                                .subpixel_sprites
                                .get()
                                .unwrap_or(&resources.pipelines.mono_sprites),
                            instance_range(range),
                            &mut pass,
                            &mut bound,
                        )?;
                    }
                    PrimitiveBatch::PolychromeSprites { texture_id, range } => {
                        self.draw_sprites(
                            &instance_bindings.polychrome_sprites,
                            texture_id,
                            &self.resources().pipelines.poly_sprites,
                            instance_range(range),
                            &mut pass,
                            &mut bound,
                        )?;
                    }
                    // Surfaces are macOS-only for video playback and are not
                    // implemented by the WGPU renderer.
                    PrimitiveBatch::Surfaces(_surfaces) => {}
                    // Native views are only composited by the Metal renderer.
                    PrimitiveBatch::NativeViews(_) => {}
                    PrimitiveBatch::BackdropBlurs(range) => {
                        let Some(blurs) = backdrop_blurs else {
                            continue;
                        };
                        for index in range.filter(|index| blurs.shows(*index)) {
                            if let Some(queries) = queries.as_deref_mut() {
                                queries.pass_ending(&mut pass);
                            }
                            drop(pass);
                            blurs.filter(index, &mut encoder, &mut queries);
                            pass = begin_pass(
                                &mut encoder,
                                "main_pass_after_backdrop_blur",
                                main_view,
                                wgpu::LoadOp::Load,
                                None,
                                &mut queries,
                            );
                            blurs.composite(index, &mut pass);
                            pass.set_bind_group(0, &self.resources().globals_bind_group, &[]);
                            bound = BoundPassState::default();
                        }
                    }
                }
            }
            if let Some(queries) = queries.as_deref_mut() {
                queries.pass_ending(&mut pass);
            }
        }
        if let Some(blurs) = backdrop_blurs {
            blurs.copy_frame(&mut encoder, frame_view, &mut queries);
        }

        self.resources()
            .queue
            .submit(std::iter::once(encoder.finish()));
        Ok(())
    }

    fn ensure_depth_texture(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;
        if let Some(depth_texture) = &self.depth_texture
            && depth_texture.texture.width() == width
            && depth_texture.texture.height() == height
        {
            return;
        }
        let usage = if self.transient_attachments {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TRANSIENT_ATTACHMENT
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };
        let texture = self
            .resources()
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("depth_texture"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.depth_texture = Some(DepthTexture { texture, view });
    }

    fn write_instances(
        &mut self,
        scene: &Scene,
        instance_offset: &mut u64,
    ) -> Result<InstanceBindings> {
        let bindings = self.write_instance_arrays(scene, instance_offset);
        self.flush_instance_staging();
        bindings
    }

    /// Uploads the staged storage-buffer bytes to the current instance buffer in one write.
    fn flush_instance_staging(&mut self) {
        if self.instance_staging.is_empty() {
            return;
        }
        if let InstanceData::Storage(buffer) = &self.resources.instance_data {
            let padded = self
                .instance_staging
                .len()
                .next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT as usize);
            self.instance_staging.resize(padded, 0);
            self.resources
                .queue
                .write_buffer(buffer, 0, &self.instance_staging);
        }
        self.instance_staging.clear();
    }

    fn write_instance_arrays(
        &mut self,
        scene: &Scene,
        instance_offset: &mut u64,
    ) -> Result<InstanceBindings> {
        let quads = self.write_instance_binding(instance_offset, &scene.quads)?;
        let shadows = self.write_instance_binding(instance_offset, &scene.shadows)?;
        let path_tiles = self.write_path_tiles(scene, instance_offset)?;
        let underlines = self.write_instance_binding(instance_offset, &scene.underlines)?;
        self.write_monochrome_sprites(scene, instance_offset)?;
        Ok(InstanceBindings {
            quads,
            shadows,
            path_tiles,
            underlines,
            monochrome_sprites: InstanceBinding {
                bind_group: self.resources.instance_bind_group.clone(),
                first_instance: 0,
            },
            compact_sprites: self
                .resources
                .compact_sprite_bind_group
                .clone()
                .map(|bind_group| InstanceBinding {
                    bind_group,
                    first_instance: 0,
                }),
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
                layout: &resources.shared_pipelines.layouts.texture,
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
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
        bound: &mut BoundPassState,
    ) {
        if range.is_empty() {
            return;
        }
        bound.set_pipeline(pipeline, pass);
        bound.set_instances(&instances.bind_group, pass);
        pass.draw(
            0..4,
            instances.first_instance + range.start..instances.first_instance + range.end,
        );
    }

    fn draw_sprites(
        &self,
        sprite_instances: &InstanceBinding,
        texture_id: AtlasTextureId,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
        bound: &mut BoundPassState,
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
        bound.set_pipeline(pipeline, pass);
        bound.set_instances(&sprite_instances.bind_group, pass);
        if bound.texture != Some(texture_id) {
            pass.set_bind_group(2, &texture.bind_group, &[]);
            bound.texture = Some(texture_id);
        }
        pass.draw(
            0..4,
            sprite_instances.first_instance + range.start
                ..sprite_instances.first_instance + range.end,
        );
        Ok(())
    }

    /// Returns `(alignment, size)` for `byte_len` bytes of `stride`-sized records (whole-instance or offset-bound alignment).
    fn instance_allocation_layout(
        &self,
        stride: u64,
        byte_len: u64,
        offset_bound: bool,
    ) -> (u64, u64) {
        // wgpu rejects zero-sized bindings, so empty primitive arrays still
        // reserve the 16-byte minimum.
        let size = byte_len.max(16);
        if self.uses_texture_instance_data {
            // The texture transport has no binding offset: the shader indexes
            // the instance texture absolutely, so each allocation must start on
            // a whole instance (a stride multiple) and a whole texel, and must
            // end on a texel boundary so the zero padding of its final partial
            // texel cannot overlap the next allocation.
            (
                least_common_multiple(self.instance_data_alignment, stride),
                size.next_multiple_of(INSTANCE_TEXTURE_TEXEL_SIZE),
            )
        } else if offset_bound {
            (self.instance_data_alignment.max(1), size)
        } else {
            (stride, size)
        }
    }

    /// The most space path data bound at its own offset can take up, including alignment padding.
    fn instance_allocation_bound<T>(&self, instances: &[T]) -> u64 {
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        let (alignment, allocation_size) =
            self.instance_allocation_layout(stride, std::mem::size_of_val(instances) as u64, true);
        alignment + allocation_size
    }

    /// Grows the instance data up front if `size` more bytes won't fit, so the
    /// allocations that follow land in the same buffer or texture.
    fn reserve_instance_data(&mut self, instance_offset: &mut u64, size: u64) -> Result<()> {
        self.frame_instances.reserve(size);
        if *instance_offset + size > self.instance_data_capacity {
            self.grow_instance_data(size)?;
            *instance_offset = 0;
        }
        Ok(())
    }

    fn write_instance_data<T>(
        &mut self,
        instance_offset: &mut u64,
        instances: &[T],
        offset_bound: bool,
    ) -> Result<InstanceAllocation> {
        let data = unsafe { instance_bytes(instances) };
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        self.write_instance_bytes(instance_offset, data, stride, offset_bound)
    }

    /// The untyped body of `write_instance_data`, kept out of its per-type copies.
    fn write_instance_bytes(
        &mut self,
        instance_offset: &mut u64,
        data: &[u8],
        stride: u64,
        offset_bound: bool,
    ) -> Result<InstanceAllocation> {
        // Nothing reads an empty array through the shared binding, so it takes no space.
        if data.is_empty() && !offset_bound {
            return Ok(InstanceAllocation {
                offset: *instance_offset,
                size: 0,
                first_instance: 0,
            });
        }
        let (alignment, allocation_size) =
            self.instance_allocation_layout(stride, data.len() as u64, offset_bound);
        self.frame_instances.allocate(alignment, allocation_size);
        let mut offset = (*instance_offset).next_multiple_of(alignment);
        if offset + allocation_size > self.instance_data_capacity {
            self.grow_instance_data(allocation_size)?;
            offset = 0;
        }
        *instance_offset = offset + allocation_size;

        let first_instance = if self.uses_texture_instance_data || !offset_bound {
            u32::try_from(offset / stride).context("instance index exceeds u32 range")?
        } else {
            0
        };

        if !data.is_empty() {
            match &self.resources.instance_data {
                InstanceData::Storage(_) => {
                    // Allocations only move forward, so the gap before this one is alignment padding.
                    debug_assert!(self.instance_staging.len() <= offset as usize);
                    self.instance_staging.resize(offset as usize, 0);
                    self.instance_staging.extend_from_slice(data);
                }
                InstanceData::Texture { .. } => {
                    Self::write_instance_texture(&self.resources, offset, data)
                }
            }
        }
        Ok(InstanceAllocation {
            offset,
            size: (data.len() as u64).max(16),
            first_instance,
        })
    }

    fn instance_binding_resource(
        &self,
        allocation: &InstanceAllocation,
    ) -> wgpu::BindingResource<'_> {
        match &self.resources().instance_data {
            InstanceData::Storage(buffer) => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: allocation.offset,
                size: NonZeroU64::new(allocation.size),
            }),
            InstanceData::Texture { view, .. } => wgpu::BindingResource::TextureView(view),
        }
    }

    fn write_instance_binding<T>(
        &mut self,
        instance_offset: &mut u64,
        instances: &[T],
    ) -> Result<InstanceBinding> {
        let allocation = self.write_instance_data(instance_offset, instances, false)?;
        Ok(InstanceBinding {
            bind_group: self.resources.instance_bind_group.clone(),
            first_instance: allocation.first_instance,
        })
    }

    /// Writes each run of sprites either compact or as it is, and tells the run where it starts.
    fn write_monochrome_sprites(&mut self, scene: &Scene, instance_offset: &mut u64) -> Result<()> {
        let mut compact = std::mem::take(&mut self.compact_sprites);
        compact.pack(scene);
        let written = self.write_sprite_runs(scene, &mut compact, instance_offset);
        self.compact_sprites = compact;
        written
    }

    fn write_sprite_runs(
        &mut self,
        scene: &Scene,
        compact: &mut CompactSprites,
        instance_offset: &mut u64,
    ) -> Result<()> {
        // Sprites and styles are bound together, so they must not be split by a grow partway
        // through. Each array starts on a multiple of its stride.
        let padding = size_of::<SpriteStyle>()
            + size_of::<CompactMonoSprite>()
            + size_of::<MonochromeSprite>();
        let size = compact.byte_len();
        if size > 0 {
            self.reserve_instance_data(instance_offset, (size + padding) as u64)?;
        }

        let styles = self.write_instance_data(instance_offset, &compact.styles, false)?;
        for sprite in &mut compact.sprites {
            sprite.style += styles.first_instance;
        }
        let sprites = self.write_instance_data(instance_offset, &compact.sprites, false)?;
        for run in &mut compact.runs {
            run.first_instance = match run.first_compact {
                Some(first) => sprites.first_instance + first,
                None => {
                    let instances = &scene.monochrome_sprites[run.sprites.clone()];
                    self.write_instance_data(instance_offset, instances, false)?
                        .first_instance
                }
            };
        }
        Ok(())
    }

    fn write_path_tiles(
        &mut self,
        scene: &Scene,
        instance_offset: &mut u64,
    ) -> Result<PathTileBinding> {
        if scene.paths.is_empty() {
            self.path_paints.clear();
            self.path_curves.clear();
            self.path_tiles.clear();
            return Ok(PathTileBinding {
                tiles: None,
                paint_base: 0,
                curve_base: 0,
            });
        }
        let mut paint_data = std::mem::take(&mut self.path_paints);
        let mut curve_data = std::mem::take(&mut self.path_curves);
        let mut tile_data = std::mem::take(&mut self.path_tiles);
        paint_data.clear();
        curve_data.clear();
        tile_data.clear();
        for path in &scene.paths {
            path.append_to(&mut paint_data, &mut curve_data, &mut tile_data);
        }
        let binding = self.write_path_data(instance_offset, &paint_data, &curve_data, &tile_data);
        self.path_paints = paint_data;
        self.path_curves = curve_data;
        self.path_tiles = tile_data;
        binding
    }

    fn write_path_data(
        &mut self,
        instance_offset: &mut u64,
        paint_data: &[PathPaint],
        curve_data: &[PathCurve],
        tile_data: &[PathTile],
    ) -> Result<PathTileBinding> {
        // All three arrays are bound together, so they must not be split by a
        // grow partway through.
        let reserved = self.instance_allocation_bound(paint_data)
            + self.instance_allocation_bound(curve_data)
            + self.instance_allocation_bound(tile_data);
        self.reserve_instance_data(instance_offset, reserved)?;

        let paints = self.write_instance_data(instance_offset, paint_data, true)?;
        let curves = self.write_instance_data(instance_offset, curve_data, true)?;
        let tiles = self.write_instance_data(instance_offset, tile_data, true)?;

        let resources = self.resources();
        let bind_group = if self.uses_texture_instance_data {
            resources
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("path_tiles_bind_group"),
                    layout: &resources.shared_pipelines.layouts.path_tiles,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.instance_binding_resource(&tiles),
                    }],
                })
        } else {
            resources
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("path_tiles_bind_group"),
                    layout: &resources.shared_pipelines.layouts.path_tiles,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: self.instance_binding_resource(&tiles),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: self.instance_binding_resource(&curves),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: self.instance_binding_resource(&paints),
                        },
                    ],
                })
        };
        Ok(PathTileBinding {
            tiles: Some(InstanceBinding {
                bind_group,
                first_instance: tiles.first_instance,
            }),
            paint_base: paints.first_instance,
            curve_base: curves.first_instance,
        })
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
        // Earlier bind groups keep the previous storage alive, so flush staged bytes before swapping to the grown one.
        self.flush_instance_staging();
        self.replace_instance_data(capacity);
        Ok(())
    }

    /// Gives back memory that recent frames didn't need. A frame grows the instance data again if
    /// it has to, so what is drawn stays the same.
    fn trim_memory(&mut self, level: TrimLevel) {
        self.release_backdrop_blurs();
        let needed = self.instance_bytes.target(level);
        trim_buffer(&mut self.instance_staging, needed);
        for used in [
            &mut self.path_paints as &mut dyn gpui::TrimBuffer,
            &mut self.path_curves,
            &mut self.path_tiles,
        ] {
            let last_frame = used.len();
            trim_buffer(used, last_frame);
        }
        self.compact_sprites.trim();

        let capacity = (needed as u64)
            .next_power_of_two()
            .max(INITIAL_INSTANCE_BUFFER_SIZE)
            .min(self.max_instance_data_size);
        if capacity < self.instance_data_capacity {
            log::debug!(
                "instance data shrunk from {} to {capacity}",
                self.instance_data_capacity
            );
            self.replace_instance_data(capacity);
            // The old one is freed when the device is next polled, and an idle window never does.
            #[cfg(not(target_family = "wasm"))]
            self.atlas.schedule_reclaim_poll();
        }
    }

    /// Replaces the instance data with an empty one. Frames already submitted keep theirs.
    fn replace_instance_data(&mut self, capacity: u64) {
        let uses_texture_instance_data = self.uses_texture_instance_data;
        let resources = self.resources_mut();
        if uses_texture_instance_data {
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
        let resources = &mut self.resources;
        resources.instance_bind_group = create_instance_bind_group(
            &resources.device,
            &resources.shared_pipelines.layouts.instances,
            &resources.instance_data,
        );
        resources.compact_sprite_bind_group = create_compact_sprite_bind_group(
            &resources.device,
            &resources.shared_pipelines.layouts,
            &resources.instance_data,
        );
    }
}

impl WgpuRenderer {
    /// Gives back memory that recent frames didn't need. The next frame looks the same.
    pub fn trim_memory(&mut self, level: TrimLevel) {
        // A lost device can't replace its buffers, and recovery starts with new ones.
        if !self.device_lost()
            && let Some(core) = self.core_mut()
        {
            core.trim_memory(level);
        }
        self.damage.trim();
    }

    /// Mark the surface as unconfigured so rendering is skipped until a new
    /// surface is provided via [`replace_surface`](Self::replace_surface).
    ///
    /// This does **not** drop the renderer — the device, queue, atlas, and
    /// pipelines stay alive.  Use this when the native window is destroyed
    /// (e.g. Android `TerminateWindow`) but you intend to re-create the
    /// surface later without losing cached atlas textures.
    pub fn unconfigure_surface(&mut self) {
        self.surface_configured = false;
        self.state = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready { core, surface } => {
                drop(surface);
                RendererState::Unconfigured { core }
            }
            state @ (RendererState::Unconfigured { .. } | RendererState::Released) => state,
        };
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
        let alpha_mode_changed = alpha_mode != self.surface_config.alpha_mode;

        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface_config.alpha_mode = alpha_mode;
        if let Some(mode) = config.preferred_present_mode {
            self.surface_config.present_mode = mode;
        }
        self.surface_config.desired_maximum_frame_latency = config.desired_maximum_frame_latency;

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
        if alpha_mode_changed {
            core.switch_pipelines(configured_view_format(&self.surface_config), alpha_mode);
        }
        surface.configure(&core.resources.device, &self.surface_config);
        self.damage.invalidate();
        self.surface_configured = true;
        self.suboptimal.swapchain_replaced();
        self.state = RendererState::Ready { surface, core };

        Ok(())
    }

    pub fn destroy(&mut self) {
        // Release surface-bound GPU resources eagerly so the underlying native
        // window can be destroyed before the renderer itself is dropped.
        self.state = RendererState::Released;
    }

    /// Returns true if this window needs [`Self::recover`]: the GPU device was lost, or it can not
    /// configure the window's surface.
    pub fn device_lost(&self) -> bool {
        self.select_gpu || self.device_errors.device_lost()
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
        let device = Arc::clone(&core.resources.device);
        let queue = Arc::clone(&core.resources.queue);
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
    ///
    /// A window whose surface the current GPU refuses selects a GPU as the first window did, down to
    /// software renderers. It panics once that has failed too often, as it could never show anything.
    #[cfg(not(target_family = "wasm"))]
    pub fn recover<W>(&mut self, window: &W) -> anyhow::Result<()>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let gpu_context = self.context.as_ref().expect("recover requires gpu_context");

        // Check if another window already recovered the context
        let needs_new_context = self.select_gpu
            || gpu_context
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

        let config = WgpuSurfaceConfig {
            size: gpui::Size {
                width: gpui::DevicePixels(self.surface_config.width as i32),
                height: gpui::DevicePixels(self.surface_config.height as i32),
            },
            transparent: self.surface_config.alpha_mode != wgpu::CompositeAlphaMode::Opaque,
            preferred_present_mode: Some(self.surface_config.present_mode),
            desired_maximum_frame_latency: self.surface_config.desired_maximum_frame_latency,
        };

        let (surface, surface_configured) = if self.select_gpu {
            self.state = RendererState::Released;
            self.gpu_fence = None;
            *gpu_context.borrow_mut() = None;
            match Self::new_context_vulkan_first(
                window,
                raw_display_handle,
                window_handle.as_raw(),
                &config,
                self.compositor_gpu,
            ) {
                Ok((new_context, surface, configured_now, _)) => {
                    *gpu_context.borrow_mut() = Some(new_context);
                    (surface, configured_now)
                }
                Err(error) => {
                    if self.configure_refusals.refused() == AfterRefusal::GiveUp {
                        panic!("No GPU can draw this window. Last error: {error:#}");
                    }
                    return Err(error);
                }
            }
        } else if needs_new_context {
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
            let new_context = WgpuContext::new_rejecting_software(
                instance,
                &surface,
                &config,
                self.compositor_gpu,
            )?;
            *gpu_context.borrow_mut() = Some(new_context);
            (surface, true)
        } else {
            let ctx_ref = gpu_context.borrow();
            let instance = &ctx_ref.as_ref().unwrap().instance;
            let surface = create_surface(instance, raw_display_handle, window_handle.as_raw())?;
            (surface, false)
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
            surface_configured,
            None,
            self.compositor_gpu,
            self.atlas.clone(),
        )?;
        self.set_subpixel_layout(is_bgr);
        self.gpu_completions = gpu_completions;

        log::info!("GPU recovery complete");
        Ok(())
    }
}

#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
struct OffscreenRenderTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
impl OffscreenRenderTarget {
    fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.texture.width() as i32),
            height: DevicePixels(self.texture.height() as i32),
        }
    }
}

#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
impl WgpuRendererCore {
    /// Creates a texture that this renderer's pipelines can draw into and
    /// [`Self::read_render_target`] can read.
    fn create_render_target(&self, size: Size<DevicePixels>) -> OffscreenRenderTarget {
        let texture = self
            .resources
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("offscreen_render_target"),
                size: wgpu::Extent3d {
                    width: size.width.0 as u32,
                    height: size.height.0 as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.target_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        OffscreenRenderTarget { texture, view }
    }

    /// Copies `target` back to the CPU, blocking until the GPU has drawn it. Dimensions come
    /// from the texture itself, so the copy can never disagree with what was rendered.
    fn read_render_target(
        &self,
        target: &OffscreenRenderTarget,
        premultiplied: bool,
    ) -> anyhow::Result<gpui::BgraImage> {
        let swap_red_and_blue = match target.texture.format() {
            wgpu::TextureFormat::Bgra8Unorm => false,
            wgpu::TextureFormat::Rgba8Unorm => true,
            format => anyhow::bail!("reading back {format:?} render targets is not supported"),
        };
        let device = &self.resources.device;
        let width = target.texture.width();
        let height = target.texture.height();
        let bytes_per_row = width
            .checked_mul(4)
            .context("render target row size overflowed")?;
        let padded_bytes_per_row = bytes_per_row
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .context("padded render target row size overflowed")?;
        let buffer_size = u64::from(padded_bytes_per_row)
            .checked_mul(u64::from(height))
            .context("readback buffer size overflowed")?;
        anyhow::ensure!(
            buffer_size <= device.limits().max_buffer_size,
            "readback buffer size {buffer_size} exceeds maximum buffer size {}",
            device.limits().max_buffer_size
        );
        let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback_buffer"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("readback_encoder"),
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
            .resources
            .queue
            .submit(std::iter::once(encoder.finish()))
            .context("readback submission did not start")?;
        let (sender, receiver) = std::sync::mpsc::channel();
        readback_buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                if sender.send(result).is_err() {
                    log::error!("Readback receiver was dropped before mapping completed");
                }
            });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .context("waiting for offscreen rendering")?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .context("receiving the readback mapping result")?
            .context("mapping the readback buffer")?;

        let mapped_data = readback_buffer.slice(..).get_mapped_range()?;
        let pixel_capacity = usize::try_from(u64::from(bytes_per_row) * u64::from(height))
            .context("image size exceeds addressable memory")?;
        let mut bytes = Vec::with_capacity(pixel_capacity);
        for row in mapped_data
            .chunks_exact(padded_bytes_per_row as usize)
            .take(height as usize)
        {
            bytes.extend_from_slice(&row[..bytes_per_row as usize]);
        }
        drop(mapped_data);
        readback_buffer.unmap();

        if swap_red_and_blue {
            for pixel in bytes.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
        if premultiplied {
            gpui::BgraImage::from_premultiplied_bgra(width, height, bytes)
        } else {
            gpui::BgraImage::from_bgra(width, height, bytes)
        }
    }
}

#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
pub struct WgpuHeadlessRenderer {
    context: WgpuContext,
    core: WgpuRendererCore,
    render_target: Option<OffscreenRenderTarget>,
    observed_error_generation: u64,
    /// `None` when the device supports neither timestamp nor pipeline statistics queries.
    #[cfg(feature = "bench-support")]
    gpu_frame_profiler: Option<GpuFrameProfiler>,
}

/// Measures frames submitted by `render_scene` with GPU queries: a start and end
/// timestamp and the vertex and fragment shader invocations of each render pass,
/// summed per frame.
///
/// Query sets are added as frames are submitted, so rendering never waits on the
/// GPU; all pending queries are resolved and read back when stats are taken.
#[cfg(all(not(target_family = "wasm"), feature = "bench-support"))]
struct GpuFrameProfiler {
    device: wgpu::Device,
    nanoseconds_per_tick: f64,
    /// `None` when the device doesn't support timestamp queries.
    timestamps: Option<QueryPool>,
    /// `None` when the device doesn't support pipeline statistics queries.
    pass_statistics: Option<QueryPool>,
    /// How many render passes each pending frame recorded.
    passes_per_frame: Vec<u32>,
}

#[cfg(all(not(target_family = "wasm"), feature = "bench-support"))]
impl GpuFrameProfiler {
    /// Results are written in flag declaration order: vertex, then fragment.
    const PASS_STATISTICS: wgpu::PipelineStatisticsTypes =
        wgpu::PipelineStatisticsTypes::VERTEX_SHADER_INVOCATIONS
            .union(wgpu::PipelineStatisticsTypes::FRAGMENT_SHADER_INVOCATIONS);

    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        let features = device.features();
        let nanoseconds_per_tick = f64::from(queue.get_timestamp_period());
        let timestamps = (features.contains(wgpu::Features::TIMESTAMP_QUERY)
            && nanoseconds_per_tick > 0.0
            && nanoseconds_per_tick.is_finite())
        .then(|| QueryPool::new(wgpu::QueryType::Timestamp));
        let pass_statistics = features
            .contains(wgpu::Features::PIPELINE_STATISTICS_QUERY)
            .then(|| QueryPool::new(wgpu::QueryType::PipelineStatistics(Self::PASS_STATISTICS)));
        if timestamps.is_none() && pass_statistics.is_none() {
            return None;
        }
        Some(Self {
            device: device.clone(),
            nanoseconds_per_tick,
            timestamps,
            pass_statistics,
            passes_per_frame: Vec::new(),
        })
    }

    fn take_stats(&mut self, queue: &wgpu::Queue) -> anyhow::Result<gpui::GpuStats> {
        let mut stats = gpui::GpuStats::default();
        let passes_per_frame = std::mem::take(&mut self.passes_per_frame);
        if let Some(timestamps) = &mut self.timestamps {
            let values = timestamps.read(&self.device, queue)?;
            let mut passes = values.chunks_exact(2);
            for pass_count in &passes_per_frame {
                let ticks: u64 = passes
                    .by_ref()
                    .take(*pass_count as usize)
                    .map(|pass| pass[1].saturating_sub(pass[0]))
                    .sum();
                stats.frame_times.push(std::time::Duration::from_nanos(
                    (ticks as f64 * self.nanoseconds_per_tick) as u64,
                ));
            }
        }
        if let Some(pass_statistics) = &mut self.pass_statistics {
            let values = pass_statistics.read(&self.device, queue)?;
            let mut passes = values.chunks_exact(2);
            for pass_count in &passes_per_frame {
                let (vertex, fragment) = passes
                    .by_ref()
                    .take(*pass_count as usize)
                    .fold((0, 0), |(vertex, fragment), pass| {
                        (vertex + pass[0], fragment + pass[1])
                    });
                stats.vertex_shader_invocations.push(vertex);
                stats.fragment_shader_invocations.push(fragment);
            }
        }
        Ok(stats)
    }
}

#[cfg(all(not(target_family = "wasm"), feature = "bench-support"))]
impl FrameQueries for GpuFrameProfiler {
    fn timestamp_writes(&mut self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if let Some(passes) = self.passes_per_frame.last_mut() {
            *passes += 1;
        }
        let timestamps = self.timestamps.as_mut()?;
        let (query_set, start_index) = timestamps.reserve(&self.device, 2);
        Some(wgpu::RenderPassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(start_index),
            end_of_pass_write_index: Some(start_index + 1),
        })
    }

    fn pass_began(&mut self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(pass_statistics) = &mut self.pass_statistics {
            let (query_set, query_index) = pass_statistics.reserve(&self.device, 1);
            pass.begin_pipeline_statistics_query(query_set, query_index);
        }
    }

    fn pass_ending(&mut self, pass: &mut wgpu::RenderPass<'_>) {
        if self.pass_statistics.is_some() {
            pass.end_pipeline_statistics_query();
        }
    }
}

/// Query sets of one type, filled in order and read back all at once.
#[cfg(all(not(target_family = "wasm"), feature = "bench-support"))]
struct QueryPool {
    ty: wgpu::QueryType,
    sets: Vec<wgpu::QuerySet>,
    reserved: u32,
}

#[cfg(all(not(target_family = "wasm"), feature = "bench-support"))]
impl QueryPool {
    const QUERIES_PER_SET: u32 = wgpu::QUERY_SET_MAX_QUERIES;

    fn new(ty: wgpu::QueryType) -> Self {
        Self {
            ty,
            sets: Vec::new(),
            reserved: 0,
        }
    }

    /// Reserves `count` consecutive queries in one query set, returning the set and
    /// the first query's index. `count` must divide `QUERIES_PER_SET`.
    fn reserve(&mut self, device: &wgpu::Device, count: u32) -> (&wgpu::QuerySet, u32) {
        debug_assert_eq!(Self::QUERIES_PER_SET % count, 0);
        let set_index = (self.reserved / Self::QUERIES_PER_SET) as usize;
        if set_index == self.sets.len() {
            self.sets
                .push(device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("gpu_frame_profiler_queries"),
                    ty: self.ty,
                    count: Self::QUERIES_PER_SET,
                }));
        }
        let query_index = self.reserved % Self::QUERIES_PER_SET;
        self.reserved += count;
        (&self.sets[set_index], query_index)
    }

    /// Waits for every query reserved since the last call and returns their
    /// values in reservation order.
    fn read(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> anyhow::Result<Vec<u64>> {
        let reserved = std::mem::take(&mut self.reserved);
        if reserved == 0 {
            return Ok(Vec::new());
        }
        let values_per_query = match self.ty {
            wgpu::QueryType::PipelineStatistics(types) => types.bits().count_ones(),
            _ => 1,
        };
        let bytes_per_query = u64::from(values_per_query) * std::mem::size_of::<u64>() as u64;
        let size = u64::from(reserved) * bytes_per_query;
        let resolve_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_frame_profiler_resolve"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_frame_profiler_readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_frame_profiler_encoder"),
        });
        let mut remaining = reserved;
        for (index, query_set) in self.sets.iter().enumerate() {
            if remaining == 0 {
                break;
            }
            let queries = remaining.min(Self::QUERIES_PER_SET);
            let offset = index as u64 * u64::from(Self::QUERIES_PER_SET) * bytes_per_query;
            encoder.resolve_query_set(query_set, 0..queries, &resolve_buffer, offset);
            remaining -= queries;
        }
        encoder.copy_buffer_to_buffer(&resolve_buffer, 0, &readback_buffer, 0, size);
        let submission = queue
            .submit(std::iter::once(encoder.finish()))
            .context("GPU frame query submission did not start")?;
        let (sender, receiver) = std::sync::mpsc::channel();
        readback_buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).ok();
            });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .context("waiting for GPU frame queries")?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .context("receiving GPU frame queries")?
            .context("mapping GPU frame queries")?;
        let mapped = readback_buffer.slice(..).get_mapped_range()?;
        Ok(bytemuck::cast_slice(&mapped).to_vec())
    }
}

#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
impl WgpuHeadlessRenderer {
    /// Creates a renderer on the backend `GPUI_HEADLESS_BACKEND` names, or on the best adapter if
    /// the variable is unset. Fails for `noop`, which has no renderer; see [`Self::from_env`].
    pub fn new() -> anyhow::Result<Self> {
        Self::with_backend(HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto))
    }

    /// Like [`Self::new`], but returns `None` for `noop`, without loading a graphics driver.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        match HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto) {
            HeadlessBackend::Noop => Ok(None),
            backend => Self::with_backend(backend).map(Some),
        }
    }

    /// Creates a renderer on `backend`, whatever the environment names.
    pub fn with_backend(backend: HeadlessBackend) -> anyhow::Result<Self> {
        let (context, target_format) = WgpuContext::new_headless(backend)?;
        Self::from_context(context, target_format)
    }

    fn from_context(
        context: WgpuContext,
        target_format: wgpu::TextureFormat,
    ) -> anyhow::Result<Self> {
        // The device may be shared with earlier renderers; observe only errors raised from
        // here on, including any while this renderer builds its pipelines.
        let observed_error_generation = context.errors().current_generation();
        #[cfg(feature = "bench-support")]
        let gpu_frame_profiler = GpuFrameProfiler::new(&context.device, &context.queue);
        let atlas = Rc::new(WgpuAtlas::from_context(&context));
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
            #[cfg(feature = "bench-support")]
            gpu_frame_profiler,
        })
    }

    /// The adapter that draws.
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.core.adapter_info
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

        self.render_target = Some(self.core.create_render_target(size));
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

    fn render(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
        time_on_gpu: bool,
    ) -> anyhow::Result<()> {
        self.check_gpu_errors()?;
        self.ensure_render_target(size)?;
        let view = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?
            .view
            .clone();
        #[cfg(feature = "bench-support")]
        let recorded_frame = self.gpu_frame_profiler.is_some() && time_on_gpu;
        #[cfg(feature = "bench-support")]
        let queries = self
            .gpu_frame_profiler
            .as_mut()
            .filter(|_| time_on_gpu)
            .map(|profiler| {
                profiler.passes_per_frame.push(0);
                profiler as &mut (dyn FrameQueries + 'static)
            });
        #[cfg(not(feature = "bench-support"))]
        let queries = {
            _ = time_on_gpu;
            None
        };
        let result = self
            .core
            .render_frame(scene, &view, size, wgpu::Color::BLACK, queries);
        #[cfg(feature = "bench-support")]
        if result.is_err() && recorded_frame {
            if let Some(profiler) = &mut self.gpu_frame_profiler {
                profiler.passes_per_frame.pop();
            }
        }
        result?;
        Ok(())
    }

    #[cfg(test)]
    fn render_rgba(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<image::RgbaImage> {
        gpui::PlatformHeadlessRenderer::render_scene_to_image(self, scene, size).map(test_rgba)
    }

    fn read_image(&mut self) -> anyhow::Result<gpui::BgraImage> {
        let target = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?;
        let image = self.core.read_render_target(target, false);
        // A GPU error explains a failed readback, so report it first.
        self.check_gpu_errors()?;
        image
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
fn test_rgba(image: gpui::BgraImage) -> image::RgbaImage {
    let size = image.size();
    image::RgbaImage::from_raw_bgra(size.width.into(), size.height.into(), image.into_bytes())
        .expect("packed pixel buffer")
}

#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
impl gpui::PlatformHeadlessRenderer for WgpuHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<gpui::BgraImage> {
        self.render(scene, size, false)?;
        self.read_image()
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.render(scene, size, true)
    }

    fn sprite_atlas(&self) -> Rc<dyn gpui::PlatformAtlas> {
        self.core.atlas.clone()
    }

    fn trim_memory(&mut self, level: TrimLevel) {
        self.core.trim_memory(level);
    }

    #[cfg(feature = "bench-support")]
    fn take_gpu_stats(&mut self) -> anyhow::Result<gpui::GpuStats> {
        let Some(profiler) = &mut self.gpu_frame_profiler else {
            return Err(gpui::GpuStatsUnsupported.into());
        };
        let stats = profiler.take_stats(&self.context.queue)?;
        self.check_gpu_errors()?;
        Ok(stats)
    }
}

/// Begins a render pass of a frame that draws into all of `view`.
fn begin_pass<'encoder>(
    encoder: &'encoder mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    depth_view: Option<&wgpu::TextureView>,
    queries: &mut Option<&mut (dyn FrameQueries + 'static)>,
) -> wgpu::RenderPass<'encoder> {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        timestamp_writes: queries
            .as_deref_mut()
            .and_then(|queries| queries.timestamp_writes()),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: depth_view.map(|view| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(0.0),
                store: wgpu::StoreOp::Discard,
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    });
    if let Some(queries) = queries.as_deref_mut() {
        queries.pass_began(&mut pass);
    }
    pass
}

/// GPU queries a benchmark records around each render pass of a frame.
trait FrameQueries {
    /// Called before each render pass begins, for the pass's timestamp writes.
    fn timestamp_writes(&mut self) -> Option<wgpu::RenderPassTimestampWrites<'_>>;

    /// Called right after each of the frame's render passes begins.
    fn pass_began(&mut self, pass: &mut wgpu::RenderPass<'_>);

    /// Called right before each of the frame's render passes ends.
    fn pass_ending(&mut self, pass: &mut wgpu::RenderPass<'_>);
}

/// # Safety
/// `T` must have no padding bytes.
pub(crate) unsafe fn instance_bytes<T>(instances: &[T]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(
            instances.as_ptr() as *const u8,
            std::mem::size_of_val(instances),
        )
    }
}

fn instance_range(range: Range<usize>) -> Range<u32> {
    range.start as u32..range.end as u32
}

#[cfg(not(target_family = "wasm"))]
fn create_surface(
    instance: &wgpu::Instance,
    raw_display_handle: raw_window_handle::RawDisplayHandle,
    raw_window_handle: raw_window_handle::RawWindowHandle,
) -> anyhow::Result<wgpu::Surface<'static>> {
    // SAFETY: The caller keeps the window and its display connection alive until the surface is dropped.
    unsafe {
        instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display_handle),
                raw_window_handle,
            })
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

struct RenderingParameters {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
}

impl RenderingParameters {
    fn new() -> Self {
        use std::env;

        let gamma = env::var("GPUI_FONTS_GAMMA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.8_f32)
            .clamp(1.0, 2.2);
        let gamma_ratios = get_gamma_correction_ratios(gamma);

        let grayscale_enhanced_contrast = env::var("GPUI_FONTS_GRAYSCALE_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0_f32)
            .max(0.0);

        let subpixel_enhanced_contrast = env::var("GPUI_FONTS_SUBPIXEL_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.5_f32)
            .max(0.0);

        Self {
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
        BorderStyle, ColorSpace, ContentMask, Corners, Edges, Hsla, MonochromeSprite, PathCurve,
        PathPaint, PathTile, Point, PolychromeSprite, Quad, Shadow, Size, SubpixelSprite,
        Underline, linear_color_stop, linear_gradient,
    };
    #[cfg(target_os = "linux")]
    use gpui::{DevicePixels, PlatformHeadlessRenderer, Scene};

    #[cfg(target_os = "linux")]
    pub(super) fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(width),
            height: DevicePixels(height),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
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

    /// A renderer that no other test shares pipelines with, though they share the device.
    #[cfg(target_os = "linux")]
    pub(super) fn renderer_with_own_pipelines() -> anyhow::Result<WgpuHeadlessRenderer> {
        let backend = HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto);
        let (context, target_format) = WgpuContext::new_headless(backend)?;
        WgpuHeadlessRenderer::from_context(context.with_own_pipelines(), target_format)
    }

    /// Channels are compared with a small tolerance so the assertions hold across
    /// drivers without pinning exact rasterizer output.
    #[cfg(target_os = "linux")]
    pub(super) fn assert_pixel(image: &image::RgbaImage, x: u32, y: u32, expected: [u8; 4]) {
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
    fn srgb_surface_views_preserve_shader_output_encoding() {
        use wgpu::TextureFormat;
        for (surface, unorm) in [
            (TextureFormat::Bgra8UnormSrgb, TextureFormat::Bgra8Unorm),
            (TextureFormat::Rgba8UnormSrgb, TextureFormat::Rgba8Unorm),
        ] {
            assert_eq!(surface_view_format(surface, true), unorm);
            assert_eq!(surface_view_format(surface, false), surface);
            assert_eq!(surface_view_format(unorm, true), unorm);
        }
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
            build_in_parallel(MAX_PIPELINE_WORKERS, jobs),
            (0..9).map(|index| index * 10).collect::<Vec<_>>()
        );
        assert!(build_in_parallel::<usize>(MAX_PIPELINE_WORKERS, Vec::new()).is_empty());
    }

    #[test]
    fn a_cached_pipeline_set_is_built_on_the_calling_thread() {
        let jobs: Vec<Box<dyn FnOnce() -> std::thread::ThreadId + Send>> = (0..6)
            .map(|_| {
                Box::new(|| std::thread::current().id())
                    as Box<dyn FnOnce() -> std::thread::ThreadId + Send>
            })
            .collect();
        assert_eq!(
            build_in_parallel(1, jobs),
            vec![std::thread::current().id(); 6]
        );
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
    pub(super) const RED: [u8; 4] = [255, 0, 0, 255];
    #[cfg(target_os = "linux")]
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    #[cfg(target_os = "linux")]
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[cfg(target_os = "linux")]
    fn save_visual_capture(image: &image::RgbaImage, name: &str) -> anyhow::Result<()> {
        if let Some(directory) = std::env::var_os("GPUI_VISUAL_TEST_CAPTURE_DIR") {
            image.save(std::path::PathBuf::from(directory).join(name))?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_gradients_mix_in_the_requested_color_space() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 257., 96., gpui::black()));
        for (row, space) in [ColorSpace::Srgb, ColorSpace::Oklab]
            .into_iter()
            .enumerate()
        {
            let mut quad = solid_quad(0., row as f32 * 48., 257., 48., gpui::black());
            quad.background = linear_gradient(
                90.,
                linear_color_stop(gpui::black(), 0.),
                linear_color_stop(gpui::white(), 1.),
            )
            .color_space(space);
            scene.insert_primitive(quad);
        }
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(257, 96))?;
        save_visual_capture(&image, "gradient.png")?;
        assert_pixel(&image, 128, 25, [128, 128, 128, 255]);
        assert_pixel(&image, 128, 73, [99, 99, 99, 255]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_gradients_project_the_box_and_honor_hard_stops() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        for (row, from, to) in [(0., 0., 1.), (40., 0.4, 0.4), (80., 0.4, 0.2)] {
            let mut quad = solid_quad(0., row, 120., 40., gpui::black());
            quad.background = linear_gradient(
                45.,
                linear_color_stop(gpui::red(), from),
                linear_color_stop(gpui::blue(), to),
            );
            scene.insert_primitive(quad);
        }
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(120, 120))?;
        // In this 45-degree gradient progress is (x + 40 - y) / 160 at pixel centers.
        for row in [40, 80] {
            assert_pixel(&image, 57, row + 38, RED);
            assert_pixel(&image, 60, row + 20, BLUE);
        }
        assert_pixel(&image, 19, 9, [175, 0, 80, 255]);
        assert_pixel(&image, 79, 29, [112, 0, 143, 255]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_cardinal_hard_stops_never_split_a_line() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        // Odd sizes put a whole line of pixel centers on the 0.5 stop.
        const LONG: u32 = 257;
        const SHORT: u32 = 9;
        const CENTER: u32 = SHORT / 2;
        let is_close = |actual: [u8; 4], expected: [u8; 4]| {
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 3)
        };
        let mut failures = Vec::new();
        for angle in [0., 90., 180., 270., -90., 450.] {
            let vertical = angle == 0. || angle == 180.;
            let (width, height) = if vertical {
                (LONG, SHORT)
            } else {
                (SHORT, LONG)
            };
            // Whether progress grows with the coordinate across the line.
            let forward = angle == 90. || angle == 180. || angle == 450.;
            for end in [0.5, 0.2] {
                let mut scene = Scene::default();
                let mut quad = solid_quad(0., 0., width as f32, height as f32, gpui::black());
                quad.background = linear_gradient(
                    angle,
                    linear_color_stop(gpui::red(), 0.5),
                    linear_color_stop(gpui::blue(), end),
                );
                scene.insert_primitive(quad);
                scene.finish();
                let image =
                    renderer.render_rgba(&scene, device_size(width as i32, height as i32))?;
                for (line, expected) in [
                    (CENTER - 1, if forward { RED } else { BLUE }),
                    (CENTER, BLUE),
                    (CENTER + 1, if forward { BLUE } else { RED }),
                ] {
                    let wrong = (0..LONG)
                        .filter(|&along| {
                            let (x, y) = if vertical {
                                (along, line)
                            } else {
                                (line, along)
                            };
                            !is_close(image.get_pixel(x, y).0, expected)
                        })
                        .count();
                    if wrong > 0 {
                        failures.push(format!(
                            "{angle} degrees, stops 0.5 and {end}, line {line}: {wrong} of {LONG}"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "wrong pixels: {failures:#?}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_shadows_dither_fractional_alpha_and_preserve_endpoints() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        // The headless target is opaque, so read each shadow's alpha through a white backdrop.
        scene.insert_primitive(solid_quad(0., 0., 24., 8., gpui::white()));
        for (x, opacity) in [(0., 0.), (8., 63.5 / 255.), (16., 1.)] {
            let bounds = solid_quad(x, 0., 8., 8., gpui::black()).bounds;
            scene.insert_primitive(Shadow {
                order: 0,
                blur_radius: 0.0.into(),
                bounds,
                content_mask: ContentMask { bounds },
                corner_radii: Corners::default(),
                color: gpui::black().opacity(opacity),
                shape_bounds: bounds,
                shape_corner_radii: Corners::default(),
                inset: false.into(),
                pad: 0,
            });
        }

        let backdrop = solid_quad(0., 8., 480., 240., gpui::rgb(0x444444).into());
        let mut popover = solid_quad(108., 49., 264., 132., gpui::rgb(0x292929).into());
        popover.corner_radii = Corners::all(12.0.into());
        let shadow_shape = popover.bounds + Point::new(0.0.into(), 12.0.into());
        scene.insert_primitive(backdrop);
        scene.insert_primitive(Shadow {
            order: 0,
            blur_radius: 24.0.into(),
            bounds: shadow_shape.dilate(72.0.into()),
            content_mask: backdrop.content_mask,
            corner_radii: Corners::default(),
            color: gpui::black().opacity(0.56),
            shape_bounds: shadow_shape,
            shape_corner_radii: popover.corner_radii,
            inset: false.into(),
            pad: 0,
        });
        scene.insert_primitive(popover);
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(480, 248))?;
        save_visual_capture(&image, "shadow.png")?;
        let mut levels = [false; 2];
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(image.get_pixel(x, y).0, [255; 4]);
                assert_eq!(image.get_pixel(x + 16, y).0, BLACK);
                let [r, g, b, _] = image.get_pixel(x + 8, y).0;
                assert_eq!([g, b], [r, r]);
                assert!((191..=192).contains(&r), "unexpected level {r}");
                levels[usize::from(r - 191)] = true;
            }
        }
        // Undithered, the 191.5 between these levels rounds the same way everywhere.
        assert_eq!(levels, [true, true]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_sprites_sample_only_inside_their_atlas_tiles() -> anyhow::Result<()> {
        use gpui::{
            AtlasKey, AtlasTile, ImageId, PlatformAtlas, RenderGlyphParams, RenderImageParams,
            RenderSvgParams, TransformationMatrix,
        };
        use std::borrow::Cow;

        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.core.atlas.clone();
        let insert = |key, data: Vec<u8>| -> anyhow::Result<AtlasTile> {
            atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((device_size(2, 2), Cow::Borrowed(&data))))
                })?
                .context("atlas fixture tile missing")
        };
        let image = |id| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(id),
                frame_index: 0,
            })
        };
        let svg = |name: &'static str| {
            AtlasKey::Svg(RenderSvgParams {
                path: name.into(),
                size: device_size(2, 2),
            })
        };
        let lcd = |id| {
            AtlasKey::Glyph(RenderGlyphParams {
                font_id: gpui::FontId(1),
                glyph_id: gpui::GlyphId(id),
                font_size: gpui::px(14.),
                subpixel_variant: Point::default(),
                scale_factor: 1.,
                is_emoji: false,
                subpixel_rendering: true,
                dilation: 0,
            })
        };
        let red = insert(image(1), [0, 0, 255, 255].repeat(4))?;
        let blue = insert(image(2), [255, 0, 0, 255].repeat(4))?;
        let blank_svg = insert(svg("blank.svg"), vec![0; 4])?;
        let solid_svg = insert(svg("solid.svg"), vec![255; 4])?;
        let blank_lcd = insert(lcd(1), vec![0; 16])?;
        let solid_lcd = insert(lcd(2), vec![255; 16])?;
        assert_eq!(red.texture_id, blue.texture_id);
        assert_eq!(blank_svg.texture_id, solid_svg.texture_id);
        assert_eq!(blank_lcd.texture_id, solid_lcd.texture_id);

        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 384., 64., gpui::black()));
        for (tile, x) in [(red, 0.), (blue, 64.)] {
            let bounds = solid_quad(x, 0., 64., 64., gpui::black()).bounds;
            scene.insert_primitive(PolychromeSprite {
                order: 0,
                pad: 0,
                tile,
                grayscale: false.into(),
                opacity: 1.,
                bounds,
                content_mask: ContentMask { bounds },
                corner_radii: Corners::default(),
            });
        }
        for (tile, x) in [(blank_svg, 128.), (solid_svg, 192.)] {
            let bounds = solid_quad(x, 0., 64., 64., gpui::black()).bounds;
            scene.insert_primitive(MonochromeSprite {
                edge_fade: [0.; 4],
                order: 0,
                animation: Default::default(),
                tile,
                bounds,
                content_mask: ContentMask { bounds },
                color: gpui::red(),
                transformation: TransformationMatrix::unit(),
            });
        }
        for (tile, x) in [(blank_lcd, 256.), (solid_lcd, 320.)] {
            let bounds = solid_quad(x, 0., 64., 64., gpui::black()).bounds;
            scene.insert_primitive(SubpixelSprite {
                edge_fade: [0.; 4],
                order: 0,
                pad: 0,
                tile,
                bounds,
                content_mask: ContentMask { bounds },
                color: gpui::white(),
                transformation: TransformationMatrix::unit(),
            });
        }
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(384, 64))?;
        let samples = [
            (0, 0),
            (32, 0),
            (63, 0),
            (0, 63),
            (32, 63),
            (63, 63),
            (0, 32),
            (63, 32),
        ];
        let mut bleed = Vec::new();
        for (index, (kind, expected)) in [
            ("red image", RED),
            ("blue image", BLUE),
            ("transparent SVG", BLACK),
            ("red SVG", RED),
            ("transparent LCD glyph", BLACK),
            ("white LCD glyph", [255; 4]),
        ]
        .into_iter()
        .enumerate()
        {
            let observed = samples.map(|(x, y)| image.get_pixel(x + index as u32 * 64, y).0);
            if let Some(pixel) = observed.into_iter().find(|pixel| {
                pixel
                    .iter()
                    .zip(expected)
                    .any(|(actual, expected)| actual.abs_diff(expected) > 3)
            }) {
                bleed.push((kind, pixel, expected));
            }
        }
        assert!(bleed.is_empty(), "atlas edge pixels: {bleed:?}");
        Ok(())
    }

    #[test]
    fn fragment_shaders_use_flat_varyings_for_instance_data() {
        for source in [STORAGE_BUFFER_SHADERS, WEBGL_SHADERS] {
            let module = naga::front::wgsl::parse_str(source).unwrap();
            let info = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::empty(),
            )
            .validate(&module)
            .unwrap();
            for name in ["fs_quad", "fs_shadow", "fs_underline", "fs_poly_sprite"] {
                let index = module
                    .entry_points
                    .iter()
                    .position(|entry| entry.name == name)
                    .unwrap();
                let usage = info.get_entry_point(index);
                for (handle, global) in module.global_variables.iter() {
                    if global
                        .binding
                        .as_ref()
                        .is_some_and(|binding| binding.group == 1)
                    {
                        assert!(usage[handle].is_empty(), "{name} reads instance data");
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_backends_draw_on_the_adapter_they_name() -> anyhow::Result<()> {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 8.0, 8.0, gpui::red()));
        scene.finish();

        let mut software = WgpuHeadlessRenderer::with_backend(HeadlessBackend::Software)?;
        assert_eq!(software.adapter_info().device_type, wgpu::DeviceType::Cpu);
        let image = software.render_rgba(&scene, device_size(8, 8))?;
        assert_pixel(&image, 4, 4, RED);

        let mut auto = WgpuHeadlessRenderer::with_backend(HeadlessBackend::Auto)?;
        let image = auto.render_rgba(&scene, device_size(8, 8))?;
        assert_pixel(&image, 4, 4, RED);

        match WgpuHeadlessRenderer::with_backend(HeadlessBackend::Hardware) {
            Ok(hardware) => {
                assert_ne!(hardware.adapter_info().device_type, wgpu::DeviceType::Cpu);
                assert_ne!(
                    auto.adapter_info().device_type,
                    wgpu::DeviceType::Cpu,
                    "auto prefers hardware"
                );
            }
            Err(error) => {
                let error = error.to_string();
                assert!(error.contains("GPUI_HEADLESS_BACKEND=hardware"), "{error}");
                assert_eq!(
                    auto.adapter_info().device_type,
                    wgpu::DeviceType::Cpu,
                    "auto falls back to software"
                );
            }
        }

        assert!(WgpuHeadlessRenderer::with_backend(HeadlessBackend::Noop).is_err());
        Ok(())
    }

    /// Runs in a child process that finds no Vulkan driver, so that every backend draws with OpenGL.
    #[cfg(target_os = "linux")]
    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "the test thread has nothing else to do while the child runs"
    )]
    fn headless_backends_draw_with_opengl_at_the_same_time() -> anyhow::Result<()> {
        const CHILD: &str = "GPUI_OPENGL_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "wgpu_renderer::tests::headless_backends_draw_with_opengl_at_the_same_time",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("VK_DRIVER_FILES", "/nonexistent")
                .env("VK_ICD_FILENAMES", "/nonexistent")
                .output()?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            anyhow::ensure!(
                output.status.success() && stdout.contains("1 passed"),
                "the child failed:\n{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let draw_red = |renderer: &mut WgpuHeadlessRenderer| -> anyhow::Result<()> {
            let mut scene = Scene::default();
            scene.insert_primitive(solid_quad(0.0, 0.0, 8.0, 8.0, gpui::red()));
            scene.finish();
            let image = renderer.render_rgba(&scene, device_size(8, 8))?;
            assert_pixel(&image, 4, 4, RED);
            Ok(())
        };
        let draw = |backend| -> anyhow::Result<()> {
            for _ in 0..4 {
                let mut renderer = WgpuHeadlessRenderer::with_backend(backend)?;
                assert_eq!(renderer.adapter_info().backend, wgpu::Backend::Gl);
                for _ in 0..8 {
                    draw_red(&mut renderer)?;
                }
                // The next renderer gets a new device while the other thread draws.
                renderer.context.errors().mark_lost();
            }
            Ok(())
        };
        // `auto` draws on the one OpenGL adapter, and so does the backend that names its type.
        let mut auto = WgpuHeadlessRenderer::with_backend(HeadlessBackend::Auto)?;
        let named = match auto.adapter_info().device_type {
            wgpu::DeviceType::Cpu => HeadlessBackend::Software,
            _ => HeadlessBackend::Hardware,
        };
        // An older device still draws after the newest one is lost and another renderer is created.
        WgpuHeadlessRenderer::with_backend(named)?
            .context
            .errors()
            .mark_lost();
        WgpuHeadlessRenderer::with_backend(HeadlessBackend::Auto)?;
        draw_red(&mut auto)?;

        std::thread::scope(|scope| {
            let threads =
                [HeadlessBackend::Auto, named].map(|backend| scope.spawn(move || draw(backend)));
            threads
                .into_iter()
                .try_for_each(|thread| thread.join().expect("the thread draws"))
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_draws_quads_with_distinct_colors() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        scene.insert_primitive(solid_quad(32.0, 0.0, 32.0, 32.0, gpui::blue()));
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(64, 32))?;
        assert_eq!(image.dimensions(), (64, 32));
        assert_pixel(&image, 8, 16, RED);
        assert_pixel(&image, 24, 16, RED);
        assert_pixel(&image, 40, 16, BLUE);
        assert_pixel(&image, 56, 16, BLUE);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_builds_the_subpixel_pipeline_on_first_use() -> anyhow::Result<()> {
        use gpui::{AtlasKey, PlatformAtlas, RenderGlyphParams, TransformationMatrix};

        let mut renderer = renderer_with_own_pipelines()?;
        let built = |renderer: &WgpuHeadlessRenderer| {
            renderer
                .core
                .resources
                .pipelines
                .subpixel_sprites
                .get()
                .is_some()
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
            edge_fade: [0.; 4],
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

    #[cfg(all(target_os = "linux", feature = "bench-support"))]
    #[test]
    fn headless_renderer_measures_each_rendered_frame_on_the_gpu() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let Some(profiler) = &renderer.gpu_frame_profiler else {
            assert!(renderer.take_gpu_stats().is_err());
            return Ok(());
        };
        let has_timestamps = profiler.timestamps.is_some();
        let has_pass_statistics = profiler.pass_statistics.is_some();

        let mut quad_scene = Scene::default();
        quad_scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        quad_scene.finish();

        let mut builder = gpui::PathBuilder::fill();
        builder.move_to(gpui::point(gpui::px(0.), gpui::px(0.)));
        builder.line_to(gpui::point(gpui::px(16.), gpui::px(0.)));
        builder.line_to(gpui::point(gpui::px(16.), gpui::px(16.)));
        builder.close();
        let path = builder.build()?;
        let content_mask = ContentMask {
            bounds: gpui::Bounds {
                origin: gpui::point(gpui::px(0.), gpui::px(0.)),
                size: gpui::size(gpui::px(32.), gpui::px(32.)),
            },
        };
        let mut path_scene = Scene::default();
        path_scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        path_scene.insert_primitive(PaintedPath::new(
            path,
            1.,
            content_mask,
            gpui::blue().into(),
        ));
        path_scene.finish();

        // More frames than one query set holds, to cover adding query sets.
        let frame_count = QueryPool::QUERIES_PER_SET as usize + 3;
        for frame in 0..frame_count {
            let scene = if frame % 2 == 0 {
                &quad_scene
            } else {
                &path_scene
            };
            renderer.render_scene(scene, device_size(32, 32))?;
        }
        renderer.render_rgba(&quad_scene, device_size(32, 32))?;

        let stats = renderer.take_gpu_stats()?;
        let expected_frames = |supported: bool| if supported { frame_count } else { 0 };
        assert_eq!(stats.frame_times.len(), expected_frames(has_timestamps));
        assert_eq!(
            stats.fragment_shader_invocations.len(),
            expected_frames(has_pass_statistics)
        );
        // Invocations are deterministic, and adding a path draws more fragments.
        for (frame, invocations) in stats.fragment_shader_invocations.iter().enumerate() {
            assert_eq!(invocations, &stats.fragment_shader_invocations[frame % 2]);
        }
        if let [quad_frame, path_frame, ..] = stats.fragment_shader_invocations.as_slice() {
            assert!(path_frame > quad_frame && *quad_frame > 0);
        }

        assert!(renderer.take_gpu_stats()?.frame_times.is_empty());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn ordered_quad(order: u32, x: f32, width: f32, color: Hsla) -> Quad {
        Quad {
            order,
            ..solid_quad(x, 0.0, width, 16.0, color)
        }
    }

    /// Opaque and translucent quads, overlapping in draw order.
    #[cfg(target_os = "linux")]
    fn layered_scene() -> Scene {
        let mut scene = Scene::default();
        scene.insert_primitive(ordered_quad(1, 0.0, 64.0, gpui::red()));
        scene.insert_primitive(ordered_quad(2, 0.0, 32.0, gpui::blue().opacity(0.5)));
        scene.insert_primitive(ordered_quad(3, 16.0, 32.0, gpui::green()));
        scene.insert_primitive(ordered_quad(4, 40.0, 16.0, gpui::black().opacity(0.5)));
        scene.finish();
        scene
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_paints_in_order_without_a_depth_target() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        assert!(
            !renderer.core.depth_prepass,
            "a desktop GPU draws without the depth prepass"
        );
        let image = renderer.render_rgba(&layered_scene(), device_size(64, 16))?;
        assert!(renderer.core.depth_texture.is_none());
        assert!(renderer.core.resources.pipelines.opaque_quads.is_none());
        let [red, green, blue, _] = image.get_pixel(8, 8).0;
        assert!(
            red > 64 && blue > 64 && green == 0,
            "translucent blue blends over red"
        );
        let [red, opaque_green, blue, alpha] = image.get_pixel(24, 8).0;
        assert!(
            red == 0 && blue == 0 && opaque_green > 64 && alpha == 255,
            "opaque green covers the blend drawn before it"
        );
        let [red, green, blue, _] = image.get_pixel(44, 8).0;
        assert!(
            red == 0 && blue == 0 && green.abs_diff(opaque_green / 2) <= 8,
            "translucent black darkens the green drawn before it"
        );
        assert_pixel(&image, 60, 8, RED);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn painter_order_matches_the_depth_prepass() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let scene = layered_scene();
        let painted = renderer.render_rgba(&scene, device_size(64, 16))?;
        renderer.core.force_depth_prepass(true);
        let depth_tested = renderer.render_rgba(&scene, device_size(64, 16))?;
        assert!(renderer.core.depth_texture.is_some());
        assert!(
            painted
                .pixels()
                .zip(depth_tested.pixels())
                .all(|(left, right)| left.0 == right.0),
            "painter's order draws what the depth prepass draws"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_draws_sprites_after_quads_from_the_shared_instance_data()
    -> anyhow::Result<()> {
        use gpui::{AtlasKey, PlatformAtlas, RenderGlyphParams};

        let mut renderer = WgpuHeadlessRenderer::new()?;
        let key = AtlasKey::Glyph(RenderGlyphParams {
            font_id: gpui::FontId(1),
            glyph_id: gpui::GlyphId(2),
            font_size: gpui::px(14.),
            subpixel_variant: Point::default(),
            scale_factor: 1.,
            is_emoji: true,
            subpixel_rendering: false,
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
        let mut scene = Scene::default();
        for x in 0..4 {
            scene.insert_primitive(solid_quad(x as f32 * 4.0, 0.0, 4.0, 8.0, gpui::red()));
        }
        let bounds = solid_quad(20.0, 2.0, 4.0, 4.0, gpui::red()).bounds;
        scene.insert_primitive(PolychromeSprite {
            order: 1,
            pad: 0,
            tile,
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
        });
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(32, 8))?;
        let instances = renderer.core.resources.instance_bind_group.clone();
        assert_pixel(&image, 2, 4, RED);
        assert_pixel(&image, 14, 4, RED);
        assert_pixel(&image, 21, 3, [255, 255, 255, 255]);
        assert_pixel(&image, 28, 4, BLACK);
        let image = renderer.render_rgba(&scene, device_size(32, 8))?;
        assert_pixel(&image, 21, 3, [255, 255, 255, 255]);
        assert!(
            renderer.core.resources.instance_bind_group == instances,
            "frames reuse the instance bind group"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wavy_underline_draws_crests_and_troughs_for_both_instance_transports() -> anyhow::Result<()>
    {
        let backend = HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto);
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 24., 12., gpui::black()));
        let bounds = solid_quad(0., 2., 24., 6., gpui::black()).bounds;
        scene.insert_primitive(Underline {
            order: 0,
            wave_thickness: 2.0.into(),
            bounds,
            content_mask: ContentMask { bounds },
            color: gpui::rgb(0xff0000).into(),
            thickness: 2.0.into(),
            wavy: true.into(),
        });
        scene.finish();

        for texture_instances in [false, true] {
            let (context, target_format) = WgpuContext::new_headless(backend)?;
            let mut renderer = WgpuHeadlessRenderer::from_context(
                context.with_instance_transport(texture_instances),
                target_format,
            )?;
            let painted = renderer.render_rgba(&scene, device_size(24, 12))?;
            assert_pixel(&painted, 4, 6, RED);
            assert_pixel(&painted, 13, 6, BLACK);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn texture_transport_draws_adjacent_clipped_polychrome_sprites() -> anyhow::Result<()> {
        use gpui::{AtlasKey, ImageId, PlatformAtlas, PrimitiveBatch, RenderImageParams};

        let backend = HeadlessBackend::from_env()?.unwrap_or(HeadlessBackend::Auto);
        let (context, target_format) = WgpuContext::new_headless(backend)?;
        let mut renderer = WgpuHeadlessRenderer::from_context(
            context.with_instance_transport(true),
            target_format,
        )?;
        assert!(renderer.core.uses_texture_instance_data);
        println!(
            "Texture instance transport on {:?}",
            renderer.adapter_info().backend
        );

        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 40., 12., gpui::black()));
        let colors = [RED, [0, 255, 0, 255], [0, 0, 255, 255]];
        for (index, [r, g, b, a]) in colors.into_iter().enumerate() {
            let key = AtlasKey::Image(RenderImageParams {
                image_id: ImageId(index),
                frame_index: 0,
            });
            let tile = renderer
                .core
                .atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((
                        device_size(8, 8),
                        std::borrow::Cow::Owned([b, g, r, a].repeat(64)),
                    )))
                })?
                .expect("image data is present");
            let x = 4. + index as f32 * 10.;
            let bounds = solid_quad(x, 2., 8., 8., gpui::black()).bounds;
            let clip = solid_quad(x + 2., 3., 4., 6., gpui::black()).bounds;
            scene.insert_primitive(PolychromeSprite {
                order: 0,
                pad: 0,
                tile,
                grayscale: false.into(),
                opacity: 1.,
                bounds,
                content_mask: ContentMask { bounds: clip },
                corner_radii: Corners::default(),
            });
        }
        scene.finish();
        assert!(scene.batches().any(|batch| matches!(
            batch,
            PrimitiveBatch::PolychromeSprites { range, .. } if range == (0..3)
        )));
        let mut offset = 0;
        let bindings = renderer.core.write_instances(&scene, &mut offset)?;
        assert!(bindings.polychrome_sprites.first_instance > 0);

        let image = renderer.render_rgba(&scene, device_size(40, 12))?;
        for (index, color) in colors.into_iter().enumerate() {
            let x = 4 + index as u32 * 10;
            assert_pixel(&image, x + 3, 5, color);
            assert_pixel(&image, x + 1, 5, BLACK);
            assert_pixel(&image, x + 6, 5, BLACK);
            assert_pixel(&image, x + 3, 2, BLACK);
            assert_pixel(&image, x + 3, 9, BLACK);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    const GLYPH_SIZE: i32 = 32;

    #[cfg(target_os = "linux")]
    fn glyph(atlas: &WgpuAtlas, id: u32) -> gpui::AtlasTile {
        use gpui::{AtlasKey, PlatformAtlas as _, RenderGlyphParams};

        let key = AtlasKey::Glyph(RenderGlyphParams {
            font_id: gpui::FontId(1),
            glyph_id: gpui::GlyphId(id),
            font_size: gpui::px(14.),
            subpixel_variant: Point::default(),
            scale_factor: 1.,
            is_emoji: true,
            subpixel_rendering: false,
            dilation: 0,
        });
        let texels = (0..GLYPH_SIZE * GLYPH_SIZE).flat_map(|texel| {
            [
                (id * 50) as u8,
                texel as u8,
                (texel / GLYPH_SIZE) as u8,
                255,
            ]
        });
        atlas
            .get_or_insert_with(key, &mut || {
                let pixels = std::borrow::Cow::Owned(texels.clone().collect());
                Ok(Some((device_size(GLYPH_SIZE, GLYPH_SIZE), pixels)))
            })
            .expect("the atlas takes a small tile")
            .expect("the builder always returns a tile")
    }

    /// Quads, and over them glyphs in rows of four.
    #[cfg(target_os = "linux")]
    fn quads_and_glyphs(
        atlas: &WgpuAtlas,
        glyphs: Range<u32>,
        quads: usize,
    ) -> (Scene, Vec<gpui::AtlasTile>) {
        let mut scene = Scene::default();
        for index in 0..quads {
            let (x, y) = (index % 128, index / 128 % 32);
            scene.insert_primitive(solid_quad(x as f32, y as f32, 1., 1., gpui::red()));
        }
        let tiles: Vec<_> = glyphs.map(|id| glyph(atlas, id)).collect();
        for (index, tile) in tiles.iter().enumerate() {
            let size = GLYPH_SIZE as f32;
            let x = (index % 4) as f32 * size;
            let bounds = solid_quad(x, 32., size, size, gpui::red()).bounds;
            scene.insert_primitive(PolychromeSprite {
                order: 1,
                pad: 0,
                tile: *tile,
                grayscale: false.into(),
                opacity: 1.0,
                bounds,
                content_mask: ContentMask { bounds },
                corner_radii: Corners::default(),
            });
        }
        scene.finish();
        (scene, tiles)
    }

    /// Draws a small scene, then one with 100,000 quads and 4,000 glyphs, then the small one again
    /// before and after everything the spike left behind is given back.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_spike_is_given_back_and_the_next_frame_looks_the_same() -> anyhow::Result<()> {
        use gpui::PlatformAtlas as _;

        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.core.atlas.clone();
        let size = device_size(128, 64);
        let used = |renderer: &WgpuHeadlessRenderer| {
            (
                renderer.core.instance_data_capacity,
                renderer.core.instance_staging.capacity(),
                renderer.core.atlas.occupied_bytes(),
            )
        };

        let (small, tiles) = quads_and_glyphs(&atlas, 0..4, 100);
        let expected = renderer.render_rgba(&small, size)?;
        assert_pixel(&expected, 40, 33, [1, 40, 50, 255]);
        let base = used(&renderer);
        assert_eq!(base.0, INITIAL_INSTANCE_BUFFER_SIZE);

        let (large, _) = quads_and_glyphs(&atlas, 0..4_000, 100_000);
        renderer.render_scene(&large, size)?;
        assert!(renderer.render_rgba(&small, size)? == expected);
        let spiked = used(&renderer);
        assert!(spiked.0 >= 8 * base.0, "{spiked:?}");
        assert!(spiked.2 >= 4 * base.2, "{spiked:?}");

        renderer.trim_memory(TrimLevel::Idle);
        let idle = used(&renderer);
        assert_eq!((idle.0, idle.2), (spiked.0, spiked.2), "it was just now");
        // Texture instance data is written without staging, so that is always 0 there.
        assert!(idle.1 >= spiked.1 / 4, "{idle:?}");

        atlas.mark_used(2, &mut tiles.iter().copied());
        let generation = atlas.generation();
        assert_eq!(atlas.evict_unused(2), 3_996);
        assert_ne!(atlas.generation(), generation);
        renderer.trim_memory(TrimLevel::Full);
        let trimmed = used(&renderer);
        println!(
            "{:?}, texture instance data: {}; bytes of (instance data, staging, atlas): \
             before {base:?}, spiked {spiked:?}, trimmed {trimmed:?}",
            renderer.core.adapter_info.backend, renderer.core.uses_texture_instance_data
        );
        assert_eq!((trimmed.0, trimmed.2), (base.0, base.2));
        assert!(trimmed.1 <= spiked.1 / 100, "{trimmed:?}");

        // The tiles that stayed, then every glyph rasterized again.
        assert!(renderer.render_rgba(&small, size)? == expected);
        assert_eq!(atlas.evict_unused(3), 4);
        assert_eq!(atlas.occupied_bytes(), 0);
        let (again, _) = quads_and_glyphs(&atlas, 0..4, 100);
        assert!(renderer.render_rgba(&again, size)? == expected);

        // It grows again when it has to.
        let (large, _) = quads_and_glyphs(&atlas, 0..4_000, 100_000);
        renderer.render_scene(&large, size)?;
        assert_eq!(renderer.core.instance_data_capacity, spiked.0);
        Ok(())
    }

    /// 12,000 quads and 4,000 sprites take up 2.2 MiB, and the quads alone still fit into the 2 MiB
    /// that a renderer starts with. So the first frame is split over two buffers.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_frame_that_grew_its_instance_data_halfway_keeps_room_for_all_of_it() -> anyhow::Result<()>
    {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let atlas = renderer.core.atlas.clone();
        let (mixed, _) = quads_and_glyphs(&atlas, 0..4_000, 12_000);
        let bytes =
            size_of_val(mixed.quads.as_slice()) + size_of_val(mixed.polychrome_sprites.as_slice());
        assert!(size_of_val(mixed.quads.as_slice()) < INITIAL_INSTANCE_BUFFER_SIZE as usize);
        assert!(bytes > INITIAL_INSTANCE_BUFFER_SIZE as usize);

        renderer.render_scene(&mixed, device_size(128, 64))?;
        let grown = renderer.core.instance_data_capacity;
        assert_eq!(grown, 2 * INITIAL_INSTANCE_BUFFER_SIZE);
        for level in [TrimLevel::Idle, TrimLevel::Full] {
            renderer.trim_memory(level);
            assert_eq!(renderer.core.instance_data_capacity, grown, "{level:?}");
            // The same frame fits without growing anything.
            renderer.render_scene(&mixed, device_size(128, 64))?;
            assert_eq!(renderer.core.instance_data_capacity, grown, "{level:?}");
        }
        let needed = renderer.core.instance_bytes.target(TrimLevel::Full);
        assert!((bytes..bytes + 1024).contains(&needed), "{needed}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_large_image_uploaded_through_its_own_buffer_draws_every_row() -> anyhow::Result<()> {
        use gpui::{AtlasKey, ImageId, PlatformAtlas, RenderImageParams};

        // 1100 px rows pad from 4,400 to 4,608 bytes, so the copy must skip the padding.
        let (width, height) = (1100, 1000);
        let texel = |x: i32, y: i32| {
            let shade = ((x / 4 + y / 4) % 256) as u8;
            [shade, (y % 256) as u8, shade, 255]
        };
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&texel(x, y));
            }
        }
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let tile = renderer
            .core
            .atlas
            .get_or_insert_with(
                AtlasKey::Image(RenderImageParams {
                    image_id: ImageId(8),
                    frame_index: 0,
                }),
                &mut || {
                    Ok(Some((
                        device_size(width, height),
                        std::borrow::Cow::Owned(pixels.clone()),
                    )))
                },
            )?
            .expect("the builder always returns a tile");
        let bounds = solid_quad(0.0, 0.0, width as f32, height as f32, gpui::red()).bounds;
        let mut scene = Scene::default();
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile,
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
        });
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(width, height))?;
        for (x, y) in [
            (0, 0),
            (1099, 0),
            (0, 999),
            (1099, 999),
            (550, 500),
            (1023, 777),
        ] {
            assert_pixel(&image, x as u32, y as u32, texel(x, y));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_stale_frame_skips_a_sprite_whose_texture_was_released() -> anyhow::Result<()> {
        use gpui::{AtlasKey, ImageId, PlatformAtlas, RenderImageParams};

        let mut renderer = WgpuHeadlessRenderer::new()?;
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(7),
            frame_index: 0,
        });
        let tile = renderer
            .core
            .atlas
            .get_or_insert_with(key.clone(), &mut || {
                Ok(Some((
                    device_size(4, 4),
                    std::borrow::Cow::Owned(vec![255; 4 * 4 * 4]),
                )))
            })?
            .expect("the builder always returns a tile");
        let bounds = solid_quad(2.0, 2.0, 4.0, 4.0, gpui::red()).bounds;
        let mut scene = Scene::default();
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile,
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
        });
        scene.finish();

        let image = renderer.render_rgba(&scene, device_size(8, 8))?;
        assert_pixel(&image, 3, 3, [255, 255, 255, 255]);
        assert!(
            renderer
                .core
                .resources
                .atlas_texture_bind_groups
                .contains_key(&tile.texture_id)
        );

        renderer.core.atlas.remove(&key);
        let image = renderer.render_rgba(&scene, device_size(8, 8))?;
        assert_pixel(&image, 3, 3, BLACK);
        assert!(
            renderer.core.resources.atlas_texture_bind_groups.is_empty(),
            "the released texture's bind group is evicted"
        );
        Ok(())
    }

    #[test]
    fn storage_array_strides_match_rust_record_sizes() {
        let module =
            naga::front::wgsl::parse_str(STORAGE_BUFFER_SHADERS).expect("shader should parse");
        let stride = |name: &str| {
            let (_, global) = module
                .global_variables
                .iter()
                .find(|(_, global)| global.name.as_deref() == Some(name))
                .expect("the storage binding exists");
            match module.types[global.ty].inner {
                naga::TypeInner::Array { stride, .. } => stride as usize,
                ref other => panic!("{name} is not an array: {other:?}"),
            }
        };
        assert_eq!(stride("b_quads"), std::mem::size_of::<Quad>());
        assert_eq!(stride("b_shadows"), std::mem::size_of::<Shadow>());
        assert_eq!(stride("b_underlines"), std::mem::size_of::<Underline>());
        assert_eq!(
            stride("b_mono_sprites"),
            std::mem::size_of::<MonochromeSprite>()
        );
        assert_eq!(
            stride("b_mono_sprites"),
            std::mem::size_of::<SubpixelSprite>()
        );
        assert_eq!(
            stride("b_poly_sprites"),
            std::mem::size_of::<PolychromeSprite>()
        );
        assert_eq!(stride("b_compact_mono_sprites"), 24);
        assert_eq!(size_of::<CompactMonoSprite>(), 24);
        assert_eq!(stride("b_sprite_styles"), size_of::<SpriteStyle>());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_captures_each_requested_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(2.0, 2.0, 4.0, 3.0, gpui::red()));
        scene.finish();

        // 13 px rows are 52 bytes, forcing readback to strip copy-row padding.
        let image = renderer.render_rgba(&scene, device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert_pixel(&image, 0, 0, BLACK);
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 12, 6, BLACK);

        let image = renderer.render_rgba(&scene, device_size(17, 9))?;
        assert_eq!(image.dimensions(), (17, 9));
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 16, 8, BLACK);

        let image = renderer.render_rgba(&Scene::default(), device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert!(image.pixels().all(|pixel| pixel.0 == BLACK));
        Ok(())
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
                renderer.render_rgba(&Scene::default(), size).is_err(),
                "{size:?} should be rejected"
            );
        }

        // Rejection must leave the renderer usable.
        let image = renderer.render_rgba(&Scene::default(), device_size(4, 4))?;
        assert_eq!(image.dimensions(), (4, 4));
        Ok(())
    }

    #[test]
    fn webgl_shader_is_valid_wgsl_without_storage_buffers() {
        assert!(!WEBGL_SHADERS.contains("var<storage"));
        validate_wgsl(WEBGL_SHADERS, naga::valid::Capabilities::empty());
    }

    #[test]
    fn storage_buffer_shader_is_valid_wgsl() {
        validate_wgsl(STORAGE_BUFFER_SHADERS, naga::valid::Capabilities::empty());
    }

    #[test]
    fn subpixel_storage_buffer_shader_is_valid_wgsl() {
        validate_wgsl(
            SUBPIXEL_STORAGE_BUFFER_SHADERS,
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }

    #[test]
    fn subpixel_webgl_shader_is_valid_wgsl_without_storage_buffers() {
        assert!(!SUBPIXEL_WEBGL_SHADERS.contains("var<storage"));
        validate_wgsl(
            SUBPIXEL_WEBGL_SHADERS,
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }

    fn validate_wgsl(source: &str, capabilities: naga::valid::Capabilities) {
        let module = naga::front::wgsl::parse_str(source).expect("shader should parse");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
            .validate(&module)
            .expect("shader should validate");
    }

    #[test]
    fn webgl_record_sizes_match_shader_word_strides() {
        let mut record_sizes = std::collections::BTreeMap::from([
            ("load_quad", size_of::<Quad>()),
            ("load_shadow", size_of::<Shadow>()),
            ("load_path_tile", size_of::<PathTile>()),
            ("load_path_curve", size_of::<PathCurve>()),
            ("load_path_paint", size_of::<PathPaint>()),
            ("load_underline", size_of::<Underline>()),
            ("load_mono_sprite", size_of::<MonochromeSprite>()),
            ("load_poly_sprite", size_of::<PolychromeSprite>()),
        ]);
        // The subpixel pipeline shares the monochrome vertex shader.
        assert_eq!(size_of::<MonochromeSprite>(), size_of::<SubpixelSprite>());

        let mut loader = "";
        for line in include_str!("shaders_webgl.wgsl").lines().map(str::trim) {
            if let Some((name, _)) = line
                .strip_prefix("fn ")
                .and_then(|line| line.split_once('('))
            {
                loader = name;
            }
            let (offset, unit_bytes) =
                if let Some(offset) = line.strip_prefix("var cursor = instance_cursor(") {
                    (offset.strip_suffix("u);").unwrap(), size_of::<u32>())
                } else if let Some(offset) = line.strip_prefix("let first_texel_index = ") {
                    (offset.strip_suffix("u;").unwrap(), 4 * size_of::<u32>())
                } else {
                    assert!(!line.contains("instance_cursor(") || loader == "instance_cursor");
                    continue;
                };
            let (_, stride) = offset.rsplit_once('*').unwrap();
            let shader_bytes = stride.trim().parse::<usize>().unwrap() * unit_bytes;
            let rust_bytes = record_sizes
                .remove(loader)
                .expect("unknown or repeated loader");
            assert_eq!(shader_bytes, rust_bytes, "{loader} byte stride");
        }
        assert!(
            record_sizes.is_empty(),
            "missing shader loaders: {record_sizes:?}"
        );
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

        let bytes = unsafe { instance_bytes(std::slice::from_ref(&quad)) };
        let words: &[u32] = bytemuck::cast_slice(bytes);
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

mod backdrop_blur;
#[cfg(all(test, target_os = "linux"))]
mod backdrop_blur_tests;
#[cfg(all(test, target_os = "linux"))]
mod compact_sprite_tests;
#[cfg(all(test, target_os = "linux"))]
mod damage_tests;
#[cfg(all(test, target_os = "linux"))]
mod shared_pipeline_tests;

#[cfg(test)]
mod frame_tests {
    use super::*;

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

    #[test]
    fn a_surface_no_gpu_configures_is_offered_to_every_gpu_and_then_ends_the_process() {
        let mut refusals = ConfigureRefusals::default();
        let after: Vec<_> = (0..ConfigureRefusals::LIMIT)
            .map(|_| refusals.refused())
            .collect();
        let (last, earlier) = after.split_last().unwrap();
        assert!(
            earlier
                .iter()
                .all(|after| *after == AfterRefusal::SelectGpu),
            "a GPU that never configured the surface is replaced at once: {after:?}"
        );
        assert_eq!(*last, AfterRefusal::GiveUp);
    }

    /// A renderer on wgpu's no-op backend, which creates any surface and device but refuses every
    /// surface configuration, as a broken driver does.
    #[cfg(target_os = "linux")]
    fn renderer_whose_surface_refuses() -> anyhow::Result<WgpuRenderer> {
        let context = WgpuContext::new_noop()?;
        // SAFETY: the no-op backend never looks at the handles.
        let surface = unsafe {
            context
                .instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(raw_window_handle::RawDisplayHandle::Xlib(
                        raw_window_handle::XlibDisplayHandle::new(None, 0),
                    )),
                    raw_window_handle: raw_window_handle::RawWindowHandle::Xlib(
                        raw_window_handle::XlibWindowHandle::new(1),
                    ),
                })?
        };
        let config = WgpuSurfaceConfig {
            size: Size {
                width: DevicePixels(64),
                height: DevicePixels(32),
            },
            transparent: true,
            preferred_present_mode: Some(wgpu::PresentMode::Fifo),
            desired_maximum_frame_latency: 1,
        };
        let provisional = WgpuRenderer::provisional_surface_configuration(&context.device, &config);
        let atlas = Rc::new(WgpuAtlas::from_context(&context));
        let shared: GpuContext = Rc::new(RefCell::new(Some(context)));
        let context = shared.borrow();
        WgpuRenderer::new_internal(
            Some(Rc::clone(&shared)),
            context.as_ref().unwrap(),
            surface,
            config,
            false,
            Some(provisional),
            None,
            atlas,
        )
    }

    /// Only the surface is fake: the frame is drawn and read back by a real device.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_window_renderer_renders_to_an_image_without_presenting() -> anyhow::Result<()> {
        use super::tests::{RED, assert_pixel, solid_quad};
        use gpui::WindowBackgroundAppearance::{Opaque, Transparent};

        let mut renderer = renderer_whose_surface_refuses()?;
        renderer.state = RendererState::Released;
        assert!(
            renderer.render_to_image(&Scene::default(), Opaque).is_err(),
            "a released renderer has nothing to draw with"
        );

        let core = WgpuHeadlessRenderer::new()?.core;
        renderer.state = RendererState::Unconfigured { core };
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        scene.insert_primitive(solid_quad(32.0, 0.0, 16.0, 32.0, gpui::blue().opacity(0.5)));
        scene.finish();

        let image = test_rgba(renderer.render_to_image(&scene, Opaque)?);
        assert_eq!(image.dimensions(), (64, 32), "the window's drawable size");
        assert_pixel(&image, 16, 16, RED);
        assert_pixel(&image, 63, 31, [0, 0, 0, 255]);

        let image = test_rgba(renderer.render_to_image(&scene, Transparent)?);
        assert_pixel(&image, 16, 16, RED);
        assert_pixel(&image, 40, 16, [0, 0, 255, 128]);
        assert_pixel(&image, 63, 31, [0, 0, 0, 0]);
        assert!(!renderer.surface_configured, "nothing is presented");

        renderer.device_errors.mark_lost();
        assert!(renderer.render_to_image(&scene, Opaque).is_err());
        Ok(())
    }

    /// wgpu reports a lost device to no error scope, so a configure that loses it looks accepted.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_configure_that_loses_the_device_is_refused() -> anyhow::Result<()> {
        let context = WgpuContext::new_noop()?;
        let (device, errors) = (&context.device, context.errors());
        assert_eq!(check_configure(device, errors, || {}), Ok(()));
        assert!(
            check_configure(device, errors, || errors.mark_lost()).is_err(),
            "the loss passed for a configured surface"
        );
        assert!(
            check_configure(device, errors, || {}).is_err(),
            "a device that was lost already configures nothing"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_first_draw_on_a_lost_device_asks_for_recovery() -> anyhow::Result<()> {
        let mut renderer = renderer_whose_surface_refuses()?;
        renderer.device_errors.mark_lost();

        assert!(!renderer.draw(&Scene::default()));
        assert!(!renderer.surface_configured);
        assert!(renderer.device_lost());
        assert!(renderer.needs_redraw(), "nothing asks for another attempt");
        assert!(
            renderer.surface_config_provisional,
            "a lost device was asked what its surface supports"
        );
        Ok(())
    }

    /// The rebuild after a lost, outdated or suboptimal acquire, on a surface that worked until then.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_refused_rebuild_is_retried_then_selects_a_gpu_and_keeps_the_suboptimal_mark()
    -> anyhow::Result<()> {
        let mut renderer = renderer_whose_surface_refuses()?;
        renderer.surface_configured = true;
        renderer.configure_refusals.accepted();
        assert!(renderer.suboptimal.rebuilds(Acquired::Suboptimal));

        assert!(!renderer.rebuild_swapchain());
        assert!(
            !renderer.surface_configured,
            "the next draw would acquire from a surface without a swapchain"
        );
        assert!(renderer.needs_redraw());
        assert!(!renderer.device_lost(), "a working GPU is retried first");
        assert!(
            !renderer.suboptimal.rebuilds(Acquired::Suboptimal),
            "a driver that stays suboptimal is rebuilt every frame"
        );

        for _ in 0..ConfigureRefusals::RETRIES_ON_A_WORKING_GPU {
            assert!(!renderer.draw(&Scene::default()));
        }
        assert!(
            renderer.device_lost(),
            "the platform is not told to recover"
        );

        renderer.update_drawable_size(Size {
            width: DevicePixels(65),
            height: DevicePixels(32),
        });
        assert!(
            renderer.suboptimal.rebuilds(Acquired::Suboptimal),
            "a swapchain of another size earns its own rebuild"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_refused_first_configuration_ends_in_gpu_selection_and_never_in_a_blank_window()
    -> anyhow::Result<()> {
        let mut renderer = renderer_whose_surface_refuses()?;
        assert!(!renderer.device_lost());

        assert!(!renderer.draw(&Scene::default()));
        assert!(!renderer.surface_configured);
        assert!(
            renderer.device_lost(),
            "the platform is not told to recover, so the window stays blank"
        );
        assert!(renderer.needs_redraw(), "nothing asks for another attempt");

        for _ in 2..ConfigureRefusals::LIMIT {
            assert!(!renderer.draw(&Scene::default()));
        }
        let last = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            renderer.draw(&Scene::default())
        }));
        assert!(last.is_err(), "a surface refused forever never ends");
        Ok(())
    }

    #[test]
    fn a_gpu_that_configured_the_surface_before_is_retried_first() {
        let mut refusals = ConfigureRefusals::default();
        refusals.accepted();
        assert_eq!(refusals.refused(), AfterRefusal::Retry);
        assert_eq!(refusals.refused(), AfterRefusal::Retry);
        assert_eq!(refusals.refused(), AfterRefusal::SelectGpu);
        refusals.accepted();
        assert_eq!(refusals.refused(), AfterRefusal::Retry);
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
        let presented = finish_frame(
            frame,
            rendered,
            |frame| {
                frame.calls.borrow_mut().push("present");
                if frame.present_loses_device {
                    frame.lost.set(true);
                }
            },
            || lost.get(),
        );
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
}
