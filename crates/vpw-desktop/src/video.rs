//! Videos, decoded by the system's `ffmpeg` in a process of its own.
//!
//! The decoder also scales, so that whoever shows a frame only has to copy
//! it: the windows are drawn on the thread that plays the game.

use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use image::RgbaImage;

const DECODER: &str = "ffmpeg";
/// Enough for full HD, and leaves the other cores to the game.
const DECODER_THREADS: &str = "2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelOrder {
    /// Red first, as textures have it.
    Rgba,
    /// Blue first, which is what a window's `0RGB` words are in memory.
    Bgr0,
}

/// The first picture of a video, at its own size.
pub fn still(path: &Path) -> Option<RgbaImage> {
    let output = decoder()
        .arg("-i")
        .arg(path)
        .args(["-map", "0:v:0", "-frames:v", "1"])
        .args(["-f", "image2pipe", "-c:v", "png", "-"])
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            log::warn!("videos need {DECODER}, which did not start: {error}");
            return None;
        }
    };
    image::load_from_memory(&output.stdout)
        .inspect_err(|error| log::warn!("{} is not playable: {error}", path.display()))
        .ok()
        .map(image::DynamicImage::into_rgba8)
}

fn decoder() -> Command {
    let mut command = Command::new(DECODER);
    command
        .args(["-nostdin", "-v", "error", "-filter_threads", "1"])
        .args(["-threads", DECODER_THREADS])
        .stdin(Stdio::null());
    command
}

#[derive(Default)]
struct Frames {
    newest: Option<Vec<u8>>,
    /// Buffers to fill again.
    spare: Vec<Vec<u8>>,
}

/// A video playing over and over, without its sound.
pub struct Video {
    pub size: (u32, u32),
    decoder: Child,
    frames: Arc<Mutex<Frames>>,
}

impl Video {
    pub fn play(path: &Path, size: (u32, u32), order: PixelOrder) -> std::io::Result<Self> {
        let pixel_format = match order {
            PixelOrder::Rgba => "rgba",
            PixelOrder::Bgr0 => "bgr0",
        };
        let mut decoder = decoder()
            .args(["-re", "-stream_loop", "-1", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-vf"])
            .arg(format!("scale={}:{}:flags=bilinear", size.0, size.1))
            .args(["-f", "rawvideo", "-pix_fmt", pixel_format, "-"])
            .stdout(Stdio::piped())
            .spawn()?;
        let output = decoder.stdout.take().expect("the output is piped");
        let frames = Arc::new(Mutex::new(Frames::default()));
        let shared = frames.clone();
        let bytes = size.0 as usize * size.1 as usize * 4;
        std::thread::spawn(move || receive(output, bytes, &shared));
        Ok(Self {
            size,
            decoder,
            frames,
        })
    }

    /// The newest frame, if there is one since the last call.
    pub fn next_frame(&self) -> Option<Vec<u8>> {
        lock(&self.frames).newest.take()
    }

    /// Takes a frame back once shown, so that its memory is used again.
    pub fn recycle(&self, frame: Vec<u8>) {
        lock(&self.frames).spare.push(frame);
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        // Its output ends with it, and so does the thread that reads it.
        let _ = self.decoder.kill();
        let _ = self.decoder.wait();
    }
}

fn lock(frames: &Mutex<Frames>) -> std::sync::MutexGuard<'_, Frames> {
    frames.lock().unwrap_or_else(PoisonError::into_inner)
}

fn receive(mut output: ChildStdout, bytes: usize, frames: &Mutex<Frames>) {
    loop {
        let mut frame = lock(frames).spare.pop().unwrap_or_default();
        frame.resize(bytes, 0);
        if output.read_exact(&mut frame).is_err() {
            return;
        }
        let mut frames = lock(frames);
        if let Some(missed) = frames.newest.replace(frame) {
            frames.spare.push(missed);
        }
    }
}
