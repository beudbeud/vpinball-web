//! Finding the dark window a backglass picture leaves for the score display.

use image::RgbaImage;

/// How far a texel may be from the window's own colour, per channel.
const TOLERANCE: u8 = 14;
/// Nothing brighter than this is an unlit display.
const DARKEST_FRAME: u8 = 60;

/// Where the display goes, as `[left, top, width, height]` fractions of the
/// picture. It is looked for in the speaker panel, the strip at the bottom
/// that starts at `panel_top`: a wide, evenly dark box on the centre line.
pub fn find(picture: &RgbaImage, panel_top: f32) -> Option<[f32; 4]> {
    let (width, height) = picture.dimensions();
    let first_row = (panel_top.clamp(0.0, 1.0) * height as f32) as u32;
    let mut best: Option<[u32; 4]> = None;
    // Every few rows, even inside a box already seen: the rows next to a frame
    // are uneven and give a box much narrower than the window.
    for row in (first_row..height).step_by((height as usize / 400).max(1)) {
        let Some([left, top, right, bottom]) = dark_box(picture, width / 2, row, first_row) else {
            continue;
        };
        let (w, h) = (right - left, bottom - top);
        let aspect = w as f32 / h as f32;
        let share = w as f32 / width as f32;
        let area = |[l, t, r, b]: [u32; 4]| (r - l) * (b - t);
        if (2.5..=8.0).contains(&aspect)
            && (0.25..=0.9).contains(&share)
            && best.is_none_or(|b| area(b) < area([left, top, right, bottom]))
        {
            best = Some([left, top, right, bottom]);
        }
    }
    let [left, top, right, bottom] = best?;
    Some([
        left as f32 / width as f32,
        top as f32 / height as f32,
        (right - left) as f32 / width as f32,
        (bottom - top) as f32 / height as f32,
    ])
}

/// The evenly dark box around a texel: across its row, then up and down for as
/// long as the row stays dark. Ends are exclusive.
fn dark_box(picture: &RgbaImage, x: u32, y: u32, first_row: u32) -> Option<[u32; 4]> {
    let seed = picture.get_pixel(x, y).0;
    if seed[..3].iter().any(|channel| *channel > DARKEST_FRAME) {
        return None;
    }
    let alike = |x: u32, y: u32| {
        let texel = picture.get_pixel(x, y).0;
        (0..3).all(|i| texel[i].abs_diff(seed[i]) <= TOLERANCE)
    };
    let left = (0..x)
        .rev()
        .take_while(|x| alike(*x, y))
        .last()
        .unwrap_or(x);
    let right = (x..picture.width()).take_while(|x| alike(*x, y)).last()? + 1;
    // A few specks are allowed for: artwork is often stored as JPEG.
    let row_alike = |y: &u32| {
        let same = (left..right).filter(|x| alike(*x, *y)).count() as u32;
        same * 100 >= (right - left) * 97
    };
    let top = (first_row..y)
        .rev()
        .take_while(row_alike)
        .last()
        .unwrap_or(y);
    let bottom = (y..picture.height()).take_while(row_alike).last()? + 1;
    Some([left, top, right, bottom])
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// A 200x160 glass whose speaker panel takes the bottom fifth.
    fn glass(window: Rgba<u8>) -> RgbaImage {
        RgbaImage::from_fn(200, 160, |x, y| {
            let framed = (55..145).contains(&x) && (134..154).contains(&y);
            let inside = (57..143).contains(&x) && (136..152).contains(&y);
            match (y < 128, framed, inside) {
                (true, ..) => Rgba([(x % 200) as u8, y as u8, 90, 255]),
                (_, _, true) => window,
                (_, true, _) => Rgba([200, 200, 200, 255]),
                _ => Rgba([20, 22, 20, 255]),
            }
        })
    }

    #[test]
    fn the_framed_window_of_a_speaker_panel_is_found() {
        let found = find(&glass(Rgba([5, 8, 6, 255])), 0.8).expect("a window");
        let expected = [57.0 / 200.0, 136.0 / 160.0, 86.0 / 200.0, 16.0 / 160.0];
        for (found, expected) in found.iter().zip(expected) {
            assert!((found - expected).abs() < 1e-5, "{found} {expected}");
        }
    }

    #[test]
    fn an_uneven_edge_does_not_hide_the_window() {
        let mut picture = glass(Rgba([5, 8, 6, 255]));
        for x in [90, 110] {
            picture.put_pixel(x, 136, Rgba([90, 90, 95, 255]));
        }
        let [left, _, width, _] = find(&picture, 0.8).expect("a window");
        assert!((left - 57.0 / 200.0).abs() < 1e-5);
        assert!((width - 86.0 / 200.0).abs() < 1e-5);
    }

    #[test]
    fn a_lit_or_missing_window_is_not_guessed_at() {
        assert_eq!(find(&glass(Rgba([230, 120, 20, 255])), 0.8), None);
        let plain = RgbaImage::from_pixel(200, 160, Rgba([10, 10, 10, 255]));
        // The whole panel is not a window.
        assert_eq!(find(&plain, 0.8), None);
    }
}
