//! Turning the playfield for a screen that stands on its side.

use std::str::FromStr;

use vpw_math::Vec2;

/// Clockwise, in quarter turns.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rotation {
    pub quarters: u32,
}

impl Rotation {
    /// The size of the upright picture in a window of this size.
    pub fn picture_size(self, window: (u32, u32)) -> (u32, u32) {
        vpw_render::turned_size(window, self.quarters)
    }

    pub fn picture_extent(self, window: Vec2) -> Vec2 {
        if self.quarters % 2 == 1 {
            Vec2::new(window.y, window.x)
        } else {
            window
        }
    }

    /// Where a point of the window is in the upright picture.
    pub fn point_in_picture(self, point: Vec2, window: Vec2) -> Vec2 {
        match self.quarters {
            1 => Vec2::new(point.y, window.x - point.x),
            2 => window - point,
            3 => Vec2::new(window.y - point.y, point.x),
            _ => point,
        }
    }
}

impl FromStr for Rotation {
    type Err = String;

    fn from_str(degrees: &str) -> Result<Self, String> {
        let quarters = match degrees {
            "0" => 0,
            "90" => 1,
            "180" => 2,
            "270" => 3,
            _ => {
                return Err(format!(
                    "the rotation is 0, 90, 180 or 270, not '{degrees}'"
                ));
            }
        };
        Ok(Self { quarters })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_of_a_turned_window_are_corners_of_the_picture() {
        let window = Vec2::new(1920.0, 1080.0);
        // The window's corner where the picture's top left ends up.
        for (degrees, corner) in [
            ("0", Vec2::ZERO),
            ("90", Vec2::new(1920.0, 0.0)),
            ("180", window),
            ("270", Vec2::new(0.0, 1080.0)),
        ] {
            let rotation: Rotation = degrees.parse().unwrap();
            assert_eq!(rotation.point_in_picture(corner, window), Vec2::ZERO);
            let opposite = rotation.point_in_picture(window - corner, window);
            assert_eq!(opposite, rotation.picture_extent(window));
        }
        assert!("45".parse::<Rotation>().is_err());
    }
}
