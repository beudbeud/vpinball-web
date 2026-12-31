//! The table's backglass, for the machine's head and for a window of its own.
//!
//! The artwork of a `.directb2s` file next to the table comes first, then
//! whatever the table itself brings. The lamps of the `.directb2s` are lit by
//! the machine; its animations and score reels are not read.

use std::path::Path;

use image::{RgbaImage, imageops};
use vpw_table::backglass::{ART_WIDTH, BACKGLASS_IMAGE};
use vpw_table::{Scene, SuppliedBackglass};

use crate::directb2s;
use crate::lit_backglass::LitBackglass;

/// More than any screen shows of a backglass.
const LARGEST_SIDE: u32 = 2048;

/// What a `.directb2s` file brings.
pub struct Backglass {
    pub supplied: SuppliedBackglass,
    /// The picture as the head of the machine wears it.
    pub on_head: LitBackglass,
    pub in_window: Option<LitBackglass>,
}

/// Reads the `.directb2s` file named like the table, if there is one.
pub fn beside_table(table: &Path, with_window: bool) -> Option<Backglass> {
    let file = std::fs::read(table.with_extension("directb2s")).ok()?;
    let Some(artwork) = directb2s::artwork(&file) else {
        log::warn!("the .directb2s next to the table has no readable picture");
        return None;
    };
    let original_size = artwork.dimensions();
    let picture = fitted(artwork);
    // Without a speaker panel there is no room for a display in the picture.
    let display = directb2s::speaker_panel_height(&file)
        .filter(|panel| (1..original_size.1).contains(panel))
        .and_then(|panel| {
            let panel_top = 1.0 - panel as f32 / original_size.1 as f32;
            crate::display_window::find(&picture, panel_top)
        });

    // At the head's size from the start, or the lamps would not fit it.
    let mut on_head = LitBackglass::new(for_head(&picture, ART_WIDTH)?);
    let mut in_window = with_window.then(|| LitBackglass::new(picture.clone()));
    for bulb in directb2s::bulbs(&file) {
        let Some(lamp) = bulb.picture() else {
            continue;
        };
        for glass in [Some(&mut on_head), in_window.as_mut()]
            .into_iter()
            .flatten()
        {
            glass.add(&bulb, &lamp, original_size);
        }
    }
    Some(Backglass {
        // With the lamps that are lit from the start: the head is only redrawn
        // where a lamp changes, and those may never do.
        supplied: SuppliedBackglass {
            picture: on_head.picture().clone(),
            display,
        },
        on_head,
        in_window,
    })
}

/// A backglass that is a video, as it looks before the video plays.
/// Every frame is uploaded at the head's size, so a slow memory wants it small.
pub fn from_video(video: &Path, with_window: bool, head_width: u32) -> Option<Backglass> {
    from_first_frame(crate::video::still(video)?, with_window, head_width)
}

fn from_first_frame(frame: RgbaImage, with_window: bool, head_width: u32) -> Option<Backglass> {
    let picture = fitted(frame);
    let head_picture = for_head(&picture, head_width)?;
    Some(Backglass {
        // The head's texture takes its size from this picture, and refuses
        // frames of any other size.
        supplied: SuppliedBackglass {
            picture: head_picture.clone(),
            display: None,
        },
        on_head: LitBackglass::new(head_picture),
        in_window: with_window.then(|| LitBackglass::new(picture)),
    })
}

/// The size the head's artwork is reduced to.
fn for_head(picture: &RgbaImage, largest_width: u32) -> Option<RgbaImage> {
    let (width, height) = picture.dimensions();
    let (rgba, width, height) =
        vpw_table::backdrop::downscale(picture.as_raw(), width, height, largest_width);
    RgbaImage::from_raw(width, height, rgba)
}

/// The picture on the head of the machine, whichever way it got there.
pub fn on_machine(scene: &Scene) -> Option<RgbaImage> {
    let image = scene.image(BACKGLASS_IMAGE)?;
    if let Some(rgba) = &image.rgba {
        return RgbaImage::from_raw(image.width, image.height, rgba.clone());
    }
    image::load_from_memory(image.encoded.as_ref()?)
        .inspect_err(|error| log::warn!("the backglass does not decode: {error}"))
        .ok()
        .map(|picture| fitted(picture.into_rgba8()))
}

fn fitted(picture: RgbaImage) -> RgbaImage {
    let (width, height) = picture.dimensions();
    let longest = width.max(height);
    if longest <= LARGEST_SIDE {
        return picture;
    }
    let scaled = |side: u32| {
        let side = u64::from(side) * u64::from(LARGEST_SIDE) / u64::from(longest);
        side.max(1) as u32
    };
    imageops::thumbnail(&picture, scaled(width), scaled(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_starts_with_the_lamps_that_are_always_lit() {
        use base64::Engine;
        let encoded = |color: [u8; 4]| {
            let mut png = std::io::Cursor::new(Vec::new());
            RgbaImage::from_pixel(8, 8, image::Rgba(color))
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            base64::engine::general_purpose::STANDARD.encode(png.into_inner())
        };
        let table = std::env::temp_dir().join(format!("lit-glass-{}.vpx", std::process::id()));
        let file = table.with_extension("directb2s");
        let text = format!(
            r#"<Bulb Parent="Backglass" InitialState="1" LocX="0" LocY="0" Width="8" Height="8" Image="{}" />
            <BackglassImage Value="{}" />"#,
            encoded([250, 240, 230, 255]),
            encoded([20, 20, 20, 255]),
        );
        std::fs::write(&file, text).unwrap();
        let glass = beside_table(&table, false);
        std::fs::remove_file(&file).unwrap();
        let picture = glass.unwrap().supplied.picture;
        assert_eq!(picture.get_pixel(4, 4).0, [250, 240, 230, 255]);
    }

    #[test]
    fn the_head_has_the_size_of_the_video_frames_it_receives() {
        for head_width in [528, ART_WIDTH] {
            let glass = from_first_frame(RgbaImage::new(1440, 1080), true, head_width).unwrap();
            let frames = glass.on_head.picture().dimensions();
            assert_eq!(glass.supplied.picture.dimensions(), frames);
            assert!(frames.0 <= head_width);
            assert!(glass.in_window.unwrap().picture().width() > frames.0);
        }
    }
}
