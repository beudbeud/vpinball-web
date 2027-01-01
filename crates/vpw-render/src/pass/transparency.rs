//! Visual Pinball's RenderPass sorts transparent draws across pipelines.
//! A flasher can be below a plastic, a decal or a lamp halo. Group adjacent
//! draws only after sorting so batching never changes the composition.
use super::{DynamicParts, Flashers, GpuScene, Lights, TablePipeline};
use crate::scene::Batch;
use std::ops::Range;

/// Depth sorting can put separate runs back together. Only coalesce draws
/// with identical state and consecutive indices in the final blend order.
pub(crate) fn contiguous_draws<K: Eq>(
    draws: impl Iterator<Item = (K, Range<u32>)>,
) -> impl Iterator<Item = (K, Range<u32>)> {
    let mut draws = draws.peekable();
    std::iter::from_fn(move || {
        let (key, mut range) = draws.next()?;
        while let Some((_, next)) =
            draws.next_if(|(state, next)| *state == key && next.start == range.end)
        {
            range.end = next.end;
        }
        Some((key, range))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Surface,
    Moving,
    MovingDepth,
    Pictured,
    Additive,
    PicturedLight,
    Light,
    Flasher,
}

struct Layer {
    source: Source,
    index: usize,
    depth: f32,
}

/// The pictures that stand in for pieces that keep still.
#[derive(Clone, Copy)]
pub(crate) struct Pictures<'a> {
    pub glass: &'a crate::flat::Resting,
    pub light: &'a crate::flat::Resting,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_layers(
    pass: &mut wgpu::RenderPass<'_>,
    pipeline: &TablePipeline,
    scene: &GpuScene,
    dynamic: Option<&DynamicParts>,
    lights: Option<&Lights>,
    flashers: Option<&Flashers>,
    filter: impl Fn(&Batch) -> bool,
    part_visible: impl Fn(usize) -> bool,
    flasher_visible: impl Fn(usize) -> bool,
    pictures: Option<Pictures<'_>>,
) {
    let mut layers = Vec::new();
    for (index, batch) in scene.batches.iter().enumerate() {
        if batch.transparent && filter(batch) {
            layers.push(Layer {
                source: Source::Surface,
                index,
                depth: batch.sort_key,
            });
        }
    }
    if let Some(parts) = dynamic {
        for (index, depth, additive, depth_mask) in parts.layer_depths() {
            if !part_visible(index) {
                continue;
            }
            let source = if additive {
                match pictures {
                    Some(pictures) if pictures.light.covers(index) => Source::PicturedLight,
                    _ => Source::Additive,
                }
            } else if pictures.is_some_and(|pictures| pictures.glass.covers(index)) {
                Source::Pictured
            } else if depth_mask {
                Source::MovingDepth
            } else {
                Source::Moving
            };
            layers.push(Layer {
                source,
                index,
                depth,
            });
        }
    }
    if let Some(lights) = lights {
        layers.extend(lights.layer_depths().map(|(index, depth)| Layer {
            source: Source::Light,
            index,
            depth,
        }));
    }
    if let Some(flashers) = flashers {
        layers.extend(flasher_layers(flashers, flasher_visible));
    }
    sort(&mut layers);
    for run in layers.chunk_by(|a, b| a.source == b.source) {
        let indices = run.iter().map(|layer| layer.index);
        match run[0].source {
            Source::Surface => {
                pass.set_pipeline(&pipeline.blended);
                pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
                pass.set_vertex_buffer(0, scene.vertices.slice(..));
                pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                let mut binding = None;
                let draws = indices.map(|i| {
                    let batch = &scene.batches[i];
                    (
                        batch.binding,
                        batch.first_index..batch.first_index + batch.index_count,
                    )
                });
                for (material, range) in contiguous_draws(draws) {
                    if binding != Some(material) {
                        pass.set_bind_group(1, &scene.bind_groups[material], &[]);
                        binding = Some(material);
                    }
                    pass.draw_indexed(range, 0, 0..1);
                }
            }
            Source::Moving | Source::MovingDepth | Source::Additive => {
                let shader = if run[0].source == Source::Additive {
                    if pipeline.ball_shadows {
                        &pipeline.dynamic_additive
                    } else {
                        &pipeline.dynamic_additive_unshadowed
                    }
                } else if run[0].source == Source::MovingDepth {
                    &pipeline.dynamic_blended_depth
                } else {
                    &pipeline.dynamic_blended
                };
                pass.set_pipeline(shader);
                pass.set_bind_group(0, &pipeline.frame_bind_group, &[]);
                dynamic
                    .expect("queued moving parts")
                    .draw_layers(pass, indices);
            }
            Source::Pictured => pictures
                .expect("queued pictures")
                .glass
                .draw_pieces(pass, indices),
            Source::PicturedLight => pictures
                .expect("queued pictures")
                .light
                .add_pieces(pass, indices),
            Source::Light => lights.expect("queued lights").draw_segments(
                pass,
                &pipeline.frame_bind_group,
                indices,
            ),
            Source::Flasher => flashers.expect("queued flashers").draw_layers(
                pass,
                &pipeline.light_frame_bind_group,
                indices,
                pipeline.ball_shadows,
            ),
        }
    }
}

fn flasher_layers(
    flashers: &Flashers,
    visible: impl Fn(usize) -> bool,
) -> impl Iterator<Item = Layer> {
    let layers = flashers.layer_depths();
    layers
        .filter(move |&(index, _)| visible(index))
        .map(|(index, depth)| Layer {
            source: Source::Flasher,
            index,
            depth,
        })
}

/// RenderDevice::DrawMesh uses depth bias minus world Z. Equal depths
/// preserve submission order, even when the material bindings differ.
fn sort(layers: &mut [Layer]) {
    layers.sort_by(|a, b| b.depth.total_cmp(&a.depth));
}

/// Draws the pictures of pieces and the flashers into the sum of the still
/// layers, in the order [`draw_layers`] has them in.
pub(crate) fn merge_layers(
    pass: &mut wgpu::RenderPass<'_>,
    pipeline: &TablePipeline,
    parts: &DynamicParts,
    flashers: Option<&Flashers>,
    pictures: Pictures<'_>,
    part_visible: impl Fn(usize) -> bool,
    flasher_visible: impl Fn(usize) -> bool,
) {
    let pieces = parts.layer_depths();
    let mut layers: Vec<Layer> = pieces
        .filter(|&(index, ..)| part_visible(index))
        .map(|(index, depth, additive, _)| Layer {
            source: match additive {
                true => Source::PicturedLight,
                false => Source::Pictured,
            },
            index,
            depth,
        })
        .collect();
    if let Some(flashers) = flashers {
        layers.extend(flasher_layers(flashers, flasher_visible));
    }
    sort(&mut layers);
    for run in layers.chunk_by(|a, b| a.source == b.source) {
        let indices = run.iter().map(|layer| layer.index);
        match run[0].source {
            Source::Pictured => pictures.glass.merge_pieces(pass, indices),
            Source::PicturedLight => pictures.light.merge_pieces(pass, indices),
            _ => {
                for index in indices {
                    flashers.expect("queued flashers").merge_layer(
                        pass,
                        &pipeline.light_frame_bind_group,
                        index,
                    );
                }
            }
        }
    }
}

#[test]
fn blend_order_survives_material_changes_gaps_and_reversed_ranges() {
    let draws = [
        (1, 0..3),
        (1, 3..9),
        (2, 9..12),
        (1, 12..15),
        (1, 24..27),
        (1, 15..24),
    ];
    assert_eq!(
        contiguous_draws(draws.into_iter()).collect::<Vec<_>>(),
        [(1, 0..9), (2, 9..12), (1, 12..15), (1, 24..27), (1, 15..24)]
    );
}
