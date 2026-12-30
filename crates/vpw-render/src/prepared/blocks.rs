//! Block compression: the GPU reads a picture in four or eight times fewer bytes.

use super::layout::StoredFormat;

/// The family of compressed formats a GPU reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockFormats {
    /// What a PC reads.
    Bc,
    /// What the Raspberry Pi and other embedded GPUs read.
    Etc2,
}

/// Compressed pictures are made of squares this many texels a side.
pub(super) const BLOCK_SIDE: u32 = 4;

impl BlockFormats {
    pub(crate) fn features() -> wgpu::Features {
        wgpu::Features::TEXTURE_COMPRESSION_BC | wgpu::Features::TEXTURE_COMPRESSION_ETC2
    }

    /// Some PC drivers only pretend to read ETC2, by unpacking it.
    /// `None` when the device reads neither, or was not asked to.
    pub(crate) fn supported(features: wgpu::Features) -> Option<Self> {
        if features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC) {
            Some(Self::Bc)
        } else if features.contains(wgpu::Features::TEXTURE_COMPRESSION_ETC2) {
            Some(Self::Etc2)
        } else {
            None
        }
    }

    pub(super) fn stored(self, translucent: bool) -> StoredFormat {
        match (self, translucent) {
            (Self::Bc, false) => StoredFormat::Bc1,
            (Self::Bc, true) => StoredFormat::Bc3,
            (Self::Etc2, false) => StoredFormat::Etc2Rgb,
            (Self::Etc2, true) => StoredFormat::Etc2Rgba,
        }
    }
}

/// Appends the blocks of an RGBA picture. Its last texels are repeated to fill
/// the blocks they do not cover.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn compress(
    rgba: &[u8],
    (width, height): (u32, u32),
    format: StoredFormat,
    out: &mut Vec<u8>,
) {
    use ctt_etcpak::Surface;
    /// Keeps the working copy small next to the picture.
    const STRIP_ROWS: u32 = 16 * BLOCK_SIDE;
    /// The encoder guesses the kind of each block. The code that tries them all
    /// is broken on ARM: it loses most of the detail within a block.
    const GUESS: bool = true;

    let texels = rgba.as_chunks::<4>().0;
    let padded_width = width.next_multiple_of(BLOCK_SIDE);
    let padded_height = height.next_multiple_of(BLOCK_SIDE);
    let mut strip = Vec::with_capacity((padded_width * STRIP_ROWS) as usize);
    for top in (0..padded_height).step_by(STRIP_ROWS as usize) {
        let bottom = (top + STRIP_ROWS).min(padded_height);
        strip.clear();
        for y in top..bottom {
            let start = (y.min(height - 1) * width) as usize;
            let row = &texels[start..start + width as usize];
            strip.extend_from_slice(row);
            strip.extend((width..padded_width).map(|_| row[row.len() - 1]));
        }
        if matches!(format, StoredFormat::Etc2Rgb | StoredFormat::Etc2Rgba) {
            // The ETC2 encoder expects blue first.
            strip.iter_mut().for_each(|texel| texel.swap(0, 2));
        }
        let surface = Surface::new(strip.as_flattened(), padded_width, bottom - top);
        out.extend(match format {
            StoredFormat::Bc1 => ctt_etcpak::bc1::compress_blocks(&surface),
            StoredFormat::Bc3 => ctt_etcpak::bc3::compress_blocks(&surface),
            StoredFormat::Etc2Rgb => ctt_etcpak::etc2_rgb::compress_blocks(&surface, GUESS),
            StoredFormat::Etc2Rgba => ctt_etcpak::etc2_rgba::compress_blocks(&surface, GUESS),
            StoredFormat::Rgba8 | StoredFormat::SharedExponent => {
                unreachable!("{format:?} is not made of blocks")
            }
        });
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn compress(_: &[u8], _: (u32, u32), format: StoredFormat, _: &mut Vec<u8>) {
    unreachable!("the browser player does not store pictures as {format:?}")
}
