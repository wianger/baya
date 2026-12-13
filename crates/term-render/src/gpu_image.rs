//! Terminal images drawn by the GPU (design §9): one texture an image,
//! its mip levels uploaded as decoded (levels larger than the device takes
//! are left out), kept within [`BUDGET`], the least recently drawn going
//! first. Each frame the images shown are one instance each, drawn in
//! their layer between the grid's quads.

#![expect(
    clippy::cast_precision_loss,
    reason = "mip levels and instance counts stay far below 2^23"
)]

use std::collections::HashMap;
use std::num::NonZeroU64;

use core_schema::ids::ImageKey;
use core_schema::term::ImageLayer;

use crate::image::{Bitmap, Look, Shown, sampling};

const SHADER: &str = include_str!("images.wgsl");

/// What image textures may take, every level.
pub(crate) const BUDGET: usize = 64 << 20;

const NEAREST: u32 = 1;
const SOLID: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    rect: [f32; 4],
    uv: [f32; 4],
    color: u32,
    lod: f32,
    flags: u32,
    _pad: u32,
}

struct Texture {
    bind: wgpu::BindGroup,
    /// Levels too large for the device, left out.
    skipped: usize,
    bytes: usize,
    /// The frame it was last drawn in.
    used: u64,
}

/// What the GPU holds of a terminal's images.
pub(crate) struct Pictures {
    pipeline: wgpu::RenderPipeline,
    frame_bind: wgpu::BindGroup,
    image_layout: wgpu::BindGroupLayout,
    smooth: wgpu::Sampler,
    sharp: wgpu::Sampler,
    /// For blocks: a texture is bound, never read.
    blank: Option<wgpu::BindGroup>,
    textures: HashMap<ImageKey, Texture>,
    bytes: usize,
    instances: wgpu::Buffer,
    capacity: usize,
    /// This frame's draws: layer, instance, texture (none for a block).
    batches: Vec<(ImageLayer, u32, Option<ImageKey>)>,
    frame: u64,
    max_side: u32,
}

impl Pictures {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        uniforms: &wgpu::Buffer,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("images"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("images frame"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(uniforms.size()),
                },
                count: None,
            }],
        });
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let image_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                sampler_entry(1),
                sampler_entry(2),
            ],
        });
        let frame_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("images frame"),
            layout: &frame_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        let smooth = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image smooth"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let sharp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image sharp"),
            ..wgpu::SamplerDescriptor::default()
        });
        let pipeline = pipeline(device, &shader, &[&frame_layout, &image_layout], format);
        let blank = Bitmap {
            levels: vec![crate::image::Level {
                width: 1,
                height: 1,
                pixels: vec![0; 4],
            }],
        };
        let mut pictures = Self {
            pipeline,
            frame_bind,
            blank: None,
            image_layout,
            smooth,
            sharp,
            textures: HashMap::new(),
            bytes: 0,
            instances: instance_buffer(device, 1),
            capacity: 1,
            batches: Vec::new(),
            frame: 0,
            max_side: device.limits().max_texture_dimension_2d,
        };
        pictures.blank = Some(pictures.upload(device, queue, &blank).0);
        pictures
    }

    /// Ready to draw `shown`, the grid `pinch` times bigger.
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shown: &[Shown],
        pinch: f32,
    ) {
        self.frame += 1;
        self.batches.clear();
        let mut instances = Vec::with_capacity(shown.len());
        for s in shown {
            let mut instance = Instance {
                rect: s.placed.rect,
                uv: s.placed.uv,
                ..Instance::default()
            };
            let key = match &s.look {
                Look::Bitmap(bitmap) => {
                    let skipped = self.texture(device, queue, s.placed.key, bitmap);
                    let (level, nearest) = sampling(&s.placed, bitmap, s.image_width, pinch);
                    instance.lod = level.saturating_sub(skipped) as f32;
                    instance.flags = if nearest { NEAREST } else { 0 };
                    Some(s.placed.key)
                }
                Look::Block(color) => {
                    instance.color = color.packed();
                    instance.flags = SOLID;
                    None
                }
            };
            let at = u32::try_from(instances.len()).unwrap_or(u32::MAX);
            self.batches.push((s.placed.layer, at, key));
            instances.push(instance);
        }
        if instances.len() > self.capacity {
            self.capacity = instances.len().next_power_of_two();
            self.instances = instance_buffer(device, self.capacity);
        }
        if !instances.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&instances));
        }
        self.evict();
    }

    /// The texture of `key`, uploaded if it is not yet: the levels left out.
    fn texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: ImageKey,
        bitmap: &Bitmap,
    ) -> usize {
        if let Some(texture) = self.textures.get_mut(&key) {
            texture.used = self.frame;
            return texture.skipped;
        }
        let (bind, skipped, bytes) = self.upload(device, queue, bitmap);
        self.bytes += bytes;
        self.textures.insert(
            key,
            Texture {
                bind,
                skipped,
                bytes,
                used: self.frame,
            },
        );
        skipped
    }

    fn upload(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bitmap: &Bitmap,
    ) -> (wgpu::BindGroup, usize, usize) {
        let skipped = bitmap
            .levels
            .iter()
            .position(|l| l.width <= self.max_side && l.height <= self.max_side)
            .unwrap_or(bitmap.levels.len() - 1);
        let levels = &bitmap.levels[skipped..];
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image"),
            size: wgpu::Extent3d {
                width: levels[0].width,
                height: levels[0].height,
                depth_or_array_layers: 1,
            },
            mip_level_count: u32::try_from(levels.len()).unwrap_or(1),
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (mip, level) in (0u32..).zip(levels) {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: mip,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &level.pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(level.width * 4),
                    rows_per_image: Some(level.height),
                },
                wgpu::Extent3d {
                    width: level.width,
                    height: level.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image"),
            layout: &self.image_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.smooth),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sharp),
                },
            ],
        });
        let bytes = levels.iter().map(|l| l.pixels.len()).sum();
        (bind, skipped, bytes)
    }

    /// Over the budget: textures not drawn this frame go, oldest first.
    fn evict(&mut self) {
        if self.bytes <= BUDGET {
            return;
        }
        let mut old: Vec<(u64, ImageKey)> = self
            .textures
            .iter()
            .filter(|(_, t)| t.used < self.frame)
            .map(|(k, t)| (t.used, *k))
            .collect();
        old.sort_unstable();
        for (_, key) in old {
            if self.bytes <= BUDGET {
                break;
            }
            if let Some(gone) = self.textures.remove(&key) {
                self.bytes -= gone.bytes;
            }
        }
    }

    /// Draws this frame's images of `layer`.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, layer: ImageLayer) {
        let mut set = false;
        for (l, at, key) in &self.batches {
            if *l != layer {
                continue;
            }
            let bind = match key {
                Some(key) => match self.textures.get(key) {
                    Some(texture) => &texture.bind,
                    None => continue,
                },
                None => match &self.blank {
                    Some(blank) => blank,
                    None => continue,
                },
            };
            if !set {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.frame_bind, &[]);
                pass.set_vertex_buffer(0, self.instances.slice(..));
                set = true;
            }
            pass.set_bind_group(1, bind, &[]);
            pass.draw(0..4, *at..*at + 1);
        }
    }

    /// Whether this frame draws anything of `layer`.
    pub(crate) fn has(&self, layer: ImageLayer) -> bool {
        self.batches.iter().any(|(l, ..)| *l == layer)
    }
}

fn instance_buffer(device: &wgpu::Device, count: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("image instances"),
        size: (count.max(1) * size_of::<Instance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layouts: &[&wgpu::BindGroupLayout],
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let layouts: Vec<Option<&wgpu::BindGroupLayout>> = layouts.iter().map(|l| Some(*l)).collect();
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("images"),
        bind_group_layouts: &layouts,
        immediate_size: 0,
    });
    let attributes = wgpu::vertex_attr_array![
        0 => Float32x4,
        1 => Float32x4,
        2 => Unorm8x4,
        3 => Float32,
        4 => Uint32,
    ];
    let premultiplied = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("images"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<Instance>() as u64,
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
