//! `tone_mapping.wgsl` and the `tone_map` of `post.wgsl` for a single color, so
//! that a pass can clear to it.

use vpw_math::{Mat3, Vec3};
use vpw_table::geometry::ToneMapper;

pub(crate) fn map_scene(color: Vec3, mapper: ToneMapper) -> Vec3 {
    match mapper {
        ToneMapper::Reinhard => reinhard(color),
        ToneMapper::AgX => agx(color),
        ToneMapper::Filmic => filmic(color),
        ToneMapper::Neutral => neutral(color),
    }
}

fn reinhard(color: Vec3) -> Vec3 {
    let luminance = color
        .dot(Vec3::new(0.176204, 0.812985, 0.0108109))
        .min(1000.0);
    color * ((luminance * 0.25 + 1.0) / (luminance + 1.0))
}

fn filmic(color: Vec3) -> Vec3 {
    color.map(|channel| {
        let x = (channel.min(1000.0) - 0.004).max(0.0);
        let encoded = x * (6.2 * x + 0.5) / (x * (6.2 * x + 1.7) + 0.06);
        if encoded > 0.04045 {
            ((encoded + 0.055) / 1.055).powf(2.4)
        } else {
            encoded / 12.92
        }
    })
}

fn neutral(color: Vec3) -> Vec3 {
    let x = color.min_element();
    let adjusted = color - if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    let peak = adjusted.max_element();
    if peak < 0.76 {
        return adjusted;
    }
    let compressed = 1.0 - 0.0576 / (peak - 0.52);
    Vec3::splat(compressed).lerp(
        adjusted * (compressed / peak),
        1.0 / (1.0 + 0.15 * (peak - compressed)),
    )
}

fn agx(color: Vec3) -> Vec3 {
    let inset = Mat3::from_cols(
        Vec3::new(0.54481475, 0.14041695, 0.08881042),
        Vec3::new(0.3737874, 0.754_137_6, 0.17887176),
        Vec3::new(0.08139786, 0.1054455, 0.732_317_8),
    );
    let outset = Mat3::from_cols(
        Vec3::new(1.964_887_4, -0.29931336, -0.16435274),
        Vec3::new(-0.8559885, 1.326_398, -0.23818397),
        Vec3::new(-0.10889892, -0.0270846, 1.402_536_8),
    );
    let mapped = (inset * color.max(Vec3::ZERO)).map(|x| {
        if x < 0.18 {
            let toe = x.powf(1.25);
            toe / (toe + 0.53411156)
        } else {
            let delta = x - 0.18;
            0.18 + 1.025 * delta * (1.0 + delta / 324.415_13) / (1.0 + 1.25 * delta)
        }
    });
    outset * mapped.min(Vec3::ONE)
}
