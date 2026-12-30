//! Many small uniform blocks in one buffer, sent to the GPU together.
//!
//! Every write to a buffer is a job of its own on a tile-based GPU. A table
//! with a lamp show changes hundreds of its pieces a frame, and on a Raspberry
//! Pi sending those one by one took longer than drawing them.

use std::marker::PhantomData;
use std::ops::Range;

pub(crate) struct UniformSlots<T> {
    buffer: wgpu::Buffer,
    /// What the buffer holds once [`Self::flush`] has run.
    bytes: Vec<u8>,
    stride: usize,
    changed: Range<usize>,
    block: PhantomData<T>,
}

impl<T: bytemuck::Pod> UniformSlots<T> {
    pub fn new(device: &wgpu::Device, label: &str, count: usize) -> Self {
        let alignment = device.limits().min_uniform_buffer_offset_alignment as usize;
        let stride = size_of::<T>().next_multiple_of(alignment);
        let bytes = vec![0; stride * count];
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            bytes,
            stride,
            changed: 0..0,
            block: PhantomData,
        }
    }

    pub fn binding(&self, slot: usize) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &self.buffer,
            offset: (slot * self.stride) as u64,
            size: wgpu::BufferSize::new(size_of::<T>() as u64),
        })
    }

    pub fn update(&mut self, slot: usize, change: impl FnOnce(&mut T)) {
        let start = slot * self.stride;
        let place = start..start + size_of::<T>();
        let mut block: T = bytemuck::pod_read_unaligned(&self.bytes[place.clone()]);
        change(&mut block);
        self.bytes[place.clone()].copy_from_slice(bytemuck::bytes_of(&block));
        self.changed = if self.changed.is_empty() {
            place
        } else {
            self.changed.start.min(place.start)..self.changed.end.max(place.end)
        };
    }

    /// Sends the changes. To be called before anything that reads them is
    /// submitted.
    pub fn flush(&mut self, queue: &wgpu::Queue) {
        let changed = std::mem::take(&mut self.changed);
        if !changed.is_empty() {
            queue.write_buffer(
                &self.buffer,
                changed.start as u64,
                &self.bytes[changed.clone()],
            );
        }
    }
}
