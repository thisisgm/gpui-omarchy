//! Draws the backdrop blurs of a scene with a dual filter.
//!
//! A pass can't read what it draws into, so a frame with a blur is drawn into a texture that is
//! copied to the window at the end. At each blur, the part of that texture around it is halved in
//! size a few times, doubled as often, and drawn back within the bounds of the blur. All of this
//! is created by the first frame that has a blur, and let go by the first one that has none.

use super::*;
use gpui::{BackdropBlur, BackdropBlurKernel};

pub(super) const SHADER: &str = include_str!("../shaders_backdrop_blur.wgsl");

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub(super) const ENTRY_POINTS: [&str; 6] = [
    "vs_blur",
    "fs_downsample",
    "fs_upsample",
    "fs_erase",
    "fs_composite",
    "fs_copy",
];

/// `BlurParams` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlurParams {
    target_rect: [f32; 4],
    target_size: [f32; 2],
    source_texel: [f32; 2],
    source_offset: [f32; 2],
    source_scale: f32,
    tap_offset: f32,
    source_limits: [f32; 4],
    bounds: PodBounds,
    content_mask: PodBounds,
    corner_radii: [f32; 4],
    opacity: f32,
    pad: [f32; 3],
}

/// The pipelines for one target format, which all windows of a device share.
pub(super) struct BackdropBlurPipelines {
    target_format: wgpu::TextureFormat,
    params_layout: wgpu::BindGroupLayout,
    downsample: wgpu::RenderPipeline,
    upsample: wgpu::RenderPipeline,
    erase: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    copy: wgpu::RenderPipeline,
}

impl SharedPipelines {
    /// The blur pipelines for `target_format`, built on first use.
    fn backdrop_blur(&self, target_format: wgpu::TextureFormat) -> Arc<BackdropBlurPipelines> {
        let mut built = self.backdrop_blurs.lock();
        if let Some(pipelines) = built
            .iter()
            .find(|pipelines| pipelines.target_format == target_format)
        {
            return Arc::clone(pipelines);
        }
        let pipelines = Arc::new(self.create_backdrop_blur_pipelines(target_format));
        built.push(Arc::clone(&pipelines));
        pipelines
    }

    fn create_backdrop_blur_pipelines(
        &self,
        target_format: wgpu::TextureFormat,
    ) -> BackdropBlurPipelines {
        let device = &self.device;
        let module = create_shader_module(device);
        let params_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_blur_params_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size_of::<BlurParams>() as u64),
                },
                count: None,
            }],
        });
        let blend = |src_factor, dst_factor| {
            let component = wgpu::BlendComponent {
                src_factor,
                dst_factor,
                operation: wgpu::BlendOperation::Add,
            };
            Some(wgpu::BlendState {
                color: component,
                alpha: component,
            })
        };
        let pipeline = |name: &str, fragment_entry: &str, blend: Option<wgpu::BlendState>| {
            create_render_pipeline(
                device,
                name,
                "vs_blur",
                fragment_entry,
                &params_layout,
                &self.layouts.texture,
                None,
                wgpu::PrimitiveTopology::TriangleStrip,
                &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                None,
                &module,
                self.disk_cache(),
            )
        };
        let erase = blend(wgpu::BlendFactor::Zero, wgpu::BlendFactor::OneMinusSrcAlpha);
        let add = blend(wgpu::BlendFactor::One, wgpu::BlendFactor::One);
        let pipelines = BackdropBlurPipelines {
            target_format,
            downsample: pipeline("backdrop_blur_downsample", "fs_downsample", None),
            upsample: pipeline("backdrop_blur_upsample", "fs_upsample", None),
            erase: pipeline("backdrop_blur_erase", "fs_erase", erase),
            composite: pipeline("backdrop_blur_composite", "fs_composite", add),
            copy: pipeline("backdrop_blur_copy", "fs_copy", None),
            params_layout,
        };
        #[cfg(not(target_family = "wasm"))]
        if let Some(cache) = &self.disk_cache {
            cache.record(PipelineVariant {
                target_format,
                depth_prepass: false,
                kind: PipelineKind::BackdropBlur,
            });
        }
        pipelines
    }

    #[cfg(test)]
    pub(super) fn built_backdrop_blurs(&self) -> usize {
        self.backdrop_blurs.lock().len()
    }
}

fn create_shader_module(device: &wgpu::Device) -> wgpu::ShaderModule {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if device
        .features()
        .contains(wgpu::Features::PASSTHROUGH_SHADERS)
    {
        use std::borrow::Cow;
        let entry_points = ENTRY_POINTS.map(|name| wgpu::PassthroughShaderEntryPoint {
            name: Cow::Borrowed(name),
            workgroup_size: (0, 0, 0),
        });
        // SAFETY: backdrop_blur_shaders.spv is compiled and validated at build time from SHADER by
        // the workspace naga version for Vulkan SPIR-V 1.0.
        return unsafe {
            device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
                label: Some("gpui_backdrop_blur_shaders_spirv"),
                entry_points: Cow::Borrowed(&entry_points),
                spirv: Some(Cow::Borrowed(wgpu::include_spirv_source!(concat!(
                    env!("OUT_DIR"),
                    "/backdrop_blur_shaders.spv"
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
        label: Some("gpui_backdrop_blur_shaders"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    })
}

/// An area of a texture, in whole texels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TexelRect {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl TexelRect {
    fn width(&self) -> u32 {
        self.right - self.left
    }

    fn height(&self) -> u32 {
        self.bottom - self.top
    }

    fn edges(&self) -> [f32; 4] {
        [self.left, self.top, self.right, self.bottom].map(|edge| edge as f32)
    }
}

/// Which pixels a blur reads and which it draws.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BlurPlan {
    kernel: BackdropBlurKernel,
    drawn: TexelRect,
    /// What is drawn and the reach of the blur around it, within the frame. It starts at a whole
    /// texel of the smallest level, so texels stay where they are when the blur moves.
    region: TexelRect,
    /// The first of the parameters for the passes of this blur.
    first_params: u32,
}

impl BlurPlan {
    /// `None` if nothing of the blur is inside the frame.
    fn new(blur: &BackdropBlur, size: Size<DevicePixels>) -> Option<Self> {
        let shown = blur.bounds.intersect(&blur.content_mask.bounds);
        let edges = [
            shown.left().0.floor(),
            shown.top().0.floor(),
            shown.right().0.ceil(),
            shown.bottom().0.ceil(),
        ];
        if edges.iter().any(|edge| edge.is_nan()) || blur.opacity.is_nan() || blur.opacity <= 0. {
            return None;
        }
        let (width, height) = (size.width.0 as u32, size.height.0 as u32);
        let [left, top, right, bottom] = edges.map(|edge| edge.max(0.) as u32);
        let drawn = TexelRect {
            left,
            top,
            right: right.min(width),
            bottom: bottom.min(height),
        };
        if drawn.left >= drawn.right || drawn.top >= drawn.bottom {
            return None;
        }
        let kernel = blur.kernel();
        let reach = kernel.reach() as u32;
        let texel = 1_u32 << kernel.levels;
        let start = |edge: u32| edge.saturating_sub(reach) / texel * texel;
        let end = |edge: u32, limit: u32| (edge + reach).next_multiple_of(texel).min(limit);
        Some(Self {
            kernel,
            drawn,
            region: TexelRect {
                left: start(drawn.left),
                top: start(drawn.top),
                right: end(drawn.right, width),
                bottom: end(drawn.bottom, height),
            },
            first_params: 0,
        })
    }

    /// The texels of `level` that cover the region, if the level covers the whole frame.
    fn level(&self, level: u32) -> TexelRect {
        let texel = 1_u32 << level;
        TexelRect {
            left: self.region.left / texel,
            top: self.region.top / texel,
            right: self.region.right.div_ceil(texel),
            bottom: self.region.bottom.div_ceil(texel),
        }
    }

    /// The passes that go down a level, those that go up again, and the draw into the frame.
    fn params_count(&self) -> u32 {
        2 * self.kernel.levels
    }

    fn downsample_params(&self, to_level: u32) -> u32 {
        self.first_params + to_level - 1
    }

    fn upsample_params(&self, to_level: u32) -> u32 {
        self.first_params + self.kernel.levels + to_level
    }
}

/// Whether anything of a blur is drawn into a frame of this size.
pub(crate) fn shows_blur(blur: &BackdropBlur, size: Size<DevicePixels>) -> bool {
    BlurPlan::new(blur, size).is_some()
}

/// A texture that is drawn into and read.
struct BlurTexture {
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

impl BlurTexture {
    fn new(
        resources: &WgpuResources,
        label: &str,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let device = &resources.device;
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
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &resources.shared_pipelines.layouts.texture,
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
        Self {
            view,
            bind_group,
            width,
            height,
        }
    }
}

/// The parameters of every pass of a frame, each at an offset that a uniform can be bound at.
struct ParamsBuffer {
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    capacity: u32,
}

impl ParamsBuffer {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        capacity: u32,
        stride: u32,
    ) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop_blur_params"),
            size: u64::from(capacity) * u64::from(stride),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop_blur_params"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(size_of::<BlurParams>() as u64),
                }),
            }],
        });
        Self {
            buffer,
            bind_group,
            capacity,
        }
    }
}

/// What a renderer needs to draw the blurs of a frame.
pub(super) struct BackdropBlurs {
    pipelines: Arc<BackdropBlurPipelines>,
    /// What the frame is drawn into, in place of the window.
    frame: BlurTexture,
    /// The content at half the size, a quarter and so on. All blurs of a frame use the same ones.
    levels: Vec<BlurTexture>,
    params: ParamsBuffer,
    params_stride: u32,
    staging: Vec<u8>,
    /// One for each blur of the scene, or `None` for those that don't show.
    plans: Vec<Option<BlurPlan>>,
}

impl WgpuRendererCore {
    /// Gets what the blurs of `scene` need, or lets go of what earlier ones needed if there are
    /// none. The result goes back into `self.backdrop_blurs` after the frame.
    pub(super) fn prepare_backdrop_blurs(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Option<BackdropBlurs> {
        if !scene
            .backdrop_blurs
            .iter()
            .any(|blur| shows_blur(blur, size))
        {
            self.release_backdrop_blurs();
            return None;
        }
        let (width, height) = (size.width.0 as u32, size.height.0 as u32);
        let fits = |blurs: &BackdropBlurs| {
            blurs.pipelines.target_format == self.target_format
                && (blurs.frame.width, blurs.frame.height) == (width, height)
        };
        let mut blurs = match self.backdrop_blurs.take().filter(fits) {
            Some(blurs) => blurs,
            None => BackdropBlurs::new(&self.resources, self.target_format, width, height),
        };
        blurs.plan(&self.resources, scene, size);
        Some(blurs)
    }

    /// Lets go of the textures. The pipelines stay, as other windows may use them.
    pub(super) fn release_backdrop_blurs(&mut self) {
        if self.backdrop_blurs.take().is_some() {
            // They are freed when the device is next polled, and an idle window never does.
            #[cfg(not(target_family = "wasm"))]
            self.atlas.schedule_reclaim_poll();
        }
    }
}

impl BackdropBlurs {
    fn new(
        resources: &WgpuResources,
        target_format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let device = &resources.device;
        let pipelines = resources.shared_pipelines.backdrop_blur(target_format);
        let params_stride = (size_of::<BlurParams>() as u32)
            .next_multiple_of(device.limits().min_uniform_buffer_offset_alignment);
        let capacity = 1 + 2 * BackdropBlurKernel::MAX_LEVELS;
        let label = "backdrop_blur_frame";
        Self {
            frame: BlurTexture::new(resources, label, target_format, width, height),
            levels: Vec::new(),
            params: ParamsBuffer::new(device, &pipelines.params_layout, capacity, params_stride),
            params_stride,
            staging: Vec::new(),
            plans: Vec::new(),
            pipelines,
        }
    }

    /// What the frame has to be drawn into.
    pub(super) fn frame_view(&self) -> &wgpu::TextureView {
        &self.frame.view
    }

    /// Sizes the levels for the blurs of `scene` and uploads the parameters of their passes.
    fn plan(&mut self, resources: &WgpuResources, scene: &Scene, size: Size<DevicePixels>) {
        self.plans.clear();
        // The copy to the window comes first.
        let mut params_count = 1;
        for blur in &scene.backdrop_blurs {
            let plan = BlurPlan::new(blur, size).map(|plan| BlurPlan {
                first_params: params_count,
                ..plan
            });
            if let Some(plan) = &plan {
                params_count += plan.params_count();
                for level in 1..=plan.kernel.levels {
                    let rect = plan.level(level);
                    self.reserve_level(resources, level, rect.width(), rect.height());
                }
            }
            self.plans.push(plan);
        }

        self.staging.clear();
        let frame_size = [self.frame.width, self.frame.height].map(|size| size as f32);
        self.push_params(BlurParams {
            target_rect: [0., 0., frame_size[0], frame_size[1]],
            target_size: frame_size,
            ..BlurParams::zeroed()
        });
        for (index, blur) in scene.backdrop_blurs.iter().enumerate() {
            if let Some(plan) = self.plans[index] {
                self.push_blur_params(blur, &plan, frame_size);
            }
        }

        if params_count > self.params.capacity {
            self.params = ParamsBuffer::new(
                &resources.device,
                &self.pipelines.params_layout,
                params_count.next_power_of_two(),
                self.params_stride,
            );
        }
        resources
            .queue
            .write_buffer(&self.params.buffer, 0, &self.staging);
    }

    fn reserve_level(&mut self, resources: &WgpuResources, level: u32, width: u32, height: u32) {
        let index = level as usize - 1;
        let held = self.levels.get(index);
        let (held_width, held_height) = held.map_or((0, 0), |held| (held.width, held.height));
        if width <= held_width && height <= held_height {
            return;
        }
        // A power of two divides positions without rounding. So a blur looks the same whatever
        // size the others need, and it stays out of the damage when they change.
        let limit = resources.device.limits().max_texture_dimension_2d;
        let grown = |needed: u32, held: u32| needed.next_power_of_two().min(limit).max(held);
        let texture = BlurTexture::new(
            resources,
            "backdrop_blur_level",
            self.pipelines.target_format,
            grown(width, held_width),
            grown(height, held_height),
        );
        // The levels of a blur are reserved from the first on, so there is never a gap.
        match self.levels.get_mut(index) {
            Some(held) => *held = texture,
            None => self.levels.push(texture),
        }
    }

    fn push_params(&mut self, params: BlurParams) {
        self.staging.extend_from_slice(bytemuck::bytes_of(&params));
        let aligned = self
            .staging
            .len()
            .next_multiple_of(self.params_stride as usize);
        self.staging.resize(aligned, 0);
    }

    fn push_blur_params(&mut self, blur: &BackdropBlur, plan: &BlurPlan, frame_size: [f32; 2]) {
        let levels = plan.kernel.levels;
        // What a pass from one level to another reads and draws. A level starts at the first texel
        // of its texture, and the frame has the whole window.
        let filter = |blurs: &Self, from: u32, to: u32| {
            let origin = |level: u32| match level {
                0 => [0., 0.],
                _ => [plan.level(level).left as f32, plan.level(level).top as f32],
            };
            let within = |level: u32| {
                let ([x, y], [left, top, right, bottom]) =
                    (origin(level), plan.level(level).edges());
                [left - x, top - y, right - x, bottom - y]
            };
            let size = |level: u32| match level {
                0 => frame_size,
                _ => {
                    let texture = &blurs.levels[level as usize - 1];
                    [texture.width as f32, texture.height as f32]
                }
            };
            let scale = if from < to { 2. } else { 0.5 };
            let (source, target) = (origin(from), origin(to));
            let [left, top, right, bottom] = within(from);
            BlurParams {
                target_rect: within(to),
                target_size: size(to),
                source_texel: size(from).map(f32::recip),
                source_offset: [target[0] * scale - source[0], target[1] * scale - source[1]],
                source_scale: scale,
                tap_offset: plan.kernel.tap_offset,
                source_limits: [left + 0.5, top + 0.5, right - 0.5, bottom - 0.5],
                ..BlurParams::zeroed()
            }
        };
        for to in 1..=levels {
            self.push_params(filter(self, to - 1, to));
        }
        let radii = &blur.corner_radii;
        self.push_params(BlurParams {
            target_rect: plan.drawn.edges(),
            bounds: blur.bounds.into(),
            content_mask: blur.content_mask.bounds.into(),
            corner_radii: [
                radii.top_left.0,
                radii.top_right.0,
                radii.bottom_right.0,
                radii.bottom_left.0,
            ],
            opacity: blur.opacity.min(1.) * plan.kernel.strength,
            ..filter(self, 1, 0)
        });
        for to in 1..levels {
            self.push_params(filter(self, to + 1, to));
        }
    }

    /// Whether the blur at `index` in the scene shows anything.
    pub(super) fn shows(&self, index: usize) -> bool {
        self.plans[index].is_some()
    }

    /// Blurs what the frame shows so far around the blur at `index`.
    pub(super) fn filter(
        &self,
        index: usize,
        encoder: &mut wgpu::CommandEncoder,
        queries: &mut Option<&mut (dyn FrameQueries + 'static)>,
    ) {
        let Some(plan) = &self.plans[index] else {
            return;
        };
        let mut run = |pipeline, params, source: &BlurTexture, to: u32| {
            let target = &self.levels[to as usize - 1];
            self.run_pass(encoder, pipeline, params, source, &target.view, queries);
        };
        for to in 1..=plan.kernel.levels {
            let source = match to {
                1 => &self.frame,
                _ => &self.levels[to as usize - 2],
            };
            run(
                &self.pipelines.downsample,
                plan.downsample_params(to),
                source,
                to,
            );
        }
        for to in (1..plan.kernel.levels).rev() {
            run(
                &self.pipelines.upsample,
                plan.upsample_params(to),
                &self.levels[to as usize],
                to,
            );
        }
    }

    /// Draws the blur at `index` into the frame. This replaces the first two bind groups.
    pub(super) fn composite(&self, index: usize, pass: &mut wgpu::RenderPass<'_>) {
        let Some(plan) = &self.plans[index] else {
            return;
        };
        self.bind(pass, plan.upsample_params(0), &self.levels[0]);
        pass.set_pipeline(&self.pipelines.erase);
        pass.draw(0..4, 0..1);
        pass.set_pipeline(&self.pipelines.composite);
        pass.draw(0..4, 0..1);
    }

    /// Copies the finished frame to the window.
    pub(super) fn copy_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        queries: &mut Option<&mut (dyn FrameQueries + 'static)>,
    ) {
        let copy = &self.pipelines.copy;
        self.run_pass(encoder, copy, 0, &self.frame, target, queries);
    }

    fn run_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        params: u32,
        source: &BlurTexture,
        target: &wgpu::TextureView,
        queries: &mut Option<&mut (dyn FrameQueries + 'static)>,
    ) {
        let load = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        let mut pass = begin_pass(encoder, "backdrop_blur_pass", target, load, None, queries);
        self.bind(&mut pass, params, source);
        pass.set_pipeline(pipeline);
        pass.draw(0..4, 0..1);
        if let Some(queries) = queries.as_deref_mut() {
            queries.pass_ending(&mut pass);
        }
    }

    fn bind(&self, pass: &mut wgpu::RenderPass<'_>, params: u32, source: &BlurTexture) {
        let offset = params * self.params_stride;
        pass.set_bind_group(0, &self.params.bind_group, &[offset]);
        pass.set_bind_group(1, &source.bind_group, &[]);
    }

    /// The sizes of the textures, the frame first.
    #[cfg(test)]
    pub(super) fn texture_sizes(&self) -> Vec<(u32, u32)> {
        std::iter::once(&self.frame)
            .chain(&self.levels)
            .map(|texture| (texture.width, texture.height))
            .collect()
    }
}
