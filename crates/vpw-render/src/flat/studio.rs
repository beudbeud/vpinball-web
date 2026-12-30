//! Where the photographs are taken when the frame has fewer samples than they
//! deserve. Several samples in one go cost far less than several photographs,
//! and it is all given back once the table is a picture.

use crate::lights::Lights;
use crate::pipeline::TablePipeline;
use crate::post::Post;

pub(super) struct Studio {
    pub post: Post,
    pub pipeline: TablePipeline,
    /// Only for its pipelines: the lamps are the table's.
    pub lights: Lights,
}

impl Studio {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &TablePipeline,
        format: wgpu::TextureFormat,
        samples: u32,
        (width, height): (u32, u32),
    ) -> Self {
        // Nothing here goes to a screen, so that format is never used.
        let post = Post::new(device, queue, format, format, samples, width, height);
        let pipeline = pipeline.resampled(device, queue, format, samples, &post);
        let lights = Lights::new(device, &pipeline, format, samples);
        Self {
            post,
            pipeline,
            lights,
        }
    }
}
