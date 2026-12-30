//! The score display a table draws for itself.
//!
//! Draws a [`DisplayPanel`] flat, as the script has it now, so that a host can
//! show it like any other display.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use vpw_math::{Vec2, Vec3};
use vpw_table::display_panel::{Area, DisplayPanel, Plane};
use vpw_table::flasher::{BlendMode, State};
use vpw_table::geometry::Image;

use crate::items::{Item, Items};

/// What decoded pictures may take, for a display with many of them.
const PICTURE_CACHE_BYTES: usize = 16 << 20;

struct Part {
    item: Rc<Item>,
    size: Vec2,
}

struct Picture {
    rgba: Vec<u8>,
    width: usize,
    height: usize,
}

pub struct ScriptDisplay {
    parts: Vec<Part>,
    plane: Plane,
    /// The corners of the panel on its plane.
    area: Area,
    sources: HashMap<String, Image>,
    pictures: RefCell<HashMap<String, Option<Rc<Picture>>>>,
}

impl ScriptDisplay {
    pub(crate) fn new(panel: DisplayPanel, items: &Items) -> Self {
        let parts: Vec<Part> = panel
            .parts
            .into_iter()
            .filter_map(|part| {
                Some(Part {
                    item: items.get(&part.name)?,
                    size: part.size,
                })
            })
            .collect();
        log::info!("the script draws its own display, on {} parts", parts.len());
        Self {
            parts,
            plane: panel.plane,
            area: panel.area,
            sources: panel.pictures,
            pictures: RefCell::default(),
        }
    }

    /// Whether this display draws a flasher, so that the scene does not.
    pub fn draws(&self, name: &str) -> bool {
        self.parts.iter().any(|part| &*part.item.name == name)
    }

    /// Changes whenever the picture does.
    pub fn digest(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for part in &self.parts {
            let state = part.item.flasher_state();
            (state.is_drawn(), &state.image_a).hash(&mut hasher);
            for number in state
                .shader_color()
                .into_iter()
                .chain([state.x, state.y, state.height])
            {
                number.to_bits().hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// The display as RGBA pixels, as large as fits and centred on black.
    pub fn draw(&self, (width, height): (u32, u32)) -> Vec<u8> {
        let mut canvas = Canvas::black(width as usize, height as usize);
        let extent = self.area.max - self.area.min;
        let scale = (width as f32 / extent.x).min(height as f32 / extent.y);
        let origin = (Vec2::new(width as f32, height as f32) - extent * scale) * 0.5;
        let drawn: Vec<(&Part, State)> = self
            .parts
            .iter()
            .map(|part| (part, part.item.flasher_state()))
            .filter(|(_, state)| state.is_drawn())
            .collect();
        for (part, state) in self.back_to_front(drawn) {
            let area = self.plane.area(&state, part.size);
            let place = Area {
                min: origin + (area.min - self.area.min) * scale,
                max: origin + (area.max - self.area.min) * scale,
            };
            let picture = self.picture(&state.image_a);
            // A blank rectangle would hide the rest of the panel.
            if picture.is_none() && !state.image_a.is_empty() {
                continue;
            }
            canvas.paint(
                picture.as_deref(),
                place,
                state.shader_color(),
                state.blend_mode == BlendMode::Add,
            );
        }
        canvas.rgba
    }

    /// The background, then the characters, then what covers the whole panel,
    /// such as a grid of dots. The heights in the file cannot tell: they order
    /// the parts for a tilted view.
    fn back_to_front<'a>(&self, parts: Vec<(&'a Part, State)>) -> Vec<(&'a Part, State)> {
        let panel = (self.area.max - self.area.min).element_product();
        let (mut sheets, characters): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .partition(|(part, _)| part.size.element_product() > panel * 0.5);
        let normal = self.plane.across.cross(self.plane.down);
        let towards_player = |state: &State| Vec3::new(state.x, state.y, state.height).dot(normal);
        sheets.sort_by(|a, b| towards_player(&a.1).total_cmp(&towards_player(&b.1)));
        let covers = sheets.split_off(sheets.len().min(1));
        sheets.into_iter().chain(characters).chain(covers).collect()
    }

    fn picture(&self, name: &str) -> Option<Rc<Picture>> {
        let key = name.to_ascii_lowercase();
        if let Some(known) = self.pictures.borrow().get(&key) {
            return known.clone();
        }
        let picture = self
            .sources
            .get(&key)
            .and_then(vpw_table::backdrop::decoded)
            .filter(|(_, width, height)| *width > 0 && *height > 0)
            .map(|(rgba, width, height)| {
                Rc::new(Picture {
                    rgba,
                    width: width as usize,
                    height: height as usize,
                })
            });
        let mut pictures = self.pictures.borrow_mut();
        let held: usize = pictures.values().flatten().map(|p| p.rgba.len()).sum();
        if held > PICTURE_CACHE_BYTES {
            pictures.clear();
        }
        pictures.insert(key, picture.clone());
        picture
    }
}

struct Canvas {
    rgba: Vec<u8>,
    width: usize,
    height: usize,
}

/// Where a pixel falls between two texels: both, and the share of the second
/// out of 256.
type Sample = (usize, usize, i32);

fn samples(pixels: std::ops::Range<usize>, start: f32, end: f32, texels: usize) -> Vec<Sample> {
    pixels
        .map(|pixel| {
            let across = (pixel as f32 + 0.5 - start) / (end - start);
            let at = (across * texels as f32 - 0.5).clamp(0.0, (texels - 1) as f32);
            let first = at as usize;
            (
                first,
                (first + 1).min(texels - 1),
                (at.fract() * 256.0) as i32,
            )
        })
        .collect()
}

impl Canvas {
    fn black(width: usize, height: usize) -> Self {
        Self {
            rgba: [0, 0, 0, 255].repeat(width * height),
            width,
            height,
        }
    }

    /// Stretches a picture over an area, or plain colour without one.
    fn paint(&mut self, picture: Option<&Picture>, place: Area, color: [f32; 4], add: bool) {
        let pixels = |from: f32, to: f32, limit: usize| {
            let clamp = |v: f32| (v.round().max(0.0) as usize).min(limit);
            clamp(from)..clamp(to)
        };
        let columns = pixels(place.min.x, place.max.x, self.width);
        let rows = pixels(place.min.y, place.max.y, self.height);
        let white = Picture {
            rgba: vec![255; 4],
            width: 1,
            height: 1,
        };
        let picture = picture.unwrap_or(&white);
        let across = samples(columns.clone(), place.min.x, place.max.x, picture.width);
        let down = samples(rows.clone(), place.min.y, place.max.y, picture.height);
        let tint = color.map(|channel| (channel.clamp(0.0, 1.0) * 256.0) as i32);
        for (row, (top, bottom, below)) in rows.zip(down) {
            let line = &mut self.rgba[(row * self.width + columns.start) * 4..];
            for (pixel, (left, right, beyond)) in
                line.as_chunks_mut::<4>().0.iter_mut().zip(&across)
            {
                let texel = |x: usize, y: usize, channel: usize| {
                    i32::from(picture.rgba[(y * picture.width + x) * 4 + channel])
                };
                let mixed = |channel| {
                    let upper = texel(*left, top, channel) * (256 - beyond)
                        + texel(*right, top, channel) * beyond;
                    let lower = texel(*left, bottom, channel) * (256 - beyond)
                        + texel(*right, bottom, channel) * beyond;
                    (upper * (256 - below) + lower * below) >> 16
                };
                let alpha = mixed(3) * tint[3] / 255;
                if alpha == 0 {
                    continue;
                }
                let kept = if add { 256 } else { 256 - alpha };
                for channel in 0..3 {
                    let source = (mixed(channel) * tint[channel]) >> 8;
                    let under = i32::from(pixel[channel]);
                    pixel[channel] = ((source * alpha + under * kept) >> 8).min(255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painting_mixes_by_alpha_and_adding_keeps_what_is_under() {
        let whole = Area {
            min: Vec2::ZERO,
            max: Vec2::splat(4.0),
        };
        let mut canvas = Canvas::black(4, 4);
        canvas.paint(None, whole, [1.0, 0.0, 0.0, 1.0], false);
        assert_eq!(canvas.rgba[..4], [255, 0, 0, 255]);
        canvas.paint(None, whole, [0.0, 1.0, 0.0, 0.5], true);
        assert!(canvas.rgba[0] >= 253 && canvas.rgba[1] > 120);
        canvas.paint(None, whole, [0.0, 0.0, 1.0, 1.0], false);
        assert!(canvas.rgba[0] <= 1 && canvas.rgba[2] >= 253);
    }
}
