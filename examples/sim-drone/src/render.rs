// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The drone's camera: draws the world on the graphics chip, without a window,
//! and hands the picture back as rows of RGBA.

use crate::world::{Moving, Vertex, World};
use anyhow::Context;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use std::sync::mpsc;
use std::time::Duration;
use wgpu::util::DeviceExt;

pub const W: u32 = 1280;
pub const H: u32 = 720;
const SAMPLES: u32 = 4;
const SHADOW: u32 = 2048;
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Room for this many moving things.
const MOVING: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Scene {
    view: [[f32; 4]; 4],
    light: [[f32; 4]; 4],
    unview: [[f32; 4]; 4],
    eye: [f32; 4],
    sun: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Instance {
    at: [[f32; 4]; 4],
    tint: [f32; 4],
}

/// Where the camera is and how it is held.
pub struct Camera {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    solid: wgpu::RenderPipeline,
    sky: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
    scene: wgpu::Buffer,
    scene_group: wgpu::BindGroup,
    shadow_group: wgpu::BindGroup,
    shadow_view: wgpu::TextureView,
    smooth_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    picture: wgpu::Texture,
    readback: wgpu::Buffer,
    vertices: wgpu::Buffer,
    /// First vertex and how many, per mesh.
    spans: Vec<(u32, u32)>,
    instances: wgpu::Buffer,
}

impl Renderer {
    pub fn new(world: &World) -> anyhow::Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .context("no graphics chip to draw on")?;
        tracing::info!(name = adapter.get_info().name, "drawing on");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let scene = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene"),
            size: size_of::<Scene>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let shadow_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });

        let texture = |size: (u32, u32), format, samples, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let draw = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let shadow_map = texture(
            (SHADOW, SHADOW),
            DEPTH,
            1,
            draw | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let smooth = texture((W, H), COLOR, SAMPLES, draw);
        let depth = texture((W, H), DEPTH, SAMPLES, draw);
        let picture = texture((W, H), COLOR, 1, draw | wgpu::TextureUsages::COPY_SRC);
        let shadow_view = shadow_map.create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let scene_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &scene_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: scene.as_entire_binding(),
            }],
        });
        let shadow_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &shadow_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x3, 3 => Float32],
        };
        let instance_layout = wgpu::VertexBufferLayout {
            array_stride: size_of::<Instance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4],
        };
        let both = [Some(vertex_layout), Some(instance_layout)];
        let pipeline = |vs: &str, fs: Option<&str>, compare, write| {
            let groups = [Some(&scene_layout), Some(&shadow_layout)];
            let used = if fs.is_some() { 2 } else { 1 };
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &groups[..used],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(vs),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers: if vs == "vs_sky" { &[] } else { &both },
                },
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(write),
                    depth_compare: Some(compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: if fs.is_some() { SAMPLES } else { 1 },
                    ..Default::default()
                },
                fragment: fs.map(|fs| wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let solid = pipeline("vs", Some("fs"), wgpu::CompareFunction::Less, true);
        let sky = pipeline(
            "vs_sky",
            Some("fs_sky"),
            wgpu::CompareFunction::LessEqual,
            false,
        );
        let shadow = pipeline("vs_shadow", None, wgpu::CompareFunction::Less, true);

        let mut spans = Vec::new();
        let mut all: Vec<Vertex> = Vec::new();
        for m in &world.meshes {
            spans.push((all.len() as u32, m.len() as u32));
            all.extend(m);
        }
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vertices"),
            contents: bytemuck::cast_slice(&all),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: (size_of::<Instance>() * MOVING) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // 1280 * 4 is a multiple of 256, as a copy to a buffer requires.
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (W * H * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Renderer {
            smooth_view: smooth.create_view(&Default::default()),
            depth_view: depth.create_view(&Default::default()),
            device,
            queue,
            solid,
            sky,
            shadow,
            scene,
            scene_group,
            shadow_group,
            shadow_view,
            picture,
            readback,
            vertices,
            spans,
            instances,
        })
    }

    /// Draws one picture into `out`, W x H x 4 bytes.
    pub fn draw(
        &self,
        cam: &Camera,
        t: f32,
        moving: &[Moving],
        out: &mut Vec<u8>,
    ) -> anyhow::Result<()> {
        let sun = Vec3::new(0.56, 0.52, 0.42).normalize();
        let (ys, yc) = cam.yaw.sin_cos();
        let (ps, pc) = cam.pitch.sin_cos();
        let ahead = Vec3::new(ys * pc, ps, -yc * pc);
        let right = Vec3::new(yc, 0.0, ys);
        let up = right.cross(ahead);
        let up = up * cam.roll.cos() + right * cam.roll.sin();
        let lens = Mat4::perspective_rh(58f32.to_radians(), W as f32 / H as f32, 0.3, 6000.0);
        let view = lens * Mat4::look_to_rh(cam.pos, ahead, up);
        // The shadows cover what is ahead, and move in whole steps so that their
        // edges do not crawl.
        let mid = cam.pos + Vec3::new(ys, 0.0, -yc) * 130.0;
        let mid = (Vec3::new(mid.x, 10.0, mid.z) / 8.0).round() * 8.0;
        let light = Mat4::orthographic_rh(-190.0, 190.0, -190.0, 190.0, 1.0, 900.0)
            * Mat4::look_at_rh(mid + sun * 450.0, mid, Vec3::Y);
        let scene = Scene {
            view: view.to_cols_array_2d(),
            light: light.to_cols_array_2d(),
            unview: view.inverse().to_cols_array_2d(),
            eye: cam.pos.extend(t).to_array(),
            sun: sun.extend(0.0).to_array(),
        };
        self.queue
            .write_buffer(&self.scene, 0, bytemuck::bytes_of(&scene));
        let mut all = vec![Instance {
            at: Mat4::IDENTITY.to_cols_array_2d(),
            tint: [1.0; 4],
        }];
        all.extend(moving.iter().take(MOVING - 1).map(|m| Instance {
            at: m.at.to_cols_array_2d(),
            tint: m.tint.extend(1.0).to_array(),
        }));
        self.queue
            .write_buffer(&self.instances, 0, bytemuck::cast_slice(&all));

        let everything = |pass: &mut wgpu::RenderPass| {
            pass.set_vertex_buffer(0, self.vertices.slice(..));
            pass.set_vertex_buffer(1, self.instances.slice(..));
            let (first, count) = self.spans[0];
            pass.draw(first..first + count, 0..1);
            for (i, m) in moving.iter().take(MOVING - 1).enumerate() {
                let (first, count) = self.spans[m.mesh];
                let i = i as u32 + 1;
                pass.draw(first..first + count, i..i + 1);
            }
        };
        let mut enc = self.device.create_command_encoder(&Default::default());
        let clear = |store| wgpu::Operations {
            load: wgpu::LoadOp::Clear(1.0),
            store,
        };
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(clear(wgpu::StoreOp::Store)),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.shadow);
            pass.set_bind_group(0, &self.scene_group, &[]);
            everything(&mut pass);
        }
        {
            let whole = self.picture.create_view(&Default::default());
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.smooth_view,
                    depth_slice: None,
                    resolve_target: Some(&whole),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(clear(wgpu::StoreOp::Discard)),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.scene_group, &[]);
            pass.set_bind_group(1, &self.shadow_group, &[]);
            pass.set_pipeline(&self.solid);
            everything(&mut pass);
            pass.set_pipeline(&self.sky);
            pass.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            self.picture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(W * 4),
                    rows_per_image: None,
                },
            },
            self.picture.size(),
        );
        self.queue.submit([enc.finish()]);
        let (tx, rx) = mpsc::channel();
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
        self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(5)),
        })?;
        rx.recv_timeout(Duration::from_secs(1))??;
        out.clear();
        out.extend_from_slice(&self.readback.slice(..).get_mapped_range()?);
        self.readback.unmap();
        Ok(())
    }
}
