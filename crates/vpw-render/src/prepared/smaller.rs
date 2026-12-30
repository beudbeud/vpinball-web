//! Halving a picture, averaging the light of the texels that merge.

use std::sync::LazyLock;

use super::shrink::{pack_shared_exponent, unpack_shared_exponent};

/// The four texels that merge into each one kept. A side of one texel, and the
/// last texel of an odd side, are used as they are.
fn merged((width, height): (u32, u32)) -> impl Iterator<Item = [usize; 4]> {
    let kept = |n: u32| (n / 2).max(1);
    (0..kept(height)).flat_map(move |y| {
        (0..kept(width)).map(move |x| {
            let right = (x * 2 + 1).min(width - 1);
            let below = (y * 2 + 1).min(height - 1);
            [
                (x * 2, y * 2),
                (right, y * 2),
                (x * 2, below),
                (right, below),
            ]
            .map(|(x, y)| (y * width + x) as usize)
        })
    })
}

pub(super) fn halve_light(packed: &[u32], size: (u32, u32)) -> Vec<u32> {
    merged(size)
        .map(|texels| {
            let mut sum = [0.0; 3];
            for color in texels.map(|i| unpack_shared_exponent(packed[i])) {
                for (total, value) in sum.iter_mut().zip(color) {
                    *total += value;
                }
            }
            pack_shared_exponent(sum.map(|total| total / 4.0))
        })
        .collect()
}

/// Clear texels often hold a color nobody chose, so colors count as much as
/// they are opaque.
pub(super) fn halve_painted(rgba: &[u8], size: (u32, u32)) -> Vec<u8> {
    let source = rgba.as_chunks::<4>().0;
    let light = &*LIGHT_OF_BYTE;
    merged(size)
        .flat_map(|texels| {
            let texels = texels.map(|i| source[i]);
            let opacity: u32 = texels.iter().map(|t| u32::from(t[3])).sum();
            let weight = |t: &[u8; 4]| if opacity == 0 { 1.0 } else { f32::from(t[3]) };
            let total: f32 = texels.iter().map(weight).sum();
            let channel = |c: usize| {
                let sum: f32 = texels
                    .iter()
                    .map(|t| light[t[c] as usize] * weight(t))
                    .sum();
                byte_of_light(sum / total)
            };
            [
                channel(0),
                channel(1),
                channel(2),
                ((opacity + 2) / 4) as u8,
            ]
        })
        .collect()
}

static LIGHT_OF_BYTE: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|byte| {
        let value = byte as f32 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    })
});

/// The sRGB byte whose light is nearest.
fn byte_of_light(light: f32) -> u8 {
    const STEPS: usize = 4096;
    static BYTES: LazyLock<Vec<u8>> = LazyLock::new(|| {
        (0..=STEPS)
            .map(|step| {
                let light = step as f32 / STEPS as f32;
                let value = if light <= 0.003_130_8 {
                    light * 12.92
                } else {
                    1.055 * light.powf(1.0 / 2.4) - 0.055
                };
                (value * 255.0).round() as u8
            })
            .collect()
    });
    BYTES[(light * STEPS as f32).round() as usize]
}
