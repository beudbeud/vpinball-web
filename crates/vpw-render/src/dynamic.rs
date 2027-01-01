//! The pieces that move, on the GPU.
//!
//! The static scene bakes its transform once and never touches it again
//! ([`crate::scene`]). That is right for the three thousand parts of a table
//! that stand still and wrong for the dozen that do not: a flipper, a gate, a
//! spinner, a trigger, a bumper's ring, the plunger and the balls.
//!
//! Those go here. Each one keeps its vertices in a local frame, gets its own
//! model matrix in a uniform of its own, and gets its own draw call. Twelve
//! draw calls against a table's twenty-six does not move the needle, and it is
//! the only way a flipper can rotate without re-uploading its vertices.
//!
//! # How it is arranged
//!
//! One vertex buffer and one index buffer for **all** the moving pieces
//! together, same as the static scene: a part is a range of indices, and the
//! buffers are bound once for the whole pass. What changes per draw is group 1
//! (the material) and group 2 (the matrix).
//!
//! Balls are a special case: they all share one range of indices —the same
//! mesh, uploaded once— and differ only in their matrix. Slots for them are
//! reserved up front and hidden while unused, so that starting a multiball does
//! not allocate a buffer in the middle of a frame.

use crate::pipeline::TablePipeline;
use crate::scene::{GpuMaterial, GpuVertex, table_sampler, white_texture};
use crate::texture_upload::geometry_buffer;
use crate::uniform_slots::UniformSlots;
use vpw_math::{Mat4, Vec3};
use vpw_table::animation::AnimatedPart;
use vpw_table::geometry::{Material, Mesh, Scene};

/// How many balls can be on the table at once.
///
/// The most crowded multiball in existence does not reach a dozen. Reserving
/// eight and hiding the unused ones costs eight matrices worth of memory and
/// saves allocating anything while the ball is in play.
pub const MAX_BALLS: usize = 8;

/// What the vertex stage needs of each piece. Mirrors `struct Model` in
/// `dynamic_vs.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuModel {
    model: [[f32; 4]; 4],
    /// Inverse transpose of the above, for the normals.
    normal: [[f32; 4]; 4],
}

impl GpuModel {
    fn new(m: Mat4) -> Self {
        Self {
            model: m.to_cols_array_2d(),
            normal: m.inverse().transpose().to_cols_array_2d(),
        }
    }
}

/// The height a piece sorts by: the middle of it, in world space.
///
/// The original takes the mesh's own centre (`RenderDevice.cpp:2708` is handed
/// `m_d.m_vPosition` for a primitive); the middle of its bounds is the same
/// thing for anything symmetrical and closer to the truth for anything that is
/// not.
fn centre_z(mesh: &Mesh) -> f32 {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for v in &mesh.vertices {
        let z = mesh
            .transform
            .transform_point3(vpw_math::Vec3::new(v.pos[0], v.pos[1], v.pos[2]))
            .z;
        lo = lo.min(z);
        hi = hi.max(z);
    }
    if lo > hi { 0.0 } else { (lo + hi) * 0.5 }
}

/// What a piece that is **light** needs remembering between frames.
///
/// See [`vpw_table::geometry::Additive`]. The layer is added in proportion to
/// how bright its lamp is right now against how bright that lamp is at full
/// power, so its material is rewritten whenever the lamp moves — and only
/// then.
struct LightLayer {
    /// Authored link for callers driving individual layers without a game.
    name: Option<String>,
    color: [f32; 3],
    /// Base alpha for standalone layers or resolved opacity from the game.
    alpha: f32,
    /// What was last written, so a still frame writes nothing.
    written: f32,
    /// Whether what it lies on is part of the table rather than a piece that
    /// can move.
    on_still_ground: bool,
}

impl LightLayer {
    fn contributes(&self) -> bool {
        // SRC_ALPHA, ONE. A black additive tint has no effect even when
        // its lamp is live. Keep the script state for the next tint change.
        self.written != 0.0 && self.color != [0.0; 3]
    }
}

/// One moving piece: a range of indices, a material and a matrix.
struct Part {
    reflected: bool,
    takes_ball_shadows: bool,
    bounds: (Vec3, Vec3),
    first_index: u32,
    index_count: u32,
    material: wgpu::BindGroup,
    material_transparent: bool,
    transparency_by_alpha: [bool; 2],
    /// Folded, as scripts write it any way they like.
    material_name: String,
    inputs: vpw_table::geometry::ShaderInputs,
    /// The script changes its opacity during play.
    fades: bool,
    image: String,
    image_translucent: bool,
    /// Told from its image, material, tint and appearance: the same again when a
    /// script puts back what it had changed. Leaves out [`Part::fade`].
    surface: u64,
    appearance: [f32; 2],
    tint: [f32; 3],
    primitive_depth_mask: Option<bool>,
    model: wgpu::BindGroup,
    transparent: bool,
    /// Hidden pieces are skipped. Only the reserved ball slots use it.
    visible: bool,
    /// What was last written to its slot of `models`.
    ///
    /// Most of a table's moving parts stand still most of the time: measured on
    /// F-14, the median number that move between one frame and the next is
    /// **zero**, out of seventy-three. Writing them all anyway was four
    /// thousand pointless buffer writes a second, each one a trip out of wasm
    /// and into the GPU process. The lights already skip an unchanged write
    /// (`Lights::set_state`); this is the same thing for the parts.
    written: Mat4,
    /// Additive atlas contribution for a baked light.
    layer: Option<LightLayer>,
    /// Where this piece sorts among the see-through ones:
    /// `depthBias - center.z`, which is the original's key
    /// (`RenderDevice.cpp:2708`). Larger is drawn first.
    ///
    /// The height matters as much as the bias, and leaving it out is what put
    /// Circus's baked playfield over its flippers: both carry no bias at all,
    /// so with only the bias to go on the order fell back to whatever they
    /// happened to be uploaded in. With the height in it the playfield sits at
    /// −7 and the flippers at +15, so the field is drawn first and the
    /// flippers over it, which is the way round they are built.
    sort_key: f32,
}

impl Part {
    /// How much there is of a piece whose picture shows it whole and is weighed
    /// by this, so that a fade does not take a new one for every step. Only
    /// where the edges do not become more opaque than the rest, and as long as
    /// it fades only nearly right where the piece covers itself.
    fn fade(&self) -> Option<f32> {
        let even = self.inputs.edge_alpha == 0.0 && self.inputs.alpha < 1.0;
        (self.fades && even).then_some(self.inputs.alpha)
    }

    /// Everything a piece looks different after.
    fn looks(&self) -> crate::flat::Looks {
        let fade = self.fade().map_or(0, f32::to_bits);
        (self.written, self.surface ^ u64::from(fade))
    }

    fn refresh_transparency(&mut self) {
        self.material_transparent = self.transparency_by_alpha[usize::from(self.image_translucent)];
        self.transparent = self.primitive_depth_mask == Some(false)
            || self.material_transparent
            || self.appearance[1] != 0.0;
    }

    fn note_surface(&mut self) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        self.image.to_ascii_lowercase().hash(&mut hasher);
        self.tint.map(f32::to_bits).hash(&mut hasher);
        self.appearance.map(f32::to_bits).hash(&mut hasher);
        let look = &self.inputs;
        let rows = [look.base_color, look.glossy_color, look.clearcoat];
        rows.map(|row| row.map(f32::to_bits)).hash(&mut hasher);
        let alpha = if self.fade().is_some() {
            -1.0
        } else {
            look.alpha
        };
        [
            alpha,
            look.glossy_image_lerp,
            look.glossy_power,
            look.wrap_lighting,
            look.edge,
            look.edge_alpha,
            look.thickness,
        ]
        .map(f32::to_bits)
        .hash(&mut hasher);
        look.is_metal.hash(&mut hasher);
        self.surface = hasher.finish();
    }
}

/// Everything that moves, ready to draw.
pub struct DynamicParts {
    pub(crate) script_images: crate::script_images::ScriptImages,
    material_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: wgpu::TextureView,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// A slot for each of `parts`.
    materials: UniformSlots<GpuMaterial>,
    models: UniformSlots<GpuModel>,
    parts: Vec<Part>,
    /// Where the ball slots start inside `parts`. The table's own pieces come
    /// first, so an index into `parts` is also an index into the
    /// `Vec<AnimatedPart>` it was built from.
    first_ball: usize,
    /// The order the transparent pass walks `parts` in: by each piece's own
    /// depth bias, more negative last, which is what puts a baked table's
    /// overlay over its playfield. Pieces that set no bias keep the order they
    /// were uploaded in. See [`vpw_table::geometry::Mesh::depth_bias`].
    blended_order: Vec<usize>,
}

impl DynamicParts {
    /// The layout of group 2: one matrix per piece.
    pub fn model_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vpw-model-layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        })
    }

    /// Uploads the table's moving pieces plus the ball slots.
    ///
    /// `scene` is only used to resolve materials and textures by name, which is
    /// why the balls —which are in no `.vpx`— carry their own.
    pub fn upload(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &TablePipeline,
        scene: &Scene,
        animated: &[AnimatedPart],
        ball: &Mesh,
        ball_material: &Material,
    ) -> Self {
        let mut images = crate::scene::SceneImages::default();
        let mut parts = Self::upload_with_images(
            device,
            queue,
            pipeline,
            scene,
            animated,
            (ball, ball_material),
            &mut images,
        );
        parts.script_images = crate::script_images::ScriptImages::new(
            scene.images.iter().map(std::borrow::Cow::Borrowed),
            images,
            &Default::default(),
        );
        parts
    }

    pub(crate) fn upload_with_images(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &TablePipeline,
        scene: &Scene,
        animated: &[AnimatedPart],
        (ball, ball_material): (&Mesh, &Material),
        images: &mut crate::scene::SceneImages,
    ) -> Self {
        let sampler = table_sampler(device);
        let white = white_texture(device, queue);

        // To the size: a modern table has millions of them, and growing holds
        // them twice.
        let count = |of: fn(&Mesh) -> usize| animated.iter().map(|part| of(&part.mesh)).sum();
        let mut vertices: Vec<GpuVertex> = Vec::with_capacity(count(|mesh| mesh.vertices.len()));
        let mut indices: Vec<u32> = Vec::with_capacity(count(|mesh| mesh.indices.len()));
        let mut parts = Vec::with_capacity(animated.len() + MAX_BALLS);

        // A piece's vertices go in **unbaked**: the whole point is that its
        // transform is alive.
        let push_mesh = |m: &Mesh, vertices: &mut Vec<GpuVertex>, indices: &mut Vec<u32>| {
            let first_index = indices.len() as u32;
            let base = vertices.len() as u32;
            vertices.extend(m.vertices.iter().map(|v| GpuVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
            }));
            indices.extend(m.indices.iter().map(|i| i + base));
            (first_index, indices.len() as u32 - first_index)
        };

        let slots = animated.len() + 2 * MAX_BALLS;
        let mut material_data = Vec::with_capacity(slots);
        let mut materials = UniformSlots::new(device, "vpw-dynamic-materials", slots);
        let mut models = UniformSlots::new(device, "vpw-models", slots);
        let mut next_slot = 0..slots;

        let mut make_part = |device: &wgpu::Device,
                             mesh: &Mesh,
                             first_index: u32,
                             index_count: u32,
                             material: Option<&Material>,
                             image: Option<&vpw_table::geometry::Image>,
                             transform: Mat4,
                             visible: bool,
                             disable_lighting: f32,
                             depth_bias: f32,
                             centre_z: f32|
         -> (Part, GpuMaterial) {
            let with_alpha = images.prepare_alpha(device, queue, image);
            let slot = next_slot.next().expect("a slot for every piece");
            let resolved = crate::scene::resolve_material(
                device,
                queue,
                &white,
                material,
                image,
                matches!(mesh.kind, vpw_table::geometry::MeshKind::Playfield),
                [disable_lighting, mesh.disable_lighting_below],
                &mut images.textures,
            );
            models.update(slot, |model| *model = GpuModel::new(transform));
            let transparent = material.is_some_and(|m| m.is_transparent(with_alpha));

            let model = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("vpw-model-bg"),
                layout: &pipeline.model_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: models.binding(slot),
                }],
            });
            (
                Part {
                    reflected: true,
                    takes_ball_shadows: false,
                    bounds: mesh.vertices.iter().fold(
                        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                        |(lo, hi), v| {
                            let p = Vec3::from_array(v.pos);
                            (lo.min(p), hi.max(p))
                        },
                    ),
                    first_index,
                    index_count,
                    written: transform,
                    material: crate::scene::material_binding(
                        device,
                        &pipeline.material_layout,
                        materials.binding(slot),
                        &resolved.view,
                        &sampler,
                    ),
                    material_transparent: transparent,
                    transparency_by_alpha: [false, true]
                        .map(|alpha| material.is_some_and(|m| m.is_transparent(alpha))),
                    material_name: material.map_or_else(String::new, |m| m.name.clone()),
                    inputs: material.map(Material::shader_inputs).unwrap_or_default(),
                    image: mesh.image.clone(),
                    fades: false,
                    image_translucent: with_alpha,
                    surface: 0,
                    appearance: [disable_lighting, 0.0],
                    tint: [1.0; 3],
                    primitive_depth_mask: None,
                    model,
                    transparent,
                    visible,
                    layer: None,
                    sort_key: depth_bias - centre_z,
                },
                resolved.data,
            )
        };

        for part in animated {
            let (first_index, index_count) = push_mesh(&part.mesh, &mut vertices, &mut indices);
            let (mut part_made, mut data) = make_part(
                device,
                &part.mesh,
                first_index,
                index_count,
                scene.material(&part.mesh.material),
                scene.image(&part.mesh.image),
                part.mesh.transform,
                true,
                part.mesh.disable_lighting,
                part.mesh.depth_bias,
                match part.anim {
                    vpw_table::animation::Animation::Primitive { origin_z, .. } => origin_z,
                    _ => centre_z(&part.mesh),
                },
            );
            if let vpw_table::animation::Animation::Primitive { depth_mask, .. } = part.anim {
                part_made.primitive_depth_mask = Some(depth_mask);
                part_made.transparent |= !depth_mask;
            }
            // A piece that is light rather than a thing: its material is not a
            // surface at all, and its brightness follows a lamp.
            if let Some(a) = &part.mesh.additive {
                part_made.tint = a.color;
                data = crate::scene::additive_material(a.color, a.alpha);
                part_made.layer = Some(LightLayer {
                    name: a.light.clone(),
                    color: a.color,
                    alpha: a.alpha,
                    written: a.alpha,
                    on_still_ground: true,
                });
            }
            let surface = scene.effects.surface(&part.mesh);
            part_made.reflected = surface.reflected;
            part_made.takes_ball_shadows = surface.shadow_light[3] > 0.0;
            data.set_surface_effects(surface.strength, surface.shadow_light);
            parts.push(part_made);
            material_data.push(data);
        }

        find_still_ground(animated, &mut parts);

        let first_ball = parts.len();
        let (ball_first, ball_count) = push_mesh(ball, &mut vertices, &mut indices);
        // The wear the ball carries: the table's own decal when it brought
        // one (`BLIF`), the made-here scratches when it did not. It rides the
        // mesh's own UVs, and the mesh turns with the physics' quaternion —
        // which is what finally makes the roll *visible*: a perfect mirror
        // looks the same from every orientation, scuffs do not.
        //
        // A table's decal is authored for the original's blending — marks in
        // the colour channels, coverage in the alpha, meant to be added over
        // its ball image — and fed to the material path raw it *becomes* the
        // ball: alpha near zero everywhere, so the steel vanishes and only
        // the scratches float. `ball_wear` folds it into the one shape the
        // shader wants: a multiplicative map, white where the steel is
        // untouched, dimmed where a mark scatters what the mirror would have
        // returned.
        let decal = soften(
            scene
                .image(&scene.ball_decal)
                .and_then(ball_wear)
                .unwrap_or_else(vpw_table::ball::scratches),
        );
        for _ in 0..MAX_BALLS {
            let (part, data) = make_part(
                device,
                ball,
                ball_first,
                ball_count,
                Some(ball_material),
                Some(&decal),
                Mat4::IDENTITY,
                false,
                0.0,
                0.0,
                0.0,
            );
            parts.push(part);
            material_data.push(data);
        }

        // And a shadow slot behind every ball slot: a soft dark disc
        // projected onto the playfield, which is most of what keeps a ball
        // looking like it is *on* the table — above all in the flat mode,
        // where the table under it is a photograph.
        let shadow_mesh = vpw_table::ball::shadow_mesh();
        let (shadow_first, shadow_count) = push_mesh(&shadow_mesh, &mut vertices, &mut indices);
        let shadow_material = vpw_table::ball::shadow_material();
        let shadow_image = vpw_table::ball::shadow_image();
        for _ in 0..MAX_BALLS {
            let (part, data) = make_part(
                device,
                &shadow_mesh,
                shadow_first,
                shadow_count,
                Some(&shadow_material),
                Some(&shadow_image),
                Mat4::IDENTITY,
                false,
                0.0,
                0.0,
                0.0,
            );
            parts.push(part);
            material_data.push(data);
        }

        parts.iter_mut().for_each(Part::note_surface);

        // The order the transparent pass walks in, worked out once: by each
        // piece's own depth bias, more negative last. Stable, so everything at
        // the same bias — which is nearly every table — comes out exactly as
        // it went in.
        let blended_order = {
            let mut order: Vec<usize> = (0..parts.len()).collect();
            order.sort_by(|&a, &b| parts[b].sort_key.total_cmp(&parts[a].sort_key));
            order
        };

        for (slot, resolved) in material_data.into_iter().enumerate() {
            materials.update(slot, |data| *data = resolved);
        }
        materials.flush(queue);
        models.flush(queue);

        Self {
            materials,
            models,
            script_images: Default::default(),
            material_layout: pipeline.material_layout.clone(),
            sampler,
            white,
            vertices: geometry_buffer(
                device,
                queue,
                "vpw-dynamic-vertices",
                vertices,
                wgpu::BufferUsages::VERTEX,
            ),
            indices: geometry_buffer(
                device,
                queue,
                "vpw-dynamic-indices",
                indices,
                wgpu::BufferUsages::INDEX,
            ),
            parts,
            first_ball,
            blended_order,
        }
    }

    pub(crate) fn reflects(&self, index: usize) -> bool {
        self.parts[index].reflected && index < self.first_ball + MAX_BALLS
    }

    /// Pack visible balls so the shader can terminate at the first empty slot.
    pub(crate) fn shadow_balls(&self) -> [[f32; 4]; MAX_BALLS] {
        let mut spheres = [[0.0; 4]; MAX_BALLS];
        for (sphere, part) in spheres.iter_mut().zip(
            self.parts[self.first_ball..][..MAX_BALLS]
                .iter()
                .filter(|p| p.visible),
        ) {
            let m = part.written;
            *sphere = m
                .w_axis
                .truncate()
                .extend(m.x_axis.truncate().length())
                .to_array();
        }
        spheres
    }

    pub(crate) fn reflection_geometry(&self) -> &wgpu::Buffer {
        &self.vertices
    }

    /// What a solid piece of the table looks like, or `None` when it is not
    /// drawn or can be seen through.
    pub(crate) fn looks(&self, index: usize) -> Option<crate::flat::Looks> {
        let part = &self.parts[index];
        let solid = part.visible && !part.transparent && part.layer.is_none();
        (solid && part.index_count != 0).then(|| part.looks())
    }

    /// The same for one that can be seen through and still hides what is drawn
    /// after it behind it. Its picture shows it whole, see [`Self::fade`].
    pub(crate) fn see_through_looks(&self, index: usize) -> Option<crate::flat::Looks> {
        let part = &self.parts[index];
        let glass = part.transparent && part.primitive_depth_mask == Some(true);
        let drawn = part.visible && part.layer.is_none() && part.index_count != 0;
        (glass && drawn).then_some((part.written, part.surface))
    }

    /// The same for a layer of light, whatever its level. One a ball throws its
    /// shadow through has no looks of its own.
    pub(crate) fn light_looks(
        &self,
        index: usize,
        ball_shadows: bool,
    ) -> Option<crate::flat::Looks> {
        let part = &self.parts[index];
        let drawn = part.visible && part.layer.is_some() && part.index_count != 0;
        let alone = !(ball_shadows && part.takes_ball_shadows);
        (drawn && alone).then_some((part.written, part.surface))
    }

    /// How much of its picture a piece shows.
    pub(crate) fn fade(&self, index: usize) -> f32 {
        self.parts[index].fade().unwrap_or(1.0)
    }

    /// The same for whatever is drawn among the layers over the table, light and
    /// all.
    pub(crate) fn layer_drawn(&self, index: usize) -> Option<crate::flat::Looks> {
        let part = &self.parts[index];
        let shows = part.layer.as_ref().is_none_or(LightLayer::contributes);
        let level = part.layer.as_ref().map_or(0, |l| l.written.to_bits());
        let (place, surface) = part.looks();
        let drawn = part.visible && part.index_count != 0 && shows;
        drawn.then_some((place, surface ^ u64::from(level)))
    }

    /// Whether a ball between this piece and its lamp shows on it.
    pub(crate) fn takes_ball_shadows(&self, index: usize) -> bool {
        self.parts[index].takes_ball_shadows
    }

    /// The layers of light that are drawn on what never moves, with the lamp
    /// each belongs to. One a ball throws its shadow through changes with the
    /// ball.
    pub(crate) fn layers_on_still_ground(
        &self,
        ball_shadows: bool,
    ) -> impl Iterator<Item = (usize, Option<&str>)> {
        self.parts
            .iter()
            .enumerate()
            .filter_map(move |(index, part)| {
                let layer = part.layer.as_ref()?;
                let still = layer.on_still_ground && !(ball_shadows && part.takes_ball_shadows);
                (still && part.visible && part.index_count != 0)
                    .then_some((index, layer.name.as_deref()))
            })
    }

    /// What a picture of a layer depends on, besides its level.
    pub(crate) fn layer_looks(&self, index: usize) -> (Mat4, &str) {
        let part = &self.parts[index];
        (part.written, &part.image)
    }

    pub(crate) fn layer_color(&self, index: usize) -> [f32; 3] {
        let layer = self.parts[index].layer.as_ref();
        layer.map_or([0.0; 3], |layer| layer.color)
    }

    /// What a layer adds against [`Self::show_layers_whole`]. `None` while it
    /// is hidden.
    pub(crate) fn layer_level(&self, index: usize) -> Option<[f32; 3]> {
        let part = &self.parts[index];
        let layer = part.layer.as_ref().filter(|_| part.visible)?;
        // Once in the color and once in the blend, see `dynamic_additive`.
        let strength = layer.written * layer.written;
        Some(layer.color.map(|channel| channel * strength))
    }

    /// Shows layers in white at full, for their photograph, or as they were.
    pub(crate) fn show_layers_whole(
        &mut self,
        queue: &wgpu::Queue,
        layers: impl Iterator<Item = usize>,
        whole: bool,
    ) {
        for index in layers {
            let Some(layer) = &self.parts[index].layer else {
                continue;
            };
            let (color, alpha) = if whole {
                ([1.0; 3], 1.0)
            } else {
                (layer.color, layer.written)
            };
            self.materials
                .update(index, |data| data.set_layer(color, alpha));
        }
        // Where they are as well: one may have moved since the last frame.
        self.flush(queue);
    }

    /// The box in the world around one piece.
    pub(crate) fn drawn_box(&self, index: usize) -> (Vec3, Vec3) {
        let part = &self.parts[index];
        crate::flat::moved_box(part.bounds, part.written)
    }

    /// Boxes in the world around the pieces and balls that are drawn.
    pub(crate) fn drawn_boxes(&self) -> impl Iterator<Item = (Vec3, Vec3)> + '_ {
        self.parts
            .iter()
            .filter(|part| part.visible && part.index_count != 0)
            .map(|part| crate::flat::moved_box(part.bounds, part.written))
    }

    /// The same around those that light from behind shows through.
    pub(crate) fn translucent_boxes(&self) -> impl Iterator<Item = (Vec3, Vec3)> + '_ {
        self.parts
            .iter()
            .filter(|part| part.visible && part.index_count != 0)
            .filter(|part| part.transparent && part.layer.is_none())
            .map(|part| crate::flat::moved_box(part.bounds, part.written))
    }

    /// The same around those that cannot be seen through.
    pub(crate) fn solid_boxes(&self) -> impl Iterator<Item = (Vec3, Vec3)> + '_ {
        (0..self.parts.len())
            .filter(|&index| self.looks(index).is_some())
            .map(|index| self.drawn_box(index))
    }

    pub(crate) fn reflected_parts(
        &self,
    ) -> impl Iterator<Item = ((Vec3, Vec3), Option<crate::flat::Looks>)> + '_ {
        self.parts.iter().enumerate().map(|(i, p)| {
            let state = (self.reflects(i) && p.visible && p.index_count != 0).then(|| {
                (
                    p.written,
                    p.looks().1
                        ^ u64::from(p.layer.as_ref().map_or(0, |layer| layer.written.to_bits())),
                )
            });
            (p.bounds, state)
        })
    }

    /// Keep the live material uniform so a swap cannot reset opacity or lighting.
    pub fn set_part_image(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        index: usize,
        name: &str,
    ) {
        let Some(part) = self.parts.get_mut(index) else {
            return;
        };
        if part.image.eq_ignore_ascii_case(name) {
            return;
        }
        part.image.clear();
        part.image.push_str(name);
        part.image.make_ascii_lowercase();
        part.note_surface();
        let picture = self.script_images.resolve(device, queue, &part.image);
        let view = picture.as_ref().map_or(&self.white, |p| &p.view);
        part.material = crate::scene::material_binding(
            device,
            &self.material_layout,
            self.materials.binding(index),
            view,
            &self.sampler,
        );
        if part.layer.is_some() {
            return;
        }
        let alpha = picture.as_ref().is_some_and(|p| p.translucent);
        part.image_translucent = alpha;
        part.refresh_transparency();
        let textured = f32::from(picture.is_some());
        let threshold = picture.map_or(-1.0, |p| p.alpha_test);
        self.materials.update(index, |data| {
            data.flags[0] = textured;
            data.extra[2] = threshold;
        });
    }

    /// Sends the pieces' changes to the GPU, all at once. To be called after
    /// the last of them and before the frame is drawn.
    pub fn flush(&mut self, queue: &wgpu::Queue) {
        self.materials.flush(queue);
        self.models.flush(queue);
    }

    /// How many table pieces there are, not counting the ball slots.
    pub fn table_parts(&self) -> usize {
        self.first_ball
    }

    /// How many there are, the balls and their shadows included.
    pub(crate) fn pieces(&self) -> usize {
        self.parts.len()
    }

    /// Moves one of the table's pieces.
    pub fn set_part_transform(&mut self, index: usize, m: Mat4) {
        self.write(index, Some(m));
    }

    pub fn set_part_tint(&mut self, index: usize, tint: [f32; 3]) {
        let Some(part) = self.parts.get_mut(index) else {
            return;
        };
        if part.tint == tint {
            return;
        }
        part.tint = tint;
        part.note_surface();
        if let Some(layer) = &mut part.layer {
            layer.color = tint;
            let level = layer.written;
            self.materials
                .update(index, |data| data.set_layer(tint, level));
        } else {
            self.materials
                .update(index, |data| data.tint[..3].copy_from_slice(&tint));
        }
    }

    /// Gives a material the script rewrote to the pieces made of it.
    pub fn set_material(&mut self, material: &Material) {
        let inputs = material.shader_inputs();
        for (index, part) in self.parts.iter_mut().enumerate() {
            if part.layer.is_some() || !part.material_name.eq_ignore_ascii_case(&material.name) {
                continue;
            }
            part.fades |= part.inputs.alpha != inputs.alpha;
            part.inputs = inputs;
            part.transparency_by_alpha = [false, true].map(|alpha| material.is_transparent(alpha));
            part.refresh_transparency();
            part.note_surface();
            let whole = part.fade().is_some();
            self.materials
                .update(index, |data| data.set_material(&inputs, whole));
        }
    }

    /// The original multiplies the final shaded alpha by the primitive's
    /// percentage. This stays independent of the texture cutout threshold.
    pub fn set_part_appearance(&mut self, index: usize, opacity: f32, lighting: f32) {
        let Some(part) = self.parts.get_mut(index) else {
            return;
        };
        if let Some(layer) = &mut part.layer {
            layer.alpha = opacity;
            self.set_layer_level(index, 1.0);
            return;
        }
        let appearance = [lighting, 1.0 - opacity.max(0.0)];
        if part.appearance == appearance {
            return;
        }
        part.appearance = appearance;
        part.note_surface();
        part.refresh_transparency();
        self.materials
            .update(index, |data| data.blend[..2].copy_from_slice(&appearance));
    }

    pub fn set_part_visible(&mut self, index: usize, visible: bool) {
        if let Some(part) = self.parts.get_mut(index) {
            part.visible = visible;
        }
    }

    /// Moves ball `index`, or hides it with `None`. Its shadow follows: the
    /// ball's translation dropped to the playfield, its radius read back off
    /// the matrix — the transform is `translation · scale · rotation`, so a
    /// basis vector's length is the radius.
    pub fn set_ball_transform(&mut self, index: usize, m: Option<Mat4>) {
        self.set_ball_pose(index, m, true);
    }

    pub fn set_ball_pose(&mut self, index: usize, m: Option<Mat4>, cast_shadow: bool) {
        if index >= MAX_BALLS {
            return;
        }
        self.write(self.first_ball + index, m);
        let shadow = m.filter(|_| cast_shadow).map(|m| {
            let at = m.w_axis;
            let radius = m.x_axis.truncate().length().max(1.0);
            vpw_table::ball::shadow_transform(Vec3::new(at.x, at.y, 0.0), radius)
        });
        self.write(self.first_ball + MAX_BALLS + index, shadow);
    }

    fn write(&mut self, index: usize, m: Option<Mat4>) {
        let Some(part) = self.parts.get_mut(index) else {
            return;
        };
        match m {
            Some(m) => {
                part.visible = true;
                // An exact comparison on purpose: the question is not whether
                // the piece moved enough to see, it is whether the bytes about
                // to be sent are the ones already there.
                if m != part.written {
                    part.written = m;
                    self.models.update(index, |model| *model = GpuModel::new(m));
                }
            }
            None => part.visible = false,
        }
    }

    /// Whether anything is going to be drawn in the given pass.
    pub fn any(&self, transparent: bool) -> bool {
        self.parts
            .iter()
            .any(|p| p.visible && p.transparent == transparent && p.index_count > 0)
    }

    /// The lamp each additive layer belongs to, by the part's index.
    ///
    /// Resolved by the caller against the *table's* lamps and not the
    /// renderer's, for the reason a bake exists at all: the lamps whose light
    /// has been baked into these layers are switched **invisible** in the file
    /// — their bulbs and halos are already painted into the bake — and an
    /// invisible light is not one this renderer carries. Its state is still
    /// live in the script, which is the only place left to ask. The flashers
    /// resolve their own light-map link the same way.
    pub fn layer_lights(&self) -> impl Iterator<Item = (usize, Option<&str>)> {
        self.parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.layer.as_ref().map(|l| (i, l.name.as_deref())))
    }

    /// How much of layer `index` to add: 0 for a lamp that is off, 1 for one at
    /// full power, and the fraction in between while it fades.
    ///
    /// The original's `m_currentIntensity / (m_intensity * m_intensity_scale)`
    /// (`Primitive::Render`). Writes nothing when the lamp has not moved,
    /// which on a table with hundreds of lamps and a handful changing is
    /// nearly every layer, every frame.
    pub fn set_layer_level(&mut self, index: usize, level: f32) {
        let Some(part) = self.parts.get_mut(index) else {
            return;
        };
        let Some(layer) = &mut part.layer else { return };
        let alpha = layer.alpha * level.max(0.0);
        if alpha == layer.written {
            return;
        }
        layer.written = alpha;
        let color = layer.color;
        self.materials
            .update(index, |data| data.set_layer(color, alpha));
    }

    /// Whether anything is light rather than a thing.
    pub fn any_additive(&self) -> bool {
        self.parts.iter().any(|p| p.visible && p.layer.is_some())
    }

    /// Emits the draws for the additive pass: the pieces that are light. Group
    /// 0 and the additive pipeline have to be bound already.
    pub fn draw_additive(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.draw_additive_filtered(pass, |_| true);
    }

    pub(crate) fn draw_additive_filtered(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        visible: impl Fn(usize) -> bool,
    ) {
        if !self.any_additive() {
            return;
        }
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        for (i, p) in self.parts.iter().enumerate() {
            // A layer with nothing left to add is skipped without changing
            // the script's visibility flag (primitive.cpp:1088).
            if !visible(i)
                || !p.visible
                || !p.layer.as_ref().is_some_and(LightLayer::contributes)
                || p.index_count == 0
            {
                continue;
            }
            pass.set_bind_group(1, &p.material, &[]);
            pass.set_bind_group(2, &p.model, &[]);
            pass.draw_indexed(p.first_index..p.first_index + p.index_count, 0, 0..1);
        }
    }

    /// Emits the draws for one of the two lit passes. Group 0 has to be bound
    /// already; the pipeline too.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, transparent: bool) {
        self.draw_filtered(pass, transparent, |_| true);
    }

    pub(crate) fn layer_depths(&self) -> impl Iterator<Item = (usize, f32, bool, bool)> + '_ {
        self.parts.iter().enumerate().filter_map(|(index, part)| {
            if !part.visible || part.index_count == 0 {
                return None;
            }
            match &part.layer {
                Some(layer) if layer.contributes() => Some((index, part.sort_key, true, false)),
                None if part.transparent => Some((
                    index,
                    part.sort_key,
                    false,
                    part.primitive_depth_mask == Some(true),
                )),
                _ => None,
            }
        })
    }

    pub(crate) fn draw_layers(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        indices: impl Iterator<Item = usize>,
    ) {
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        for index in indices {
            let part = &self.parts[index];
            pass.set_bind_group(1, &part.material, &[]);
            pass.set_bind_group(2, &part.model, &[]);
            pass.draw_indexed(
                part.first_index..part.first_index + part.index_count,
                0,
                0..1,
            );
        }
    }

    pub(crate) fn draw_filtered(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        transparent: bool,
        visible: impl Fn(usize) -> bool,
    ) {
        if !self.any(transparent) {
            return;
        }
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        // The transparent pass has an order to keep; the opaque one has a
        // depth buffer and does not care.
        let order: &[usize] = if transparent {
            &self.blended_order
        } else {
            &[]
        };
        let walk: Box<dyn Iterator<Item = usize>> = if transparent {
            Box::new(order.iter().copied())
        } else {
            Box::new(0..self.parts.len())
        };
        for i in walk {
            if !visible(i) {
                continue;
            }
            let p = &self.parts[i];
            // A layer of light is drawn by `draw_additive` and nowhere else.
            if !p.visible || p.layer.is_some() || p.transparent != transparent || p.index_count == 0
            {
                continue;
            }
            pass.set_bind_group(1, &p.material, &[]);
            pass.set_bind_group(2, &p.model, &[]);
            pass.draw_indexed(p.first_index..p.first_index + p.index_count, 0, 0..1);
        }
    }
}

/// Marks the layers of light that lie on the table itself.
///
/// A baked layer is a copy of the surface it lights, so one that shares its
/// corners with a piece that can move belongs to that piece. A few in common
/// only mean that the two touch.
fn find_still_ground(animated: &[AnimatedPart], parts: &mut [Part]) {
    const LOOKED_AT: usize = 64;
    const TOUCHING: usize = 10;
    let corner = |mesh: &Mesh, vertex: &vpw_table::geometry::Vertex| {
        let at = mesh
            .transform
            .transform_point3(Vec3::from_array(vertex.pos));
        (at * 8.0).round().as_ivec3()
    };
    let moving: std::collections::HashSet<_> = animated
        .iter()
        .zip(parts.iter())
        .filter(|(_, part)| part.layer.is_none())
        .flat_map(|(piece, _)| piece.mesh.vertices.iter().map(|v| corner(&piece.mesh, v)))
        .collect();
    for (piece, part) in animated.iter().zip(parts) {
        if let Some(layer) = &mut part.layer {
            let vertices = &piece.mesh.vertices;
            let step = (vertices.len() / LOOKED_AT).max(1);
            let looked_at = vertices.iter().step_by(step);
            let shared = looked_at
                .clone()
                .filter(|v| moving.contains(&corner(&piece.mesh, v)))
                .count();
            layer.on_still_ground = shared * TOUCHING <= looked_at.len();
        }
    }
}

/// A table's ball decal, folded into the wear map the shader expects.
///
/// The original blends the decal over its ball image — marks in the colour
/// channels, coverage in the alpha (`BallShader.hlsl`, scratches mode). The
/// material path here has no second layer to blend: the ball's one texture
/// multiplies its reflections. So the decal becomes that multiplier — white
/// where it covers nothing, dimmed in proportion to how much mark it carries —
/// which is what a scratch does to a mirror: scatter part of what it would
/// have returned. `None` when the image cannot be decoded, and the caller
/// falls back to the scratches made in `vpw_table::ball`.
/// Blurs the wear until it reads as haze rather than engraving.
///
/// A decal's strokes are drawn pixel-sharp, and pixel-sharp marks on a curved
/// mirror look like cracks in it. Real wear is thousands of overlapping
/// micro-scratches, and what the eye gets of it is a soft smudge. Two passes
/// of a small box blur are that smudge; the horizontal pass wraps, because
/// the sphere's UV seam is a meridian and a blur that stopped at it would
/// draw the seam on the ball.
fn soften(mut wear: vpw_table::geometry::Image) -> vpw_table::geometry::Image {
    let (w, h) = (wear.width as usize, wear.height as usize);
    let Some(px) = wear.rgba.as_mut() else {
        return wear;
    };
    let mut gray: Vec<u16> = px.as_chunks::<4>().0.iter().map(|t| t[0] as u16).collect();
    let mut pass = vec![0u16; gray.len()];
    const R: isize = 2;
    for _ in 0..2 {
        // Horizontal, wrapping.
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0u32;
                for dx in -R..=R {
                    let sx = (x as isize + dx).rem_euclid(w as isize) as usize;
                    sum += gray[y * w + sx] as u32;
                }
                pass[y * w + x] = (sum / (2 * R + 1) as u32) as u16;
            }
        }
        // Vertical, clamped: the poles are not each other's neighbours.
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0u32;
                for dy in -R..=R {
                    let sy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                    sum += pass[sy * w + x] as u32;
                }
                gray[y * w + x] = (sum / (2 * R + 1) as u32) as u16;
            }
        }
    }
    for (texel, g) in px.as_chunks_mut::<4>().0.iter_mut().zip(&gray) {
        let v = *g as u8;
        texel[0] = v;
        texel[1] = v;
        texel[2] = v;
    }
    wear
}

fn ball_wear(image: &vpw_table::geometry::Image) -> Option<vpw_table::geometry::Image> {
    let rgba: std::borrow::Cow<[u8]> = match (&image.rgba, &image.encoded) {
        (Some(px), _) => std::borrow::Cow::Borrowed(px),
        (None, Some(bytes)) => {
            std::borrow::Cow::Owned(image::load_from_memory(bytes).ok()?.to_rgba8().into_raw())
        }
        (None, None) => return None,
    };
    if rgba.len() < (image.width * image.height * 4) as usize {
        return None;
    }
    let px = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|texel| {
            // The mark is the colour itself. Decals of this era are additive
            // maps — black adds nothing, a bright stroke is a scratch — and
            // their alpha is noise (F-14's "Scratches" never rises above 43).
            let mark = texel[..3].iter().copied().max().unwrap_or(0) as u32;
            // Well under half strength: wear is something noticed on the
            // second look, and at full weight the ball reads as damaged
            // rather than played.
            let dim = 255 - (mark / 4) as u8;
            [dim, dim, dim, 255]
        })
        .collect();
    Some(vpw_table::geometry::Image {
        name: "vpw-ball-wear".into(),
        encoded: None,
        rgba: Some(px),
        width: image.width,
        height: image.height,
        has_alpha: false,
        alpha_test: -1.0,
        redrawn: false,
    })
}
