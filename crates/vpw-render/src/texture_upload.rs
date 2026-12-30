//! Size table art for both the texture and the temporary upload buffer.

use image::{ImageBuffer, Rgba};
use wgpu::util::DeviceExt;

mod scanline_exr;
pub(crate) use scanline_exr::ScanlineExr;

fn staging_bytes(width: u32, height: u32) -> u64 {
    upload_size(width, height, 4)
}

fn upload_size(width: u32, height: u32, bytes_per_pixel: u64) -> u64 {
    // Dawn may initialize the entire texture before the first partial write.
    // Count padded rows even when the source pixels are tightly packed.
    let stride = (u64::from(width) * bytes_per_pixel)
        .next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));
    stride.saturating_mul(u64::from(height))
}

pub(crate) fn device_limits(defaults: wgpu::Limits, adapter: wgpu::Limits) -> wgpu::Limits {
    // This grants permission to stage one full RGBA8 image. It allocates
    // nothing up front. Limit the request to a 16K square even on larger GPUs.
    let side = adapter.max_texture_dimension_2d.min(16384);
    let buffer_size = defaults
        .max_buffer_size
        .max(staging_bytes(side, side))
        .min(adapter.max_buffer_size);
    let mut limits = defaults.using_resolution(adapter);
    limits.max_buffer_size = buffer_size;
    limits
}

/// Lowers the largest texture side the device will be asked for, never below
/// what every pass of the renderer needs. Larger pictures are then scaled down
/// as they are uploaded.
pub(crate) fn cap_texture_side(limits: &mut wgpu::Limits, side: u32) {
    let floor = wgpu::Limits::downlevel_webgl2_defaults().max_texture_dimension_2d;
    limits.max_texture_dimension_2d = limits.max_texture_dimension_2d.min(side.max(floor));
}

fn fitted_size(width: u32, height: u32, limits: &wgpu::Limits) -> Option<(u32, u32)> {
    fitted_dimensions(width, height, limits, 4)
}

fn fitted_dimensions(
    width: u32,
    height: u32,
    limits: &wgpu::Limits,
    bytes_per_pixel: u64,
) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let longest = width.max(height);
    let dimensions = |side: u32| {
        let scale = |n| ((u64::from(n) * u64::from(side)) / u64::from(longest)).max(1) as u32;
        (scale(width), scale(height))
    };
    let fits = |side| {
        let (w, h) = dimensions(side);
        upload_size(w, h, bytes_per_pixel) <= limits.max_buffer_size
    };
    let mut upper = longest.min(limits.max_texture_dimension_2d);
    if upper > 0 && fits(upper) {
        return Some(dimensions(upper));
    }
    // Find the largest proportional image that fits after row alignment.
    let mut lower = 0;
    while lower < upper {
        let mid = lower + (upper - lower).div_ceil(2);
        if fits(mid) {
            lower = mid;
        } else {
            upper = mid - 1;
        }
    }
    (lower > 0).then(|| dimensions(lower))
}

pub(crate) fn create_table_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    name: &str,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Option<wgpu::Texture> {
    let (w, h) = fitted_size(width, height, &device.limits())?;
    let source = ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, pixels)?;
    let resized;
    let data = if (w, h) == (width, height) {
        pixels
    } else {
        log::warn!("Scaling {name} from {width}x{height} to {w}x{h} for this device");
        resized = image::imageops::thumbnail(&source, w, h);
        resized.as_raw().as_slice()
    };
    Some(upload(
        device,
        queue,
        name,
        (w, h),
        wgpu::TextureFormat::Rgba8UnormSrgb,
        1,
        data,
    ))
}

/// VPX stores HDR artwork in linear half floats. Resample before conversion
/// and include the eight-byte pixel stride in the staging buffer limit.
pub(crate) fn create_hdr_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    name: &str,
    image: image::DynamicImage,
) -> Option<wgpu::Texture> {
    let (w, h) = fitted_dimensions(image.width(), image.height(), &device.limits(), 8)?;
    let image = if image.width() == w && image.height() == h {
        image
    } else {
        image.resize_exact(w, h, image::imageops::FilterType::Triangle)
    };
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    let mut push = |c: f32| data.push(half::f16::from_f32(c.clamp(0.0, 65504.0)).to_bits());
    match image {
        image::DynamicImage::ImageRgb32F(rgb) => {
            for pixel in rgb.pixels() {
                pixel.0.into_iter().for_each(&mut push);
                push(1.0);
            }
        }
        image::DynamicImage::ImageRgba32F(rgba) => rgba.into_raw().into_iter().for_each(push),
        _ => return None,
    }
    Some(upload(
        device,
        queue,
        name,
        (w, h),
        wgpu::TextureFormat::Rgba16Float,
        1,
        bytemuck::cast_slice(&data),
    ))
}

/// `data` holds every level, largest first.
pub(crate) fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    name: &str,
    (w, h): (u32, u32),
    format: wgpu::TextureFormat,
    levels: u32,
    data: &[u8],
) -> wgpu::Texture {
    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some(name),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        data,
    );
    release_staging(device, queue, data.len());
    texture
}

/// Moves a table's geometry to the GPU, leaving no copy of it behind.
pub(crate) fn geometry_buffer<T: bytemuck::NoUninit>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    contents: Vec<T>,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    let bytes = bytemuck::cast_slice(&contents);
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytes,
        usage,
    });
    release_staging(device, queue, bytes.len());
    buffer
}

/// Hands a large upload to the GPU at once and frees its temporary copy.
///
/// Native wgpu keeps the staging copy of every written texture until the next
/// submission, and a table is uploaded in full before its first frame. On a
/// modern table that is gigabytes held twice, in the same memory as everything
/// else on an integrated GPU. A browser manages its own staging memory.
#[cfg(not(target_arch = "wasm32"))]
fn release_staging(device: &wgpu::Device, queue: &wgpu::Queue, bytes: usize) {
    /// Small pictures are left to pile up: waiting for each costs more time
    /// than their copies cost memory.
    const LARGE_UPLOAD_BYTES: usize = 8 * 1024 * 1024;
    if bytes >= LARGE_UPLOAD_BYTES {
        finish_writes(device, queue);
    }
}

#[cfg(target_arch = "wasm32")]
fn release_staging(_: &wgpu::Device, _: &wgpu::Queue, _: usize) {}

/// Carries out the writes made so far, and frees what they held.
///
/// However small, each one costs the driver of a Raspberry Pi half a megabyte
/// until it is submitted: gigabytes over the thousand pieces of a table.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn finish_writes(device: &wgpu::Device, queue: &wgpu::Queue) {
    queue.submit(None);
    if let Err(error) = device.poll(wgpu::PollType::wait_indefinitely()) {
        log::warn!("could not wait for an upload: {error}");
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn finish_writes(_: &wgpu::Device, _: &wgpu::Queue) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_texture_cap_scales_pictures_but_keeps_the_renderer_working() {
        let mut limits = limits(8192, 1 << 30);
        cap_texture_side(&mut limits, 4096);
        assert_eq!(fitted_size(8192, 4096, &limits), Some((4096, 2048)));
        assert_eq!(fitted_size(1024, 512, &limits), Some((1024, 512)));
        cap_texture_side(&mut limits, 16);
        assert_eq!(limits.max_texture_dimension_2d, 2048);
    }

    fn limits(side: u32, bytes: u64) -> wgpu::Limits {
        device_limits(
            wgpu::Limits::downlevel_webgl2_defaults(),
            wgpu::Limits {
                max_texture_dimension_2d: side,
                max_buffer_size: bytes,
                ..Default::default()
            },
        )
    }

    #[test]
    fn half_float_art_obeys_padded_upload_limits() {
        let device = limits(16384, 256 * 1024 * 1024);
        let (w, h) = fitted_dimensions(8192, 8192, &device, 8).unwrap();
        assert!(upload_size(w, h, 8) <= device.max_buffer_size);
        assert!(upload_size(w + 1, h + 1, 8) > device.max_buffer_size);
    }

    #[test]
    fn f14_plastics_keep_full_resolution_on_a_capable_adapter() {
        let device = limits(16384, 2 << 30);
        assert_eq!(device.max_buffer_size, 1 << 30);
        assert_eq!(staging_bytes(15000, 8794), 529_047_040);
        assert_eq!(fitted_size(15000, 8794, &device), Some((15000, 8794)));
    }

    #[test]
    fn f14_plastics_fit_a_smaller_buffer_even_with_padded_rows() {
        let device = limits(16384, 256 << 20);
        assert_eq!(device.max_buffer_size, 256 << 20);
        let (w, h) = fitted_size(15000, 8794, &device).unwrap();
        assert!(staging_bytes(w, h) <= device.max_buffer_size);
        assert!(staging_bytes(w + 1, (w + 1) * 8794 / 15000) > device.max_buffer_size);
        assert_eq!(h, w * 8794 / 15000);
    }

    #[test]
    fn smaller_texture_limits_preserve_aspect_and_nonzero_dimensions() {
        let device = limits(8192, 1 << 30);
        assert_eq!(fitted_size(15000, 8794, &device), Some((8192, 4802)));
        assert_eq!(fitted_size(1, 9000, &device), Some((1, 8192)));
        assert_eq!(fitted_size(320, 240, &device), Some((320, 240)));
        assert_eq!(fitted_size(0, 240, &device), None);
        assert_eq!(fitted_size(1, 1, &limits(8192, 128)), None);
    }
}
