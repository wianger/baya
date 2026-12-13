//! The picture drawn by the GPU (design §9): the screen's quads in three
//! instanced draws, every row's backgrounds, then what is drawn over them,
//! then the overlay, with the terminal's images between them by layer.
//! Each row owns a fixed stretch of both parts of the instance buffer, so
//! a row that changed is one write each and the rest stay as they were;
//! unused instances are empty and draw nothing.

#![expect(
    clippy::cast_precision_loss,
    reason = "viewport and atlas pixels stay far below 2^23"
)]

use std::num::NonZeroU64;

use wgpu::util::DeviceExt as _;

use core_schema::term::ImageLayer;

use crate::atlas::Upload;
use crate::color::Rgb;
use crate::gpu_image::Pictures;
use crate::image::Shown;
use crate::layout::{
    Changed, Layout, Quad, background_capacity, foreground_capacity, overlay_capacity,
};
use crate::raster::Kind;

const SHADER: &str = include_str!("quads.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    viewport: [f32; 2],
    offset: [f32; 2],
    scale: f32,
    side: f32,
    /// The target stores sRGB: the shader hands it linear values.
    srgb: u32,
    _pad: u32,
}

/// Where and how big the grid is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Transform {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) scale: f32,
}

/// What the GPU holds for one terminal.
pub(crate) struct Gpu {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,
    masks: wgpu::Texture,
    colors: wgpu::Texture,
    side: u32,
    quads: wgpu::Buffer,
    /// The grid the instance buffer is laid out for.
    grid: (u16, usize),
    format: wgpu::TextureFormat,
    pictures: Pictures,
}

/// Where each part of the instance buffer starts, and how long it is.
fn parts(grid: (u16, usize)) -> [std::ops::Range<usize>; 3] {
    let backgrounds = grid.1 * background_capacity(grid.0);
    let foreground = backgrounds + grid.1 * foreground_capacity(grid.0);
    [
        0..backgrounds,
        backgrounds..foreground,
        foreground..foreground + overlay_capacity(grid.0),
    ]
}

impl std::fmt::Debug for Gpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gpu")
            .field("format", &self.format)
            .field("grid", &self.grid)
            .finish_non_exhaustive()
    }
}

/// How big atlas pages can be here, and how many of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AtlasLimits {
    pub(crate) side: u32,
    pub(crate) masks: u32,
    pub(crate) colors: u32,
}

impl AtlasLimits {
    pub(crate) fn of(limits: &wgpu::Limits) -> Self {
        let layers = limits.max_texture_array_layers;
        Self {
            side: limits.max_texture_dimension_2d.min(2048),
            masks: layers.min(4),
            colors: layers.min(2),
        }
    }
}

fn page_texture(
    device: &wgpu::Device,
    side: u32,
    layers: u32,
    format: wgpu::TextureFormat,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn array_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..wgpu::TextureViewDescriptor::default()
    })
}

impl Gpu {
    pub(crate) fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        atlas: AtlasLimits,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quads"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2Array,
                multisampled: false,
            },
            count: None,
        };
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quads"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(size_of::<Uniforms>() as u64),
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline = pipeline(&device, &shader, &bind_layout, format);
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Linear: exact at scale 1 (every sample on a texel's centre), smooth
        // while a pinch scales the grid.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let masks = page_texture(
            &device,
            atlas.side,
            atlas.masks,
            wgpu::TextureFormat::R8Unorm,
            "masks",
        );
        let colors = page_texture(
            &device,
            atlas.side,
            atlas.colors,
            wgpu::TextureFormat::Rgba8Unorm,
            "colours",
        );
        let bind_group = bind(&device, &bind_layout, &uniforms, &masks, &colors, &sampler);
        let quads = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quads"),
            contents: bytemuck::cast_slice(&[Quad::default(); 1]),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        let pictures = Pictures::new(&device, &queue, format, &uniforms);
        Self {
            device,
            queue,
            pictures,
            pipeline,
            bind_layout,
            bind_group,
            uniforms,
            sampler,
            masks,
            colors,
            side: atlas.side,
            quads,
            grid: (0, 0),
            format,
        }
    }

    pub(crate) fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub(crate) fn upload(&self, uploads: &[Upload]) {
        for up in uploads {
            let (texture, bytes) = match up.kind {
                Kind::Mask => (&self.masks, 1),
                Kind::Color => (&self.colors, 4),
            };
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: up.x,
                        y: up.y,
                        z: up.page,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &up.bitmap.pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(up.bitmap.w * bytes),
                    rows_per_image: Some(up.bitmap.h),
                },
                wgpu::Extent3d {
                    width: up.bitmap.w,
                    height: up.bitmap.h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    /// The instance buffer as the layout now stands: rows that changed and
    /// the overlay, or everything when the grid changed size.
    pub(crate) fn write(&mut self, layout: &Layout, changed: &Changed) {
        let grid = (layout.cols(), layout.rows());
        let size = size_of::<Quad>();
        let [backgrounds, foreground, overlay_at] = parts(grid);
        let all = changed.all || grid != self.grid;
        if all && self.grid != grid {
            self.quads = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("quads"),
                size: (overlay_at.end.max(1) * size) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.grid = grid;
        }
        let rows: Vec<usize> = if all {
            (0..grid.1).collect()
        } else {
            changed.rows.clone()
        };
        let strides = [background_capacity(grid.0), foreground_capacity(grid.0)];
        let mut padded = vec![Quad::default(); strides[1]];
        for row in rows {
            let (under, over) = layout.parts(row);
            for (quads, (start, stride)) in [under, over].into_iter().zip([
                (backgrounds.start, strides[0]),
                (foreground.start, strides[1]),
            ]) {
                let shown = quads.len().min(stride);
                padded[..shown].copy_from_slice(&quads[..shown]);
                padded[shown..stride].fill(Quad::default());
                self.queue.write_buffer(
                    &self.quads,
                    ((start + row * stride) * size) as u64,
                    bytemuck::cast_slice(&padded[..stride]),
                );
            }
        }
        let mut overlay = vec![Quad::default(); overlay_at.len()];
        let shown = layout.overlay().len().min(overlay.len());
        overlay[..shown].copy_from_slice(&layout.overlay()[..shown]);
        self.queue.write_buffer(
            &self.quads,
            (overlay_at.start * size) as u64,
            bytemuck::cast_slice(&overlay),
        );
    }

    /// Draws the grid and `images` onto `target`, `size` pixels big.
    pub(crate) fn draw(
        &mut self,
        target: &wgpu::TextureView,
        size: (u32, u32),
        at: Transform,
        bg: Rgb,
        images: &[Shown],
    ) {
        self.pictures
            .prepare(&self.device, &self.queue, images, at.scale);
        let srgb = self.format.is_srgb();
        let uniforms = Uniforms {
            viewport: [size.0 as f32, size.1 as f32],
            offset: [at.x, at.y],
            scale: at.scale,
            side: self.side as f32,
            srgb: u32::from(srgb),
            _pad: 0,
        };
        self.queue
            .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));
        let channel = |c: u8| {
            let v = f64::from(c) / 255.0;
            if srgb { srgb_to_linear(v) } else { v }
        };
        let clear = wgpu::Color {
            r: channel(bg.0[0]),
            g: channel(bg.0[1]),
            b: channel(bg.0[2]),
            a: 1.0,
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("quads"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if self.grid.1 > 0 {
                let layers = [
                    ImageLayer::BelowBackground,
                    ImageLayer::BelowText,
                    ImageLayer::AboveText,
                ];
                let mut bound = false;
                for (i, part) in parts(self.grid).into_iter().enumerate() {
                    if let Some(layer) = layers.get(i).filter(|l| self.pictures.has(**l)) {
                        self.pictures.draw(&mut pass, *layer);
                        bound = false;
                    }
                    if !bound {
                        pass.set_pipeline(&self.pipeline);
                        pass.set_bind_group(0, &self.bind_group, &[]);
                        pass.set_vertex_buffer(0, self.quads.slice(..));
                        bound = true;
                    }
                    let range = u32::try_from(part.start).unwrap_or(u32::MAX)
                        ..u32::try_from(part.end).unwrap_or(u32::MAX);
                    pass.draw(0..4, range);
                }
            }
        }
        self.queue.submit([encoder.finish()]);
    }

    /// The atlas was emptied: pages start over, at `side` if it changed.
    pub(crate) fn forget_pages(&mut self, atlas: AtlasLimits) {
        if atlas.side != self.side {
            self.masks = page_texture(
                &self.device,
                atlas.side,
                atlas.masks,
                wgpu::TextureFormat::R8Unorm,
                "masks",
            );
            self.colors = page_texture(
                &self.device,
                atlas.side,
                atlas.colors,
                wgpu::TextureFormat::Rgba8Unorm,
                "colours",
            );
            self.side = atlas.side;
            self.bind_group = bind(
                &self.device,
                &self.bind_layout,
                &self.uniforms,
                &self.masks,
                &self.colors,
                &self.sampler,
            );
        }
    }
}

/// The pipeline drawing quads onto a `format` target, blending premultiplied.
fn pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    bind_layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("quads"),
        bind_group_layouts: &[Some(bind_layout)],
        immediate_size: 0,
    });
    let attributes = wgpu::vertex_attr_array![
        0 => Float32x4,
        1 => Float32x4,
        2 => Unorm8x4,
        3 => Uint32,
    ];
    let premultiplied = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("quads"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<Quad>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &attributes,
            })],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState {
                    color: premultiplied,
                    alpha: premultiplied,
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    masks: &wgpu::Texture,
    colors: &wgpu::Texture,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("quads"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&array_view(masks)),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&array_view(colors)),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Reads a texture back, for tests: premultiplied RGBA rows.
#[cfg(test)]
pub(crate) fn read_back(gpu: &Gpu, texture: &wgpu::Texture) -> Vec<u8> {
    let (w, h) = (texture.width(), texture.height());
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("read back"),
        size: u64::from(row * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        texture.size(),
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("mapped"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("polled");
    let data = slice.get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let at = (y * row) as usize;
        out.extend_from_slice(&data[at..at + (w * 4) as usize]);
    }
    out
}
