//! Decoding a picture straight to the size and layout it will be drawn at.

use std::io::Cursor;

use exr::prelude::{ReadChannels, ReadLayers};
use image::{DynamicImage, ImageFormat};
use vpw_table::geometry::Image;

pub(super) enum Pixels {
    /// Four sRGB bytes a texel.
    Standard(Vec<u8>),
    /// Linear light as three 9-bit mantissas and a shared exponent. Half the
    /// size of half floats; the alpha it lacks is always opaque in a float
    /// picture (`Texture.cpp:883`).
    HighRange(Vec<u32>),
}

pub(super) struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    pub translucent: bool,
}

/// The size a picture is kept at, in the same proportions.
pub(super) fn shrunk_size(width: u32, height: u32, largest_side: u32) -> (u32, u32) {
    let longest = width.max(height);
    let covered = u64::from(width) * u64::from(height);
    // Playfields are long and narrow, and shown over the whole screen.
    let narrow = longest <= largest_side.saturating_mul(2)
        && covered <= u64::from(largest_side) * u64::from(largest_side);
    if longest <= largest_side || narrow {
        return (width, height);
    }
    let scale = |n| ((u64::from(n) * u64::from(largest_side)) / u64::from(longest)).max(1) as u32;
    (scale(width), scale(height))
}

/// Roughly what [`decode`] allocates at its worst moment.
pub(super) fn memory_needed(image: &Image, largest_side: u32) -> u64 {
    let texels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    let encoded = image.encoded.as_deref().unwrap_or_default();
    if image::guess_format(encoded).is_ok_and(|f| f == ImageFormat::OpenExr) {
        texels(shrunk_size(image.width, image.height, largest_side)) * 20
    } else {
        // The unpacked picture and the decoder's own copy.
        texels((image.width, image.height)) * 8
    }
}

/// Decodes a picture no larger than `largest_side`. One that has to shrink is
/// given sides that are multiples of `side_step`.
pub(super) fn decode(encoded: &[u8], largest_side: u32, side_step: u32) -> Result<Picture, String> {
    let format = image::guess_format(encoded).map_err(|error| error.to_string())?;
    if format == ImageFormat::OpenExr
        && let Some(picture) = stream_exr(encoded, largest_side)
    {
        return Ok(picture);
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(encoded), format);
    // Baked atlases can exceed the decoder's default memory estimate.
    reader.limits(image::Limits::no_limits());
    let decoded = reader.decode().map_err(|error| error.to_string())?;
    let (width, height) = shrunk_size(decoded.width(), decoded.height(), largest_side);
    if matches!(
        decoded,
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_)
    ) {
        let source = decoded.into_rgb32f();
        let mut shrinker = Shrinker::new(source.dimensions(), (width, height));
        for (x, y, pixel) in source.enumerate_pixels() {
            shrinker.add(x, y, pixel.0);
        }
        return Ok(shrinker.finish());
    }
    let (width, height) = if width == decoded.width() && height == decoded.height() {
        (width, height)
    } else {
        let whole_steps = |side: u32| (side / side_step).max(1) * side_step;
        (whole_steps(width), whole_steps(height))
    };
    let mut rgba = decoded.into_rgba8();
    let translucent = rgba.as_raw().as_chunks::<4>().0.iter().any(|p| p[3] != 255);
    if rgba.dimensions() != (width, height) {
        rgba = image::imageops::thumbnail(&rgba, width, height);
    }
    Ok(Picture {
        width,
        height,
        pixels: Pixels::Standard(rgba.into_raw()),
        translucent,
    })
}

/// Averages an EXR while it is read, so that it never exists at full size.
/// `None` leaves unusual files to the general decoder.
fn stream_exr(encoded: &[u8], largest_side: u32) -> Option<Picture> {
    let metadata = exr::meta::MetaData::read_from_buffered(Cursor::new(encoded), false).ok()?;
    let [header] = metadata.headers.as_slice() else {
        return None;
    };
    let window = header.shared_attributes.display_window;
    if header.own_attributes.layer_position != window.position || header.layer_size != window.size {
        return None;
    }
    let size = (
        u32::try_from(window.size.width()).ok()?,
        u32::try_from(window.size.height()).ok()?,
    );
    let shrunk = shrunk_size(size.0, size.1, largest_side);
    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .rgb_channels(
            move |_, _| Shrinker::new(size, shrunk),
            |shrinker: &mut Shrinker, at, (r, g, b): (f32, f32, f32)| {
                shrinker.add(at.x() as u32, at.y() as u32, [r, g, b]);
            },
        )
        .first_valid_layer()
        .all_attributes()
        .non_parallel()
        .from_buffered(Cursor::new(encoded))
        .ok()?;
    Some(image.layer_data.channel_data.pixels.finish())
}

/// Averages the texels of a linear picture that fall into each kept one.
struct Shrinker {
    from: (u32, u32),
    to: (u32, u32),
    /// Red, green, blue and how many texels were added.
    sums: Vec<[f32; 4]>,
}

impl Shrinker {
    fn new(from: (u32, u32), to: (u32, u32)) -> Self {
        Self {
            from,
            to,
            sums: vec![[0.0; 4]; to.0 as usize * to.1 as usize],
        }
    }

    fn add(&mut self, x: u32, y: u32, color: [f32; 3]) {
        let place = |n: u32, from: u32, to: u32| {
            if from == to {
                n as usize
            } else {
                (u64::from(n) * u64::from(to) / u64::from(from)) as usize
            }
        };
        let column = place(x, self.from.0, self.to.0);
        let row = place(y, self.from.1, self.to.1);
        let sum = &mut self.sums[row * self.to.0 as usize + column];
        for (total, value) in sum.iter_mut().zip(color) {
            // Also turns "not a number" into black. The ceiling is the one of
            // the half floats these pictures are stored in.
            #[expect(clippy::manual_clamp, reason = "clamp would let NaN through")]
            let value = value.max(0.0).min(65504.0);
            *total += value;
        }
        sum[3] += 1.0;
    }

    fn finish(self) -> Picture {
        let packed = self
            .sums
            .iter()
            .map(|[r, g, b, count]| {
                let count = count.max(1.0);
                pack_shared_exponent([r / count, g / count, b / count])
            })
            .collect();
        Picture {
            width: self.to.0,
            height: self.to.1,
            pixels: Pixels::HighRange(packed),
            translucent: false,
        }
    }
}

/// `RGB9E5`, as the Vulkan and WebGPU specifications define its encoding.
pub(super) fn pack_shared_exponent(color: [f32; 3]) -> u32 {
    const MANTISSA_BITS: i32 = 9;
    const BIAS: i32 = 15;
    const LARGEST: f32 = 65408.0;
    let color = color.map(|c| c.clamp(0.0, LARGEST));
    let brightest = color[0].max(color[1]).max(color[2]);
    // The exponent field of the float itself: the floor of its logarithm.
    let magnitude = (brightest.to_bits() >> 23) as i32 - 127;
    let mut exponent = magnitude.max(-BIAS - 1) + 1 + BIAS;
    let step = |exponent: i32| 2f32.powi(exponent - BIAS - MANTISSA_BITS);
    if (brightest / step(exponent)).round() as u32 == 1 << MANTISSA_BITS {
        exponent += 1;
    }
    let step = step(exponent);
    let [r, g, b] = color.map(|c| (c / step).round() as u32);
    r | g << 9 | b << 18 | (exponent as u32) << 27
}

pub(super) fn unpack_shared_exponent(packed: u32) -> [f32; 3] {
    let step = 2f32.powi((packed >> 27) as i32 - 24);
    [0, 9, 18].map(|shift| (packed >> shift & 0x1ff) as f32 * step)
}
