//! Pictures of the pieces that could move and do not.
//!
//! A toy with thousands of triangles costs as much standing still as moving.
//! Once a piece has kept its place and its looks for a while it is
//! photographed, color and depth, and its picture is drawn in its place until
//! something about it changes.

use super::Flat;
use crate::dynamic::DynamicParts;
use crate::pipeline::{DEPTH_FORMAT, TablePipeline};
use crate::scene::GpuFrame;
use vpw_math::{Mat4, Vec3};

/// How many frames a piece has to keep still, and how many there are at least
/// between two rounds of photographs.
const PATIENCE: u32 = 15;

/// How close a ball has to be for its shadow to show on a piece, in radii.
const SHADOW_REACH: f32 = 4.0;

/// Everything a piece looks different after.
pub(crate) type Looks = (Mat4, u32);

/// Mirrors `RestingIn` in `resting.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuSprite {
    /// Left, top, right and bottom in clip space.
    rect: [f32; 4],
    /// From a pixel of the screen to the one of the atlas.
    offset: [i32; 2],
}

#[derive(Clone, Copy)]
struct Sprite {
    /// Left, top, width and height on the screen.
    area: [u32; 4],
    slot: [u32; 2],
}

#[derive(Default)]
struct Piece {
    looks: Option<Looks>,
    still_frames: u32,
    sprite: Option<Sprite>,
    /// A ball is close enough to darken it, which its picture cannot show.
    shadowed: bool,
}

impl Piece {
    fn shown_sprite(&self) -> Option<Sprite> {
        self.sprite.filter(|_| !self.shadowed)
    }
}

struct Atlas {
    size: (u32, u32),
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    bind: wgpu::BindGroup,
    shelves: Shelves,
    /// Pixels of slots whose piece has changed since.
    wasted: u64,
    blank: bool,
}

pub(super) struct Resting {
    /// `None` where the scene is multisampled, or the depth of a picture
    /// cannot be read back.
    pipeline: Option<wgpu::RenderPipeline>,
    layout: wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    atlas: Option<Atlas>,
    /// What the pictures were taken with: a frame without balls.
    seen_under: Option<Box<GpuFrame>>,
    pieces: Vec<Piece>,
    frames_since_round: u32,
    instances: Option<wgpu::Buffer>,
    sprites: u32,
}

impl Resting {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, samples: u32) -> Self {
        let texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vpw-resting"),
            entries: &[
                texture(0, wgpu::TextureSampleType::Float { filterable: false }),
                texture(1, wgpu::TextureSampleType::Depth),
            ],
        });
        let supported = samples == 1 && device.adapter_info().backend != wgpu::Backend::Gl;
        let pipeline = supported.then(|| {
            let shader = device.create_shader_module(wgpu::include_wgsl!("resting.wgsl"));
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("vpw-resting"),
                layout: Some(
                    &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("vpw-resting"),
                        bind_group_layouts: &[Some(&layout)],
                        immediate_size: 0,
                    }),
                ),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<GpuSprite>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Sint32x2],
                    })],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::COLOR,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        Self {
            pipeline,
            layout,
            format,
            atlas: None,
            seen_under: None,
            pieces: Vec::new(),
            frames_since_round: 0,
            instances: None,
            sprites: 0,
        }
    }

    pub fn forget(&mut self) {
        self.pieces.clear();
        self.atlas = None;
    }

    pub fn pictured(&self) -> usize {
        (0..self.pieces.len()).filter(|&i| self.covers(i)).count()
    }

    /// Whether a picture stands in for this piece.
    pub fn covers(&self, piece: usize) -> bool {
        self.pieces
            .get(piece)
            .is_some_and(|p| p.shown_sprite().is_some())
    }

    /// Drops the pictures that no longer hold and takes the ones that are due.
    /// `frame` is the uniform the pieces are drawn with.
    #[expect(clippy::too_many_arguments, reason = "a pass of its own")]
    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &TablePipeline,
        dynamic: &DynamicParts,
        frame: &GpuFrame,
        camera: Mat4,
        size: (u32, u32),
    ) {
        if self.pipeline.is_none() {
            return;
        }
        let mut conditions = *frame;
        conditions.balls.fill([0.0; 4]);
        if self.seen_under.as_deref() != Some(&conditions) {
            self.seen_under = Some(Box::new(conditions));
            self.pieces.clear();
        }
        if self.atlas.as_ref().is_none_or(|atlas| atlas.size != size) {
            self.pieces.clear();
            self.atlas = Some(self.atlas(device, size));
        }
        let atlas = self.atlas.as_mut().expect("made above");

        self.pieces
            .resize_with(dynamic.table_parts(), Default::default);
        for (index, piece) in self.pieces.iter_mut().enumerate() {
            let looks = dynamic.looks(index);
            piece.shadowed = looks.is_some() && in_reach(&frame.balls, dynamic.drawn_box(index));
            if looks.is_some() && piece.looks == looks {
                piece.still_frames = piece.still_frames.saturating_add(1);
                continue;
            }
            piece.looks = looks;
            piece.still_frames = 0;
            if let Some(sprite) = piece.sprite.take() {
                atlas.wasted += pixels(sprite.area);
            }
        }

        self.frames_since_round += 1;
        let due = |piece: &Piece| piece.still_frames >= PATIENCE && piece.sprite.is_none();
        if self.frames_since_round >= PATIENCE && self.pieces.iter().any(due) {
            self.frames_since_round = 0;
            let area = |index| {
                let bounds = dynamic.drawn_box(index);
                Flat::occupied_pixels(camera, std::iter::once(bounds), size)
            };
            let mut taken = Vec::new();
            let mut full = false;
            for (index, piece) in self.pieces.iter_mut().enumerate() {
                if due(piece) {
                    piece.sprite = atlas.shelves.place(area(index));
                    full |= piece.sprite.is_none();
                    taken.extend(piece.sprite.map(|sprite| (index, sprite)));
                }
            }
            // Out of room, with a good part of it taken by old pictures.
            if full && atlas.wasted * 4 > u64::from(size.0) * u64::from(size.1) {
                atlas.shelves = Shelves::new(size);
                atlas.wasted = 0;
                atlas.blank = true;
                taken.clear();
                for (index, piece) in self.pieces.iter_mut().enumerate() {
                    piece.sprite = None;
                    if due(piece) {
                        piece.sprite = atlas.shelves.place(area(index));
                        taken.extend(piece.sprite.map(|sprite| (index, sprite)));
                    }
                }
            }
            if !taken.is_empty() {
                let mut encoder = device.create_command_encoder(&Default::default());
                atlas.photograph(&mut encoder, pipeline, dynamic, &taken);
                pipeline.write_live_frame(queue, &conditions);
                queue.submit(Some(encoder.finish()));
                pipeline.write_live_frame(queue, frame);
            }
        }
        self.write_instances(device, queue, size);
    }

    fn write_instances(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: (u32, u32)) {
        let (width, height) = (size.0 as f32, size.1 as f32);
        let sprites: Vec<GpuSprite> = self
            .pieces
            .iter()
            .filter_map(Piece::shown_sprite)
            .map(|Sprite { area, slot }| {
                let [x, y, w, h] = area;
                GpuSprite {
                    rect: [
                        x as f32 / width * 2.0 - 1.0,
                        1.0 - y as f32 / height * 2.0,
                        (x + w) as f32 / width * 2.0 - 1.0,
                        1.0 - (y + h) as f32 / height * 2.0,
                    ],
                    offset: [slot[0] as i32 - x as i32, slot[1] as i32 - y as i32],
                }
            })
            .collect();
        self.sprites = sprites.len() as u32;
        if sprites.is_empty() {
            return;
        }
        let bytes: &[u8] = bytemuck::cast_slice(&sprites);
        let needed = (self.pieces.len() * std::mem::size_of::<GpuSprite>()) as u64;
        let buffer = match &mut self.instances {
            Some(buffer) if buffer.size() >= needed => buffer,
            instances => instances.insert(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vpw-resting-instances"),
                size: needed,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })),
        };
        queue.write_buffer(buffer, 0, bytes);
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let (Some(pipeline), Some(atlas), Some(instances)) =
            (&self.pipeline, &self.atlas, &self.instances)
        else {
            return;
        };
        if self.sprites == 0 {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &atlas.bind, &[]);
        pass.set_vertex_buffer(0, instances.slice(..));
        pass.draw(0..6, 0..self.sprites);
    }

    fn atlas(&self, device: &wgpu::Device, size: (u32, u32)) -> Atlas {
        let target = |label, format| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let color = target("vpw-resting-color", self.format);
        let depth = target("vpw-resting-depth", DEPTH_FORMAT);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vpw-resting"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&color),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&depth),
                },
            ],
        });
        Atlas {
            size,
            color,
            depth,
            bind,
            shelves: Shelves::new(size),
            wasted: 0,
            blank: true,
        }
    }
}

impl Atlas {
    fn photograph(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &TablePipeline,
        dynamic: &DynamicParts,
        taken: &[(usize, Sprite)],
    ) {
        let blank = std::mem::take(&mut self.blank);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("vpw-resting-photographs"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: if blank {
                        wgpu::LoadOp::Clear(wgpu::Color::BLACK)
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: if blank {
                        wgpu::LoadOp::Clear(1.0)
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&pipeline.dynamic_opaque);
        pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
        for &(index, Sprite { area, slot }) in taken {
            // The whole screen, moved so that the piece lands on its slot.
            pass.set_viewport(
                slot[0] as f32 - area[0] as f32,
                slot[1] as f32 - area[1] as f32,
                self.size.0 as f32,
                self.size.1 as f32,
                0.0,
                1.0,
            );
            pass.set_scissor_rect(slot[0], slot[1], area[2], area[3]);
            dynamic.draw_filtered(&mut pass, false, |piece| piece == index);
        }
    }
}

/// Whether the shadow of one of the balls can reach a box.
fn in_reach(balls: &[[f32; 4]], (low, high): (Vec3, Vec3)) -> bool {
    balls.iter().any(|&[x, y, z, radius]| {
        let ball = Vec3::new(x, y, z);
        radius > 0.0 && ball.distance(ball.clamp(low, high)) < radius * SHADOW_REACH
    })
}

fn pixels([_, _, width, height]: [u32; 4]) -> u64 {
    u64::from(width) * u64::from(height)
}

/// Hands out room in rows, left to right and top to bottom.
struct Shelves {
    size: (u32, u32),
    at: [u32; 2],
    row_height: u32,
}

impl Shelves {
    fn new(size: (u32, u32)) -> Self {
        Self {
            size,
            at: [0, 0],
            row_height: 0,
        }
    }

    fn place(&mut self, area: [u32; 4]) -> Option<Sprite> {
        let [_, _, width, height] = area;
        if width == 0 || height == 0 {
            return None;
        }
        let (mut at, mut row_height) = (self.at, self.row_height);
        if at[0] + width > self.size.0 {
            at = [0, at[1] + row_height];
            row_height = 0;
        }
        if at[0] + width > self.size.0 || at[1] + height > self.size.1 {
            return None;
        }
        self.at = [at[0] + width, at[1]];
        self.row_height = row_height.max(height);
        Some(Sprite { area, slot: at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_fill_rows_and_never_overlap_or_leave_the_picture() {
        let mut shelves = Shelves::new((100, 60));
        let mut place = |w, h| shelves.place([7, 7, w, h]).map(|sprite| sprite.slot);
        assert_eq!(place(60, 20), Some([0, 0]));
        assert_eq!(place(40, 30), Some([60, 0]));
        assert_eq!(place(10, 30), Some([0, 30]));
        assert_eq!(place(95, 1), None, "a new row starts below the picture");
        assert_eq!(place(90, 30), Some([10, 30]), "what is left is still used");
        assert_eq!(place(0, 5), None);
    }
}
