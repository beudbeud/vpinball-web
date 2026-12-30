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
        supplied: SuppliedBackglass { picture, display },
        on_head,
        in_window,
    })
}

/// A backglass that is a video, as it looks before the video plays.
/// Every frame is uploaded at the head's size, so a slow memory wants it small.
pub fn from_video(video: &Path, with_window: bool, head_width: u32) -> Option<Backglass> {
    let picture = fitted(crate::video::still(video)?);
    let on_head = LitBackglass::new(for_head(&picture, head_width)?);
    let in_window = with_window.then(|| LitBackglass::new(picture.clone()));
    Some(Backglass {
        supplied: SuppliedBackglass {
            picture,
            display: None,
        },
        on_head,
        in_window,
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
