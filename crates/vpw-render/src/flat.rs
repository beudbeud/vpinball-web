//! The flat engine: the table photographed once and played as pictures.
//!
//! For a machine whose GPU cannot afford the table — six hundred thousand
//! triangles through a physically-based shader, twice with the reflection
//! probe — this trades all of it for a handful of textured quads, the way the
//! nineties pinball games did, and leans on one physical fact to stay honest:
//! **light is additive**. Photograph the table dark, photograph it with one
//! lamp lit, and the difference of the two photographs is that lamp's light —
//! its halo, its glow through the plastics, its share of the baked lightmap,
//! everything the real renderer would have drawn for it. Composite
//! `base + Σ level·layer` in HDR, before the tone map, and the arithmetic is
//! the scene's own.
//!
//! What stays live, in real 3D, is everything that moves: the balls, the
//! flippers and the rest of the [`DynamicParts`], the flashers (one of them is
//! the DMD), and the head's score display. A few thousand triangles against
//! the table's fraction of a million. They draw *into* the photograph's own
//! depth — the bake keeps it — so a ball still disappears behind a post that
//! is now only a picture of a post.
//!
//! The bake itself is resumable: a few photographs per frame while the real
//! renderer keeps playing, and the switch happens when the last lamp is done.
//! Nothing here reads back to the CPU — each lamp's screen rectangle comes
//! from projecting its own falloff sphere, and the photographs go straight
//! into an atlas.

mod baked_light;
mod cells;
mod resting;
mod steady_light;
mod still_layers;
mod studio;

use crate::dynamic::DynamicParts;
use crate::flashers::Flashers;
use crate::lights::{Gi, Lights};
use crate::pipeline::TablePipeline;
use crate::post::Post;
use crate::scene::{GpuFrame, GpuScene, GpuVertex};
use vpw_math::glam::BVec3;
use vpw_math::{Mat4, Vec2, Vec3, Vec4};
use wgpu::util::DeviceExt;

use resting::Kind;
pub(crate) use resting::supported as keeps_pictures;
pub(crate) use resting::{Looks, PICTURE_FORMATS, Resting};
pub(crate) use still_layers::SUM_FORMATS;

/// Where a layer's light comes from.
#[derive(Clone, Copy)]
enum Source {
    /// One of the table's lights.
    Lamp(usize),
    /// Light the table brought baked, one of [`Baked::groups`].
    Baked(usize),
}

/// A photographed lamp: where its light lands on screen, and where in the
/// atlas the photograph went.
struct Layer {
    light: Source,
    /// Clip-space rect: x0, y0 (bottom-left) to x1, y1 (top-right).
    rect: [f32; 4],
    /// The atlas slot as uv: top-left, then bottom-right.
    uv: [f32; 4],
    page: u32,
}

impl Layer {
    fn shown_at(&self, [red, green, blue]: [f32; 3]) -> GpuLayer {
        GpuLayer {
            rect: self.rect,
            uv: self.uv,
            meta: [self.page as f32, red, green, blue],
        }
    }
}

/// What one layer instance carries to the vertex stage. Mirrors `LayerIn`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuLayer {
    rect: [f32; 4],
    uv: [f32; 4],
    meta: [f32; 4],
}

impl GpuLayer {
    const ATTRIBUTES: [wgpu::VertexAttribute; 3] =
        wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4];

    /// The parts of it that have light in them.
    fn filled_parts(
        self,
        cells: &cells::Cells,
        (width, height): (u32, u32),
    ) -> impl Iterator<Item = Self> {
        let [left, top, right, bottom] = self.uv;
        let pixel = |at: f32, size: u32| (at * size as f32).round() as u32;
        let (x, y) = (pixel(left, width), pixel(top, height));
        let slot = [x, y, pixel(right, width) - x, pixel(bottom, height) - y];
        let [screen_left, screen_bottom, screen_right, screen_top] = self.rect;
        let parts = cells.filled_parts(self.meta[0] as u32, slot);
        parts.into_iter().map(move |part| {
            // Parts that touch share an edge to the last bit.
            let across = |at: u32| (at - slot[0]) as f32 / slot[2] as f32;
            let down = |at: u32| (at - slot[1]) as f32 / slot[3] as f32;
            let (from, to) = (across(part[0]), across(part[0] + part[2]));
            let (high, low) = (down(part[1]), down(part[1] + part[3]));
            let between = |a: f32, b: f32, share: f32| a * (1.0 - share) + b * share;
            Self {
                rect: [
                    between(screen_left, screen_right, from),
                    between(screen_top, screen_bottom, low),
                    between(screen_left, screen_right, to),
                    between(screen_top, screen_bottom, high),
                ],
                uv: [
                    between(left, right, from),
                    between(top, bottom, high),
                    between(left, right, to),
                    between(top, bottom, low),
                ],
                meta: self.meta,
            }
        })
    }

    fn level(&self) -> Vec3 {
        let [_, red, green, blue] = self.meta;
        Vec3::new(red, green, blue)
    }

    fn set_level(&mut self, level: Vec3) {
        self.meta[1..].copy_from_slice(&level.to_array());
    }

    fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &Self::ATTRIBUTES,
        }
    }
}

fn instance_buffer(device: &wgpu::Device, layers: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("vpw-flat-instances"),
        size: (layers * std::mem::size_of::<GpuLayer>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// Everything that exists once the base photograph is taken.
struct Baked {
    base: wgpu::TextureView,
    /// Depth in an `R32Float` colour texture. See the shader module note.
    depth: wgpu::TextureView,
    /// A real depth buffer for the keep-depth pass itself to sort with.
    scratch_depth: wgpu::TextureView,
    /// One view per page, to photograph into.
    pages: Vec<wgpu::TextureView>,
    live_bind: wgpu::BindGroup,
    blit_bind: wgpu::BindGroup,
    diff_bind: wgpu::BindGroup,
    layers: Vec<Layer>,
    groups: Vec<baked_light::LightGroup>,
    /// The pieces whose light is in the picture this frame.
    pictured_light: Vec<bool>,
    /// Every layer at full, for the photographs to find their slots.
    slots: wgpu::Buffer,
    instances: wgpu::Buffer,
    cells: cells::Cells,
    steady: steady_light::SteadyLight,
    size: (u32, u32),
    /// The part of the picture with anything in it, in pixels: left, top,
    /// width and height. The rest is the color the frame is cleared to.
    occupied: [u32; 4],
}

enum State {
    /// Nothing baked, or what was baked no longer matches the world.
    Invalid,
    /// The base is photographed; lamps from `next` on still need theirs.
    Baking {
        next: usize,
    },
    Ready,
}

pub struct Flat {
    live_layout: wgpu::BindGroupLayout,
    bake_layout: wgpu::BindGroupLayout,
    base_pipeline: wgpu::RenderPipeline,
    layer_pipeline: wgpu::RenderPipeline,
    /// The same into a picture of its own.
    sum_pipeline: wgpu::RenderPipeline,
    resting: Resting,
    resting_glass: Resting,
    resting_light: Resting,
    still_layers: still_layers::StillLayers,
    blit_pipeline: wgpu::RenderPipeline,
    diff_pipeline: wgpu::RenderPipeline,
    light_pipeline: wgpu::RenderPipeline,
    /// Finds the parts of the atlas that have light in them.
    marking_pipeline: wgpu::RenderPipeline,
    /// The static scene's geometry alone, for the depth the photograph keeps.
    depth_only: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    /// How many samples a frame has in each pixel, and a photograph.
    samples: u32,
    photograph_samples: u32,
    /// Made for the time of a bake, where the two differ.
    studio: Option<studio::Studio>,
    state: State,
    baked: Option<Baked>,
}

/// Where in a pixel each photograph is taken. Their mean has smooth edges and
/// calm artwork, which costs nothing once the table is a picture.
const WITHIN_PIXEL: [Vec2; 4] = [
    Vec2::new(0.125, 0.375),
    Vec2::new(-0.375, 0.125),
    Vec2::new(0.375, -0.125),
    Vec2::new(-0.125, -0.375),
];

/// The cameras to photograph from, a fraction of a pixel apart. One is enough
/// where every photograph is already multisampled.
fn cameras(vp: Mat4, (width, height): (u32, u32), samples: u32) -> Vec<Mat4> {
    if samples > 1 {
        return vec![vp];
    }
    let pixel = Vec2::new(2.0 / width as f32, 2.0 / height as f32);
    WITHIN_PIXEL
        .iter()
        .map(|&offset| Mat4::from_translation((offset * pixel).extend(0.0)) * vp)
        .collect()
}

/// Each photograph counts for the share in the blend constant.
pub(crate) const SHARE: wgpu::BlendState = {
    let part = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Constant,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: part,
        alpha: part,
    }
};

/// What one of so many photographs counts for.
fn share_of(photographs: usize) -> wgpu::Color {
    let share = 1.0 / photographs as f64;
    wgpu::Color {
        r: share,
        g: share,
        b: share,
        a: share,
    }
}

/// The batches the photograph excludes and the live pass draws instead: the
/// head's score display and its glass, whose pictures change during play. What
/// is hidden belongs to neither.
fn is_live(b: &crate::scene::Batch) -> bool {
    !b.hidden
        && (vpw_table::backbox::is_score_image(&b.image)
            || (b.backbox && b.image == vpw_table::backglass::BACKGLASS_IMAGE))
}

impl Flat {
    pub fn new(
        device: &wgpu::Device,
        pipeline: &TablePipeline,
        format: wgpu::TextureFormat,
        [samples, photograph_samples]: [u32; 2],
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vpw-flat-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("flat.wgsl").into()),
        });

        let texture = |binding, dimension, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: dimension,
                multisampled: false,
            },
            count: None,
        };
        let float = wgpu::TextureSampleType::Float { filterable: true };
        let live_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vpw-flat-live-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture(1, wgpu::TextureViewDimension::D2, float),
                // Non-filterable: the depth-keeping texture is `R32Float`,
                // and it is only ever `textureLoad`ed.
                texture(
                    2,
                    wgpu::TextureViewDimension::D2,
                    wgpu::TextureSampleType::Float { filterable: false },
                ),
                texture(3, wgpu::TextureViewDimension::D2Array, float),
            ],
        });
        let bake_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vpw-flat-bake-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture(5, wgpu::TextureViewDimension::D2, float),
                texture(6, wgpu::TextureViewDimension::D2, float),
            ],
        });

        let live_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vpw-flat-live-pipeline-layout"),
            bind_group_layouts: &[Some(&live_layout)],
            immediate_size: 0,
        });
        let bake_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vpw-flat-bake-pipeline-layout"),
            bind_group_layouts: &[Some(&bake_layout)],
            immediate_size: 0,
        });

        // The base draw restores the photograph's depth through `frag_depth`,
        // so it writes depth unconditionally; the layers touch neither.
        let base_depth = wgpu::DepthStencilState {
            format: crate::pipeline::DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        };
        let layer_depth = wgpu::DepthStencilState {
            depth_write_enabled: Some(false),
            ..base_depth.clone()
        };

        let base_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("vpw-flat-base"),
            layout: Some(&live_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_full"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_base"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: Some(base_depth),
            multisample: wgpu::MultisampleState {
                count: samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        let layers = |name, depth_stencil, samples| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&live_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_layer"),
                    buffers: &[Some(GpuLayer::layout())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_layer"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        // Added whole: the fragment already scaled itself by the
                        // lamp's level, and a negative difference subtracts.
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent::REPLACE,
                        }),
                        write_mask: wgpu::ColorWrites::COLOR,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil,
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                multiview_mask: None,
                cache: None,
            })
        };
        let layer_pipeline = layers("vpw-flat-layer", Some(layer_depth), samples);
        let sum_pipeline = layers("vpw-flat-sum", None, 1);

        let bake = |name: &str, [vertex, fragment]: [&str; 2], buffers: &[_], format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&bake_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    buffers,
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(SHARE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let blit_pipeline = bake("vpw-flat-blit", ["vs_full", "fs_blit"], &[], format);
        let into_slot = |name: &str, fragment| {
            let buffers = [Some(GpuLayer::layout())];
            bake(name, ["vs_slot", fragment], &buffers, signed_format(format))
        };
        let diff_pipeline = into_slot("vpw-flat-diff", "fs_diff");
        let light_pipeline = into_slot("vpw-flat-light", "fs_light");
        let marking_pipeline = cells::marking_pipeline(
            device,
            &live_pipeline_layout,
            &shader,
            ["vs_full", "fs_cell"],
        );

        // The static scene's vertex stage plus a one-line fragment that
        // writes the fragment's own depth into a colour channel. Written to a
        // colour texture rather than kept as a depth texture because the live
        // pass has to read it back, and the WebGL2 backend cannot fetch from
        // a depth texture.
        let scene_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vpw-flat-depth-shader"),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "{}{}{}{}",
                    include_str!("material.wgsl"),
                    include_str!("ball_shadows.wgsl"),
                    include_str!("table_vs.wgsl"),
                    "@fragment
fn fs_keep_depth(in : VsOut) -> @location(0) vec4<f32> {
                         let texel = textureSample(tex, samp, in.uv);
                         // Holes stay holes, as in fs_main: a flipper is
                         // seen through a sheet of cut-out artwork.
                         let alpha_test = material.extra.z;
                         if (material.flags.x > 0.5 && alpha_test >= 0.0
                             && texel.a <= alpha_test) {
                             discard;
                         }
                         return vec4<f32>(in.clip.z, 0.0, 0.0, 1.0);
}
"
                )
                .into(),
            ),
        });
        let depth_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vpw-flat-depth-pipeline-layout"),
            bind_group_layouts: &[
                Some(&pipeline.frame_layout),
                Some(&pipeline.material_layout),
            ],
            immediate_size: 0,
        });
        let depth_only = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("vpw-flat-depth"),
            layout: Some(&depth_layout),
            vertex: wgpu::VertexState {
                module: &scene_shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(GpuVertex::layout())],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &scene_shader,
                entry_point: Some("fs_keep_depth"),
                targets: &[Some(wgpu::TextureFormat::R32Float.into())],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: crate::pipeline::DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vpw-flat-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            still_layers: still_layers::StillLayers::new(device, format, samples, &live_layout),
            live_layout,
            bake_layout,
            base_pipeline,
            layer_pipeline,
            sum_pipeline,
            resting: Resting::new(device, format, samples, Kind::Solid),
            resting_glass: Resting::new(device, format, samples, Kind::SeeThrough),
            resting_light: Resting::new(device, format, samples, Kind::Light),
            blit_pipeline,
            diff_pipeline,
            light_pipeline,
            marking_pipeline,
            depth_only,
            sampler,
            samples,
            photograph_samples,
            studio: None,
            state: State::Invalid,
            baked: None,
        }
    }

    /// Whatever was baked no longer matches the world: a resize, a new view,
    /// a different room, a lightmap that arrived. The next `bake_step` starts
    /// over.
    pub fn invalidate(&mut self) {
        self.state = State::Invalid;
        self.baked = None;
        self.studio = None;
        self.resting.forget();
        self.resting_glass.forget();
        self.resting_light.forget();
        self.still_layers.forget();
    }

    /// How many layers of baked light the last frame showed from pictures.
    pub(crate) fn pictured_light(&self) -> usize {
        let pictured = self.baked.iter().flat_map(|b| &b.pictured_light);
        pictured.filter(|&&pictured| pictured).count() + self.resting_light.pictured()
    }

    /// How many still pieces are pictures, and whether steady lamps are summed.
    pub(crate) fn savings(&self) -> (usize, bool) {
        let summed = self.baked.as_ref().is_some_and(|b| b.steady.ready);
        (
            self.resting.pictured() + self.resting_glass.pictured(),
            summed,
        )
    }

    /// Whether the last frame showed the still layers merged into one.
    pub(crate) fn merges_layers(&self) -> bool {
        self.still_layers.is_shown()
    }

    pub(crate) fn baking(&self) -> bool {
        matches!(self.state, State::Baking { .. })
    }

    pub fn ready(&self) -> bool {
        matches!(self.state, State::Ready)
    }

    /// Projects a lamp's reach onto the screen. Conservative: the corners of
    /// the box around its falloff sphere, unioned with its mesh's own extent,
    /// expanded a little for the light that creeps along geometry.
    /// What a small photograph counts for against a whole one. All of the
    /// geometry goes through the vertex stage for either.
    const SMALLEST_SHARE: f32 = 0.1;

    /// How many times the picture's own pixels the lamps may take together.
    const LARGEST_ATLAS: u64 = 10;

    /// The pixels these boxes can cover. What reaches behind the eye or out of
    /// the picture is cut off first: the front of a cabinet does both.
    fn occupied_pixels(
        vp: Mat4,
        boxes: impl Iterator<Item = (Vec3, Vec3)>,
        (width, height): (u32, u32),
    ) -> [u32; 4] {
        // Corners by their bits, one for each axis on its high side.
        const FACES: [[u8; 4]; 6] = [
            [0, 1, 3, 2],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 3, 7, 6],
            [0, 2, 6, 4],
            [1, 3, 7, 5],
        ];
        let size = Vec2::new(width as f32, height as f32);
        let (mut first, mut last) = (size, Vec2::ZERO);
        for (low, high) in boxes {
            for face in FACES {
                let corners = face.map(|bits| {
                    let on_low = BVec3::new(bits & 1 == 0, bits & 2 == 0, bits & 4 == 0);
                    vp * Vec3::select(on_low, low, high).extend(1.0)
                });
                for clip in inside_picture(corners.to_vec()) {
                    let at = Vec2::new(clip.x / clip.w + 1.0, 1.0 - clip.y / clip.w) * 0.5 * size;
                    first = first.min(at);
                    last = last.max(at);
                }
            }
        }
        let first = (first.floor() - 1.0).clamp(Vec2::ZERO, size);
        let last = (last.ceil() + 1.0).clamp(first, size);
        let extent = last - first;
        [
            first.x as u32,
            first.y as u32,
            extent.x as u32,
            extent.y as u32,
        ]
    }

    fn screen_rect(
        vp: Mat4,
        foot: &crate::lights::Footprint,
        (width, height): (u32, u32),
    ) -> Option<[f32; 4]> {
        let (bmin, bmax) = (
            foot.bounds.0.min(foot.center - Vec3::splat(foot.radius)),
            foot.bounds.1.max(foot.center + Vec3::splat(foot.radius)),
        );
        let mut min = [f32::MAX; 2];
        let mut max = [f32::MIN; 2];
        let mut ahead = 0;
        for i in 0..8 {
            let corner = Vec3::new(
                if i & 1 == 0 { bmin.x } else { bmax.x },
                if i & 2 == 0 { bmin.y } else { bmax.y },
                if i & 4 == 0 { bmin.z } else { bmax.z },
            );
            let clip = vp * corner.extend(1.0);
            // A corner behind the eye has no screen position — dividing by a
            // negative `w` gives a confident wrong one — so it is left out of
            // the box rather than allowed to define it. A lamp with *every*
            // corner behind the eye is not in this picture at all, and
            // saying so is what keeps the head's four hundred display
            // segments out of an overhead bake: they used to fall back to
            // "the whole screen", which is the most expensive possible
            // answer for a lamp that cannot be seen.
            if clip.w <= 0.0 {
                continue;
            }
            ahead += 1;
            let x = clip.x / clip.w;
            let y = clip.y / clip.w;
            min[0] = min[0].min(x);
            min[1] = min[1].min(y);
            max[0] = max[0].max(x);
            max[1] = max[1].max(y);
        }
        if ahead == 0 {
            return None;
        }
        // Transmitted glow on the plastics above the lamp lands near it on
        // screen but not inside it: as far as it is blurred.
        let spread = 2.0 * crate::post::TRANSMISSION_SPREAD as f32;
        let (w, h) = (spread / width as f32, spread / height as f32);
        Some([
            (min[0] - w).max(-1.0),
            (min[1] - h).max(-1.0),
            (max[0] + w).min(1.0),
            (max[1] + h).min(1.0),
        ])
    }

    /// Plans every lamp's slot and allocates the textures. The atlas pages
    /// are screen-sized; small slots shelf-pack into them, and the lamps
    /// whose light spans the field — the baked-lightmap ones above all — are
    /// photographed at reduced resolution, because a floodlight is
    /// low-frequency by nature.
    /// The smallest surface worth photographing.
    ///
    /// The player starts on a one-by-one canvas and is resized once the page
    /// has measured itself, so the first frames of a session can arrive with
    /// a surface that is not yet a picture. Baking one is worthless — and it
    /// used to be worse than worthless: the shelf packer subtracts its
    /// padding from the width, and one minus two is where this engine
    /// panicked, taking the whole player down with it.
    const SMALLEST: u32 = 32;

    #[expect(
        clippy::too_many_arguments,
        reason = "it lays out everything that is photographed"
    )]
    fn plan(
        &mut self,
        device: &wgpu::Device,
        post: &Post,
        lights: &Lights,
        vp: Mat4,
        format: wgpu::TextureFormat,
        geometry: impl Iterator<Item = (Vec3, Vec3)>,
        dynamic: Option<&DynamicParts>,
        ball_shadows: bool,
    ) {
        let (w, h) = post.scene_size();
        let halos = (0..lights.len()).filter_map(|i| Some(lights.footprint(i)?.bounds));
        let occupied = Self::occupied_pixels(vp, geometry.chain(halos), (w, h));
        log::debug!("flat picture: {occupied:?} of {w}x{h}");
        let (wf, hf) = (w as f32, h as f32);

        // Slot sizes in pixels, from the projected rects.
        struct Planned {
            light: Source,
            rect: [f32; 4],
            size: (u32, u32),
        }
        let mut planned: Vec<Planned> = Vec::new();
        for i in 0..lights.len() {
            let Some(foot) = lights.footprint(i) else {
                continue;
            };
            if lights.full_level(i) <= 0.0 {
                continue;
            }
            let rect = if foot.baked {
                // Its share of the lightmap reaches the whole field, so it
                // gets the whole screen and no projection is asked for.
                [-1.0, -1.0, 1.0, 1.0]
            } else {
                match Self::screen_rect(vp, &foot, (w, h)) {
                    Some(rect) => rect,
                    // Behind the camera: nothing of it is in the photograph.
                    None => continue,
                }
            };
            let Some((rect, size)) = whole_pixels(rect, occupied, (w, h)) else {
                continue;
            };
            planned.push(Planned {
                light: Source::Lamp(i),
                rect,
                size,
            });
        }
        let groups = dynamic
            .map(|dynamic| baked_light::LightGroup::of(dynamic, ball_shadows))
            .unwrap_or_default();
        for (index, group) in groups.iter().enumerate() {
            let boxes = group.boxes(dynamic.expect("where the groups are from"));
            let [x, y, width, height] = Self::occupied_pixels(vp, boxes, (w, h));
            let rect = [
                x as f32 / wf * 2.0 - 1.0,
                1.0 - (y + height) as f32 / hf * 2.0,
                (x + width) as f32 / wf * 2.0 - 1.0,
                1.0 - y as f32 / hf * 2.0,
            ];
            if let Some((rect, size)) = whole_pixels(rect, [0, 0, w, h], (w, h)) {
                planned.push(Planned {
                    light: Source::Baked(index),
                    rect,
                    size,
                });
            }
        }

        // A lamp's photograph has the artwork it lights in it, so every step
        // down shows. Only a table with too much light on it takes one, and
        // the widest lights first.
        let pixels = |size: (u32, u32)| u64::from(size.0) * u64::from(size.1);
        let most_pixels = Self::LARGEST_ATLAS * pixels((w, h));
        log::debug!(
            "flat light: {} photographs, {} of baked light, {:.1} pictures in all",
            planned.len(),
            groups.len(),
            planned.iter().map(|p| pixels(p.size)).sum::<u64>() as f32 / pixels((w, h)) as f32
        );
        for share in [4, 16, 64] {
            if planned.iter().map(|p| pixels(p.size)).sum::<u64>() <= most_pixels {
                break;
            }
            for p in &mut planned {
                if pixels(p.size) * share > pixels((w, h)) {
                    p.size = (p.size.0.div_ceil(2), p.size.1.div_ceil(2));
                }
            }
        }

        // Shelf-pack, tallest first, into screen-sized pages.
        planned.sort_by_key(|p| std::cmp::Reverse(p.size.1));
        const PAD: u32 = 2;
        let mut layers: Vec<Layer> = Vec::new();
        let (mut page, mut x, mut y, mut shelf) = (0u32, 0u32, 0u32, 0u32);
        for p in &planned {
            let (sw, sh) = (p.size.0.clamp(1, w), p.size.1.clamp(1, h));
            if x > 0 && x + sw > w {
                x = 0;
                y += shelf + PAD;
                shelf = 0;
            }
            if y > 0 && y + sh > h {
                page += 1;
                x = 0;
                y = 0;
                shelf = 0;
            }
            layers.push(Layer {
                light: p.light,
                rect: p.rect,
                uv: [
                    x as f32 / wf,
                    y as f32 / hf,
                    (x + sw) as f32 / wf,
                    (y + sh) as f32 / hf,
                ],
                page,
            });
            x += sw + PAD;
            shelf = shelf.max(sh);
        }
        let pages = page + 1;

        let make_target = |label: &str, format: wgpu::TextureFormat, layers: u32| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: layers,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let base_tex = make_target("vpw-flat-base", format, 1);
        let depth_tex = make_target("vpw-flat-base-depth", wgpu::TextureFormat::R32Float, 1);
        let scratch_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vpw-flat-scratch-depth"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: crate::pipeline::DEPTH_FORMAT,
            usage: crate::pipeline::discardable_usage(device),
            view_formats: &[],
        });
        // Two layers minimum: wgpu-hal reads a single layer as a plain
        // picture rather than the array the shader binds.
        let atlas_tex = make_target("vpw-flat-atlas", signed_format(format), pages.max(2));

        let base = base_tex.create_view(&Default::default());
        let depth = depth_tex.create_view(&Default::default());
        let scratch_depth = scratch_tex.create_view(&Default::default());
        let atlas = atlas_tex.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let pages_views = (0..pages)
            .map(|i| {
                atlas_tex.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: i,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();

        let live_bind = |base: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("vpw-flat-live-bg"),
                layout: &self.live_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(base),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&depth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&atlas),
                    },
                ],
            })
        };
        let bake_bind = |lit: &wgpu::TextureView, dark: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("vpw-flat-bake-bg"),
                layout: &self.bake_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(lit),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(dark),
                    },
                ],
            })
        };
        // The blit writes `base`, so its bind group must not also carry it.
        let blit_bind = bake_bind(post.scene_view(), post.scene_view());
        let diff_bind = bake_bind(post.scene_view(), &base);
        let sum = make_target("vpw-flat-steady-light", format, 1).create_view(&Default::default());
        let sum_live = live_bind(&sum);
        let steady = steady_light::SteadyLight::new(
            device,
            sum,
            bake_bind(&base, &base),
            sum_live,
            layers.len(),
        );
        let live_bind = live_bind(&base);

        let slots: Vec<GpuLayer> = layers
            .iter()
            .map(|layer| layer.shown_at([1.0; 3]))
            .collect();
        let slots = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vpw-flat-slots"),
            contents: bytemuck::cast_slice(&slots),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let instances = instance_buffer(device, layers.len().max(1));

        self.baked = Some(Baked {
            base,
            depth,
            scratch_depth,
            pages: pages_views,
            live_bind,
            blit_bind,
            diff_bind,
            layers,
            groups,
            pictured_light: Vec::new(),
            slots,
            instances,
            cells: cells::Cells::new(device, (w, h), pages),
            steady,
            size: (w, h),
            occupied,
        });
    }

    /// One photograph: the static table with the given lamp levels, into the
    /// scene's HDR buffer. The same passes the live renderer runs, minus
    /// everything that moves.
    #[expect(
        clippy::too_many_arguments,
        reason = "a photograph needs the whole studio"
    )]
    fn photograph(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        post: &Post,
        pipeline: &TablePipeline,
        scene: &GpuScene,
        lights: &Lights,
        lamp_pipelines: Option<&Lights>,
        head: bool,
        room: bool,
        reflection: bool,
        backdrop: Option<&wgpu::BindGroup>,
        area: [u32; 4],
    ) {
        // The transmitted-light buffer, with exactly these lamps in it.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vpw-flat-transmitted"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: post.transmission_view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            lights.draw_flat(&mut pass, &pipeline.light_frame_bind_group);
        }
        post.blur_transmission(encoder, &post.transmission_areas(Some(vec![area])));

        if reflection && scene.lighting.reflection_strength > 0.0 {
            let (color, resolve) = post.reflection_color();
            crate::pass::reflection_pass(
                encoder,
                color,
                resolve,
                post.reflection_depth(),
                pipeline,
                scene,
                None,
                Some(crate::post::scaled_area(
                    area,
                    post.scene_size(),
                    post.reflection_size(),
                )),
                |_| true,
                |_| true,
                false,
            );
        }

        let (color, resolve) = post.scene_color();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("vpw-flat-photo"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(pipeline.clear),
                    store: if resolve.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &post.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: crate::pass::depth_store(&post.depth),
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        let [x, y, width, height] = area;
        pass.set_scissor_rect(x, y, width, height);
        if let Some(backdrop) = backdrop {
            pass.set_pipeline(&pipeline.backdrop);
            pass.set_bind_group(0, backdrop, &[]);
            pass.draw(0..6, 0..1);
        }
        pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
        pass.set_pipeline(&pipeline.opaque);
        scene.draw_filtered(&mut pass, |b| {
            !b.transparent && !b.culled && !is_live(b) && b.visible_in(head, room)
        });
        pass.set_pipeline(&pipeline.opaque_culled);
        scene.draw_filtered(&mut pass, |b| {
            b.culled && !is_live(b) && b.visible_in(head, room)
        });
        if scene.batches.iter().any(|b| b.transparent) {
            pass.set_pipeline(&pipeline.blended);
            scene.draw_filtered(&mut pass, |b| {
                b.transparent && !is_live(b) && b.visible_in(head, room)
            });
        }
        let lamp_pipelines = lamp_pipelines.unwrap_or(lights);
        lights.draw_with(lamp_pipelines, &mut pass, &pipeline.frame_bind_group);
    }

    /// Advances the bake by up to `budget` lamp photographs the size of the picture, or more
    /// smaller ones. Returns whether
    /// the flat scene is ready to draw. The caller keeps rendering the real
    /// scene meanwhile; every submission here restores nothing — the caller's
    /// next frame rewrites the frame uniform and the lamp levels it owns.
    #[expect(
        clippy::too_many_arguments,
        reason = "the bake borrows the renderer piecewise"
    )]
    pub fn bake_step(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &TablePipeline,
        post: &Post,
        scene: &GpuScene,
        lights: &mut Lights,
        mut dynamic: Option<&mut DynamicParts>,
        camera_vp: Mat4,
        eye: Vec3,
        lighting: &vpw_table::geometry::Lighting,
        head: bool,
        room: bool,
        reflection: bool,
        backdrop: Option<&wgpu::BindGroup>,
        budget: usize,
    ) -> bool {
        let format = post.format();
        if matches!(self.state, State::Invalid) {
            let (w, h) = post.scene_size();
            if w < Self::SMALLEST || h < Self::SMALLEST {
                // Nothing to photograph yet. Staying invalid means the next
                // frame tries again, which is what happens as soon as the
                // page reports the size it actually laid out.
                return false;
            }
            if self.photograph_samples != self.samples {
                let samples = self.photograph_samples;
                let studio = studio::Studio::new(device, queue, pipeline, format, samples, (w, h));
                self.studio = Some(studio);
            }
        }
        let ball_shadows = pipeline.ball_shadows;
        let studio = self.studio.take();
        let (post, pipeline) = match &studio {
            Some(studio) => (&studio.post, &studio.pipeline),
            None => (post, pipeline),
        };
        let lamp_pipelines = studio.as_ref().map(|studio| &studio.lights);
        let zeros = vec![0.0f32; lights.len()];
        let dark_gi = Gi {
            rows: Vec::new(),
            bounce: [0.0; 3],
            levels: [0.0; 4],
        };

        if matches!(self.state, State::Invalid) {
            let geometry = scene
                .batches
                .iter()
                .filter(|batch| batch.visible_in(head, room))
                .flat_map(|batch| batch.boxes().iter().copied());
            self.plan(
                device,
                post,
                lights,
                camera_vp,
                format,
                geometry,
                dynamic.as_deref(),
                ball_shadows,
            );
            let baked = self.baked.as_ref().expect("plan just built it");

            // The dark photograph, and the depth the live pass will restore.
            lights.prepare(device, queue, Some(&zeros), room);
            let cameras = cameras(camera_vp, baked.size, self.photograph_samples);
            let share = share_of(cameras.len());
            for (taken, &camera) in cameras.iter().enumerate() {
                pipeline.set_frame(
                    queue,
                    camera,
                    eye,
                    lighting,
                    baked.size,
                    &dark_gi,
                    scene.field,
                    None,
                );
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("vpw-flat-bake-base"),
                });
                self.photograph(
                    &mut encoder,
                    post,
                    pipeline,
                    scene,
                    lights,
                    lamp_pipelines,
                    head,
                    room,
                    reflection,
                    backdrop,
                    [0, 0, baked.size.0, baked.size.1],
                );
                // Into its keeping texture.
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("vpw-flat-keep-base"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &baked.base,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: if taken == 0 {
                                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                                } else {
                                    wgpu::LoadOp::Load
                                },
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    pass.set_pipeline(&self.blit_pipeline);
                    pass.set_blend_constant(share);
                    pass.set_bind_group(0, &baked.blit_bind, &[]);
                    pass.draw(0..3, 0..1);
                }
                queue.submit(Some(encoder.finish()));
            }
            // The depth is not a mean: it is seen from the camera itself.
            pipeline.set_frame(
                queue,
                camera_vp,
                eye,
                lighting,
                baked.size,
                &dark_gi,
                scene.field,
                None,
            );
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vpw-flat-bake-depth"),
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("vpw-flat-keep-depth"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &baked.depth,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            // Cleared to the far plane: where no geometry
                            // lands, the live pieces must always win.
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 1.0,
                                g: 1.0,
                                b: 1.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &baked.scratch_depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    ..Default::default()
                });
                pass.set_pipeline(&self.depth_only);
                pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
                scene.draw_filtered(&mut pass, |b| {
                    !b.transparent && !is_live(b) && b.visible_in(head, room)
                });
            }
            queue.submit(Some(encoder.finish()));
            self.state = State::Baking { next: 0 };
            log::trace!(
                "flat bake: base photographed, {} lamps to go",
                baked.layers.len()
            );
        }

        let State::Baking { next } = self.state else {
            return self.ready();
        };
        let baked = self.baked.as_ref().expect("baking implies planned");
        let (w, h) = baked.size;
        let cameras = cameras(camera_vp, baked.size, self.photograph_samples);
        let share = share_of(cameras.len());
        let mut spent = 0.0;
        let mut end = next;
        while end < baked.layers.len() && spent < budget as f32 {
            let l = end;
            end += 1;
            let layer = &baked.layers[l];
            // Only the pixels that are kept, and one around them for the
            // filter of a sprite that shrinks.
            let area = photographed_area(layer.rect, (w, h));
            let covered = (area[2] * area[3]) as f32 / (w * h) as f32;
            spent += covered.max(Self::SMALLEST_SHARE);
            let mut lit = None;
            let gi = match layer.light {
                Source::Lamp(lamp) => {
                    let mut levels = zeros.clone();
                    levels[lamp] = lights.full_level(lamp);
                    lights.prepare(device, queue, Some(&levels), room);
                    lights.gi_solo(lamp)
                }
                Source::Baked(group) => {
                    lit = dynamic.as_deref_mut().map(|d| (&baked.groups[group], d));
                    dark_gi.clone()
                }
            };
            if let Some((group, dynamic)) = &mut lit {
                dynamic.show_layers_whole(queue, group.pieces(), true);
            }

            for &camera in &cameras {
                pipeline.set_frame(queue, camera, eye, lighting, (w, h), &gi, scene.field, None);
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("vpw-flat-bake-lamps"),
                });
                let into_slot = if let Some((group, dynamic)) = &lit {
                    let still = |b: &crate::scene::Batch| {
                        !b.transparent && !is_live(b) && b.visible_in(head, room)
                    };
                    photograph_light(
                        &mut encoder,
                        post,
                        pipeline,
                        scene,
                        still,
                        dynamic,
                        group,
                        area,
                    );
                    &self.light_pipeline
                } else {
                    self.photograph(
                        &mut encoder,
                        post,
                        pipeline,
                        scene,
                        lights,
                        lamp_pipelines,
                        head,
                        room,
                        reflection,
                        backdrop,
                        area,
                    );
                    &self.diff_pipeline
                };
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("vpw-flat-diff"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &baked.pages[layer.page as usize],
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                // The page holds its neighbours, and starts
                                // out blank.
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    pass.set_pipeline(into_slot);
                    pass.set_blend_constant(share);
                    pass.set_bind_group(0, &baked.diff_bind, &[]);
                    pass.set_vertex_buffer(0, baked.slots.slice(..));
                    pass.draw(0..6, l as u32..end as u32);
                }
                queue.submit(Some(encoder.finish()));
            }
            if let Some((group, dynamic)) = &mut lit {
                dynamic.show_layers_whole(queue, group.pieces(), false);
            }
        }

        if end >= baked.layers.len() {
            self.state = State::Ready;
            let baked = self.baked.as_mut().expect("baking implies planned");
            let (atlas, marking) = (&baked.live_bind, &self.marking_pipeline);
            baked.cells.mark(device, queue, marking, atlas, None);
            log::trace!("flat bake: {} lamp sprites ready", baked.layers.len());
        } else {
            self.state = State::Baking { next: end };
            self.studio = studio;
        }
        self.ready()
    }

    /// The pixels of the flat frame that something is drawn on, the pieces
    /// that move included.
    pub(crate) fn occupied(
        &self,
        vp: Mat4,
        dynamic: Option<&DynamicParts>,
        flashers: &Flashers,
    ) -> Option<[u32; 4]> {
        let baked = self.baked.as_ref().filter(|_| self.ready())?;
        let moving = dynamic.into_iter().flat_map(DynamicParts::drawn_boxes);
        let live = Self::occupied_pixels(vp, moving.chain(flashers.drawn_boxes()), baked.size);
        Some(around(baked.occupied, live))
    }

    /// The pixels of what is drawn over the photograph and lets light through,
    /// which is all the live transmitted light is for.
    pub(crate) fn translucent_areas(
        &self,
        vp: Mat4,
        scene: &GpuScene,
        dynamic: Option<&DynamicParts>,
        head: bool,
    ) -> Option<Vec<[u32; 4]>> {
        let baked = self.baked.as_ref().filter(|_| self.ready())?;
        let glass = scene.batches.iter();
        let glass = glass.filter(|batch| head && is_live(batch) && batch.transparent);
        let boxes = dynamic
            .into_iter()
            .flat_map(DynamicParts::translucent_boxes)
            .chain(glass.map(|batch| batch.bounds));
        Some(merged(boxes.map(|bounds| {
            Self::occupied_pixels(vp, std::iter::once(bounds), baked.size)
        })))
    }

    /// The flat frame: the photograph, the lamps at their live levels, and
    /// everything that genuinely moves drawn live over it. Runs inside the
    /// caller's encoder, into the scene's HDR buffer — bloom and tone mapping
    /// pick it up from there exactly as they would a rendered frame.
    ///
    /// `shown` is the part of the photograph to bring back, for when there is
    /// more to it than the table.
    #[expect(
        clippy::too_many_arguments,
        reason = "the live pieces each bring their own state"
    )]
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        post: &Post,
        pipeline: &TablePipeline,
        scene: &GpuScene,
        dynamic: Option<&DynamicParts>,
        lights: &Lights,
        flashers: Option<&Flashers>,
        head: bool,
        overlay: Option<&crate::overlay::ScoreOverlay>,
        camera_vp: Mat4,
        frame: &GpuFrame,
        shown: Option<[u32; 4]>,
    ) {
        let Some(baked) = &mut self.baked else { return };

        let mut pictured_light = std::mem::take(&mut baked.pictured_light);
        pictured_light.clear();
        pictured_light.resize(dynamic.map_or(0, DynamicParts::pieces), false);
        // The lamps' levels this frame, as fractions of their bakes. Only the
        // ones that are not in the picture yet are drawn.
        let mut instances: Vec<GpuLayer> = baked
            .layers
            .iter()
            .map(|layer| {
                layer.shown_at(match layer.light {
                    Source::Lamp(lamp) => {
                        let full = lights.full_level(lamp);
                        [if full > 0.0 {
                            lights.level(lamp) / full
                        } else {
                            0.0
                        }; 3]
                    }
                    Source::Baked(group) => {
                        let group = &baked.groups[group];
                        let level = dynamic.and_then(|dynamic| group.level(dynamic));
                        if level.is_some() {
                            for piece in group.pieces() {
                                pictured_light[piece] = true;
                            }
                        }
                        level.unwrap_or_default()
                    }
                })
            })
            .collect();
        baked.pictured_light = pictured_light;
        baked.steady.update(
            queue,
            encoder,
            [&self.blit_pipeline, &self.sum_pipeline],
            &baked.live_bind,
            &mut instances,
        );
        if let Some(dynamic) = dynamic {
            for resting in [
                &mut self.resting,
                &mut self.resting_glass,
                &mut self.resting_light,
            ] {
                resting.update(
                    device,
                    queue,
                    pipeline,
                    dynamic,
                    frame,
                    camera_vp,
                    baked.size,
                    post.transmission_view(),
                    &baked.pictured_light,
                );
            }
            let live = scene.batches.iter().filter(|b| head && is_live(b));
            let live: Vec<[u32; 4]> = live
                .map(|batch| {
                    Self::occupied_pixels(camera_vp, std::iter::once(batch.bounds), baked.size)
                })
                .collect();
            let table = still_layers::Table {
                pipeline,
                dynamic,
                flashers,
                solid: &self.resting,
                glass: &self.resting_glass,
                light: &self.resting_light,
                photograph: &baked.live_bind,
                transmission: post.transmission_view(),
                camera: camera_vp,
                size: baked.size,
            };
            let pictured_light = &baked.pictured_light;
            self.still_layers
                .update(device, queue, encoder, &table, pictured_light, &live);
        }
        baked.cells.receive();
        let instances: Vec<GpuLayer> = instances
            .iter()
            .flat_map(|layer| layer.filled_parts(&baked.cells, baked.size))
            .collect();
        if !instances.is_empty() {
            let bytes: &[u8] = bytemuck::cast_slice(&instances);
            if baked.instances.size() < bytes.len() as u64 {
                baked.instances = instance_buffer(device, instances.len().next_power_of_two());
            }
            queue.write_buffer(&baked.instances, 0, bytes);
        }

        let (color, resolve) = post.scene_color();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("vpw-flat-frame"),
            timestamp_writes: crate::timing::stamps(
                pipeline.timer.as_ref(),
                crate::timing::Stage::Scene,
            ),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(pipeline.clear),
                    store: if resolve.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &post.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    // The composite reads it back for ambient occlusion.
                    store: crate::pass::depth_store(&post.depth),
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });

        let [left, top, width, height] = shown.unwrap_or(baked.occupied);
        pass.set_scissor_rect(left, top, width, height);
        // The photograph, colour and depth in one draw.
        pass.set_pipeline(&self.base_pipeline);
        let photograph = if baked.steady.ready {
            &baked.steady.live
        } else {
            &baked.live_bind
        };
        pass.set_bind_group(0, photograph, &[]);
        pass.draw(0..3, 0..1);

        // The lamps: one instanced draw for every lit light on the table.
        if !instances.is_empty() {
            pass.set_pipeline(&self.layer_pipeline);
            pass.set_vertex_buffer(0, baked.instances.slice(..));
            pass.draw(0..6, 0..instances.len() as u32);
        }

        pass.set_scissor_rect(0, 0, baked.size.0, baked.size.1);

        self.resting.draw(&mut pass);

        // And the things that truly move, in real 3D against the
        // photograph's depth: the parts and balls, the score display, the
        // flashers. The frame uniform is live, so the ball still catches
        // the lit lamps' glints.
        pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
        if let Some(d) = dynamic.filter(|d| d.any(false)) {
            pass.set_pipeline(&pipeline.dynamic_opaque);
            d.draw_filtered(&mut pass, false, |piece| !self.resting.covers(piece));
        }
        if head && scene.batches.iter().any(|b| is_live(b) && !b.transparent) {
            pass.set_pipeline(&pipeline.opaque);
            scene.draw_filtered(&mut pass, |b| is_live(b) && !b.transparent);
        }
        // The still layers in one go, and one by one around what moves.
        let still = Some(&self.still_layers).filter(|still| still.is_shown());
        let whole = [[0, 0, baked.size.0, baked.size.1]];
        for &area in still.map_or(&whole[..], |still| still.apart()) {
            let [left, top, width, height] = area;
            pass.set_scissor_rect(left, top, width, height);
            crate::pass::draw_layers(
                &mut pass,
                pipeline,
                scene,
                dynamic,
                None,
                flashers,
                |batch| head && is_live(batch),
                |piece| {
                    let near = still.is_none_or(|still| still.piece_reaches(piece, area));
                    near && !baked.pictured_light[piece]
                },
                |flasher| still.is_none_or(|still| still.flasher_reaches(flasher, area)),
                Some(crate::pass::Pictures {
                    glass: &self.resting_glass,
                    light: &self.resting_light,
                }),
            );
        }
        pass.set_scissor_rect(0, 0, baked.size.0, baked.size.1);
        if let Some(still) = still {
            still.draw(&mut pass);
        }
        // The score on the backdrop. Over the photograph whichever kind of
        // window it is: the photograph already has the table in it, and a
        // painted window the table stands on cannot go under it here. The
        // windows are chosen from the corners, where the table is not.
        if let Some(o) = overlay.filter(|o| !o.is_empty()) {
            pass.set_pipeline(&pipeline.sprite);
            o.draw(&mut pass);
        }
    }
}

/// Baked light on its own: the table only hides what is behind it.
#[expect(
    clippy::too_many_arguments,
    reason = "a photograph needs the whole studio"
)]
fn photograph_light(
    encoder: &mut wgpu::CommandEncoder,
    post: &Post,
    pipeline: &TablePipeline,
    scene: &GpuScene,
    still: impl Fn(&crate::scene::Batch) -> bool,
    dynamic: &DynamicParts,
    group: &baked_light::LightGroup,
    [x, y, width, height]: [u32; 4],
) {
    let (color, resolve) = post.scene_color();
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("vpw-flat-baked-light"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            depth_slice: None,
            resolve_target: resolve,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: if resolve.is_some() {
                    wgpu::StoreOp::Discard
                } else {
                    wgpu::StoreOp::Store
                },
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &post.depth,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(1.0),
                store: crate::pass::depth_store(&post.depth),
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    });
    pass.set_scissor_rect(x, y, width, height);
    pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
    pass.set_pipeline(&pipeline.opaque_depth);
    scene.draw_filtered(&mut pass, |b| still(b) && !b.culled);
    pass.set_pipeline(&pipeline.opaque_culled_depth);
    scene.draw_filtered(&mut pass, |b| still(b) && b.culled);
    pass.set_pipeline(&pipeline.dynamic_additive);
    dynamic.draw_layers(&mut pass, group.pieces());
}

/// The box around a box that has been moved.
pub(crate) fn moved_box((low, high): (Vec3, Vec3), by: Mat4) -> (Vec3, Vec3) {
    let start = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    (0..8u8).fold(start, |(least, most), bits| {
        let on_low = BVec3::new(bits & 1 == 0, bits & 2 == 0, bits & 4 == 0);
        let at = by.transform_point3(Vec3::select(on_low, low, high));
        (least.min(at), most.max(at))
    })
}

fn pixels([_, _, width, height]: [u32; 4]) -> u64 {
    u64::from(width) * u64::from(height)
}

/// The same areas without the empty ones, and with those that overlap a lot
/// made into one: a flipper is several pieces in the same place.
fn merged(areas: impl Iterator<Item = [u32; 4]>) -> Vec<[u32; 4]> {
    let mut apart: Vec<[u32; 4]> = Vec::new();
    for mut area in areas.filter(|&area| pixels(area) > 0) {
        while let Some(index) = apart
            .iter()
            .position(|&other| pixels(around(area, other)) <= pixels(area) + pixels(other))
        {
            area = around(area, apart.swap_remove(index));
        }
        apart.push(area);
    }
    apart
}

/// The smallest area around two, either of which may be empty.
fn around(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let empty = |area: [u32; 4]| area[2] == 0 || area[3] == 0;
    if empty(a) {
        return b;
    }
    if empty(b) {
        return a;
    }
    let (left, top) = (a[0].min(b[0]), a[1].min(b[1]));
    let right = (a[0] + a[2]).max(b[0] + b[2]);
    let bottom = (a[1] + a[3]).max(b[1] + b[3]);
    [left, top, right - left, bottom - top]
}

/// The part of a polygon, in clip space, that is ahead of the eye and between
/// the four sides of the picture.
fn inside_picture(mut polygon: Vec<Vec4>) -> Vec<Vec4> {
    const NEAREST: f32 = 1e-3;
    let sides: [fn(Vec4) -> f32; 5] = [
        |p| p.w - NEAREST,
        |p| p.w + p.x,
        |p| p.w - p.x,
        |p| p.w + p.y,
        |p| p.w - p.y,
    ];
    for distance in sides {
        let corners = std::mem::take(&mut polygon);
        for (i, &to) in corners.iter().enumerate() {
            let from = corners[(i + corners.len() - 1) % corners.len()];
            let (before, after) = (distance(from), distance(to));
            if (before < 0.0) != (after < 0.0) {
                polygon.push(from.lerp(to, before / (before - after)));
            }
            if after >= 0.0 {
                polygon.push(to);
            }
        }
    }
    polygon
}

/// A rectangle in clip space, cut to the occupied pixels and widened to whole
/// ones, so that its photograph goes back exactly where it was taken.
fn whole_pixels(
    [left, bottom, right, top]: [f32; 4],
    occupied: [u32; 4],
    (width, height): (u32, u32),
) -> Option<([f32; 4], (u32, u32))> {
    let size = Vec2::new(width as f32, height as f32);
    let from = Vec2::new(occupied[0] as f32, occupied[1] as f32);
    let to = from + Vec2::new(occupied[2] as f32, occupied[3] as f32);
    let first = (Vec2::new(left + 1.0, 1.0 - top) * 0.5 * size).floor();
    let last = (Vec2::new(right + 1.0, 1.0 - bottom) * 0.5 * size).ceil();
    let (first, last) = (first.max(from), last.min(to));
    let extent = last - first;
    if extent.min_element() < 1.0 {
        return None;
    }
    let (low, high) = (first / size * 2.0 - 1.0, last / size * 2.0 - 1.0);
    Some((
        [low.x, -high.y, high.x, -low.y],
        (extent.x as u32, extent.y as u32),
    ))
}

/// The pixels of a rectangle in clip space, and one more on every side.
fn photographed_area(
    [left, bottom, right, top]: [f32; 4],
    (width, height): (u32, u32),
) -> [u32; 4] {
    let size = Vec2::new(width as f32, height as f32);
    let first = (Vec2::new(left + 1.0, 1.0 - top) * 0.5 * size).round() - 1.0;
    let last = (Vec2::new(right + 1.0, 1.0 - bottom) * 0.5 * size).round() + 1.0;
    let first = first.max(Vec2::ZERO);
    let extent = (last.min(size) - first).max(Vec2::ZERO);
    [first.x, first.y, extent.x, extent.y].map(|pixels| pixels as u32)
}

/// What the lamps are kept in. One that darkens has negative light, which the
/// compact format cannot hold.
fn signed_format(scene: wgpu::TextureFormat) -> wgpu::TextureFormat {
    match scene {
        wgpu::TextureFormat::Rg11b10Ufloat => crate::post::HDR_FORMAT,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lights::Footprint;

    fn footprint(at: Vec3) -> Footprint {
        Footprint {
            center: at,
            radius: 20.0,
            bounds: (at - Vec3::splat(20.0), at + Vec3::splat(20.0)),
            baked: false,
        }
    }

    #[test]
    fn pieces_in_the_same_place_are_one_area() {
        let areas = [
            [0, 0, 10, 10],
            [50, 0, 10, 10],
            [2, 0, 10, 10],
            [0, 0, 0, 5],
        ];
        let areas = merged(areas.into_iter());
        assert_eq!(areas, [[50, 0, 10, 10], [0, 0, 12, 10]]);
    }

    #[test]
    fn only_the_part_of_the_picture_with_something_in_it_is_drawn() {
        let half = Vec3::new(0.5, 0.25, 0.5);
        let table = || std::iter::once((-half, half));
        let size = (400, 400);
        assert_eq!(
            Flat::occupied_pixels(Mat4::IDENTITY, table(), size),
            [99, 149, 202, 102]
        );
        let eye_inside =
            vpw_math::glam::camera::lh::proj::directx::perspective(1.0, 1.0, 0.1, 10.0);
        assert_eq!(
            Flat::occupied_pixels(eye_inside, table(), size),
            [0, 0, 400, 400]
        );
        // A narrow table that starts behind the eye and ends far ahead.
        let table = std::iter::once((Vec3::new(-0.1, -2.0, -1.0), Vec3::new(0.1, -1.0, 9.0)));
        let [left, _, width, _] = Flat::occupied_pixels(eye_inside, table, size);
        assert!(left > 100 && width < 200, "{left} {width}");
    }

    /// A lamp the camera cannot see is not photographed.
    ///
    /// This is what keeps a machine's head out of an overhead bake. F-14
    /// carries four hundred and forty-three lamps and most of them are the
    /// display's own segments, standing behind the camera in that view; when
    /// a failed projection fell back to "the whole screen" they each asked
    /// for a full-screen sprite, which is the most expensive possible answer
    /// for something nobody can see.
    #[test]
    fn a_lamp_behind_the_camera_is_not_in_the_picture() {
        let eye = Vec3::new(0.0, -500.0, 200.0);
        let view = vpw_math::glam::camera::lh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
        let proj = vpw_math::glam::camera::lh::proj::directx::perspective(
            45f32.to_radians(),
            1.0,
            10.0,
            5000.0,
        );
        let vp = proj * view;

        // In front of the eye, on the table: it has a rectangle.
        let ahead = Flat::screen_rect(vp, &footprint(Vec3::new(0.0, 0.0, 0.0)), (400, 400));
        assert!(ahead.is_some(), "a lamp on the table is in shot");
        let rect = ahead.expect("just checked");
        assert!(rect[0] < rect[2] && rect[1] < rect[3], "a real rectangle");

        // Well behind it: nothing at all, rather than everything.
        let behind = Flat::screen_rect(vp, &footprint(Vec3::new(0.0, -2000.0, 200.0)), (400, 400));
        assert!(behind.is_none(), "a lamp behind the eye is not in shot");
    }
}
