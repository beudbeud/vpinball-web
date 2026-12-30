//! A window that shows one picture: the score display or the backglass.
//!
//! These change a few times a second at most, so they are drawn on the CPU
//! and never compete with the playfield for the GPU or its frame pacing.

use std::num::NonZeroU32;
use std::ops::Range;
use std::rc::Rc;

use image::RgbaImage;
use winit::window::{Window, WindowId};

use crate::lit_backglass::Area;

/// RGBA pixels, row by row.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Picture {
    fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    fn whole(&self) -> Area {
        Area {
            columns: 0..self.width,
            rows: 0..self.height,
        }
    }
}

impl From<image::RgbaImage> for Picture {
    fn from(image: image::RgbaImage) -> Self {
        Self {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        }
    }
}

/// One frame of a video, blue first, at the size it has in the window.
struct Film {
    size: (u32, u32),
    frame: Vec<u8>,
}

pub struct PictureWindow {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    /// Kept for the surface, which is made from it.
    _context: softbuffer::Context<Rc<Window>>,
    picture: Option<Picture>,
    /// Shown in place of the picture while it fits the window.
    film: Option<Film>,
    /// A smaller picture on top, and its left and top in the window.
    inset: Option<(Picture, (u32, u32))>,
    /// The part of the picture that is not in the window yet.
    stale: Option<Area>,
    drawn_size: (u32, u32),
}

impl PictureWindow {
    pub fn new(window: Window) -> Result<Self, softbuffer::SoftBufferError> {
        let window = Rc::new(window);
        let context = softbuffer::Context::new(window.clone())?;
        let surface = softbuffer::Surface::new(&context, window.clone())?;
        window.request_redraw();
        Ok(Self {
            window,
            surface,
            _context: context,
            picture: None,
            film: None,
            inset: None,
            stale: None,
            drawn_size: (0, 0),
        })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// The window's size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        self.window.inner_size().into()
    }

    pub fn show(&mut self, picture: Picture) {
        self.stale = Some(picture.whole());
        self.picture = Some(picture);
        self.window.request_redraw();
    }

    /// Takes over one area of a newer version of the picture on show.
    pub fn update(&mut self, newer: &RgbaImage, area: &Area) {
        let Some(picture) = &mut self.picture else {
            return;
        };
        if newer.dimensions() != (picture.width, picture.height) {
            return;
        }
        for row in area.rows.clone() {
            let start = row as usize * picture.width as usize;
            let bytes =
                (start + area.columns.start as usize) * 4..(start + area.columns.end as usize) * 4;
            picture.rgba[bytes.clone()].copy_from_slice(&newer.as_raw()[bytes]);
        }
        self.stale = Some(
            self.stale
                .take()
                .map_or_else(|| area.clone(), |stale| stale.joined(area)),
        );
        self.window.request_redraw();
    }

    /// The size the picture has in the window, for a video in its place.
    pub fn picture_size(&self) -> Option<(u32, u32)> {
        let [_, _, width, height] = self.place_of([0.0, 0.0, 1.0, 1.0])?;
        Some((width, height))
    }

    /// Shows a frame of `picture_size`, and returns the one before.
    pub fn show_frame(&mut self, size: (u32, u32), frame: Vec<u8>) -> Option<Vec<u8>> {
        self.window.request_redraw();
        self.film
            .replace(Film { size, frame })
            .map(|before| before.frame)
    }

    /// Where `[left, top, width, height]` fractions of the picture are in the
    /// window, in pixels.
    pub fn place_of(&self, fractions: [f32; 4]) -> Option<[u32; 4]> {
        let picture = self
            .picture
            .as_ref()
            .filter(|picture| !picture.is_empty())?;
        let (left, top, width, height) = contained(self.size(), picture);
        let [x, y, w, h] = fractions;
        let scaled = |fraction: f32, length: u32| (fraction * length as f32).round() as u32;
        Some([
            left + scaled(x, width),
            top + scaled(y, height),
            scaled(w, width),
            scaled(h, height),
        ])
    }

    /// Shows a picture on top, pixel for pixel, at this left and top.
    pub fn show_inset(&mut self, picture: Picture, place: (u32, u32)) {
        self.inset = Some((picture, place));
        self.window.request_redraw();
    }

    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    pub fn draw(&mut self) -> Result<(), softbuffer::SoftBufferError> {
        let (width, height) = self.size();
        let (Some(columns), Some(rows)) = (NonZeroU32::new(width), NonZeroU32::new(height)) else {
            return Ok(());
        };
        self.surface.resize(columns, rows)?;
        let mut buffer = self.surface.buffer_mut()?;
        let film = self.film.as_ref().and_then(|film| {
            let (left, top, columns, rows) = contained((width, height), self.picture.as_ref()?);
            (film.size == (columns, rows)).then_some((film, left, top))
        });
        if let Some((film, left, top)) = film {
            // Only the bars around it can be kept, from any earlier buffer.
            if buffer.age() == 0 || self.drawn_size != (width, height) {
                buffer.fill(0);
            }
            copy_frame(&mut buffer, width, film, (left, top));
            if let Some((picture, place)) = &self.inset {
                overlay(&mut buffer, (width, height), picture, *place);
            }
            self.drawn_size = (width, height);
            return buffer.present();
        }
        // Unless the buffer still holds the last frame, all of it is drawn.
        let mut stale = self.stale.take();
        if buffer.age() != 1 || self.drawn_size != (width, height) {
            buffer.fill(0);
            stale = self.picture.as_ref().map(Picture::whole);
        }
        self.drawn_size = (width, height);
        if let (Some(picture), Some(stale)) = (&self.picture, &stale) {
            paint(&mut buffer, (width, height), picture, stale);
        }
        if let Some((picture, place)) = &self.inset {
            overlay(&mut buffer, (width, height), picture, *place);
        }
        buffer.present()
    }
}

/// The largest area of the picture's shape that fits, and where it starts.
fn contained(target: (u32, u32), picture: &Picture) -> (u32, u32, u32, u32) {
    let scale = (f64::from(target.0) / f64::from(picture.width))
        .min(f64::from(target.1) / f64::from(picture.height));
    let fitted =
        |length: u32, limit: u32| ((f64::from(length) * scale).round() as u32).clamp(1, limit);
    let width = fitted(picture.width, target.0);
    let height = fitted(picture.height, target.1);
    (
        (target.0 - width) / 2,
        (target.1 - height) / 2,
        width,
        height,
    )
}

fn opaque(rgba: [u8; 4]) -> u32 {
    let [red, green, blue, alpha] = rgba.map(u32::from);
    (red * alpha / 255) << 16 | (green * alpha / 255) << 8 | (blue * alpha / 255)
}

fn copy_frame(target: &mut [u32], width: u32, film: &Film, (left, top): (u32, u32)) {
    let columns = film.size.0 as usize;
    let lines = film.frame.as_chunks::<4>().0.chunks_exact(columns.max(1));
    let first = (top * width + left) as usize;
    for (row, line) in target[first..].chunks_mut(width as usize).zip(lines) {
        for (pixel, bgr0) in row.iter_mut().zip(line) {
            *pixel = u32::from_le_bytes(*bgr0);
        }
    }
}

/// Copies the picture as it is, cut at the edges of the window.
fn overlay(target: &mut [u32], size: (u32, u32), picture: &Picture, (left, top): (u32, u32)) {
    let columns = picture.width.min(size.0.saturating_sub(left)) as usize;
    let rows = picture.height.min(size.1.saturating_sub(top));
    let source = picture.rgba.as_chunks::<4>().0;
    if columns == 0 {
        return;
    }
    for row in 0..rows {
        let from = row as usize * picture.width as usize;
        let to = ((top + row) * size.0 + left) as usize;
        for (pixel, rgba) in target[to..to + columns]
            .iter_mut()
            .zip(&source[from..from + columns])
        {
            *pixel = opaque(*rgba);
        }
    }
}

/// Enlarges `area` of the picture, keeping the shape of the whole, into `0RGB`
/// pixels, over black where it is transparent.
fn paint(target: &mut [u32], size: (u32, u32), picture: &Picture, area: &Area) {
    if picture.is_empty() {
        return;
    }
    let (left, top, width, height) = contained(size, picture);
    // The window's pixels that show any of the area.
    let covering = |span: &Range<u32>, length: u32, original: u32| {
        let scaled = |at: u32| u64::from(at) * u64::from(length);
        let original = u64::from(original);
        (scaled(span.start) / original) as u32..scaled(span.end).div_ceil(original) as u32
    };
    let shown_columns = covering(&area.columns, width, picture.width);
    let columns: Vec<usize> = shown_columns
        .clone()
        .map(|x| (u64::from(x) * u64::from(picture.width) / u64::from(width)) as usize * 4)
        .collect();
    for y in covering(&area.rows, height, picture.height) {
        let source_row = (u64::from(y) * u64::from(picture.height) / u64::from(height)) as usize;
        let source = &picture.rgba[source_row * picture.width as usize * 4..];
        let start = ((top + y) * size.0 + left + shown_columns.start) as usize;
        let row = &mut target[start..start + columns.len()];
        for (pixel, &at) in row.iter_mut().zip(&columns) {
            *pixel = opaque([source[at], source[at + 1], source[at + 2], source[at + 3]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_pixels() -> Picture {
        Picture {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 0],
        }
    }

    #[test]
    fn a_contained_picture_keeps_its_shape_over_black() {
        let mut target = [0; 16];
        paint(&mut target, (4, 4), &two_pixels(), &two_pixels().whole());
        let red = 0xff_0000;
        assert_eq!(target[..4], [0; 4]);
        assert_eq!(target[4..8], [red, red, 0, 0]);
        assert_eq!(target[8..12], [red, red, 0, 0]);
        assert_eq!(target[12..], [0; 4]);
    }

    #[test]
    fn a_frame_is_copied_to_its_place() {
        let film = Film {
            size: (2, 2),
            frame: [[1, 2, 3, 0], [4, 5, 6, 0], [7, 8, 9, 0], [10, 11, 12, 0]].concat(),
        };
        let mut target = [0; 16];
        copy_frame(&mut target, 4, &film, (1, 1));
        assert_eq!(target[4..8], [0, 0x03_0201, 0x06_0504, 0]);
        assert_eq!(target[8..12], [0, 0x09_0807, 0x0c_0b0a, 0]);
        assert_eq!(target[12..], [0; 4]);
    }

    #[test]
    fn only_the_changed_area_is_painted() {
        let untouched = 7;
        let mut target = [untouched; 16];
        let right_pixel = Area {
            columns: 1..2,
            rows: 0..1,
        };
        paint(&mut target, (4, 4), &two_pixels(), &right_pixel);
        assert_eq!(target[4..8], [untouched, untouched, 0, 0]);
        assert_eq!(target[..4], [untouched; 4]);
    }

    #[test]
    fn an_inset_is_cut_at_the_edge_of_the_window() {
        let mut target = [7; 4];
        overlay(&mut target, (2, 2), &two_pixels(), (1, 1));
        assert_eq!(target, [7, 7, 7, 0xff_0000]);
        overlay(&mut target, (2, 2), &two_pixels(), (5, 5));
        assert_eq!(target, [7, 7, 7, 0xff_0000]);
    }
}
