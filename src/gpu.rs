use crate::spec::Blend;
use anyhow::{Result, anyhow, bail};
use bytemuck::{Pod, Zeroable};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use wgpu::{BindingResource, BindingType, BufferUsages, TextureUsages};

const TARGET: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
pub struct Inst {
    pub m: [f32; 4],
    pub t_size: [f32; 4],
    pub uv: [f32; 4],
    pub color: [f32; 4],
    pub clip_m: [f32; 4],
    pub clip_t: [f32; 4],
    pub lbox: [f32; 4],
    pub reveal: [f32; 4],
    pub mask_r: [f32; 4],
    pub params: [f32; 4],
}

/// A texture and the bind group that draws it. Clones share the pixels.
#[derive(Clone)]
pub struct Texture {
    pixels: wgpu::Texture,
    view: wgpu::TextureView,
    bind: wgpu::BindGroup,
}

impl PartialEq for Texture {
    fn eq(&self, other: &Texture) -> bool {
        self.bind == other.bind
    }
}

/// A render target: the composition, or an isolated group's own layer.
#[derive(Clone)]
pub struct Target {
    pub texture: Texture,
    /// What shaders read as what's below them, when any do.
    pub backdrop: Option<Texture>,
    globals: wgpu::BindGroup,
}

/// A shader layer compiled for the blend it draws with.
pub struct Program {
    pipelines: Vec<wgpu::RenderPipeline>,
    bind: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
}

/// One shader layer's uniforms (must match `U` in `shader_layer.wgsl`).
pub type Uniforms = [f32; 20 + 16 * 4];

/// One step of drawing into a target.
pub enum Op {
    Pass(Vec<Draw>),
    CopyTo(Texture),
    Isolate { target: Target, ops: Vec<Op> },
}

pub enum Draw {
    Quads { blend: Blend, texture: Texture, mask: Texture, instances: Range<u32> },
    Shader(Rc<Program>),
}

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    pub max_texture: u32,
    pub white: Texture,
    kit: Kit,
    composite: [Vec<wgpu::RenderPipeline>; 4],
    instances: wgpu::Buffer,
}

/// The layouts and sampler that textures, targets and programs are built with.
struct Kit {
    sampler: wgpu::Sampler,
    globals: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    shader: wgpu::BindGroupLayout,
}

impl Kit {
    fn new(device: &wgpu::Device) -> Kit {
        let layout = |label, types: &[BindingType]| {
            let visibility = wgpu::ShaderStages::VERTEX_FRAGMENT;
            let entry = |(ty, binding): (&BindingType, u32)| wgpu::BindGroupLayoutEntry {
                binding,
                visibility,
                ty: *ty,
                count: None,
            };
            let entries: Vec<_> = types.iter().zip(0..).map(entry).collect();
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries: &entries })
        };
        let texture = BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let uniform = BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let sampler = BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        Kit {
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("linear"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            }),
            globals: layout("globals", &[uniform, sampler]),
            texture: layout("texture", &[texture]),
            shader: layout("shader layer", &[uniform, texture, sampler]),
        }
    }

    fn texture(
        &self,
        device: &wgpu::Device,
        label: &str,
        format: wgpu::TextureFormat,
        (size, levels): (wgpu::Extent3d, u32),
    ) -> Texture {
        let drawn_into = TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_DST
                | if format == TARGET { drawn_into } else { TextureUsages::empty() },
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = bind_group(device, &self.texture, &[BindingResource::TextureView(&view)]);
        Texture { pixels: texture, view, bind }
    }
}

fn bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, resources: &[BindingResource]) -> wgpu::BindGroup {
    let entries: Vec<_> = resources
        .iter()
        .zip(0..)
        .map(|(resource, binding)| wgpu::BindGroupEntry { binding, resource: resource.clone() })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries })
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d { width, height, depth_or_array_layers: 1 }
}

const BLENDS: [Blend; 4] = [Blend::Normal, Blend::Add, Blend::Multiply, Blend::Screen];

fn blend_states(b: Blend) -> Vec<wgpu::BlendState> {
    use wgpu::{BlendComponent as C, BlendFactor as F, BlendOperation as O};
    let c = |src_factor, dst_factor| C { src_factor, dst_factor, operation: O::Add };
    let over = c(F::One, F::OneMinusSrcAlpha);
    match b {
        Blend::Normal => vec![wgpu::BlendState { color: over, alpha: over }],
        Blend::Add => vec![wgpu::BlendState { color: c(F::One, F::One), alpha: c(F::One, F::One) }],
        Blend::Screen => vec![wgpu::BlendState { color: c(F::One, F::OneMinusSrc), alpha: over }],
        Blend::Multiply => {
            let multiply_holding_alpha =
                wgpu::BlendState { color: c(F::Dst, F::OneMinusSrcAlpha), alpha: c(F::Zero, F::One) };
            let source_where_nothing_was_below =
                wgpu::BlendState { color: c(F::OneMinusDstAlpha, F::One), alpha: c(F::OneMinusDstAlpha, F::One) };
            vec![multiply_holding_alpha, source_where_nothing_was_below]
        }
    }
}

/// Check WGSL with naga so a bad shader is a readable error instead of a crash.
pub fn check_wgsl(src: &str, what: &str) -> Result<()> {
    use wgpu::naga;
    let module = naga::front::wgsl::parse_str(src).map_err(|e| anyhow!("{what}: {}", e.emit_to_string(src)))?;
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .map_err(|e| anyhow!("{what}: {}", e.emit_to_string(src)))?;
    Ok(())
}

fn request_device() -> Result<(wgpu::Device, wgpu::Queue, wgpu::AdapterInfo, wgpu::Limits)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|e| {
        anyhow!(
            "no GPU adapter found ({e}). On a Linux machine without a GPU, install a software Vulkan driver \
             (Debian/Ubuntu: apt install mesa-vulkan-drivers)"
        )
    })?;
    let info = adapter.get_info();
    let al = adapter.limits();
    let limits = wgpu::Limits {
        max_texture_dimension_2d: al.max_texture_dimension_2d,
        max_buffer_size: al.max_buffer_size,
        max_storage_buffer_binding_size: al.max_storage_buffer_binding_size,
        ..wgpu::Limits::downlevel_defaults()
    }
    .or_worse_values_from(&al);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("yehi"),
        required_features: wgpu::Features::empty(),
        required_limits: limits.clone(),
        ..Default::default()
    }))?;
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
        eprintln!("GPU error: {e}");
        std::process::exit(2);
    }));
    Ok((device, queue, info, limits))
}

/// A module that draws quads into a target, and what its pipelines share.
struct QuadShader<'a> {
    device: &'a wgpu::Device,
    label: &'a str,
    module: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
}

impl<'a> QuadShader<'a> {
    fn new(
        device: &'a wgpu::Device,
        label: &'a str,
        source: &str,
        groups: &[Option<&wgpu::BindGroupLayout>],
    ) -> Result<QuadShader<'a>> {
        let module = shader_module(device, label, source)?;
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: groups,
            immediate_size: 0,
        });
        Ok(QuadShader { device, label, module, layout })
    }

    /// The pipelines that draw with a blend, one after the other.
    fn pipelines(&self, blend: Blend, buffers: &[Option<wgpu::VertexBufferLayout>]) -> Vec<wgpu::RenderPipeline> {
        let pipeline = |blend| {
            self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(self.label),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some("fs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        blend_states(blend).into_iter().map(pipeline).collect()
    }
}

fn shader_module(device: &wgpu::Device, label: &str, source: &str) -> Result<wgpu::ShaderModule> {
    check_wgsl(source, label)?;
    let source = wgpu::ShaderSource::Wgsl(source.into());
    Ok(device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source }))
}

fn composite_pipelines(device: &wgpu::Device, kit: &Kit) -> Result<[Vec<wgpu::RenderPipeline>; 4]> {
    let groups = [Some(&kit.globals), Some(&kit.texture), Some(&kit.texture)];
    let shader = QuadShader::new(device, "composite.wgsl", include_str!("shaders/composite.wgsl"), &groups)?;
    let attributes = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
        4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4];
    let instances = wgpu::VertexBufferLayout {
        array_stride: INSTANCE_SIZE,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &attributes,
    };
    Ok(BLENDS.map(|blend| shader.pipelines(blend, &[Some(instances.clone())])))
}

const INSTANCE_SIZE: u64 = std::mem::size_of::<Inst>() as u64;

impl Gpu {
    pub fn new() -> Result<Gpu> {
        let (device, queue, info, limits) = request_device()?;
        let kit = Kit::new(&device);
        let composite = composite_pipelines(&device, &kit)?;
        let white = kit.texture(&device, "white", wgpu::TextureFormat::Rgba8Unorm, (extent(1, 1), 1));
        let instances = instance_buffer(&device, 64 * 1024);
        let gpu =
            Gpu { device, queue, info, max_texture: limits.max_texture_dimension_2d, white, kit, composite, instances };
        gpu.write(&gpu.white, 0, &[255; 4]);
        Ok(gpu)
    }

    pub fn buffer(&self, label: &str, size: u64, usage: BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage,
            mapped_at_creation: false,
        })
    }

    /// A texture from its mip levels, largest first. Color is premultiplied.
    pub fn image(
        &self,
        label: &str,
        format: wgpu::TextureFormat,
        (width, height): (u32, u32),
        levels: &[Vec<u8>],
    ) -> Texture {
        let texture = self.kit.texture(&self.device, label, format, (extent(width, height), levels.len() as u32));
        for (level, pixels) in (0..).zip(levels) {
            self.write(&texture, level, pixels);
        }
        texture
    }

    pub fn write(&self, texture: &Texture, mip_level: u32, pixels: &[u8]) {
        let texture = &texture.pixels;
        let (width, height) = ((texture.width() >> mip_level).max(1), (texture.height() >> mip_level).max(1));
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { mip_level, ..texture.as_image_copy() },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pixels.len() as u32 / height),
                rows_per_image: Some(height),
            },
            extent(width, height),
        );
    }

    /// A render target of a size; `backdrop` gives it a copy texture for shaders that read what's below.
    pub fn target(&self, width: u32, height: u32, backdrop: Backdrop) -> Result<Target> {
        if width > self.max_texture || height > self.max_texture {
            bail!("{width}x{height} is larger than this GPU's largest texture ({})", self.max_texture);
        }
        let texture = |label| self.kit.texture(&self.device, label, TARGET, (extent(width, height), 1));
        let size = self.buffer("globals", 16, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
        self.queue.write_buffer(&size, 0, bytemuck::cast_slice(&[width as f32, height as f32, 0.0, 0.0]));
        let resources = [size.as_entire_binding(), BindingResource::Sampler(&self.kit.sampler)];
        Ok(Target {
            texture: texture("target"),
            backdrop: (backdrop == Backdrop::Read).then(|| texture("backdrop")),
            globals: bind_group(&self.device, &self.kit.globals, &resources),
        })
    }

    /// Compile a shader layer drawing into `target`.
    pub fn program(&self, source: &str, target: &Target, blend: Blend) -> Result<Program> {
        let shader = QuadShader::new(&self.device, "shader", source, &[Some(&self.kit.shader)])?;
        let size = std::mem::size_of::<Uniforms>() as u64;
        let uniforms = self.buffer("shader uniforms", size, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
        let resources = [
            uniforms.as_entire_binding(),
            BindingResource::TextureView(&target.backdrop.as_ref().unwrap_or(&self.white).view),
            BindingResource::Sampler(&self.kit.sampler),
        ];
        let bind = bind_group(&self.device, &self.kit.shader, &resources);
        Ok(Program { pipelines: shader.pipelines(blend, &[]), bind, uniforms })
    }

    pub fn write_uniforms(&self, program: &Program, uniforms: &Uniforms) {
        self.queue.write_buffer(&program.uniforms, 0, bytemuck::cast_slice(uniforms));
    }

    /// Upload a frame's instances, growing the buffer when needed.
    pub fn write_instances(&mut self, instances: &[Inst]) {
        let bytes: &[u8] = bytemuck::cast_slice(instances);
        if bytes.len() as u64 > self.instances.size() {
            self.instances = instance_buffer(&self.device, (bytes.len() as u64).next_power_of_two());
        }
        self.queue.write_buffer(&self.instances, 0, bytes);
    }

    /// Record a target's ops. Its first pass clears it.
    pub fn record(&self, enc: &mut wgpu::CommandEncoder, target: &Target, clear: [f64; 4], ops: &[Op]) {
        let [r, g, b, a] = clear;
        let mut clear = Some(wgpu::Color { r: r * a, g: g * a, b: b * a, a });
        for op in ops {
            match op {
                Op::Pass(draws) => self.pass(enc, target, clear.take(), draws),
                Op::Isolate { target, ops } => self.record(enc, target, [0.0; 4], ops),
                Op::CopyTo(backdrop) => self.copy(enc, target, clear.take(), backdrop),
            }
        }
        if clear.is_some() {
            self.pass(enc, target, clear, &[]);
        }
    }

    fn copy(&self, enc: &mut wgpu::CommandEncoder, target: &Target, clear: Option<wgpu::Color>, to: &Texture) {
        if clear.is_some() {
            self.pass(enc, target, clear, &[]);
        }
        let (from, to) = (&target.texture.pixels, &to.pixels);
        enc.copy_texture_to_texture(from.as_image_copy(), to.as_image_copy(), from.size());
    }

    fn pass(&self, enc: &mut wgpu::CommandEncoder, target: &Target, clear: Option<wgpu::Color>, draws: &[Draw]) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.texture.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        for draw in draws {
            let (pipelines, count) = match draw {
                Draw::Quads { blend, texture, mask, instances } => {
                    pass.set_bind_group(0, &target.globals, &[]);
                    pass.set_bind_group(1, &texture.bind, &[]);
                    pass.set_bind_group(2, &mask.bind, &[]);
                    let bytes = u64::from(instances.start) * INSTANCE_SIZE..u64::from(instances.end) * INSTANCE_SIZE;
                    pass.set_vertex_buffer(0, self.instances.slice(bytes));
                    (&self.composite[*blend as usize], instances.len() as u32)
                }
                Draw::Shader(program) => {
                    pass.set_bind_group(0, &program.bind, &[]);
                    (&program.pipelines, 1)
                }
            };
            for pipeline in pipelines {
                pass.set_pipeline(pipeline);
                pass.draw(0..6, 0..count);
            }
        }
    }

    /// What turns a target's pixels into bytes to read back.
    pub fn converter(&self, target: &Target, format: PixelFormat) -> Result<Converter> {
        let (width, height) = (target.texture.pixels.width(), target.texture.pixels.height());
        let pixels = u64::from(width) * u64::from(height);
        let (entry, size, groups) = match format {
            PixelFormat::Yuv420 => ("yuv", pixels * 3 / 2, ((width / 8).div_ceil(8), (height / 2).div_ceil(8))),
            PixelFormat::Rgba => ("rgba", pixels * 4, (width.div_ceil(8), height.div_ceil(8))),
        };
        let pipeline = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: None,
            module: &shader_module(&self.device, "convert.wgsl", include_str!("shaders/convert.wgsl"))?,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let output = self.buffer("converted", size, BufferUsages::STORAGE | BufferUsages::COPY_SRC);
        let params = self.buffer("convert", 16, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
        let resources = [
            BindingResource::TextureView(&target.texture.view),
            output.as_entire_binding(),
            params.as_entire_binding(),
        ];
        let bind = bind_group(&self.device, &pipeline.get_bind_group_layout(0), &resources);
        Ok(Converter { pipeline, bind, params, output, frame_size: [width, height], groups })
    }

    /// Convert a frame and copy it to a buffer the CPU can read.
    pub fn convert(&self, enc: &mut wgpu::CommandEncoder, converter: &Converter, frame: u32, into: &wgpu::Buffer) {
        let [width, height] = converter.frame_size;
        self.queue.write_buffer(&converter.params, 0, bytemuck::cast_slice(&[width, height, frame, 0]));
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&converter.pipeline);
        pass.set_bind_group(0, &converter.bind, &[]);
        pass.dispatch_workgroups(converter.groups.0, converter.groups.1, 1);
        drop(pass);
        enc.copy_buffer_to_buffer(&converter.output, 0, into, 0, converter.output.size());
    }
}

fn instance_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    let usage = BufferUsages::VERTEX | BufferUsages::COPY_DST;
    device.create_buffer(&wgpu::BufferDescriptor { label: Some("instances"), size, usage, mapped_at_creation: false })
}

/// Whether a target's shaders read what's below them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    Read,
    Unread,
}

#[derive(Clone, Copy)]
pub enum PixelFormat {
    Yuv420,
    Rgba,
}

pub struct Converter {
    pipeline: wgpu::ComputePipeline,
    bind: wgpu::BindGroup,
    params: wgpu::Buffer,
    output: wgpu::Buffer,
    frame_size: [u32; 2],
    groups: (u32, u32),
}

impl Converter {
    /// A buffer that holds one converted frame, for the CPU to read.
    pub fn readback(&self, gpu: &Gpu) -> wgpu::Buffer {
        gpu.buffer("readback", self.output.size(), BufferUsages::MAP_READ | BufferUsages::COPY_DST)
    }
}
