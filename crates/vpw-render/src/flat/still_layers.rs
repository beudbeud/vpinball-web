//! The still layers over the table, merged into one picture.
//!
//! Plastics, ramps, decals and painted flashers cover a table several times
//! over, and most of them never change. Even from pictures, drawing them one
//! over the other is most of a frame on a small GPU. Their sum is kept
//! instead: what they add, how much light from behind they let through, and
//! how much of what is under them they keep.
//!
//! The sum has one depth for all of them, so it cannot have a ball between two
//! layers. Around everything that differs from what was merged, the layers are
//! drawn one by one as before, and the sum everywhere else.

use super::{Flat, Resting, around, merged, pixels};
use crate::dynamic::DynamicParts;
use crate::flashers::Flashers;
use crate::flat::Looks;
use crate::pipeline::{DEPTH_FORMAT, TablePipeline};
use crate::post::HDR_FORMAT;
use vpw_math::{Mat4, Vec3};

/// How many frames a layer keeps still before it is merged, and how many there
/// are at least between two merges.
const PATIENCE: u32 = 30;
/// The same for a layer that kept still and then changed at once. A large share
/// of the screen of those does not wait for the next merge either.
const PATIENCE_AT_ONCE: u32 = 2;
const LARGE_SHARE: f32 = 0.05;
/// The same between merges that only save a small area.
const PATIENCE_FOR_LITTLE: u32 = 240;
/// How many layers deep they have to be for their sum to be worth its memory.
const WORTHWHILE_DEPTH: f32 = 1.5;
/// The most areas to draw layer by layer. Each goes through all the layers.
const MOST_AREAS: usize = 12;

/// What the layers add, how much light from behind they let through, and how
/// much they keep of what is under them.
pub(crate) const SUM_FORMATS: [wgpu::TextureFormat; 3] = [HDR_FORMAT; 3];

type Area = [u32; 4];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Sort {
    /// Only its depth matters: it hides layers.
    Solid,
    /// A flasher that brightens each channel by its own amount.
    Tinting,
    #[default]
    Covering,
}

/// What one piece or flasher is like in this frame.
struct Observed {
    /// `None` while it is not drawn.
    looks: Option<Looks>,
    sort: Sort,
    /// Whether it could go in the sum.
    mergeable: bool,
    /// A ball darkens it, which its looks do not tell.
    shadowed: bool,
}

#[derive(Default)]
struct Layer {
    sort: Sort,
    now: Option<Looks>,
    area: Area,
    still_frames: u32,
    /// How many of those it takes to be merged.
    patience: u32,
    mergeable: bool,
    shadowed: bool,
    /// What it looked like when it was merged, if it was.
    merged: Option<Looks>,
    merged_area: Area,
}

impl Layer {
    fn observe(&mut self, observed: Observed, area: impl FnOnce() -> Area) {
        self.mergeable = observed.mergeable;
        self.shadowed = observed.shadowed;
        if self.now == observed.looks {
            self.still_frames = self.still_frames.saturating_add(1);
            return;
        }
        self.sort = observed.sort;
        self.now = observed.looks;
        self.patience = match self.still_frames {
            PATIENCE.. => PATIENCE_AT_ONCE,
            _ => PATIENCE,
        };
        self.still_frames = 0;
        self.area = if self.now.is_some() { area() } else { [0; 4] };
    }

    fn differs(&self) -> bool {
        self.now != self.merged
    }

    fn is_due(&self) -> bool {
        let settled = self.still_frames >= self.patience;
        self.differs() && settled && (self.mergeable || self.now.is_none())
    }

    fn is_translucent(&self) -> bool {
        self.sort != Sort::Solid
    }

    /// Where it was and where it is.
    fn areas(&self) -> [Area; 2] {
        [self.merged_area, self.area]
    }
}

struct Sum {
    /// One for each of [`SUM_FORMATS`].
    colors: [wgpu::TextureView; 3],
    depth: wgpu::TextureView,
    size: (u32, u32),
    show: wgpu::BindGroup,
    transmission: wgpu::TextureView,
    blank: bool,
    /// Where there is anything in it, without overlap.
    cover: Vec<Area>,
    /// Where the channels are not kept alike.
    tinted: Vec<Area>,
}

struct Pipelines {
    blank: wgpu::RenderPipeline,
    even: wgpu::RenderPipeline,
    kept: wgpu::RenderPipeline,
    added: wgpu::RenderPipeline,
}

/// What the layers are drawn from.
pub(super) struct Table<'a> {
    pub pipeline: &'a TablePipeline,
    pub dynamic: &'a DynamicParts,
    pub flashers: Option<&'a Flashers>,
    pub solid: &'a Resting,
    pub glass: &'a Resting,
    pub light: &'a Resting,
    /// The photograph the table stands on.
    pub photograph: &'a wgpu::BindGroup,
    pub transmission: &'a wgpu::TextureView,
    pub camera: Mat4,
    pub size: (u32, u32),
}

pub(super) struct StillLayers {
    /// `None` where pieces are not pictured either.
    pipelines: Option<Pipelines>,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    sum: Option<Sum>,
    /// The table's pieces, and the flashers after them.
    layers: Vec<Layer>,
    pieces: usize,
    /// Which pictures of the pieces were merged.
    generation: u32,
    frames_since_merge: u32,
    instances: Option<wgpu::Buffer>,
    /// How many of the instances show evenly, and how many tinted after them.
    shown: [u32; 2],
    /// Where the layers are drawn one by one, without overlap.
    apart: Vec<Area>,
}

impl StillLayers {
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        samples: u32,
        photograph: &wgpu::BindGroupLayout,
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
        let float = |filterable| wgpu::TextureSampleType::Float { filterable };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vpw-still-layers"),
            entries: &[
                texture(0, float(false)),
                texture(1, float(false)),
                texture(3, float(false)),
                texture(4, wgpu::TextureSampleType::Depth),
                texture(5, float(true)),
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vpw-still-layers-transmission"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let pipelines = super::resting::supported(device, samples).then(|| {
            let shader = device.create_shader_module(wgpu::include_wgsl!("still_layers.wgsl"));
            Pipelines::new(device, &shader, format, [photograph, &layout])
        });
        Self {
            pipelines,
            layout,
            sampler,
            sum: None,
            layers: Vec::new(),
            pieces: 0,
            generation: 0,
            frames_since_merge: 0,
            instances: None,
            shown: [0; 2],
            apart: Vec::new(),
        }
    }

    pub fn forget(&mut self) {
        self.sum = None;
        self.layers.clear();
        self.shown = [0; 2];
        self.apart.clear();
        self.frames_since_merge = 0;
    }

    /// Whether the sum stands in for the layers outside of [`Self::apart`].
    pub fn is_shown(&self) -> bool {
        self.shown != [0; 2]
    }

    /// Where the layers have to be drawn one by one while the sum is shown.
    pub fn apart(&self) -> &[Area] {
        &self.apart
    }

    pub fn piece_reaches(&self, piece: usize, area: Area) -> bool {
        overlap(self.layers[piece].area, area).is_some()
    }

    pub fn flasher_reaches(&self, flasher: usize, area: Area) -> bool {
        self.piece_reaches(self.pieces + flasher, area)
    }

    /// Takes in how the layers look in this frame, merges anew the ones that
    /// have settled, and works out where the sum shows. `live` is where the
    /// scene has something else over the photograph.
    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        table: &Table<'_>,
        pictured_light: &[bool],
        live: &[Area],
    ) {
        if self.pipelines.is_none() {
            return;
        }
        let generation = [table.solid, table.glass, table.light]
            .iter()
            .map(|pictures| pictures.generation())
            .sum();
        let same_place = self.sum.as_ref().is_none_or(|sum| sum.size == table.size);
        if generation != self.generation || !same_place {
            self.forget();
            self.generation = generation;
        }
        self.observe(table, pictured_light);
        self.frames_since_merge = self.frames_since_merge.saturating_add(1);
        self.merge(device, encoder, table);
        self.lay_out(device, queue, table, live);
    }

    fn observe(&mut self, table: &Table<'_>, pictured_light: &[bool]) {
        let Table {
            dynamic, flashers, ..
        } = *table;
        let on_screen = |bounds: (Vec3, Vec3)| {
            Flat::occupied_pixels(table.camera, std::iter::once(bounds), table.size)
        };
        self.pieces = dynamic.pieces();
        let flasher_count = flashers.map_or(0, Flashers::len);
        self.layers
            .resize_with(self.pieces + flasher_count, Default::default);
        let (pieces, lit) = self.layers.split_at_mut(self.pieces);
        for (index, layer) in pieces.iter_mut().enumerate() {
            let observed = if let Some(looks) = dynamic.looks(index) {
                Observed {
                    looks: Some(looks),
                    sort: Sort::Solid,
                    mergeable: table.solid.covers(index),
                    shadowed: false,
                }
            } else {
                Observed {
                    looks: dynamic
                        .layer_drawn(index)
                        .filter(|_| !pictured_light[index]),
                    sort: Sort::Covering,
                    mergeable: table.glass.covers(index) || table.light.covers(index),
                    shadowed: table.glass.is_shadowed(index) || table.light.is_shadowed(index),
                }
            };
            layer.observe(observed, || on_screen(dynamic.drawn_box(index)));
        }
        let Some(flashers) = flashers else { return };
        for (index, layer) in lit.iter_mut().enumerate() {
            let drawn = flashers.layer_looks(index);
            let observed = Observed {
                looks: drawn.map(|(revision, _)| (Mat4::IDENTITY, u64::from(revision))),
                sort: match drawn {
                    Some((_, true)) => Sort::Tinting,
                    _ => Sort::Covering,
                },
                mergeable: flashers.can_merge(index, table.pipeline.ball_shadows),
                shadowed: false,
            };
            layer.observe(observed, || on_screen(flashers.drawn_box(index)));
        }
    }

    /// Whether enough has settled to be merged now.
    fn is_worthwhile(&self, size: (u32, u32)) -> bool {
        if !self.layers.iter().any(Layer::is_due) {
            return false;
        }
        let waited = self.frames_since_merge >= PATIENCE;
        let area = |areas: &[Area]| areas.iter().copied().map(pixels).sum::<u64>() as f32;
        if self.sum.is_none() {
            let settled = self.layers.iter();
            let settled = settled.filter(|layer| layer.is_translucent() && layer.is_due());
            let areas: Vec<Area> = settled.map(|layer| layer.area).collect();
            let cover = disjoint(areas.iter().copied());
            return waited && area(&areas) > area(&cover) * WORTHWHILE_DEPTH;
        }
        let due = self.layers.iter().filter(|layer| layer.is_due());
        let due = area(&disjoint(due.flat_map(Layer::areas)));
        let screen = (u64::from(size.0) * u64::from(size.1)) as f32;
        let enough = if waited { 0.01 } else { LARGE_SHARE };
        due > screen * enough || self.frames_since_merge >= PATIENCE_FOR_LITTLE
    }

    fn merge(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        table: &Table<'_>,
    ) {
        if !self.is_worthwhile(table.size) {
            return;
        }
        // Everything that differs comes out, and what has settled goes back in.
        let changed = self.layers.iter().filter(|layer| layer.differs());
        let renewed = disjoint(changed.flat_map(|layer| {
            let [was, now] = layer.areas();
            [was, if layer.is_due() { now } else { [0; 4] }]
        }));
        let stays = |layer: &Layer| layer.now.is_some() && (!layer.differs() || layer.is_due());
        let reaches = |area: Area| renewed.iter().any(|&r| overlap(area, r).is_some());
        // A piece without a picture right now cannot be put back.
        let ready = |layer: &Layer| layer.mergeable || !stays(layer) || !reaches(layer.area);
        if !self.layers.iter().all(ready) {
            return;
        }
        for layer in self.layers.iter_mut().filter(|layer| layer.differs()) {
            let due = layer.is_due();
            layer.merged = layer.now.filter(|_| due);
            layer.merged_area = if layer.merged.is_some() {
                layer.area
            } else {
                [0; 4]
            };
        }
        self.frames_since_merge = 0;

        let mut sum = match self.sum.take() {
            Some(sum) => sum,
            None => self.make_sum(device, table),
        };
        let merged = |sort: fn(Sort) -> bool| {
            let layers = self.layers.iter();
            layers
                .filter(move |layer| layer.merged.is_some() && sort(layer.sort))
                .map(|layer| layer.merged_area)
        };
        sum.cover = disjoint(merged(|sort| sort != Sort::Solid));
        sum.tinted = disjoint(merged(|sort| sort == Sort::Tinting));

        let load = |clear| match sum.blank {
            true => wgpu::LoadOp::Clear(clear),
            false => wgpu::LoadOp::Load,
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("vpw-still-layers"),
            color_attachments: &sum.colors.each_ref().map(|view| {
                Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: load(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })
            }),
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &sum.depth,
                depth_ops: Some(wgpu::Operations {
                    load: match sum.blank {
                        true => wgpu::LoadOp::Clear(1.0),
                        false => wgpu::LoadOp::Load,
                    },
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        let pipelines = self.pipelines.as_ref().expect("checked by the caller");
        for &area in &renewed {
            let [left, top, width, height] = area;
            pass.set_scissor_rect(left, top, width, height);
            pass.set_pipeline(&pipelines.blank);
            pass.set_bind_group(0, table.photograph, &[]);
            pass.draw(0..3, 0..1);
            let inside = |index: usize| {
                let layer: &Layer = &self.layers[index];
                layer.merged.is_some() && overlap(layer.merged_area, area).is_some()
            };
            let hides = |&index: &usize| self.layers[index].sort == Sort::Solid && inside(index);
            table
                .solid
                .merge_pieces(&mut pass, (0..self.pieces).filter(hides));
            crate::pass::merge_layers(
                &mut pass,
                table.pipeline,
                table.dynamic,
                table.flashers,
                crate::pass::Pictures {
                    glass: table.glass,
                    light: table.light,
                },
                |piece| self.layers[piece].is_translucent() && inside(piece),
                |flasher| inside(self.pieces + flasher),
            );
        }
        drop(pass);
        sum.blank = false;
        self.sum = Some(sum);
    }

    /// Divides the picture between the sum and the layers one by one.
    fn lay_out(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        table: &Table<'_>,
        live: &[Area],
    ) {
        self.shown = [0; 2];
        self.apart.clear();
        let Some(sum) = &mut self.sum else { return };
        let covered = |area: Area| sum.cover.iter().any(|&c| overlap(area, c).is_some());
        let changed = self.layers.iter().filter(|l| l.differs() || l.shadowed);
        let changed = changed.flat_map(|layer| {
            let matters = move |&area: &Area| layer.is_translucent() || covered(area);
            layer.areas().into_iter().filter(matters)
        });
        let apart = gathered(disjoint(changed.chain(live.iter().copied())), MOST_AREAS);
        let total = |areas: &[Area]| areas.iter().copied().map(pixels).sum::<u64>();
        if total(&apart) * 2 > total(&sum.cover) {
            return;
        }
        let outside = |areas: &[Area], holes: &[Area]| -> Vec<Area> {
            let areas = areas.iter();
            areas.flat_map(|&area| without(area, holes)).collect()
        };
        let mut shown = outside(&outside(&sum.cover, &apart), &sum.tinted);
        let even = shown.len();
        shown.extend(outside(&sum.tinted, &apart));
        if shown.is_empty() {
            return;
        }
        if sum.transmission != *table.transmission {
            let (colors, depth) = (&sum.colors, &sum.depth);
            sum.show = show_binding(
                device,
                &self.layout,
                &self.sampler,
                colors,
                depth,
                table.transmission,
            );
            sum.transmission = table.transmission.clone();
        }
        let (width, height) = (table.size.0 as f32, table.size.1 as f32);
        let rects: Vec<[f32; 4]> = shown
            .iter()
            .map(|&[x, y, w, h]| {
                [
                    x as f32 / width * 2.0 - 1.0,
                    1.0 - y as f32 / height * 2.0,
                    (x + w) as f32 / width * 2.0 - 1.0,
                    1.0 - (y + h) as f32 / height * 2.0,
                ]
            })
            .collect();
        let bytes: &[u8] = bytemuck::cast_slice(&rects);
        let buffer = match &mut self.instances {
            Some(buffer) if buffer.size() >= bytes.len() as u64 => buffer,
            instances => instances.insert(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vpw-still-layers-areas"),
                size: bytes.len().next_power_of_two() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })),
        };
        queue.write_buffer(buffer, 0, bytes);
        self.shown = [even as u32, (shown.len() - even) as u32];
        self.apart = apart;
    }

    /// Draws the sum everywhere but in [`Self::apart`].
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let (Some(pipelines), Some(sum), Some(instances)) =
            (&self.pipelines, &self.sum, &self.instances)
        else {
            return;
        };
        let [even, tinted] = self.shown;
        pass.set_bind_group(0, &sum.show, &[]);
        pass.set_vertex_buffer(0, instances.slice(..));
        if even != 0 {
            pass.set_pipeline(&pipelines.even);
            pass.draw(0..6, 0..even);
        }
        if tinted != 0 {
            for pipeline in [&pipelines.kept, &pipelines.added] {
                pass.set_pipeline(pipeline);
                pass.draw(0..6, even..even + tinted);
            }
        }
    }

    fn make_sum(&self, device: &wgpu::Device, table: &Table<'_>) -> Sum {
        let target = |format| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("vpw-still-layers"),
                    size: wgpu::Extent3d {
                        width: table.size.0,
                        height: table.size.1,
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
        let colors = SUM_FORMATS.map(target);
        let depth = target(DEPTH_FORMAT);
        let transmission = table.transmission;
        let show = show_binding(
            device,
            &self.layout,
            &self.sampler,
            &colors,
            &depth,
            transmission,
        );
        Sum {
            colors,
            depth,
            size: table.size,
            show,
            transmission: transmission.clone(),
            blank: true,
            cover: Vec::new(),
            tinted: Vec::new(),
        }
    }
}

impl Pipelines {
    fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        [photograph, show]: [&wgpu::BindGroupLayout; 2],
    ) -> Self {
        let make = |stages: [&str; 2],
                    layout: &wgpu::BindGroupLayout,
                    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
                    targets: &[Option<wgpu::ColorTargetState>],
                    writes_depth| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("vpw-still-layers"),
                layout: Some(
                    &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("vpw-still-layers"),
                        bind_group_layouts: &[Some(layout)],
                        immediate_size: 0,
                    }),
                ),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some(stages[0]),
                    buffers,
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(stages[1]),
                    targets,
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                // What the solid pieces hide was left out of the sum, and
                // where one has moved since the sum is not drawn.
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(writes_depth),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let area = [Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<[f32; 4]>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![0 => Float32x4],
        })];
        let onto_scene = |stage, src_factor, dst_factor, writes_depth| {
            let target = wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor,
                        dst_factor,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent::REPLACE,
                }),
                write_mask: wgpu::ColorWrites::COLOR,
            };
            make(
                ["vs_area", stage],
                show,
                &area,
                &[Some(target)],
                writes_depth,
            )
        };
        use wgpu::BlendFactor::{One, OneMinusSrcAlpha, Src, Zero};
        Self {
            blank: make(
                ["vs_full", "fs_blank"],
                photograph,
                &[],
                &SUM_FORMATS.map(|format| Some(format.into())),
                true,
            ),
            even: onto_scene("fs_even", One, OneMinusSrcAlpha, true),
            kept: onto_scene("fs_kept", Zero, Src, false),
            added: onto_scene("fs_added", One, One, true),
        }
    }
}

fn show_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    [color, through, kept]: &[wgpu::TextureView; 3],
    depth: &wgpu::TextureView,
    transmission: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let view = |binding, view| wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vpw-still-layers"),
        layout,
        entries: &[
            view(0, color),
            view(1, through),
            view(3, kept),
            view(4, depth),
            view(5, transmission),
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn overlap(a: Area, b: Area) -> Option<Area> {
    let (left, top) = (a[0].max(b[0]), a[1].max(b[1]));
    let right = (a[0] + a[2]).min(b[0] + b[2]);
    let bottom = (a[1] + a[3]).min(b[1] + b[3]);
    (left < right && top < bottom).then(|| [left, top, right - left, bottom - top])
}

/// What is left of an area around the holes in it, without overlap.
fn without(area: Area, holes: &[Area]) -> Vec<Area> {
    let mut left_over = vec![area];
    for &hole in holes {
        left_over = left_over
            .into_iter()
            .flat_map(|area| {
                let [x, y, width, height] = area;
                let Some([left, top, w, h]) = overlap(area, hole) else {
                    return [area, [0; 4], [0; 4], [0; 4]];
                };
                let (right, bottom) = (left + w, top + h);
                [
                    [x, y, width, top - y],
                    [x, bottom, width, y + height - bottom],
                    [x, top, left - x, h],
                    [right, top, x + width - right, h],
                ]
            })
            .filter(|&area| pixels(area) != 0)
            .collect();
    }
    left_over
}

/// The same pixels in areas that do not overlap.
fn disjoint(areas: impl Iterator<Item = Area>) -> Vec<Area> {
    let mut apart = Vec::new();
    for area in merged(areas) {
        let rest = without(area, &apart);
        apart.extend(rest);
    }
    apart
}

/// Joins the neighbours that waste the least until few enough are left. Every
/// step leaves fewer of them, and none that overlap.
fn gathered(mut areas: Vec<Area>, most: usize) -> Vec<Area> {
    while areas.len() > most {
        let wasted = |&(a, b): &(usize, usize)| {
            let (a, b) = (areas[a], areas[b]);
            pixels(around(a, b)).saturating_sub(pixels(a) + pixels(b))
        };
        let pairs = (0..areas.len()).flat_map(|b| (0..b).map(move |a| (a, b)));
        let Some((a, b)) = pairs.min_by_key(wasted) else {
            break;
        };
        let mut joined = around(areas.swap_remove(b), areas.swap_remove(a));
        while let Some(index) = areas.iter().position(|&a| overlap(a, joined).is_some()) {
            joined = around(joined, areas.swap_remove(index));
        }
        areas.push(joined);
    }
    areas
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_divided_without_a_gap_or_an_overlap() {
        let areas = [[2, 2, 10, 4], [8, 0, 6, 12], [20, 5, 4, 4], [0, 9, 9, 9]];
        let holes = [[4, 3, 6, 6], [21, 6, 1, 1], [40, 40, 5, 5]];
        let covers = |areas: &[Area], x, y| {
            let at = areas
                .iter()
                .filter(|&&area| overlap(area, [x, y, 1, 1]).is_some());
            at.count()
        };
        let apart = disjoint(areas.into_iter());
        let around: Vec<Area> = apart.iter().flat_map(|&a| without(a, &holes)).collect();
        for (x, y) in (0..50).flat_map(|x| (0..50).map(move |y| (x, y))) {
            let covered = covers(&areas, x, y) != 0;
            // Areas may be rounded up to the one around several.
            assert!(covers(&apart, x, y) <= 1 && (!covered || covers(&apart, x, y) == 1));
            let expected = covers(&apart, x, y) == 1 && covers(&holes, x, y) == 0;
            assert_eq!(covers(&around, x, y), usize::from(expected), "{x} {y}");
        }
    }

    #[test]
    fn many_small_areas_become_a_few_that_still_hold_them_all() {
        let areas: Vec<Area> = (0..60)
            .map(|i| [i * 37 % 200, i * 53 % 300, 5, 4])
            .collect();
        let few = gathered(disjoint(areas.iter().copied()), 6);
        assert!(few.len() <= 6);
        for &area in &areas {
            assert!(without(area, &few).is_empty());
        }
        let overlaps = |&(a, b): &(usize, usize)| overlap(few[a], few[b]).is_some();
        let mut pairs = (0..few.len()).flat_map(|b| (0..b).map(move |a| (a, b)));
        assert!(!pairs.any(|pair| overlaps(&pair)));
    }
}
