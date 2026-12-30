//! The photograph with the lamps that burn steadily already in it.
//!
//! Most of a table's light changes rarely and covers it several times over.
//! Its sum is kept in a picture, and what is drawn over that picture is only
//! how far each lamp is from the level it was summed at.

use super::GpuLayer;
use vpw_math::Vec3;

/// The least difference in level that shows.
const VISIBLE: f32 = 0.001;
/// How many frames a lamp keeps its level to be called steady, and how many
/// there are at least between two sums.
const PATIENCE: u32 = 30;
/// How much of the picture has to be saved to make a new sum worth its pass.
const WORTHWHILE: f32 = 0.25;

#[derive(Clone, Copy, Default)]
struct Lamp {
    level: Vec3,
    steady_frames: u32,
    /// The level in the sum.
    summed: Vec3,
}

pub(super) struct SteadyLight {
    target: wgpu::TextureView,
    /// Copies the photograph without any light.
    copy: wgpu::BindGroup,
    /// What the frame draws in place of that photograph.
    pub live: wgpu::BindGroup,
    instances: wgpu::Buffer,
    lamps: Vec<Lamp>,
    frames_since_sum: u32,
    pub ready: bool,
}

impl SteadyLight {
    pub fn new(
        device: &wgpu::Device,
        target: wgpu::TextureView,
        copy: wgpu::BindGroup,
        live: wgpu::BindGroup,
        lamps: usize,
    ) -> Self {
        Self {
            target,
            copy,
            live,
            instances: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vpw-steady-light"),
                size: (lamps.max(1) * std::mem::size_of::<GpuLayer>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            lamps: vec![Lamp::default(); lamps],
            frames_since_sum: PATIENCE,
            ready: false,
        }
    }

    /// Takes in this frame's lamps at their levels, sums them anew when that
    /// saves enough, and leaves in `layers` what is still to be drawn.
    pub fn update(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        [copy, layer]: [&wgpu::RenderPipeline; 2],
        atlas: &wgpu::BindGroup,
        layers: &mut Vec<GpuLayer>,
    ) {
        for (lamp, layer) in self.lamps.iter_mut().zip(layers.iter()) {
            lamp.follow(layer.level());
        }
        self.frames_since_sum = self.frames_since_sum.saturating_add(1);
        let saved: f32 = self
            .lamps
            .iter()
            .zip(layers.iter())
            .filter(|(lamp, _)| lamp.steady_frames >= PATIENCE && lamp.shows())
            .map(|(_, layer)| share_of_picture(layer.rect))
            .sum();
        if self.frames_since_sum >= PATIENCE && saved >= WORTHWHILE {
            self.frames_since_sum = 0;
            self.ready = true;
            for lamp in &mut self.lamps {
                lamp.summed = lamp.level;
            }
            layers.retain(|layer| shows(layer.level()));
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(layers));
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vpw-steady-light"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(copy);
            pass.set_blend_constant(wgpu::Color::WHITE);
            pass.set_bind_group(0, &self.copy, &[]);
            pass.draw(0..3, 0..1);
            pass.set_pipeline(layer);
            pass.set_bind_group(0, atlas, &[]);
            pass.set_vertex_buffer(0, self.instances.slice(..));
            pass.draw(0..6, 0..layers.len() as u32);
            layers.clear();
            return;
        }
        for (lamp, layer) in self.lamps.iter().zip(layers.iter_mut()) {
            layer.set_level(lamp.level - lamp.summed);
        }
        layers.retain(|layer| shows(layer.level()));
    }
}

impl Lamp {
    fn follow(&mut self, level: Vec3) {
        if !shows(level - self.level) {
            self.steady_frames = self.steady_frames.saturating_add(1);
        } else {
            self.level = level;
            self.steady_frames = 0;
        }
    }

    fn shows(&self) -> bool {
        shows(self.level - self.summed)
    }
}

fn shows(level: Vec3) -> bool {
    level.abs().max_element() > VISIBLE
}

fn share_of_picture([left, bottom, right, top]: [f32; 4]) -> f32 {
    (right - left) * (top - bottom) / 4.0
}
