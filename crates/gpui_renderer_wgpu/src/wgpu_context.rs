#[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
use crate::HeadlessBackend;
#[cfg(not(target_family = "wasm"))]
use crate::pipeline_cache::DiskPipelineCache;
use crate::wgpu_renderer::SharedPipelines;
#[cfg(not(target_family = "wasm"))]
use crate::wgpu_renderer::configure_surface_checked;
#[cfg(not(target_family = "wasm"))]
use crate::{WgpuRenderer, WgpuSurfaceConfig};
#[cfg(not(target_family = "wasm"))]
use anyhow::Context as _;
#[cfg(not(target_family = "wasm"))]
use gpui_util::ResultExt;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use wgpu::TextureFormat;

#[cfg(not(target_family = "wasm"))]
pub(crate) struct PrewarmedVulkanDevice {
    adapter: wgpu::Adapter,
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    dual_source_blending: bool,
    color_texture_format: TextureFormat,
    errors: Arc<DeviceErrorState>,
    pipelines: Arc<SharedPipelines>,
    single_hardware_gpu: bool,
}

#[cfg(not(target_family = "wasm"))]
pub(crate) struct PrewarmedVulkan {
    pub(crate) instance: wgpu::Instance,
    pub(crate) device: Option<PrewarmedVulkanDevice>,
}

#[cfg(not(target_family = "wasm"))]
/// A Vulkan instance (and when possible its primary hardware device, cache, and shader) being created ahead of the first window.
enum Prewarmed {
    Pending(std::thread::JoinHandle<PrewarmedVulkan>),
    Taken,
}

#[cfg(not(target_family = "wasm"))]
static PREWARMED_VULKAN_INSTANCE: Mutex<Option<Prewarmed>> = Mutex::new(None);

#[derive(Clone)]
pub struct WgpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
    backend: WgpuBackend,
    dual_source_blending: bool,
    color_texture_format: wgpu::TextureFormat,
    errors: Arc<DeviceErrorState>,
    pipelines: Arc<SharedPipelines>,
}

/// Errors reported by wgpu's device-wide callbacks.
///
/// A device has exactly one lost callback and one uncaptured-error callback, so this
/// state is installed once per device and shared by every renderer using it. Renderers
/// keep their own handle so they can keep observing a loss after the context that
/// produced it has been dropped for recovery.
#[derive(Default)]
pub struct DeviceErrorState {
    lost: AtomicBool,
    last_error: Mutex<(u64, Option<String>)>,
}

impl DeviceErrorState {
    fn install(device: &wgpu::Device) -> Arc<Self> {
        let errors = Arc::new(Self::default());
        device.set_device_lost_callback({
            let errors = Arc::clone(&errors);
            move |reason, message| {
                // Stored before the log line, so a frame ending on another thread reads the loss as early as it can.
                if reason != wgpu::DeviceLostReason::Destroyed {
                    errors.mark_lost();
                }
                log::error!("wgpu device lost: reason={reason:?}, message={message}");
            }
        });
        device.on_uncaptured_error(Arc::new({
            let errors = Arc::clone(&errors);
            move |error| errors.record(error.to_string())
        }));
        errors
    }

    /// Returns true if the GPU device was lost (e.g., due to driver crash, suspend/resume).
    pub fn device_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_lost(&self) {
        self.lost.store(true, Ordering::Relaxed);
    }

    pub(crate) fn record(&self, error: String) {
        let mut last_error = self.last_error.lock();
        last_error.0 = last_error.0.wrapping_add(1);
        last_error.1 = Some(error);
    }

    /// Returns the latest error once per observer, without consuming shared state.
    /// Start each observer at zero, including after switching devices, so errors
    /// raised during construction are observed. Multiple errors between observations
    /// coalesce into the latest error; this is not an error queue.
    pub fn observe_error(&self, generation: &mut u64) -> Option<String> {
        let last_error = self.last_error.lock();
        if *generation == last_error.0 {
            return None;
        }
        *generation = last_error.0;
        last_error.1.clone()
    }

    /// The generation an observer should start from to see only errors raised after
    /// this call, for a renderer joining a device other renderers already used.
    pub fn current_generation(&self) -> u64 {
        self.last_error.lock().0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WgpuBackend {
    BrowserWebGpu,
    Gl,
    Native(wgpu::Backend),
}

#[cfg(target_family = "wasm")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WebBackendPreference {
    #[default]
    Auto,
    WebGpu,
    WebGl,
}

#[cfg(target_family = "wasm")]
pub struct PreparedWebGraphics {
    pub context: WgpuContext,
    pub surface: wgpu::Surface<'static>,
}

/// wgpu-core refuses to create a surface when neither the instance nor the surface
/// target carries a display handle, and `SurfaceTarget::Canvas` always passes `None`.
/// The WebGL2 backend never reads the handle (WebGPU bypasses wgpu-core entirely), so
/// a unit web display handle on the instance satisfies the check.
#[cfg(target_family = "wasm")]
#[derive(Debug)]
struct WebDisplaySource;

#[cfg(target_family = "wasm")]
impl raw_window_handle::HasDisplayHandle for WebDisplaySource {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::web())
    }
}

#[derive(Clone, Copy)]
pub struct CompositorGpuHint {
    pub vendor_id: u32,
    pub device_id: u32,
}

impl WgpuContext {
    #[cfg(not(target_family = "wasm"))]
    pub fn new(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<Self> {
        Self::new_with_options(instance, surface, config, compositor_gpu, false)
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn new_rejecting_software(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<Self> {
        Self::new_with_options(instance, surface, config, compositor_gpu, true)
    }

    #[cfg(not(target_family = "wasm"))]
    fn new_with_options(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
        reject_software: bool,
    ) -> anyhow::Result<Self> {
        let device_id_filter = Self::device_id_filter();

        // Select an adapter by actually testing surface configuration with the real device.
        // This is the only reliable way to determine compatibility on hybrid GPU systems.
        let (adapter, device, queue, dual_source_blending, color_texture_format, errors) =
            gpui::block_on(Self::select_adapter_and_device(
                &instance,
                device_id_filter,
                surface,
                config,
                compositor_gpu.as_ref(),
                reject_software,
            ))?;

        Ok(Self::from_native_adapter_and_device(
            instance,
            adapter,
            device,
            queue,
            dual_source_blending,
            color_texture_format,
            errors,
        ))
    }

    /// A context on wgpu's no-op backend, whose surfaces refuse every configuration.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(crate) fn new_noop() -> anyhow::Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions {
                    enable: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapter = gpui::block_on(instance.enumerate_adapters(wgpu::Backends::NOOP))
            .into_iter()
            .next()
            .context("the no-op backend has no adapter")?;
        let (device, queue) = gpui::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits::downlevel_defaults(),
            ..Default::default()
        }))?;
        let errors = DeviceErrorState::install(&device);
        Ok(Self::from_native_adapter_and_device(
            instance,
            adapter,
            device,
            queue,
            false,
            TextureFormat::Bgra8Unorm,
            errors,
        ))
    }

    #[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
    pub(crate) fn new_headless(
        headless_backend: HeadlessBackend,
    ) -> anyhow::Result<(Self, wgpu::TextureFormat)> {
        // Creating a device takes tens of milliseconds, and benchmarks create a headless
        // renderer for every window they open, so the process shares one device for each backend
        // until it is lost. A static rather than a thread-local: the cached device is never dropped,
        // because wgpu's queue reads its own thread-locals on drop and would panic if
        // dropped while a thread's thread-locals are being destroyed.
        static HEADLESS: Mutex<Vec<(HeadlessBackend, WgpuContext, wgpu::TextureFormat)>> =
            Mutex::new(Vec::new());
        let mut headless = HEADLESS.lock();
        if let Some((_, context, format)) = headless
            .iter()
            .find(|(backend, context, _)| *backend == headless_backend && !context.device_lost())
        {
            return Ok((context.clone(), *format));
        }
        let (context, format) = Self::create_headless(headless_backend)?;
        // Drop a lost device only once its adapter has a newer one. OpenGL devices of one adapter
        // share a context, where the newest device's vertex array stays bound. Dropping that
        // device unbinds it, and the draws of the others then fail without an error.
        headless.retain(|(_, old, _)| !old.device_lost() || old.adapter != context.adapter);
        headless.push((headless_backend, context.clone(), format));
        Ok((context, format))
    }

    #[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
    fn create_headless(
        headless_backend: HeadlessBackend,
    ) -> anyhow::Result<(Self, wgpu::TextureFormat)> {
        anyhow::ensure!(
            headless_backend != HeadlessBackend::Noop,
            "the noop headless backend has no renderer"
        );
        // Shared by every backend and never dropped: the Vulkan loader can crash a thread that
        // creates a device while another one destroys an instance. The adapters are shared too,
        // even with the device that replaces a lost one: each enumeration gives the instance's one
        // EGL context a lock of its own, and threads that hold different locks fail with
        // `BadAccess`.
        static INSTANCE: std::sync::OnceLock<(wgpu::Instance, Vec<wgpu::Adapter>)> =
            std::sync::OnceLock::new();
        let (instance, mut adapters) = INSTANCE
            .get_or_init(|| {
                let instance = Self::instance(None);
                let adapters = gpui::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
                (instance, adapters)
            })
            .clone();
        let device_id_filter = Self::device_id_filter();
        let (adapter, device, queue, dual_source_blending, color_texture_format, target_format) =
            gpui::block_on(async {
                Self::sort_adapters(&mut adapters, device_id_filter, None);

                let mut skipped = Vec::new();
                for adapter in adapters {
                    let adapter_info = adapter.get_info();
                    if !headless_backend.accepts(adapter_info.device_type) {
                        skipped.push(adapter_info.name);
                        continue;
                    }
                    let Some(target_format) = Self::headless_target_format(&adapter) else {
                        log::warn!(
                            "Adapter {:?} has no supported headless render target format",
                            adapter_info.name
                        );
                        continue;
                    };

                    match Self::create_device(&adapter).await {
                        Ok((device, queue, dual_source_blending, color_texture_format)) => {
                            #[cfg(feature = "bench-support")]
                            if adapter_info.device_type == wgpu::DeviceType::Cpu {
                                log::error!(
                                    "Headless renderer selected software adapter {:?}; \
                                     benchmark results measure CPU software rendering, not hardware GPU rendering",
                                    adapter_info.name
                                );
                            }
                            return Ok((
                                adapter,
                                device,
                                queue,
                                dual_source_blending,
                                color_texture_format,
                                target_format,
                            ));
                        }
                        Err(error) => {
                            log::warn!(
                                "Failed to create a headless device for adapter {:?}: {error:#}",
                                adapter_info.name
                            );
                        }
                    }
                }

                let hint = match headless_backend {
                    HeadlessBackend::Hardware => "",
                    _ => "; install Mesa's Lavapipe Vulkan driver to draw without a GPU",
                };
                anyhow::bail!(
                    "No usable headless GPU adapter found for {}={} (skipped {skipped:?}){hint}",
                    HeadlessBackend::ENV,
                    headless_backend.name(),
                )
            })?;

        let errors = DeviceErrorState::install(&device);
        Ok((
            Self::from_native_adapter_and_device(
                instance,
                adapter,
                device,
                queue,
                dual_source_blending,
                color_texture_format,
                errors,
            ),
            target_format,
        ))
    }

    #[cfg(all(not(target_family = "wasm"), any(test, feature = "headless-renderer")))]
    /// Both candidates are 8-bit RGBA-ordered or BGRA-ordered formats: headless readback
    /// copies rows as 4 bytes per pixel and only swizzles, so no other formats may be added
    /// here without updating it.
    fn headless_target_format(adapter: &wgpu::Adapter) -> Option<wgpu::TextureFormat> {
        let required_usages =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
        [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ]
        .into_iter()
        .find(|format| {
            adapter
                .get_texture_format_features(*format)
                .allowed_usages
                .contains(required_usages)
        })
    }

    #[cfg(not(target_family = "wasm"))]
    fn from_native_adapter_and_device(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        dual_source_blending: bool,
        color_texture_format: TextureFormat,
        errors: Arc<DeviceErrorState>,
    ) -> Self {
        let info = adapter.get_info();
        log::info!("Selected GPU adapter: {:?} ({:?})", info.name, info.backend);
        let backend = WgpuBackend::Native(info.backend);
        let uses_texture = Self::requires_texture_instance_data(&adapter);
        let pipeline_cache = if !uses_texture {
            DiskPipelineCache::load(&device, &info, crate::wgpu_renderer::CACHED_SHADERS)
        } else {
            None
        };
        let device = Arc::new(device);
        let pipelines = Arc::new(SharedPipelines::new(
            Arc::clone(&device),
            uses_texture,
            pipeline_cache,
        ));

        Self {
            instance,
            adapter,
            device,
            queue: Arc::new(queue),
            backend,
            dual_source_blending,
            color_texture_format,
            errors,
            pipelines,
        }
    }

    /// The same device, with none of the pipelines that were built for it.
    #[cfg(test)]
    pub(crate) fn with_own_pipelines(&self) -> Self {
        self.with_instance_transport(self.uses_texture_instance_data())
    }

    #[cfg(test)]
    pub(crate) fn with_instance_transport(&self, uses_texture: bool) -> Self {
        let pipelines = SharedPipelines::new(Arc::clone(&self.device), uses_texture, None);
        Self {
            pipelines: Arc::new(pipelines),
            ..self.clone()
        }
    }

    /// The pipelines that every renderer on this device draws with.
    pub(crate) fn pipelines(&self) -> &Arc<SharedPipelines> {
        &self.pipelines
    }

    /// Whether a present can tell the compositor which parts of the window changed.
    pub(crate) fn supports_partial_present(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        // SAFETY: the device is only asked for its extensions.
        if let Some(device) = unsafe { self.device.as_hal::<wgpu::hal::api::Vulkan>() } {
            return device
                .enabled_device_extensions()
                .contains(&c"VK_KHR_incremental_present");
        }
        false
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn try_from_prewarmed(
        prewarmed: PrewarmedVulkan,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> Result<
        (
            Self,
            (
                wgpu::SurfaceConfiguration,
                wgpu::CompositeAlphaMode,
                wgpu::CompositeAlphaMode,
            ),
            bool,
        ),
        wgpu::Instance,
    > {
        let Some(ready) = prewarmed.device else {
            return Err(prewarmed.instance);
        };
        let info = ready.adapter.get_info();
        if let Some(hint) = compositor_gpu
            && info.device != 0
            && (info.vendor != hint.vendor_id || info.device != hint.device_id)
        {
            return Err(prewarmed.instance);
        }
        // Defer initial swapchain allocation only when Vulkan saw a single hardware GPU AND the
        // compositor reported a matching PCI vendor/device hint. When the hint is absent (e.g. a
        // hybrid laptop with one Vulkan driver or a compositor without dmabuf v4), configure now
        // inside error scopes so surface failures still fall back to other adapters or GL.
        // A deferred surface is not even queried: its first configure asks the driver anyway.
        let (surface_cfg, configured_now) = if should_defer_initial_configure(
            ready.single_hardware_gpu,
            compositor_gpu,
            info.vendor,
            info.device,
        ) {
            (
                WgpuRenderer::provisional_surface_configuration(&ready.device, config),
                false,
            )
        } else {
            match gpui::block_on(Self::configure_existing_device_with_surface(
                &ready.adapter,
                &ready.device,
                &ready.errors,
                surface,
                config,
            )) {
                Ok(cfg) => (cfg, true),
                Err(error) => {
                    log::info!(
                        "Prewarmed Vulkan device {} failed surface configuration: {error}; retrying full selection",
                        info.name
                    );
                    return Err(prewarmed.instance);
                }
            }
        };
        log::info!(
            "Selected prewarmed GPU (configured={configured_now}): {} ({:?})",
            info.name,
            info.backend
        );
        let backend = WgpuBackend::Native(info.backend);
        Ok((
            Self {
                instance: prewarmed.instance,
                adapter: ready.adapter,
                device: ready.device,
                queue: ready.queue,
                backend,
                dual_source_blending: ready.dual_source_blending,
                color_texture_format: ready.color_texture_format,
                errors: ready.errors,
                pipelines: ready.pipelines,
            },
            surface_cfg,
            configured_now,
        ))
    }

    #[cfg(not(target_family = "wasm"))]
    async fn configure_existing_device_with_surface(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        errors: &DeviceErrorState,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
    ) -> anyhow::Result<(
        wgpu::SurfaceConfiguration,
        wgpu::CompositeAlphaMode,
        wgpu::CompositeAlphaMode,
    )> {
        let (surface_config, transparent_alpha_mode, opaque_alpha_mode) =
            WgpuRenderer::surface_configuration(surface, adapter, device, config)?;
        configure_surface_checked(surface, device, errors, &surface_config)
            .map_err(|error| anyhow::anyhow!("surface configuration failed: {error}"))?;
        Ok((surface_config, transparent_alpha_mode, opaque_alpha_mode))
    }

    #[cfg(not(target_family = "wasm"))]
    fn device_id_filter() -> Option<u32> {
        match std::env::var("GPUI_DEVICE_ID") {
            Ok(value) => parse_pci_id(&value)
                .context("Failed to parse device ID from `GPUI_DEVICE_ID` environment variable")
                .log_err(),
            Err(std::env::VarError::NotPresent) => None,
            error => {
                error
                    .context("Failed to read value of `GPUI_DEVICE_ID` environment variable")
                    .log_err();
                None
            }
        }
    }

    pub fn supports_transient_attachments(&self) -> bool {
        #[cfg(target_family = "wasm")]
        if self.backend == WgpuBackend::BrowserWebGpu {
            // wgpu passes usage bits straight to the browser without knowing
            // whether it recognizes this one.
            return js_sys::Reflect::get(&js_sys::global(), &"GPUTextureUsage".into())
                .and_then(|usage| js_sys::Reflect::has(&usage, &"TRANSIENT_ATTACHMENT".into()))
                .unwrap_or(false);
        }
        true
    }

    #[cfg(target_family = "wasm")]
    pub async fn new_web(
        canvas: &web_sys::HtmlCanvasElement,
        preference: WebBackendPreference,
    ) -> anyhow::Result<PreparedWebGraphics> {
        Self::new_web_with_backend(canvas, preference).await
    }

    #[cfg(target_family = "wasm")]
    #[allow(clippy::arc_with_non_send_sync)]
    async fn new_web_with_backend(
        canvas: &web_sys::HtmlCanvasElement,
        preference: WebBackendPreference,
    ) -> anyhow::Result<PreparedWebGraphics> {
        let backends = match preference {
            WebBackendPreference::Auto => wgpu::Backends::BROWSER_WEBGPU | wgpu::Backends::GL,
            WebBackendPreference::WebGpu => wgpu::Backends::BROWSER_WEBGPU,
            WebBackendPreference::WebGl => wgpu::Backends::GL,
        };
        let descriptor = wgpu::InstanceDescriptor {
            backends,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: Some(Box::new(WebDisplaySource)),
        };
        let instance = if preference == WebBackendPreference::Auto {
            wgpu::util::new_instance_with_webgpu_detection(descriptor).await
        } else {
            wgpu::Instance::new(descriptor)
        };
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .map_err(|error| {
                anyhow::anyhow!("Failed to create browser graphics surface: {error}")
            })?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "Failed to request a {preference:?} adapter compatible with the canvas: {error}"
                )
            })?;
        let adapter_info = adapter.get_info();
        let backend = match adapter_info.backend {
            wgpu::Backend::BrowserWebGpu => WgpuBackend::BrowserWebGpu,
            wgpu::Backend::Gl => WgpuBackend::Gl,
            backend => {
                anyhow::bail!(
                    "Browser graphics initialization selected unexpected backend {backend:?}"
                )
            }
        };

        let (device, queue, dual_source_blending, color_texture_format) =
            Self::create_device(&adapter).await?;
        let errors = DeviceErrorState::install(&device);
        log::info!(
            "Browser graphics initialized: requested={preference:?}, selected={backend:?}, \
             adapter={:?}, limits={:?}, dual_source_blending={dual_source_blending}",
            adapter_info.name,
            device.limits(),
        );

        let device = Arc::new(device);
        let pipelines = Arc::new(SharedPipelines::new(
            Arc::clone(&device),
            Self::requires_texture_instance_data(&adapter),
        ));
        let context = Self {
            instance,
            adapter,
            device,
            queue: Arc::new(queue),
            backend,
            dual_source_blending,
            color_texture_format,
            errors,
            pipelines,
        };
        Ok(PreparedWebGraphics { context, surface })
    }

    async fn create_device(
        adapter: &wgpu::Adapter,
    ) -> anyhow::Result<(wgpu::Device, wgpu::Queue, bool, TextureFormat)> {
        let dual_source_blending = adapter
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING);

        let mut required_features = wgpu::Features::empty();
        // Lets benchmarks measure frames on the GPU when the adapter supports it.
        #[cfg(feature = "bench-support")]
        {
            required_features |= adapter.features()
                & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::PIPELINE_STATISTICS_QUERY);
        }
        if dual_source_blending {
            required_features |= wgpu::Features::DUAL_SOURCE_BLENDING;
        } else {
            log::warn!(
                "Dual-source blending not available on this GPU. \
                Subpixel text antialiasing will be disabled."
            );
        }
        #[cfg(not(target_family = "wasm"))]
        if adapter.features().contains(wgpu::Features::PIPELINE_CACHE) {
            required_features |= wgpu::Features::PIPELINE_CACHE;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if adapter.get_info().backend == wgpu::Backend::Vulkan
            && adapter
                .features()
                .contains(wgpu::Features::PASSTHROUGH_SHADERS)
        {
            required_features |= wgpu::Features::PASSTHROUGH_SHADERS;
        }

        let color_atlas_texture_format = Self::select_color_texture_format(adapter)?;
        let base_limits = if Self::requires_texture_instance_data(adapter) {
            wgpu::Limits::downlevel_webgl2_defaults()
        } else {
            wgpu::Limits::downlevel_defaults()
        };
        let required_limits = base_limits
            .using_resolution(adapter.limits())
            .using_alignment(adapter.limits());

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("gpui_device"),
                required_features,
                required_limits,
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                default_queue: wgpu::QueueDescriptor::default(),
            })
            .await
            .map_err(|e| anyhow::anyhow!("Failed to create wgpu device: {e}"))?;

        Ok((
            device,
            queue,
            dual_source_blending,
            color_atlas_texture_format,
        ))
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn instance(display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>) -> wgpu::Instance {
        let backends = if opengl_forced() {
            wgpu::Backends::GL
        } else {
            wgpu::Backends::VULKAN | wgpu::Backends::GL
        };
        Self::instance_with_backends(display, backends)
    }

    /// The first renderer that needs a Vulkan instance takes this one, waiting for it; later calls do nothing.
    /// Does nothing when `FLEA_GPUI_BACKEND` asks for OpenGL, so no Vulkan driver is ever loaded.
    #[cfg(not(target_family = "wasm"))]
    pub fn prewarm_vulkan_instance() {
        if opengl_forced() {
            return;
        }
        let mut slot = PREWARMED_VULKAN_INSTANCE.lock();
        if slot.is_none() {
            *slot = std::thread::Builder::new()
                .name("gpu-instance-prewarm".into())
                .spawn(Self::build_prewarmed_vulkan)
                .log_err()
                .map(Prewarmed::Pending);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn build_prewarmed_vulkan() -> PrewarmedVulkan {
        let instance = Self::instance_with_backends(None, wgpu::Backends::VULKAN);
        let device_id_filter = Self::device_id_filter();
        let mut adapters: Vec<_> =
            gpui::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        Self::sort_adapters(&mut adapters, device_id_filter, None);
        let hardware_count = adapters
            .iter()
            .filter(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
            .count();
        // On hybrid/multi-GPU hosts, adapter choice depends on the compositor GPU hint, so
        // return the prewarmed Vulkan instance only and avoid wasting a device + pipeline build
        // on the discrete GPU when the compositor renders on the integrated GPU.
        if hardware_count != 1 {
            return PrewarmedVulkan {
                instance,
                device: None,
            };
        }
        let single_hardware_gpu = true;
        let ready = adapters
            .into_iter()
            .find(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
            .and_then(|adapter| {
                let (device, queue, dual_source_blending, color_texture_format) =
                    gpui::block_on(Self::create_device(&adapter)).ok()?;
                let errors = DeviceErrorState::install(&device);
                let info = adapter.get_info();
                let uses_texture = Self::requires_texture_instance_data(&adapter);
                let pipeline_cache = (!uses_texture)
                    .then(|| {
                        DiskPipelineCache::load(
                            &device,
                            &info,
                            crate::wgpu_renderer::CACHED_SHADERS,
                        )
                    })
                    .flatten();
                let device = Arc::new(device);
                let pipelines = Arc::new(SharedPipelines::new(
                    Arc::clone(&device),
                    uses_texture,
                    pipeline_cache,
                ));
                if !uses_texture {
                    pipelines.prewarm();
                }
                Some(PrewarmedVulkanDevice {
                    adapter,
                    device,
                    queue: Arc::new(queue),
                    dual_source_blending,
                    color_texture_format,
                    errors,
                    pipelines,
                    single_hardware_gpu,
                })
            });
        PrewarmedVulkan {
            instance,
            device: ready,
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn take_prewarmed_vulkan() -> Option<PrewarmedVulkan> {
        let mut slot = PREWARMED_VULKAN_INSTANCE.lock();
        match slot.replace(Prewarmed::Taken)? {
            Prewarmed::Pending(thread) => thread.join().ok(),
            Prewarmed::Taken => None,
        }
    }

    /// Instance flags for native wgpu instances.
    /// Includes `ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER` so pre-conformance Vulkan drivers
    /// (such as Apple Silicon Mesa drivers reporting conformanceVersion 0.0.0.0) are not
    /// filtered out before surface compatibility testing.
    #[cfg(not(target_family = "wasm"))]
    fn native_instance_flags() -> wgpu::InstanceFlags {
        wgpu::InstanceFlags::default() | wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER
    }

    /// An instance limited to `backends`; each backend in the set is brought up when the instance is created.
    #[cfg(not(target_family = "wasm"))]
    pub fn instance_with_backends(
        display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>,
        backends: wgpu::Backends,
    ) -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            flags: Self::native_instance_flags(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display,
        })
    }

    pub fn check_compatible_with_surface(&self, surface: &wgpu::Surface<'_>) -> anyhow::Result<()> {
        let caps = surface.get_capabilities(&self.adapter);
        if caps.formats.is_empty() {
            let info = self.adapter.get_info();
            anyhow::bail!(
                "Adapter {:?} (backend={:?}, device={:#06x}) is not compatible with the \
                 display surface for this window.",
                info.name,
                info.backend,
                info.device,
            );
        }
        Ok(())
    }

    /// Select an adapter and create a device, testing that the surface can actually be configured.
    /// This is the only reliable way to determine compatibility on hybrid GPU systems, where
    /// adapters may report surface compatibility via get_capabilities() but fail when actually
    /// configuring (e.g., NVIDIA reporting Vulkan Wayland support but failing because the
    /// Wayland compositor runs on the Intel GPU).
    #[cfg(not(target_family = "wasm"))]
    async fn select_adapter_and_device(
        instance: &wgpu::Instance,
        device_id_filter: Option<u32>,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
        compositor_gpu: Option<&CompositorGpuHint>,
        reject_software: bool,
    ) -> anyhow::Result<(
        wgpu::Adapter,
        wgpu::Device,
        wgpu::Queue,
        bool,
        TextureFormat,
        Arc<DeviceErrorState>,
    )> {
        let mut adapters = Self::enumerate_adapters(instance).await?;

        if let Some(device_id) = device_id_filter {
            log::info!("GPUI_DEVICE_ID filter: {:#06x}", device_id);
        }

        Self::sort_adapters(&mut adapters, device_id_filter, compositor_gpu);
        if adapters
            .iter()
            .any(|adapter| is_old_software_vulkan(&adapter.get_info()))
        {
            adapters.sort_by_cached_key(|adapter| presents_nothing(adapter, surface));
        }

        // Log all available adapters (in sorted order)
        log::info!("Found {} GPU adapter(s):", adapters.len());
        for adapter in &adapters {
            let info = adapter.get_info();
            log::info!(
                "  - {} (vendor={:#06x}, device={:#06x}, backend={:?}, type={:?})",
                info.name,
                info.vendor,
                info.device,
                info.backend,
                info.device_type,
            );
        }

        // Applications often run without a logger, so the error has to say why each adapter
        // was rejected.
        let mut rejections = String::new();

        // Test each adapter by creating a device and configuring the surface
        for adapter in adapters {
            let info = adapter.get_info();

            if reject_software && info.device_type == wgpu::DeviceType::Cpu {
                log::info!(
                    "Skipping software renderer: {} ({:?})",
                    info.name,
                    info.backend
                );
                rejections.push_str(&format!(
                    "\n- {} ({:?}): skipped because it is a software renderer",
                    info.name, info.backend
                ));
                continue;
            }

            log::info!("Testing adapter: {} ({:?})...", info.name, info.backend);

            match Self::try_adapter_with_surface(&adapter, surface, config).await {
                Ok((device, queue, dual_source_blending, color_atlas_texture_format, errors)) => {
                    log::info!(
                        "Selected GPU (passed configuration test): {} ({:?})",
                        info.name,
                        info.backend
                    );
                    return Ok((
                        adapter,
                        device,
                        queue,
                        dual_source_blending,
                        color_atlas_texture_format,
                        errors,
                    ));
                }
                Err(e) => {
                    log::info!(
                        "  Adapter {} ({:?}) failed: {}, trying next...",
                        info.name,
                        info.backend,
                        e
                    );
                    // wgpu's validation errors span several lines and end with a newline.
                    let reason = format!("{e:#}");
                    rejections.push_str(&format!(
                        "\n- {} ({:?}): {}",
                        info.name,
                        info.backend,
                        reason.trim_end()
                    ));
                }
            }
        }

        anyhow::bail!("No GPU adapter found that can configure the display surface:{rejections}")
    }

    /// Lists the instance's adapters. If there are none, the error says why for each backend.
    #[cfg(not(target_family = "wasm"))]
    async fn enumerate_adapters(instance: &wgpu::Instance) -> anyhow::Result<Vec<wgpu::Adapter>> {
        let mut adapters = instance.enumerate_adapters(wgpu::Backends::all()).await;
        if adapters.is_empty() {
            // Enumeration doesn't say why it found nothing, but a failed request does.
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions::default())
                .await
                .map_err(|error| anyhow::anyhow!("No GPU adapters found: {error}"))?;
            adapters.push(adapter);
        }
        Ok(adapters)
    }

    /// Sort adapters into a single priority order. Tiers (from highest to lowest):
    ///
    /// 1. GPUI_DEVICE_ID match — explicit user override
    /// 2. Compositor GPU match — the GPU the display server is rendering on
    /// 3. Device type (Discrete > Integrated > Other > Virtual > Cpu).
    ///    "Other" ranks above "Virtual" because OpenGL seems to count as "Other".
    /// 4. Backend — prefer Vulkan/Metal/Dx12 over GL/etc.
    #[cfg(not(target_family = "wasm"))]
    fn sort_adapters(
        adapters: &mut [wgpu::Adapter],
        device_id_filter: Option<u32>,
        compositor_gpu: Option<&CompositorGpuHint>,
    ) {
        adapters.sort_by_key(|adapter| {
            let info = adapter.get_info();
            // Backends like OpenGL report device=0 for all adapters, so
            // device-based matching is only meaningful when non-zero.
            let device_known = info.device != 0;
            let user_override: u8 = match device_id_filter {
                Some(id) if device_known && info.device == id => 0,
                _ => 1,
            };
            let compositor_match: u8 = match compositor_gpu {
                Some(hint)
                    if device_known
                        && info.vendor == hint.vendor_id
                        && info.device == hint.device_id =>
                {
                    0
                }
                _ => 1,
            };
            let type_priority: u8 = match info.device_type {
                wgpu::DeviceType::DiscreteGpu => 0,
                wgpu::DeviceType::IntegratedGpu => 1,
                wgpu::DeviceType::Other => 2,
                wgpu::DeviceType::VirtualGpu => 3,
                wgpu::DeviceType::Cpu => 4,
            };
            let backend_priority: u8 = match info.backend {
                wgpu::Backend::Vulkan | wgpu::Backend::Metal | wgpu::Backend::Dx12 => 0,
                _ => 1,
            };

            (
                user_override,
                compositor_match,
                type_priority,
                backend_priority,
            )
        });
    }

    /// Try to use an adapter with a surface by creating a device and testing configuration.
    /// Returns the device and queue if successful, allowing them to be reused.
    #[cfg(not(target_family = "wasm"))]
    async fn try_adapter_with_surface(
        adapter: &wgpu::Adapter,
        surface: &wgpu::Surface<'_>,
        config: &WgpuSurfaceConfig,
    ) -> anyhow::Result<(
        wgpu::Device,
        wgpu::Queue,
        bool,
        TextureFormat,
        Arc<DeviceErrorState>,
    )> {
        let caps = surface.get_capabilities(adapter);
        if caps.formats.is_empty() {
            anyhow::bail!("no compatible surface formats");
        }
        if caps.alpha_modes.is_empty() {
            anyhow::bail!("no compatible alpha modes");
        }

        let (device, queue, dual_source_blending, color_atlas_texture_format) =
            Self::create_device(adapter).await?;
        // Installed before the test, because a device the driver loses there is reported nowhere else.
        let errors = DeviceErrorState::install(&device);
        // Test with the configuration the renderer will use, so that it doesn't need to
        // configure the surface a second time.
        let (surface_config, _, _) =
            WgpuRenderer::surface_configuration(surface, adapter, &device, config)?;
        configure_surface_checked(surface, &device, &errors, &surface_config)
            .map_err(|error| anyhow::anyhow!("surface configuration failed: {error}"))?;

        Ok((
            device,
            queue,
            dual_source_blending,
            color_atlas_texture_format,
            errors,
        ))
    }

    fn select_color_texture_format(adapter: &wgpu::Adapter) -> anyhow::Result<wgpu::TextureFormat> {
        let required_usages = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let bgra_features = adapter.get_texture_format_features(wgpu::TextureFormat::Bgra8Unorm);
        let rgba_features = adapter.get_texture_format_features(wgpu::TextureFormat::Rgba8Unorm);
        #[cfg(target_family = "wasm")]
        if adapter.get_info().backend == wgpu::Backend::Gl
            && rgba_features.allowed_usages.contains(required_usages)
        {
            return Ok(wgpu::TextureFormat::Rgba8Unorm);
        }
        if bgra_features.allowed_usages.contains(required_usages) {
            return Ok(wgpu::TextureFormat::Bgra8Unorm);
        }
        if rgba_features.allowed_usages.contains(required_usages) {
            let info = adapter.get_info();
            log::warn!(
                "Adapter {} ({:?}) does not support Bgra8Unorm atlas textures with usages {:?}; \
                 falling back to Rgba8Unorm atlas textures.",
                info.name,
                info.backend,
                required_usages,
            );
            return Ok(wgpu::TextureFormat::Rgba8Unorm);
        }

        let info = adapter.get_info();
        Err(anyhow::anyhow!(
            "Adapter {} ({:?}, device={:#06x}) does not support a usable color atlas texture \
             format with usages {:?}. Bgra8Unorm allowed usages: {:?}; \
             Rgba8Unorm allowed usages: {:?}.",
            info.name,
            info.backend,
            info.device,
            required_usages,
            bgra_features.allowed_usages,
            rgba_features.allowed_usages,
        ))
    }
    pub fn backend(&self) -> WgpuBackend {
        self.backend
    }

    pub fn uses_texture_instance_data(&self) -> bool {
        self.pipelines.uses_texture_instance_data
    }

    fn requires_texture_instance_data(adapter: &wgpu::Adapter) -> bool {
        if adapter.get_info().backend != wgpu::Backend::Gl {
            return false;
        }
        !gl_supports_instance_buffers(adapter.get_downlevel_capabilities().flags)
    }

    pub fn supports_dual_source_blending(&self) -> bool {
        self.dual_source_blending
    }

    pub fn color_texture_format(&self) -> wgpu::TextureFormat {
        self.color_texture_format
    }

    /// Returns true if the GPU device was lost (e.g., due to driver crash, suspend/resume).
    /// When this returns true, the context should be recreated.
    pub fn device_lost(&self) -> bool {
        self.errors.device_lost()
    }

    /// The device-wide error state, shared with renderers on this device.
    pub fn errors(&self) -> &Arc<DeviceErrorState> {
        &self.errors
    }
}

fn gl_supports_instance_buffers(flags: wgpu::DownlevelFlags) -> bool {
    // The path shaders bind arrays of 56-byte tiles and 40-byte curves.
    flags.contains(
        wgpu::DownlevelFlags::VERTEX_STORAGE
            | wgpu::DownlevelFlags::FRAGMENT_STORAGE
            | wgpu::DownlevelFlags::BUFFER_BINDINGS_NOT_16_BYTE_ALIGNED,
    )
}

/// Whether frames that `adapter` presents to `surface` never reach the window, although
/// configuring the surface and presenting both succeed.
///
/// Unless an X11 server offers DRI3 and shared-memory pixmaps, Mesa's software Vulkan driver
/// sends it frames with `PutImage`. Before Mesa 24.0.2 it always gave them a depth of 24,
/// which the server rejects for GPUI's windows with a depth of 32. The driver reports no
/// opaque alpha mode for windows with an alpha channel, and always reports one on Wayland.
///
/// Fixed by <https://gitlab.freedesktop.org/mesa/mesa/-/merge_requests/27605>.
/// Remove this workaround once GPUI drops support for systems with an older Mesa, such as
/// Ubuntu 22.04 and Debian 12.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn presents_nothing(adapter: &wgpu::Adapter, surface: &wgpu::Surface<'_>) -> bool {
    is_old_software_vulkan(&adapter.get_info())
        && !surface
            .get_capabilities(adapter)
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::Opaque)
}

#[cfg(not(target_family = "wasm"))]
fn is_old_software_vulkan(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Vulkan
        && info.driver == "llvmpipe"
        && mesa_version(&info.driver_info).is_some_and(|version| version < [24, 0, 2])
}

/// Reads the version out of a driver description such as `Mesa 23.2.1-1ubuntu3.1 (LLVM 15.0.7)`.
#[cfg(not(target_family = "wasm"))]
fn mesa_version(driver_info: &str) -> Option<[u32; 3]> {
    let version = driver_info.strip_prefix("Mesa ")?;
    let end = version.find(|c: char| !c.is_ascii_digit() && c != '.');
    let mut parts = version[..end.unwrap_or(version.len())].split('.');
    let mut part = || parts.next()?.parse().ok();
    Some([part()?, part()?, part()?])
}

#[cfg(not(target_family = "wasm"))]
fn parse_pci_id(id: &str) -> anyhow::Result<u32> {
    let mut id = id.trim();

    if id.starts_with("0x") || id.starts_with("0X") {
        id = &id[2..];
    }
    let is_hex_string = id.chars().all(|c| c.is_ascii_hexdigit());
    let is_4_chars = id.len() == 4;
    anyhow::ensure!(
        is_4_chars && is_hex_string,
        "Expected a 4 digit PCI ID in hexadecimal format"
    );

    u32::from_str_radix(id, 16).context("parsing PCI ID as hex")
}

/// Whether `FLEA_GPUI_BACKEND` asks for OpenGL, the way out for a machine whose Vulkan driver misbehaves.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn opengl_forced() -> bool {
    std::env::var("FLEA_GPUI_BACKEND").is_ok_and(|value| names_opengl(&value))
}

#[cfg(not(target_family = "wasm"))]
fn names_opengl(backend: &str) -> bool {
    let backend = backend.trim();
    backend.eq_ignore_ascii_case("opengl") || backend.eq_ignore_ascii_case("gl")
}

/// Whether the operator chose the Vulkan drivers to load, which may well be Lavapipe alone.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn vulkan_drivers_named() -> bool {
    names_vulkan_drivers(|name| std::env::var_os(name))
}

/// An empty variable counts as unset. Flea pins hybrid GPUs through the same variables and then sets
/// `FLEA_VK_PIN`, so its own list is not an operator's choice.
#[cfg(not(target_family = "wasm"))]
fn names_vulkan_drivers(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let is_set = |name| var(name).is_some_and(|value| !value.is_empty());
    !is_set("FLEA_VK_PIN") && (is_set("VK_DRIVER_FILES") || is_set("VK_ICD_FILENAMES"))
}

/// The backends to try for a window in order, and whether a software renderer is refused there.
///
/// Every hardware GPU is tried before any software renderer: a machine whose only Vulkan driver is
/// llvmpipe still has a hardware OpenGL driver more often than not. Vulkan drivers the operator
/// named are all accepted at once, software or not.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn backend_attempts(
    opengl_forced: bool,
    vulkan_drivers_named: bool,
) -> &'static [(wgpu::Backends, bool)] {
    const ATTEMPTS: &[(wgpu::Backends, bool)] = &[
        (wgpu::Backends::VULKAN, true),
        (wgpu::Backends::GL, true),
        (wgpu::Backends::VULKAN, false),
        (wgpu::Backends::GL, false),
    ];
    const OPENGL_ATTEMPTS: &[(wgpu::Backends, bool)] =
        &[(wgpu::Backends::GL, true), (wgpu::Backends::GL, false)];
    const NAMED_DRIVER_ATTEMPTS: &[(wgpu::Backends, bool)] = &[
        (wgpu::Backends::VULKAN, false),
        (wgpu::Backends::GL, true),
        (wgpu::Backends::GL, false),
    ];
    if opengl_forced {
        OPENGL_ATTEMPTS
    } else if vulkan_drivers_named {
        NAMED_DRIVER_ATTEMPTS
    } else {
        ATTEMPTS
    }
}

#[cfg(not(target_family = "wasm"))]
fn should_defer_initial_configure(
    single_hardware_gpu: bool,
    compositor_gpu: Option<CompositorGpuHint>,
    adapter_vendor: u32,
    adapter_device: u32,
) -> bool {
    single_hardware_gpu
        && adapter_device != 0
        && compositor_gpu.is_some_and(|hint| {
            hint.vendor_id == adapter_vendor && hint.device_id == adapter_device
        })
}

/// The latest failure of each backend that was tried for a window.
///
/// A backend's software pass tests every adapter its hardware pass did, so its error replaces the
/// earlier one.
#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
pub(crate) struct BackendFailures(Vec<(wgpu::Backends, anyhow::Error)>);

#[cfg(not(target_family = "wasm"))]
impl BackendFailures {
    pub(crate) fn record(&mut self, backends: wgpu::Backends, error: anyhow::Error) {
        match self.0.iter_mut().find(|(tried, _)| *tried == backends) {
            Some((_, last)) => *last = error,
            None => self.0.push((backends, error)),
        }
    }

    pub(crate) fn into_error(self) -> anyhow::Error {
        if self.0.is_empty() {
            return anyhow::anyhow!("no GPU backend was tried");
        }
        let mut message = String::from("No GPU backend can draw this window");
        for (backends, error) in self.0 {
            let names: Vec<_> = backends.iter_names().map(|(name, _)| name).collect();
            message.push_str(&format!("\n{}: {error:#}", names.join(", ")));
        }
        anyhow::anyhow!(message)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_family = "wasm"))]
    use super::{
        BackendFailures, WgpuContext, backend_attempts, is_old_software_vulkan, mesa_version,
        names_opengl, names_vulkan_drivers, should_defer_initial_configure,
    };
    use super::{CompositorGpuHint, DeviceErrorState, parse_pci_id};
    #[cfg(not(target_family = "wasm"))]
    use crate::WgpuSurfaceConfig;
    #[cfg(not(target_family = "wasm"))]
    use gpui::{DevicePixels, size};
    #[cfg(not(target_family = "wasm"))]
    use raw_window_handle::{RawDisplayHandle, RawWindowHandle, WebDisplayHandle, WebWindowHandle};

    #[test]
    fn gl_requires_texture_instances_for_16_byte_only_bindings() {
        use super::gl_supports_instance_buffers;
        use wgpu::DownlevelFlags as Flags;

        let storage = Flags::VERTEX_STORAGE | Flags::FRAGMENT_STORAGE;
        assert!(!gl_supports_instance_buffers(storage));
        assert!(gl_supports_instance_buffers(
            storage | Flags::BUFFER_BINDINGS_NOT_16_BYTE_ALIGNED
        ));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn only_old_mesa_software_vulkan_is_a_last_resort() {
        let old = |backend, driver: &str, driver_info: &str| {
            is_old_software_vulkan(&wgpu::AdapterInfo {
                backend,
                driver: driver.into(),
                driver_info: driver_info.into(),
                ..wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, backend)
            })
        };
        let ubuntu_22_04 = "Mesa 23.2.1-1ubuntu3.1~22.04.4 (LLVM 15.0.7)";
        assert!(old(wgpu::Backend::Vulkan, "llvmpipe", ubuntu_22_04));
        assert!(old(wgpu::Backend::Vulkan, "llvmpipe", "Mesa 24.0.1"));
        assert!(!old(wgpu::Backend::Vulkan, "llvmpipe", "Mesa 24.0.2"));
        assert!(!old(wgpu::Backend::Vulkan, "radv", ubuntu_22_04));
        assert!(!old(wgpu::Backend::Gl, "llvmpipe", ubuntu_22_04));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn mesa_versions_are_read_from_the_driver_info() {
        assert_eq!(mesa_version("Mesa 22.3.6 (LLVM 15.0.6)"), Some([22, 3, 6]));
        assert_eq!(mesa_version("Mesa 24.0.2"), Some([24, 0, 2]));
        assert_eq!(mesa_version("Mesa 24.0.0-rc2 (git-1234)"), Some([24, 0, 0]));
        assert_eq!(mesa_version("550.54.14"), None);
        assert_eq!(mesa_version("Mesa"), None);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn backend_override_accepts_both_opengl_names_in_any_case() {
        for name in ["opengl", "gl", "OpenGL", "GL", " gl "] {
            assert!(names_opengl(name), "{name:?}");
        }
        for name in ["", "vulkan", "gles", "opengl4", "auto"] {
            assert!(!names_opengl(name), "{name:?}");
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn every_hardware_backend_is_tried_before_a_software_renderer() {
        use wgpu::Backends;
        assert_eq!(
            backend_attempts(false, false),
            [
                (Backends::VULKAN, true),
                (Backends::GL, true),
                (Backends::VULKAN, false),
                (Backends::GL, false),
            ]
        );
        for vulkan_drivers_named in [false, true] {
            assert_eq!(
                backend_attempts(true, vulkan_drivers_named),
                [(Backends::GL, true), (Backends::GL, false)]
            );
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_vulkan_driver_the_operator_named_is_used_even_when_it_is_software() {
        let named = |vars: &[(&str, &str)]| {
            names_vulkan_drivers(|name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.into())
            })
        };
        let lavapipe = "/usr/share/vulkan/icd.d/lvp_icd.x86_64.json";
        assert!(named(&[("VK_DRIVER_FILES", lavapipe)]));
        assert!(named(&[("VK_ICD_FILENAMES", lavapipe)]));
        assert!(named(&[("VK_DRIVER_FILES", lavapipe), ("FLEA_VK_PIN", "")]));
        assert!(!named(&[]));
        assert!(!named(&[("VK_DRIVER_FILES", ""), ("VK_ICD_FILENAMES", "")]));
        assert!(
            !named(&[("VK_DRIVER_FILES", lavapipe), ("FLEA_VK_PIN", "1")]),
            "Flea's own pin for a hybrid GPU is not the operator's choice"
        );

        assert_eq!(
            backend_attempts(false, true)[0],
            (wgpu::Backends::VULKAN, false),
            "hardware OpenGL replaced the driver the operator named"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn defer_initial_configure_requires_single_gpu_and_matching_hint() {
        let intel = CompositorGpuHint {
            vendor_id: 0x8086,
            device_id: 0x3e92,
        };
        let nvidia = CompositorGpuHint {
            vendor_id: 0x10de,
            device_id: 0x2684,
        };
        assert!(should_defer_initial_configure(
            true,
            Some(intel),
            0x8086,
            0x3e92
        ));
        // Missing compositor hint (e.g. no dmabuf v4 or hybrid laptop with one Vulkan driver) must not defer.
        assert!(!should_defer_initial_configure(true, None, 0x8086, 0x3e92));
        // Mismatched hint must not defer.
        assert!(!should_defer_initial_configure(
            true,
            Some(nvidia),
            0x8086,
            0x3e92
        ));
        // Multi-GPU host must not defer.
        assert!(!should_defer_initial_configure(
            false,
            Some(intel),
            0x8086,
            0x3e92
        ));
        // Zero PCI device ID (unknown/virtual adapter) must not defer.
        assert!(!should_defer_initial_configure(
            true,
            Some(intel),
            0x8086,
            0
        ));
    }

    #[test]
    fn device_errors_are_observed_independently() {
        let errors = DeviceErrorState::default();
        let mut first = 0;
        let mut second = 0;
        assert_eq!(errors.observe_error(&mut first), None);
        errors.record("first".into());
        assert_eq!(errors.observe_error(&mut first).as_deref(), Some("first"));
        assert_eq!(errors.observe_error(&mut first), None);
        assert_eq!(errors.observe_error(&mut second).as_deref(), Some("first"));
        assert_eq!(errors.observe_error(&mut second), None);

        errors.record("second".into());
        assert_eq!(errors.observe_error(&mut second).as_deref(), Some("second"));
        assert_eq!(errors.observe_error(&mut first).as_deref(), Some("second"));
        assert_eq!(errors.observe_error(&mut first), None);
        assert_eq!(errors.observe_error(&mut second), None);
    }

    #[test]
    fn device_errors_coalesce_and_new_observers_see_latest() {
        let errors = DeviceErrorState::default();
        errors.record("older".into());
        errors.record("latest".into());
        let mut generation = 0;
        assert_eq!(
            errors.observe_error(&mut generation).as_deref(),
            Some("latest")
        );
        assert_eq!(errors.observe_error(&mut generation), None);

        let replacement = DeviceErrorState::default();
        replacement.record("replacement".into());
        generation = 0;
        assert_eq!(
            replacement.observe_error(&mut generation).as_deref(),
            Some("replacement")
        );
        assert_eq!(replacement.observe_error(&mut generation), None);
    }

    /// An instance with only wgpu's no-op backend. When enabled, the backend lists one software
    /// adapter, which can't present to any surface.
    #[cfg(not(target_family = "wasm"))]
    fn noop_instance(enable: bool) -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions {
                    enable,
                    device_type: Some(wgpu::DeviceType::Cpu),
                    ..Default::default()
                },
                ..Default::default()
            },
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        })
    }

    #[cfg(not(target_family = "wasm"))]
    fn noop_surface(instance: &wgpu::Instance) -> wgpu::Surface<'static> {
        // SAFETY: The instance only has the no-op backend, which never reads the handles.
        unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(RawDisplayHandle::Web(WebDisplayHandle::new())),
                raw_window_handle: RawWindowHandle::Web(WebWindowHandle::new(0)),
            })
        }
        .unwrap()
    }

    #[cfg(not(target_family = "wasm"))]
    const SURFACE_CONFIG: WgpuSurfaceConfig = WgpuSurfaceConfig {
        size: size(DevicePixels(1), DevicePixels(1)),
        transparent: false,
        preferred_present_mode: None,
        desired_maximum_frame_latency: 2,
    };

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn selection_error_says_why_each_adapter_failed() {
        let instance = noop_instance(true);
        let surface = noop_surface(&instance);
        let error = WgpuContext::new(instance, &surface, &SURFACE_CONFIG, None)
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "No GPU adapter found that can configure the display surface:\n\
             - noop wgpu backend (Noop): no compatible surface formats"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn selection_error_lists_skipped_software_adapters() {
        let instance = noop_instance(true);
        let surface = noop_surface(&instance);
        let error = WgpuContext::new_rejecting_software(instance, &surface, &SURFACE_CONFIG, None)
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "No GPU adapter found that can configure the display surface:\n\
             - noop wgpu backend (Noop): skipped because it is a software renderer"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn selection_error_says_why_backends_have_no_adapters() {
        let error = gpui::block_on(WgpuContext::enumerate_adapters(&noop_instance(false)))
            .err()
            .unwrap()
            .to_string();
        assert!(error.starts_with("No GPU adapters found: "), "{error}");
        assert!(error.contains("noop not explicitly enabled"), "{error}");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn window_error_keeps_the_last_failure_of_every_backend() {
        use wgpu::Backends;
        let mut failures = BackendFailures::default();
        for (backends, error) in [
            (Backends::VULKAN, "software skipped"),
            (Backends::GL, "no EGL display"),
            (Backends::VULKAN, "no compatible formats"),
        ] {
            failures.record(backends, anyhow::anyhow!(error));
        }
        assert_eq!(
            failures.into_error().to_string(),
            "No GPU backend can draw this window\n\
             VULKAN: no compatible formats\n\
             GL: no EGL display"
        );
        assert_eq!(
            BackendFailures::default().into_error().to_string(),
            "no GPU backend was tried"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn native_instance_flags_allows_noncompliant_adapters() {
        assert!(
            WgpuContext::native_instance_flags()
                .contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER)
        );
    }

    #[test]
    fn test_parse_device_id() {
        assert!(parse_pci_id("0xABCD").is_ok());
        assert!(parse_pci_id("ABCD").is_ok());
        assert!(parse_pci_id("abcd").is_ok());
        assert!(parse_pci_id("1234").is_ok());
        assert!(parse_pci_id("123").is_err());
        assert_eq!(
            parse_pci_id(&format!("{:x}", 0x1234)).unwrap(),
            parse_pci_id(&format!("{:X}", 0x1234)).unwrap(),
        );

        assert_eq!(
            parse_pci_id(&format!("{:#x}", 0x1234)).unwrap(),
            parse_pci_id(&format!("{:#X}", 0x1234)).unwrap(),
        );
    }
}
