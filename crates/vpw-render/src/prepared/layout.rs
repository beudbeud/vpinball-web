//! The bytes of a picture exactly as the GPU takes them.

use super::blocks::{self, BLOCK_SIDE, BlockFormats};
use super::shrink::{Picture, Pixels};
use super::smaller::{halve_light, halve_painted};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StoredFormat {
    /// Four sRGB bytes a texel.
    Rgba8,
    /// `RGB9E5`, for pictures brighter than white.
    SharedExponent,
    Bc1,
    Bc3,
    Etc2Rgb,
    Etc2Rgba,
}

impl StoredFormat {
    /// In the order of the numbers they are written as.
    const ALL: [Self; 6] = [
        Self::Rgba8,
        Self::SharedExponent,
        Self::Bc1,
        Self::Bc3,
        Self::Etc2Rgb,
        Self::Etc2Rgba,
    ];

    pub fn number(self) -> u32 {
        self as u32
    }

    pub fn from_number(number: u32) -> Option<Self> {
        Self::ALL.get(number as usize).copied()
    }

    pub fn gpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba8 => wgpu::TextureFormat::Rgba8UnormSrgb,
            Self::SharedExponent => wgpu::TextureFormat::Rgb9e5Ufloat,
            Self::Bc1 => wgpu::TextureFormat::Bc1RgbaUnormSrgb,
            Self::Bc3 => wgpu::TextureFormat::Bc3RgbaUnormSrgb,
            Self::Etc2Rgb => wgpu::TextureFormat::Etc2Rgb8UnormSrgb,
            Self::Etc2Rgba => wgpu::TextureFormat::Etc2Rgba8UnormSrgb,
        }
    }

    fn level_bytes(self, width: u32, height: u32) -> u64 {
        let blocks = u64::from(width.div_ceil(BLOCK_SIDE)) * u64::from(height.div_ceil(BLOCK_SIDE));
        match self {
            Self::Rgba8 | Self::SharedExponent => u64::from(width) * u64::from(height) * 4,
            Self::Bc1 | Self::Etc2Rgb => blocks * 8,
            Self::Bc3 | Self::Etc2Rgba => blocks * 16,
        }
    }

    /// What a picture takes with all its levels.
    pub fn bytes(self, (width, height): (u32, u32), levels: u32) -> u64 {
        (0..levels.min(u32::BITS))
            .map(|level| self.level_bytes((width >> level).max(1), (height >> level).max(1)))
            .sum()
    }
}

/// How pictures are laid out for the GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PictureLayout {
    /// Compresses the painted pictures. Light brighter than white has no
    /// compressed format that a Raspberry Pi reads, and stays as it is.
    pub compression: Option<BlockFormats>,
    /// Adds ever smaller copies of each picture, for the GPU to read where it
    /// is drawn small.
    pub smaller_copies: bool,
}

pub(super) struct StoredPicture {
    pub width: u32,
    pub height: u32,
    pub format: StoredFormat,
    pub levels: u32,
    pub translucent: bool,
    /// Every level, largest first.
    pub bytes: Vec<u8>,
}

impl StoredPicture {
    pub fn new(picture: Picture, layout: PictureLayout) -> Self {
        let size @ (width, height) = (picture.width, picture.height);
        let whole_blocks = width.is_multiple_of(BLOCK_SIDE) && height.is_multiple_of(BLOCK_SIDE);
        let format = match (&picture.pixels, layout.compression) {
            (Pixels::HighRange(_), _) => StoredFormat::SharedExponent,
            (Pixels::Standard(_), Some(formats)) if whole_blocks => {
                formats.stored(picture.translucent)
            }
            (Pixels::Standard(_), _) => StoredFormat::Rgba8,
        };
        let levels = if layout.smaller_copies {
            width.max(height).ilog2() + 1
        } else {
            1
        };
        let mut bytes = Vec::with_capacity(format.bytes(size, levels) as usize);
        match picture.pixels {
            Pixels::HighRange(packed) => {
                each_level(packed, size, levels, halve_light, |level, _| {
                    bytes.extend_from_slice(bytemuck::cast_slice(level));
                });
            }
            Pixels::Standard(rgba) => {
                each_level(rgba, size, levels, halve_painted, |level, size| {
                    if format == StoredFormat::Rgba8 {
                        bytes.extend_from_slice(level);
                    } else {
                        blocks::compress(level, size, format, &mut bytes);
                    }
                });
            }
        }
        Self {
            width,
            height,
            format,
            levels,
            translucent: picture.translucent,
            bytes,
        }
    }
}

fn each_level<T>(
    mut texels: Vec<T>,
    (mut width, mut height): (u32, u32),
    levels: u32,
    halve: fn(&[T], (u32, u32)) -> Vec<T>,
    mut store: impl FnMut(&[T], (u32, u32)),
) {
    store(&texels, (width, height));
    for _ in 1..levels {
        texels = halve(&texels, (width, height));
        (width, height) = ((width / 2).max(1), (height / 2).max(1));
        store(&texels, (width, height));
    }
}
