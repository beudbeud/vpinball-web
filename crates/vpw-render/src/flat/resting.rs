//! Pictures of the pieces that could move and do not.
//!
//! A toy with thousands of triangles costs as much standing still as moving.
//! Once a piece has kept its place and its looks for a while it is
//! photographed, color and depth, and its picture is drawn in its place until
//! something about it changes.
//!
//! Pieces that can be seen through are pictured apart from the solid ones.
//! Their pictures carry how much they cover and how much light from behind they
//! let through, and are drawn in their place among the other layers.

use super::Flat;
use crate::dynamic::DynamicParts;
use crate::pipeline::{DEPTH_FORMAT, TablePipeline};
use crate::scene::GpuFrame;
use vpw_math::{Mat4, Vec3};

/// How many frames a piece has to keep still, and how many there are at least
/// between two rounds of photographs.
const PATIENCE: u32 = 15;

/// Pieces that kept still and then change at once, as when a table swaps the
/// images on its toys for a flash, are photographed in the same frame if they
/// fill this share of the screen: drawing them costs as much as the photograph.
const LARGE_SHARE: u64 = 100;
/// How many frames count as having kept still for that.
const QUIET: u32 = 3;

/// The most room there is for the pictures of one kind, in screens.
const MOST_SCREENS: u32 = 8;

/// How close a ball has to be for its shadow to show on a piece, in radii.
const SHADOW_REACH: f32 = 4.0;

/// What a see-through piece is photographed in: how it looks and how much it
/// covers, and how much of the light behind it comes through.
pub(crate) const PICTURE_FORMATS: [wgpu::TextureFormat; 2] =
    [crate::post::HDR_FORMAT, wgpu::TextureFormat::Rgb10a2Unorm];

/// Everything a piece looks different after.
pub(crate) type Looks = (Mat4, u64);

/// Mirrors `RestingIn` in `resting.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuSprite {
    /// Left, top, right and bottom in clip space.
    rect: [f32; 4],
    /// From a pixel of the screen to the one of the atlas.
    offset: [i32; 2],
    fade: f32,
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
    /// How many of those it takes for its photograph.
    patience: u32,
    sprite: Option<Sprite>,
    /// The pictures of how it looked before, while their slots last.
    earlier: Vec<(Looks, Sprite)>,
    /// Which of the instances shows it.
    instance: u32,
    /// A ball is close enough to darken it, which its picture cannot show.
    shadowed: bool,
}

impl Piece {
    fn is_due(&self) -> bool {
        self.looks.is_some() && self.still_frames >= self.patience && self.sprite.is_none()
    }

    fn shown_sprite(&self) -> Option<Sprite> {
        self.sprite.filter(|_| !self.shadowed)
    }
}

/// Which pieces are pictured.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Solid,
    SeeThrough,
}

impl Kind {
    fn looks(self, dynamic: &DynamicParts, piece: usize) -> Option<Looks> {
        match self {
            Self::Solid => dynamic.looks(piece),
            Self::SeeThrough => dynamic.see_through_looks(piece),
        }
    }
}

struct Atlas {
    /// The size of the screen the pictures are taken of.
    size: (u32, u32),
    color: wgpu::TextureView,
    /// How much light from behind comes through, for see-through pieces.
    through: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    bind: wgpu::BindGroup,
    /// The light from behind that `bind` reads.
    transmission: wgpu::TextureView,
    shelves: Shelves,
    /// Pixels of slots whose piece has changed since.
    wasted: u64,
    blank: bool,
}

impl Atlas {
    fn clear(&mut self) {
        self.shelves = Shelves::new(self.shelves.size);
        self.wasted = 0;
        self.blank = true;
    }
}

pub(crate) struct Resting {
    kind: Kind,
    /// `None` where the scene is multisampled, or the depth of a picture
    /// cannot be read back.
    pipeline: Option<wgpu::RenderPipeline>,
    /// Draws a picture into the sum of the still layers, or only the depth of a
    /// solid piece.
    merging: Option<wgpu::RenderPipeline>,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
    atlas: Option<Atlas>,
    /// How much room the atlas has, in screens. Doubles when it is full.
    screens: u32,
    /// What the pictures were taken with: a frame without balls.
    seen_under: Option<Box<GpuFrame>>,
    pieces: Vec<Piece>,
    /// Counts how often all the pictures lost their worth.
    generation: u32,
    frames_since_round: u32,
    instances: Option<wgpu::Buffer>,
    sprites: u32,
}

impl Resting {
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        samples: u32,
        kind: Kind,
    ) -> Self {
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
                texture(2, wgpu::TextureSampleType::Float { filterable: false }),
                texture(3, wgpu::TextureSampleType::Float { filterable: true }),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vpw-resting-transmission"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (stage, blend) = match kind {
            Kind::Solid => ("fs_main", None),
            Kind::SeeThrough => (
                "fs_see_through",
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            ),
        };
        let shader = supported(device, samples)
            .then(|| device.create_shader_module(wgpu::include_wgsl!("resting.wgsl")));
        let make = |stage: &str, targets: &[Option<wgpu::ColorTargetState>]| {
            let shader = shader.as_ref()?;
            Some(device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("vpw-resting"),
                layout: Some(
                    &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("vpw-resting"),
                        bind_group_layouts: &[Some(&layout)],
                        immediate_size: 0,
                    }),
                ),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<GpuSprite>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Sint32x2, 2 => Float32],
                    })],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(stage),
                    targets,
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
            }))
        };
        let pipeline = make(
            stage,
            &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::COLOR,
            })],
        );
        let (stage, write_mask) = match kind {
            Kind::Solid => ("fs_main", wgpu::ColorWrites::empty()),
            Kind::SeeThrough => ("fs_merge", wgpu::ColorWrites::ALL),
        };
        let into_sum = super::still_layers::SUM_FORMATS.map(|format| {
            Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask,
            })
        });
        let merging = make(stage, &into_sum);
        Self {
            kind,
            pipeline,
            merging,
            layout,
            sampler,
            format,
            atlas: None,
            // Ramps and plastics overlap a lot.
            screens: match kind {
                Kind::Solid => 1,
                Kind::SeeThrough => 2,
            },
            seen_under: None,
            pieces: Vec::new(),
            generation: 0,
            frames_since_round: 0,
            instances: None,
            sprites: 0,
        }
    }

    pub fn forget(&mut self) {
        self.drop_pictures();
        self.atlas = None;
    }

    fn drop_pictures(&mut self) {
        self.pieces.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Changes whenever pieces that look the same need new pictures.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Whether a ball darkens a piece, which its picture cannot show.
    pub fn is_shadowed(&self, piece: usize) -> bool {
        self.pieces.get(piece).is_some_and(|p| p.shadowed)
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
        transmission: &wgpu::TextureView,
    ) {
        let kind = self.kind;
        let studio = match kind {
            Kind::Solid => Some(&pipeline.dynamic_opaque),
            Kind::SeeThrough => pipeline.dynamic_pictured.as_ref(),
        };
        let Some(studio) = studio.filter(|_| self.pipeline.is_some()) else {
            return;
        };
        if (0..dynamic.table_parts()).all(|piece| kind.looks(dynamic, piece).is_none()) {
            if !self.pieces.is_empty() {
                self.forget();
            }
            self.sprites = 0;
            return;
        }
        let mut conditions = *frame;
        conditions.balls.fill([0.0; 4]);
        if self.seen_under.as_deref() != Some(&conditions) {
            self.seen_under = Some(Box::new(conditions));
            self.drop_pictures();
        }
        let holds = |atlas: &Atlas| atlas.size == size && atlas.transmission == *transmission;
        if !self.atlas.as_ref().is_some_and(holds) {
            self.drop_pictures();
            self.atlas = Some(self.atlas(device, size, transmission));
        }
        let mut atlas = self.atlas.as_mut().expect("made above");

        if self.pieces.is_empty() {
            atlas.clear();
        }
        self.pieces
            .resize_with(dynamic.table_parts(), Default::default);
        let area = |index| {
            let bounds = dynamic.drawn_box(index);
            Flat::occupied_pixels(camera, std::iter::once(bounds), size)
        };
        let large = u64::from(size.0) * u64::from(size.1) / LARGE_SHARE;
        for (index, piece) in self.pieces.iter_mut().enumerate() {
            let looks = kind.looks(dynamic, index);
            piece.shadowed = looks.is_some()
                && dynamic.takes_ball_shadows(index)
                && in_reach(&frame.balls, dynamic.drawn_box(index));
            if piece.looks == looks {
                piece.still_frames = piece.still_frames.saturating_add(1);
                continue;
            }
            if let (Some(before), Some(sprite)) = (piece.looks, piece.sprite.take()) {
                atlas.wasted += pixels(sprite.area);
                piece.earlier.push((before, sprite));
            }
            piece.looks = looks;
            let known = piece.earlier.iter().position(|(l, _)| Some(*l) == looks);
            if let Some(known) = known {
                let (_, sprite) = piece.earlier.swap_remove(known);
                atlas.wasted -= pixels(sprite.area);
                piece.sprite = Some(sprite);
            }
            // One that has only just changed before may well go on changing.
            let at_once = looks.is_some()
                && piece.sprite.is_none()
                && piece.still_frames >= QUIET
                && pixels(area(index)) > large;
            piece.patience = if at_once { 0 } else { PATIENCE };
            piece.still_frames = 0;
        }

        self.frames_since_round += 1;
        let waiting = |pieces: &[Piece]| -> u64 {
            let due = (0..).zip(pieces).filter(|(_, piece)| piece.is_due());
            due.map(|(index, _)| pixels(area(index))).sum()
        };
        let mut due = self.pieces.iter().filter(|piece| piece.is_due());
        let waited = self.frames_since_round >= PATIENCE;
        if due.any(|piece| waited || piece.patience == 0) {
            self.frames_since_round = 0;
            let mut taken = atlas.shelves.place_all(&mut self.pieces, area);
            let missing = waiting(&self.pieces);
            let grows = self.screens < MOST_SCREENS;
            let crowded = atlas.wasted * if grows { 4 } else { 16 } > atlas.shelves.pixels();
            if missing != 0 && (crowded || grows) {
                // Old pictures make room first, then a larger atlas does.
                if crowded {
                    atlas.clear();
                } else {
                    self.screens *= 2;
                    self.atlas = Some(self.atlas(device, size, transmission));
                }
                atlas = self.atlas.as_mut().expect("made above");
                for piece in &mut self.pieces {
                    piece.sprite = None;
                    piece.earlier.clear();
                }
                taken = atlas.shelves.place_all(&mut self.pieces, area);
            }
            if !taken.is_empty() {
                let mut encoder = device.create_command_encoder(&Default::default());
                atlas.photograph(&mut encoder, (pipeline, studio), dynamic, &taken);
                pipeline.write_live_frame(queue, &conditions);
                queue.submit(Some(encoder.finish()));
                pipeline.write_live_frame(queue, frame);
            }
        }
        self.write_instances(device, queue, dynamic, size);
    }

    fn write_instances(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        dynamic: &DynamicParts,
        size: (u32, u32),
    ) {
        let (width, height) = (size.0 as f32, size.1 as f32);
        let pieces = self.pieces.iter_mut().enumerate();
        let shown = pieces.filter_map(|(index, piece)| {
            let sprite = piece.shown_sprite()?;
            Some((&mut piece.instance, sprite, dynamic.fade(index)))
        });
        let sprites: Vec<GpuSprite> = (0..)
            .zip(shown)
            .map(|(number, (instance, Sprite { area, slot }, fade))| {
                *instance = number;
                let [x, y, w, h] = area;
                GpuSprite {
                    rect: [
                        x as f32 / width * 2.0 - 1.0,
                        1.0 - y as f32 / height * 2.0,
                        (x + w) as f32 / width * 2.0 - 1.0,
                        1.0 - (y + h) as f32 / height * 2.0,
                    ],
                    offset: [slot[0] as i32 - x as i32, slot[1] as i32 - y as i32],
                    fade,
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

    /// Draws all the pictures at once.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw_instances(pass, &self.pipeline, std::iter::once(0..self.sprites));
    }

    /// Draws the pictures of some of the pieces, which all have to have one, in
    /// the order they are given.
    pub fn draw_pieces(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pieces: impl Iterator<Item = usize>,
    ) {
        self.draw_instances(pass, &self.pipeline, self.instances_of(pieces));
    }

    /// The same into the sum of the still layers.
    pub fn merge_pieces(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pieces: impl Iterator<Item = usize>,
    ) {
        self.draw_instances(pass, &self.merging, self.instances_of(pieces));
    }

    fn instances_of(
        &self,
        pieces: impl Iterator<Item = usize>,
    ) -> impl Iterator<Item = std::ops::Range<u32>> {
        let instances = pieces.map(|piece| self.pieces[piece].instance);
        instances.map(|instance| instance..instance + 1)
    }

    fn draw_instances(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &Option<wgpu::RenderPipeline>,
        ranges: impl Iterator<Item = std::ops::Range<u32>>,
    ) {
        let (Some(pipeline), Some(atlas), Some(instances)) =
            (pipeline, &self.atlas, &self.instances)
        else {
            return;
        };
        if self.sprites == 0 {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &atlas.bind, &[]);
        pass.set_vertex_buffer(0, instances.slice(..));
        for range in ranges {
            pass.draw(0..6, range);
        }
    }

    fn atlas(
        &self,
        device: &wgpu::Device,
        size: (u32, u32),
        transmission: &wgpu::TextureView,
    ) -> Atlas {
        let see_through = self.kind == Kind::SeeThrough;
        let room = room(size, self.screens, device.limits().max_texture_dimension_2d);
        let target = |label, format| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: room.0,
                        height: room.1,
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
        let color = target(
            "vpw-resting-color",
            match self.kind {
                Kind::Solid => self.format,
                Kind::SeeThrough => PICTURE_FORMATS[0],
            },
        );
        let through = see_through.then(|| target("vpw-resting-through", PICTURE_FORMATS[1]));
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
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(
                        through.as_ref().unwrap_or(&color),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(transmission),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        Atlas {
            size,
            color,
            through,
            depth,
            bind,
            transmission: transmission.clone(),
            shelves: Shelves::new(room),
            wasted: 0,
            blank: true,
        }
    }
}

impl Atlas {
    fn photograph(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        (pipeline, studio): (&TablePipeline, &wgpu::RenderPipeline),
        dynamic: &DynamicParts,
        taken: &[(usize, Sprite)],
    ) {
        let blank = std::mem::take(&mut self.blank);
        let target = |view| {
            Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: if blank {
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                },
            })
        };
        let targets = std::iter::once(&self.color).chain(&self.through);
        let targets: Vec<_> = targets.map(target).collect();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("vpw-resting-photographs"),
            color_attachments: &targets,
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
        pass.set_pipeline(studio);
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
            dynamic.draw_layers(&mut pass, std::iter::once(index));
        }
    }
}

/// Whether still pieces can be pictured: not where the scene is multisampled,
/// or the depth of a picture cannot be read back.
pub(crate) fn supported(device: &wgpu::Device, samples: u32) -> bool {
    samples == 1 && device.adapter_info().backend != wgpu::Backend::Gl
}

/// The size of a texture with room for so many screens, as far as the device
/// goes. Never less than a screen wide, or a piece could be left without a slot.
fn room((width, height): (u32, u32), screens: u32, largest: u32) -> (u32, u32) {
    let tall = (height * screens).min(largest);
    let wide = (width * height * screens).div_ceil(tall);
    (wide.clamp(width, largest.max(width)), tall)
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

    fn pixels(&self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1)
    }

    /// Gives a slot to each piece that is due, the tallest first: rows of
    /// pictures of one height leave the least room between them.
    fn place_all(
        &mut self,
        pieces: &mut [Piece],
        area: impl Fn(usize) -> [u32; 4],
    ) -> Vec<(usize, Sprite)> {
        let mut waiting: Vec<(usize, [u32; 4])> = (0..pieces.len())
            .filter(|&index| pieces[index].is_due())
            .map(|index| (index, area(index)))
            .collect();
        waiting.sort_by_key(|(_, area)| std::cmp::Reverse(area[3]));
        waiting
            .into_iter()
            .filter_map(|(index, area)| {
                pieces[index].sprite = self.place(area);
                Some((index, pieces[index].sprite?))
            })
            .collect()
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
    fn the_atlas_grows_downwards_then_sideways_within_the_device() {
        assert_eq!(room((1920, 1080), 1, 4096), (1920, 1080));
        assert_eq!(room((1920, 1080), 2, 4096), (1920, 2160));
        assert_eq!(room((1920, 1080), 4, 4096), (2025, 4096));
        assert_eq!(room((1080, 1920), 4, 4096), (2025, 4096));
        assert_eq!(room((1920, 1080), 8, 2048), (2048, 2048));
        assert_eq!(room((3840, 2160), 1, 2048), (3840, 2048));
    }

    #[test]
    fn pieces_of_mixed_heights_are_placed_without_wasting_rows() {
        let due = || Piece {
            looks: Some((Mat4::IDENTITY, 0)),
            ..Default::default()
        };
        let mut pieces: Vec<Piece> = (0..8).map(|_| due()).collect();
        let height = |index: usize| [40, 10][index % 2];
        let area = |index| [0, 0, 50, height(index)];
        // In the order they come, every row would be 40 high and take 160.
        let taken = Shelves::new((100, 100)).place_all(&mut pieces, area);
        assert_eq!(taken.len(), 8);
        assert!(pieces.iter().all(|piece| piece.sprite.is_some()));
    }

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
