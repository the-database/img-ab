//! The image view: one fragment shader draws overlay, slider and difference
//! modes straight from mipmapped textures, at physical-pixel precision.

use std::collections::HashMap;
use std::sync::Mutex;

use eframe::egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use eframe::wgpu;
use wgpu::util::DeviceExt;

use crate::loader::{Decoded, GpuFormat};

pub const MODE_SINGLE: u32 = 0;
pub const MODE_SLIDER: u32 = 1;
pub const MODE_DIFF: u32 = 2;

pub const FLAG_CHECKER: u32 = 1;
pub const FLAG_A: u32 = 2;
pub const FLAG_B: u32 = 4;
pub const FLAG_NEAREST: u32 = 8;
pub const FLAG_KEEP_ALPHA: u32 = 16;
pub const FLAG_A_GRAY: u32 = 32;
pub const FLAG_B_GRAY: u32 = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Params {
    /// origin.x, origin.y (target px of canvas 0,0), scale (target px per canvas unit), split x (target px)
    pub oss: [f32; 4],
    /// display size of A and B in canvas units
    pub sizes: [f32; 4],
    /// texture size of A and B in texels
    pub tex: [f32; 4],
    /// diff gain, divider width px, checker size px, background gray
    pub misc: [f32; 4],
    /// mode, flags
    pub mode: [u32; 4],
}

const SHADER: &str = r#"
struct P { oss: vec4f, sizes: vec4f, tex: vec4f, misc: vec4f, mode: vec4u };
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var ta: texture_2d<f32>;
@group(0) @binding(3) var tb: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(uv * 2.0 - 1.0, 0.0, 1.0);
}

fn inside(c: vec2f, size: vec2f) -> bool {
    return all(c >= vec2f(0.0)) && all(c < size);
}

fn lod(size: vec2f, tex: vec2f) -> f32 {
    if ((p.mode.y & 8u) != 0u) { return 0.0; }
    let texels_per_px = tex.x / (size.x * p.oss.z);
    return max(0.0, log2(texels_per_px));
}

fn gray(v: vec4f, on: bool) -> vec4f {
    return select(v, vec4f(v.r, v.r, v.r, 1.0), on);
}
fn sample_a(c: vec2f) -> vec4f {
    return gray(textureSampleLevel(ta, samp, c / p.sizes.xy, lod(p.sizes.xy, p.tex.xy)), (p.mode.y & 32u) != 0u);
}
fn sample_b(c: vec2f) -> vec4f {
    return gray(textureSampleLevel(tb, samp, c / p.sizes.zw, lod(p.sizes.zw, p.tex.zw)), (p.mode.y & 64u) != 0u);
}

fn checker(pos: vec2f) -> vec3f {
    let s = max(p.misc.z, 1.0);
    let k = (u32(floor(pos.x / s)) + u32(floor(pos.y / s))) & 1u;
    return select(vec3f(0.36), vec3f(0.26), k == 1u);
}

fn finish(col: vec4f, pos: vec2f) -> vec4f {
    if ((p.mode.y & 16u) != 0u) { return clamp(col, vec4f(0.0), vec4f(1.0)); }
    var under = vec3f(p.misc.w);
    if ((p.mode.y & 1u) != 0u) { under = checker(pos); }
    let a = clamp(col.a, 0.0, 1.0);
    return vec4f(clamp(mix(under, col.rgb, a), vec3f(0.0), vec3f(1.0)), 1.0);
}

@fragment fn fs(@builtin(position) pos4: vec4f) -> @location(0) vec4f {
    let pos = pos4.xy;
    let c = (pos - p.oss.xy) / p.oss.z;
    let flags = p.mode.y;
    let has_a = (flags & 2u) != 0u && inside(c, p.sizes.xy);
    let has_b = (flags & 4u) != 0u && inside(c, p.sizes.zw);
    let a = sample_a(c);
    let b = sample_b(c);
    let bg = select(vec4f(p.misc.w, p.misc.w, p.misc.w, 1.0), vec4f(0.0), (flags & 16u) != 0u);
    let mode = p.mode.x;
    if (mode == 1u) {
        let half_w = p.misc.y * 0.5;
        if (p.misc.y > 0.0 && abs(pos.x - p.oss.w) < half_w) {
            return vec4f(1.0, 1.0, 1.0, 1.0);
        }
        if (pos.x < p.oss.w) {
            if (has_a) { return finish(a, pos); }
            return bg;
        }
        if (has_b) { return finish(b, pos); }
        return bg;
    }
    if (mode == 2u) {
        if (has_a && has_b) {
            let d = abs(a.rgb - b.rgb) * p.misc.x;
            return vec4f(clamp(d, vec3f(0.0), vec3f(1.0)), 1.0);
        }
        return bg;
    }
    if (has_a) { return finish(a, pos); }
    return bg;
}
"#;

const BLIT: &str = r#"
@group(0) @binding(0) var s: sampler;
@group(0) @binding(1) var t: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(uv * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let src = vec2f(textureDimensions(t, 0));
    let dst = max(floor(src / 2.0), vec2f(1.0));
    return textureSampleLevel(t, s, pos.xy / dst, 0.0);
}
"#;

pub struct GpuImage {
    pub view: wgpu::TextureView,
    pub gray: bool,
    pub bytes: u64,
}

/// Shared GPU state, kept in egui-wgpu's callback resources.
pub struct Gpu {
    bgl: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    nearest: wgpu::Sampler,
    linear: wgpu::Sampler,
    dummy: wgpu::TextureView,
    blit_bgl: wgpu::BindGroupLayout,
    blit_pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    blit_module: wgpu::ShaderModule,
    blit_layout: wgpu::PipelineLayout,
    pub max_texture: u32,
    target: wgpu::TextureFormat,
}

fn fullscreen_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("img-ab"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

impl Gpu {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, target: wgpu::TextureFormat) -> Gpu {
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                sampler_entry(1),
                tex_entry(2),
                tex_entry(3),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("view"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("view"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blit"),
            entries: &[sampler_entry(0), tex_entry(1)],
        });
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blit"),
            bind_group_layouts: &[Some(&blit_bgl)],
            immediate_size: 0,
        });
        let blit_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blit"),
            source: wgpu::ShaderSource::Wgsl(BLIT.into()),
        });
        let sampler = |filter: wgpu::FilterMode, mip: wgpu::MipmapFilterMode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: None,
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                mag_filter: filter,
                min_filter: filter,
                mipmap_filter: mip,
                ..Default::default()
            })
        };
        let nearest = sampler(wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest);
        let linear = sampler(wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear);
        let dummy_tex = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("dummy"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &[0, 0, 0, 0],
        );
        let mut g = Gpu {
            bgl,
            layout,
            module,
            pipelines: HashMap::new(),
            nearest,
            linear,
            dummy: dummy_tex.create_view(&Default::default()),
            blit_bgl,
            blit_pipelines: HashMap::new(),
            blit_module,
            blit_layout,
            max_texture: device.limits().max_texture_dimension_2d,
            target,
        };
        g.ensure_pipeline(device, target);
        for f in [wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Rgba16Float] {
            let p = fullscreen_pipeline(device, &g.blit_layout, &g.blit_module, f);
            g.blit_pipelines.insert(f, p);
        }
        g
    }

    pub fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if !self.pipelines.contains_key(&format) {
            let p = fullscreen_pipeline(device, &self.layout, &self.module, format);
            self.pipelines.insert(format, p);
        }
    }

    fn bind_group(
        &self,
        device: &wgpu::Device,
        params: &Params,
        a: Option<&wgpu::TextureView>,
        b: Option<&wgpu::TextureView>,
    ) -> wgpu::BindGroup {
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("params"),
            contents: bytemuck::bytes_of(params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let sampler = if params.mode[1] & FLAG_NEAREST != 0 { &self.nearest } else { &self.linear };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(a.unwrap_or(&self.dummy)) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(b.unwrap_or(&self.dummy)) },
            ],
        })
    }

    /// Upload a decoded image and build its mip chain.
    pub fn upload(&self, device: &wgpu::Device, queue: &wgpu::Queue, d: &Decoded) -> Result<GpuImage, String> {
        if d.width > self.max_texture || d.height > self.max_texture {
            return Err(format!(
                "{}×{} is larger than this GPU's texture limit ({} px)",
                d.width, d.height, self.max_texture
            ));
        }
        let (format, bpp) = match d.gpu_format {
            GpuFormat::R8 => (wgpu::TextureFormat::R8Unorm, 1u32),
            GpuFormat::Rgba8 => (wgpu::TextureFormat::Rgba8Unorm, 4u32),
            GpuFormat::Rgba16F => (wgpu::TextureFormat::Rgba16Float, 8u32),
        };
        let mips = 32 - d.width.max(d.height).leading_zeros();
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image"),
            size: wgpu::Extent3d { width: d.width, height: d.height, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let data = d.upload_bytes();
        let row = (d.width * bpp) as usize;
        let rows_per_chunk = ((64 << 20) / row).max(1);
        let mut y = 0usize;
        while y < d.height as usize {
            let rows = rows_per_chunk.min(d.height as usize - y);
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: y as u32, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &data[y * row..(y + rows) * row],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(rows as u32) },
                wgpu::Extent3d { width: d.width, height: rows as u32, depth_or_array_layers: 1 },
            );
            y += rows;
        }
        if mips > 1 {
            let pipeline = &self.blit_pipelines[&format];
            let mut enc = device.create_command_encoder(&Default::default());
            for level in 1..mips {
                let src = tex.create_view(&wgpu::TextureViewDescriptor {
                    base_mip_level: level - 1,
                    mip_level_count: Some(1),
                    ..Default::default()
                });
                let dst = tex.create_view(&wgpu::TextureViewDescriptor {
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    ..Default::default()
                });
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.blit_bgl,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(&self.linear) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&src) },
                    ],
                });
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("mip"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &dst,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.draw(0..3, 0..1);
            }
            queue.submit([enc.finish()]);
        }
        let bytes = (d.width as u64 * d.height as u64 * bpp as u64) * 4 / 3;
        Ok(GpuImage { view: tex.create_view(&Default::default()), gray: d.gpu_format == GpuFormat::R8, bytes })
    }

    /// Render draws into an offscreen RGBA8 image and read it back.
    pub fn render_offscreen(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        draws: &[Draw],
    ) -> Result<Vec<u8>, String> {
        if width == 0 || height == 0 || width > self.max_texture || height > self.max_texture {
            return Err(format!("capture size {width}×{height} is outside the GPU limit ({} px)", self.max_texture));
        }
        let format = wgpu::TextureFormat::Rgba8Unorm;
        self.ensure_pipeline(device, format);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("capture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let groups: Vec<wgpu::BindGroup> =
            draws.iter().map(|d| self.bind_group(device, &d.params, d.a.as_ref(), d.b.as_ref())).collect();
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("capture"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipelines[&format]);
            for (d, g) in draws.iter().zip(&groups) {
                let [x, y, w, h] = d.rect;
                let x0 = x.max(0.0).min(width as f32);
                let y0 = y.max(0.0).min(height as f32);
                let x1 = (x + w).min(width as f32);
                let y1 = (y + h).min(height as f32);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                pass.set_viewport(x0, y0, x1 - x0, y1 - y0, 0.0, 1.0);
                pass.set_scissor_rect(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
                pass.set_bind_group(0, g, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        let row = width * 4;
        let padded = row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: padded as u64 * height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
            .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mapped = slice.get_mapped_range().map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity((row * height) as usize);
        for y in 0..height as usize {
            out.extend_from_slice(&mapped[y * padded as usize..y * padded as usize + row as usize]);
        }
        drop(mapped);
        buf.unmap();
        Ok(out)
    }
}

/// One draw of the view shader into a rectangle (target pixels: x, y, w, h).
#[derive(Clone)]
pub struct Draw {
    pub rect: [f32; 4],
    pub params: Params,
    pub a: Option<wgpu::TextureView>,
    pub b: Option<wgpu::TextureView>,
}

/// egui paint callback for one draw on screen.
pub struct ViewCallback {
    pub draw: Draw,
    bind_group: Mutex<Option<wgpu::BindGroup>>,
}

impl ViewCallback {
    pub fn new(draw: Draw) -> Self {
        ViewCallback { draw, bind_group: Mutex::new(None) }
    }
}

impl CallbackTrait for ViewCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(gpu) = resources.get::<Gpu>() {
            let bg = gpu.bind_group(device, &self.draw.params, self.draw.a.as_ref(), self.draw.b.as_ref());
            *self.bind_group.lock().unwrap() = Some(bg);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: eframe::egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        let Some(gpu) = resources.get::<Gpu>() else { return };
        let guard = self.bind_group.lock().unwrap();
        let Some(bg) = guard.as_ref() else { return };
        let Some(pipeline) = gpu.pipelines.get(&gpu.target) else { return };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

