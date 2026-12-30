//! A backglass picture with the lamps behind it.
//!
//! Composed on the CPU, and only where a lamp has changed: a few times a
//! second at most, on a picture far smaller than the screen.

use std::ops::Range;

use image::{RgbaImage, imageops};
use vpw_game::controller::Machine;

use crate::directb2s::{Bulb, LampDriver};

/// The part of a picture that changed, in pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    pub columns: Range<u32>,
    pub rows: Range<u32>,
}

impl Area {
    pub fn joined(&self, other: &Self) -> Self {
        let join = |a: &Range<u32>, b: &Range<u32>| a.start.min(b.start)..a.end.max(b.end);
        Self {
            columns: join(&self.columns, &other.columns),
            rows: join(&self.rows, &other.rows),
        }
    }

    fn shared(&self, other: &Self) -> Option<Self> {
        let share = |a: &Range<u32>, b: &Range<u32>| a.start.max(b.start)..a.end.min(b.end);
        let shared = Self {
            columns: share(&self.columns, &other.columns),
            rows: share(&self.rows, &other.rows),
        };
        (!shared.columns.is_empty() && !shared.rows.is_empty()).then_some(shared)
    }
}

struct Lamp {
    driver: LampDriver,
    inverted: bool,
    area: Area,
    /// The size of `area`, with its colours already multiplied by its alpha.
    picture: RgbaImage,
    /// What the driver was when last looked at.
    driven: bool,
    lit: bool,
}

pub struct LitBackglass {
    /// With every driven lamp off.
    artwork: RgbaImage,
    shown: RgbaImage,
    lamps: Vec<Lamp>,
}

impl LitBackglass {
    pub fn new(artwork: RgbaImage) -> Self {
        Self {
            shown: artwork.clone(),
            artwork,
            lamps: Vec::new(),
        }
    }

    /// The picture with the lamps that are lit now.
    pub fn picture(&self) -> &RgbaImage {
        &self.shown
    }

    /// The whole picture.
    fn glass(&self) -> Area {
        Area {
            columns: 0..self.artwork.width(),
            rows: 0..self.artwork.height(),
        }
    }

    /// Adds a lamp in front of the others. `picture` is the bulb's own, and
    /// `original_size` that of the artwork the bulb was placed on.
    pub fn add(&mut self, bulb: &Bulb, picture: &RgbaImage, original_size: (u32, u32)) {
        let (width, height) = self.artwork.dimensions();
        let scaled = |span: &Range<u32>, length: u32, original: u32| {
            let scale = f64::from(length) / f64::from(original.max(1));
            let edge = |at: u32| (f64::from(at) * scale).round() as u32;
            edge(span.start)..edge(span.end)
        };
        let placed = Area {
            columns: scaled(&bulb.columns, width, original_size.0),
            rows: scaled(&bulb.rows, height, original_size.1),
        };
        let size = (placed.columns.len() as u32, placed.rows.len() as u32);
        if size.0 == 0 || size.1 == 0 || picture.is_empty() {
            return;
        }
        // Before scaling, so that transparent pixels lend no colour to edges.
        let mut picture = premultiplied(picture);
        if picture.dimensions() != size {
            picture = imageops::thumbnail(&picture, size.0, size.1);
        }
        let Some(area) = opaque_area(&picture, &placed).and_then(|area| area.shared(&self.glass()))
        else {
            return;
        };
        let picture = imageops::crop_imm(
            &picture,
            area.columns.start - placed.columns.start,
            area.rows.start - placed.rows.start,
            area.columns.len() as u32,
            area.rows.len() as u32,
        )
        .to_image();
        let lamp = Lamp {
            driver: bulb.driver,
            inverted: bulb.inverted,
            area,
            picture,
            driven: false,
            lit: bulb.initially_lit,
        };
        if lamp.driver == LampDriver::Always && self.lamps.is_empty() {
            // Nothing can come behind it, so it may as well be artwork.
            lamp.draw(&mut self.artwork, &lamp.area);
            lamp.draw(&mut self.shown, &lamp.area);
        } else {
            if lamp.lit {
                lamp.draw(&mut self.shown, &lamp.area);
            }
            self.lamps.push(lamp);
        }
    }

    /// Follows the machine's outputs, and says which part changed, if any.
    pub fn follow(&mut self, machine: &Machine) -> Option<Area> {
        self.switch(|driver| match driver {
            LampDriver::Lamp(number) => machine.lamp_lit(number),
            LampDriver::Solenoid(number) => machine.solenoid_fired(number),
            LampDriver::IlluminationString(number) => machine.illumination_string_lit(number),
            LampDriver::Always => false,
        })
    }

    fn switch(&mut self, is_on: impl Fn(LampDriver) -> bool) -> Option<Area> {
        let mut changed: Option<Area> = None;
        for lamp in &mut self.lamps {
            // Until its driver first moves, a lamp stays as the file has it.
            let driven = is_on(lamp.driver);
            if driven == lamp.driven {
                continue;
            }
            lamp.driven = driven;
            let lit = driven != lamp.inverted;
            if lit != lamp.lit {
                lamp.lit = lit;
                changed = Some(changed.map_or_else(|| lamp.area.clone(), |a| a.joined(&lamp.area)));
            }
        }
        let changed = changed?;
        let row_bytes = self.artwork.width() as usize * 4;
        let columns = changed.columns.start as usize * 4..changed.columns.end as usize * 4;
        for row in changed.rows.clone() {
            let start = row as usize * row_bytes;
            let bytes = start + columns.start..start + columns.end;
            self.shown.as_mut()[bytes.clone()].copy_from_slice(&self.artwork.as_raw()[bytes]);
        }
        for lamp in self.lamps.iter().filter(|lamp| lamp.lit) {
            if let Some(visible) = lamp.area.shared(&changed) {
                lamp.draw(&mut self.shown, &visible);
            }
        }
        Some(changed)
    }
}

impl Lamp {
    /// Draws the part of the lamp inside `visible`, which lies within its area.
    fn draw(&self, target: &mut RgbaImage, visible: &Area) {
        let target_width = target.width() as usize;
        let bytes = |width: usize, row: u32, columns: Range<u32>| {
            let start = row as usize * width;
            (start + columns.start as usize) * 4..(start + columns.end as usize) * 4
        };
        let left = self.area.columns.start;
        for row in visible.rows.clone() {
            let source = &self.picture.as_raw()[bytes(
                self.picture.width() as usize,
                row - self.area.rows.start,
                visible.columns.start - left..visible.columns.end - left,
            )];
            let range = bytes(target_width, row, visible.columns.clone());
            let under = target.as_mut()[range].as_chunks_mut::<4>().0;
            for (under, over) in under.iter_mut().zip(source.as_chunks::<4>().0) {
                let through = 255 - u16::from(over[3]);
                for (under, over) in under.iter_mut().zip(over) {
                    *under = over.saturating_add(scaled_by(*under, through));
                }
            }
        }
    }
}

/// `value × factor / 255`, rounded.
fn scaled_by(value: u8, factor: u16) -> u8 {
    ((u16::from(value) * factor + 127) / 255) as u8
}

fn premultiplied(picture: &RgbaImage) -> RgbaImage {
    let mut picture = picture.clone();
    for pixel in picture.pixels_mut() {
        let alpha = u16::from(pixel.0[3]);
        for channel in &mut pixel.0[..3] {
            *channel = scaled_by(*channel, alpha);
        }
    }
    picture
}

/// Where the picture, placed at `placed`, shows anything at all.
fn opaque_area(picture: &RgbaImage, placed: &Area) -> Option<Area> {
    let mut found: Option<Area> = None;
    for (y, row) in picture.rows().enumerate() {
        let mut row = row.map(|pixel| pixel.0[3] > 0);
        let Some(first) = row.position(|opaque| opaque) else {
            continue;
        };
        let last = row
            .rposition(|opaque| opaque)
            .map_or(first, |after| first + 1 + after);
        let y = placed.rows.start + y as u32;
        let left = placed.columns.start;
        let line = Area {
            columns: left + first as u32..left + last as u32 + 1,
            rows: y..y + 1,
        };
        found = Some(found.map_or_else(|| line.clone(), |area| area.joined(&line)));
    }
    found
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;
    use crate::directb2s::bulbs;

    const DARK: Rgba<u8> = Rgba([10, 10, 10, 255]);

    fn glass_with(lamps: &[(&str, Rgba<u8>)]) -> LitBackglass {
        let mut glass = LitBackglass::new(RgbaImage::from_pixel(8, 8, DARK));
        for (attributes, colour) in lamps {
            let file = format!(r#"<Bulb Parent="Backglass" {attributes} Image="" />"#);
            let bulb = bulbs(file.as_bytes()).next().unwrap();
            // The artwork was twice this size when the bulbs were placed.
            glass.add(&bulb, &RgbaImage::from_pixel(8, 8, *colour), (16, 16));
        }
        glass
    }

    #[test]
    fn lamps_light_the_glass_and_go_out_again() {
        let mut glass = glass_with(&[
            (
                r#"RomID="1" RomIDType="1" LocX="4" LocY="4" Width="8" Height="8""#,
                Rgba([200, 0, 0, 255]),
            ),
            (
                r#"RomID="2" RomIDType="2" RomInverted="1" LocX="0" LocY="0" Width="8" Height="8""#,
                Rgba([0, 200, 0, 128]),
            ),
        ]);
        // Nothing moves until a driver does, not even an inverted lamp.
        assert_eq!(glass.switch(|_| false), None);
        assert_eq!(*glass.picture().get_pixel(0, 0), DARK);
        glass.switch(|driver| driver == LampDriver::Solenoid(2));
        let changed = glass.switch(|_| false).unwrap();
        assert_eq!((changed.columns, changed.rows), (0..4, 0..4));
        assert_eq!(*glass.picture().get_pixel(0, 0), Rgba([5, 105, 5, 255]));
        assert_eq!(*glass.picture().get_pixel(5, 5), DARK);
        assert_eq!(glass.switch(|_| false), None);

        glass.switch(|driver| driver == LampDriver::Lamp(1));
        assert_eq!(*glass.picture().get_pixel(5, 5), Rgba([200, 0, 0, 255]));
        // Where both shine, the later one is in front.
        assert_eq!(*glass.picture().get_pixel(3, 3), Rgba([100, 100, 0, 255]));

        glass.switch(|_| true);
        glass.switch(|driver| driver == LampDriver::Solenoid(2));
        assert_eq!(glass.picture(), &RgbaImage::from_pixel(8, 8, DARK));
    }

    #[test]
    fn a_lamp_starts_as_the_file_has_it() {
        let place = r#"LocX="0" LocY="0" Width="16" Height="16" InitialState="1""#;
        let red = Rgba([200, 0, 0, 255]);
        let wired = format!(r#"RomID="1" RomIDType="1" {place}"#);
        let mut glass = glass_with(&[(&wired, red)]);
        assert_eq!(*glass.picture().get_pixel(0, 0), red);
        glass.switch(|_| true);
        glass.switch(|_| false);
        assert_eq!(*glass.picture().get_pixel(0, 0), DARK);

        let mut glass = glass_with(&[(&wired, red), (place, Rgba([0, 200, 0, 255]))]);
        glass.switch(|driver| driver == LampDriver::Lamp(1));
        assert_eq!(*glass.picture().get_pixel(0, 0), Rgba([0, 200, 0, 255]));
    }

    #[test]
    fn a_lamp_beyond_the_edge_is_cut_and_an_empty_one_is_dropped() {
        let place = r#"RomID="1" RomIDType="1" LocX="12" LocY="12" Width="8" Height="8""#;
        let mut glass = glass_with(&[(place, Rgba([200; 4])), (place, Rgba([200, 0, 0, 0]))]);
        assert_eq!(glass.lamps.len(), 1);
        let changed = glass.switch(|_| true).unwrap();
        assert_eq!((changed.columns, changed.rows), (6..8, 6..8));
    }
}
