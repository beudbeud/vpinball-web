//! Which parts of an atlas of pictures have anything in them.
//!
//! The picture of a lamp or of a wire ramp is a rectangle that is mostly
//! empty, and adding nothing costs a small GPU as much as adding light. The
//! GPU marks the cells of the atlas that hold something, the marks are read
//! back a few frames later, and from then on only those cells are drawn.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The side of a cell in pixels. `CELL` in `flat.wgsl` and `resting.wgsl`.
const CELL: u32 = 16;
const MARK: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Left, top, width and height.
type Area = [u32; 4];

/// Marks on their way back from the GPU.
struct Pending {
    buffer: wgpu::Buffer,
    arrived: Arc<AtomicBool>,
}

pub(super) struct Cells {
    /// Cells across and down a page. The pages stand side by side.
    grid: (u32, u32),
    marks: wgpu::Texture,
    /// Whether each cell holds something, or is not known to be empty.
    filled: Vec<bool>,
    pending: Option<Pending>,
}

/// Marks the cells, with a shader that knows what counts as something.
pub(super) fn marking_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    [vertex, fragment]: [&str; 2],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("vpw-flat-cells"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vertex),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            targets: &[Some(MARK.into())],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

impl Cells {
    /// For an atlas of pages of this size. All of it counts as filled until the
    /// first marks are back.
    pub fn new(device: &wgpu::Device, page: (u32, u32), pages: u32) -> Self {
        let grid = (page.0.div_ceil(CELL), page.1.div_ceil(CELL));
        // Pages that do not fit beside the others are drawn whole.
        let pages = pages.min(device.limits().max_texture_dimension_2d / grid.0);
        let marks = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vpw-flat-cells"),
            size: wgpu::Extent3d {
                width: grid.0 * pages,
                height: grid.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MARK,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            grid,
            filled: vec![true; (grid.0 * pages * grid.1) as usize],
            marks,
            pending: None,
        }
    }

    /// Something else is in the atlas now.
    pub fn forget(&mut self) {
        self.filled.fill(true);
        self.pending = None;
    }

    /// Marks these areas of the first page anew, or the whole atlas. They count
    /// as filled until the marks are back, with all the earlier ones.
    pub fn mark(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &wgpu::RenderPipeline,
        atlas: &wgpu::BindGroup,
        changed: Option<&[Area]>,
    ) {
        let size = self.marks.size();
        let whole = [[0, 0, size.width, size.height]];
        let changed = changed.map(|areas| areas.iter().copied().map(touched).collect::<Vec<_>>());
        let changed = changed.as_deref().unwrap_or(&whole);
        let bytes_per_row = size
            .width
            .next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vpw-flat-cells"),
            size: u64::from(bytes_per_row) * u64::from(size.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let view = self.marks.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vpw-flat-cells"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, atlas, &[]);
            for &[left, top, width, height] in changed {
                pass.set_scissor_rect(left, top, width, height);
                pass.draw(0..3, 0..1);
                for row in top..top + height {
                    let first = (row * size.width + left) as usize;
                    self.filled[first..first + width as usize].fill(true);
                }
            }
        }
        encoder.copy_texture_to_buffer(
            self.marks.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: None,
                },
            },
            size,
        );
        queue.submit(Some(encoder.finish()));
        let arrived = Arc::new(AtomicBool::new(false));
        let signal = arrived.clone();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            signal.store(result.is_ok(), Ordering::Release);
        });
        self.pending = Some(Pending { buffer, arrived });
    }

    /// Takes in the marks if they are back.
    pub fn receive(&mut self) {
        let arrived = |pending: &mut Pending| pending.arrived.load(Ordering::Acquire);
        let Some(pending) = self.pending.take_if(arrived) else {
            return;
        };
        let Ok(bytes) = pending.buffer.get_mapped_range(..) else {
            return;
        };
        let across = self.marks.width() as usize;
        let rows =
            bytes.chunks(across.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize));
        for (filled, marks) in self.filled.chunks_mut(across).zip(rows) {
            for (filled, mark) in filled.iter_mut().zip(marks) {
                *filled = *mark != 0;
            }
        }
    }

    fn index(&self, page: u32, column: u32, row: u32) -> usize {
        let across = self.marks.width();
        (row * across + page * self.grid.0 + column) as usize
    }

    /// The filled parts of an area of a page.
    pub fn filled_parts(&self, page: u32, area: Area) -> Vec<Area> {
        if (page + 1) * self.grid.0 > self.marks.width() {
            return vec![area];
        }
        filled_parts(area, |column, row| {
            self.filled[self.index(page, column, row)]
        })
    }
}

/// The cells an area has a part in.
fn touched([x, y, width, height]: Area) -> Area {
    let (left, top) = (x / CELL, y / CELL);
    let (right, bottom) = ((x + width).div_ceil(CELL), (y + height).div_ceil(CELL));
    [left, top, right - left, bottom - top]
}

/// Covers the filled cells of an area with rectangles that never overlap, each
/// as wide as its row of cells goes and as tall as that stays the same.
fn filled_parts([x, y, width, height]: Area, filled: impl Fn(u32, u32) -> bool) -> Vec<Area> {
    let (right, bottom) = (x + width, y + height);
    let columns = x / CELL..right.div_ceil(CELL);
    let mut parts: Vec<Area> = Vec::new();
    // Where the rectangles that reach down to this row begin.
    let mut open = 0;
    for row in y / CELL..bottom.div_ceil(CELL) {
        let (top, low) = ((row * CELL).max(y), ((row + 1) * CELL).min(bottom));
        let begun = parts.len();
        let mut column = columns.start;
        let mut above = Vec::new();
        while column < columns.end {
            let start = column;
            while column < columns.end && filled(column, row) {
                column += 1;
            }
            if column > start {
                let (from, to) = ((start * CELL).max(x), (column * CELL).min(right));
                let same = |part: &Area| {
                    part[0] == from && part[2] == to - from && part[1] + part[3] == top
                };
                match (open..begun).find(|&index| same(&parts[index])) {
                    Some(index) => above.push((index, low - top)),
                    None => parts.push([from, top, to - from, low - top]),
                }
            }
            column += 1;
        }
        for (index, more) in above {
            parts[index][3] += more;
        }
        // Nothing before the first one that still reaches down matters.
        while open < parts.len() && parts[open][1] + parts[open][3] < low {
            open += 1;
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_cover_every_filled_cell_once_and_no_empty_one() {
        // A frame with a bar in it, in an area that starts and ends within cells.
        let filled = |column: u32, row: u32| {
            column == 1 || column == 6 || row == 2 || (row == 5 && column != 3)
        };
        let area @ [x, y, width, height] = [20, 9, 93, 90];
        let parts = filled_parts(area, filled);
        for at_y in 0..140 {
            for at_x in 0..140 {
                let inside = |&&[x, y, w, h]: &&Area| {
                    (x..x + w).contains(&at_x) && (y..y + h).contains(&at_y)
                };
                let within = inside(&&[x, y, width, height]);
                let expected = within && filled(at_x / CELL, at_y / CELL);
                let times = parts.iter().filter(inside).count();
                assert_eq!(times, usize::from(expected), "{at_x}, {at_y}");
            }
        }
    }

    #[test]
    fn a_filled_area_stays_in_one_piece() {
        assert_eq!(
            filled_parts([5, 7, 300, 200], |_, _| true),
            [[5, 7, 300, 200]]
        );
        assert!(filled_parts([5, 7, 300, 200], |_, _| false).is_empty());
    }
}
