//! The game's sound, out of the system's default device.
//!
//! The game renders sound in bursts, once a frame, and the device drains it
//! evenly from a thread of its own. A queue between the two absorbs the
//! difference.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};
use vpw_game::{AUDIO_RATE, Game};

const CHANNELS: usize = 2;
/// Enough to ride out a couple of slow frames, short enough that a flipper is
/// still heard when it moves.
const TARGET_FRAMES: usize = AUDIO_RATE as usize * 60 / 1000;
/// The device buffer to ask for first. The default can be a large one.
const DEVICE_FRAMES: u32 = 512;

type Queue = Arc<Mutex<VecDeque<f32>>>;

fn lock(queue: &Queue) -> MutexGuard<'_, VecDeque<f32>> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct AudioOutput {
    queue: Queue,
    scratch: Vec<f32>,
    /// Held because dropping it stops the sound.
    _stream: cpal::Stream,
}

impl AudioOutput {
    pub fn open() -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("there is no sound device")?;
        let queue = Queue::default();
        let stream = open_stream(&device, BufferSize::Fixed(DEVICE_FRAMES), &queue)
            .or_else(|_| open_stream(&device, BufferSize::Default, &queue))
            .map_err(|error| error.to_string())?;
        stream.play().map_err(|error| error.to_string())?;
        Ok(Self {
            queue,
            scratch: Vec::new(),
            _stream: stream,
        })
    }

    /// Renders whatever keeps the queue at its target depth.
    pub fn pump(&mut self, game: &mut Game) {
        let queued = lock(&self.queue).len() / CHANNELS;
        let wanted = TARGET_FRAMES.saturating_sub(queued);
        if wanted == 0 {
            return;
        }
        self.scratch.clear();
        self.scratch.resize(wanted * CHANNELS, 0.0);
        game.render_audio(&mut self.scratch);
        lock(&self.queue).extend(&self.scratch);
    }
}

fn open_stream(
    device: &cpal::Device,
    buffer_size: BufferSize,
    queue: &Queue,
) -> Result<cpal::Stream, cpal::Error> {
    let config = StreamConfig {
        channels: CHANNELS as u16,
        sample_rate: AUDIO_RATE,
        buffer_size,
    };
    let queue = queue.clone();
    device.build_output_stream(
        config,
        move |output: &mut [f32], _: &cpal::OutputCallbackInfo| drain(&queue, output),
        |error| log::warn!("sound: {error}"),
        None,
    )
}

/// Fills the device's buffer, with silence once the queue runs dry.
fn drain(queue: &Queue, output: &mut [f32]) {
    let mut queue = lock(queue);
    let ready = queue.len().min(output.len());
    for (sample, queued) in output.iter_mut().zip(queue.drain(..ready)) {
        *sample = queued;
    }
    output[ready..].fill(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dry_queue_plays_silence() {
        let queue = Queue::default();
        lock(&queue).extend([0.5, -0.5]);
        let mut output = [1.0; 4];
        drain(&queue, &mut output);
        assert_eq!(output, [0.5, -0.5, 0.0, 0.0]);
        assert!(lock(&queue).is_empty());
    }
}
