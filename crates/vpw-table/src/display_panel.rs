//! The panel of flashers an original table writes its score on.
//!
//! Such a table has no machine to say its score. A widespread script library
//! uses one flasher per character and changes their images. For a desktop
//! view they stand on a tilted panel beside the playfield, which only the
//! original's camera frames, so a host needs to know them to show the score
//! where it shows any other.

use std::collections::HashMap;

use vpw_math::{Mat4, Vec2, Vec3};

use crate::flasher::{Flasher, RenderMode, State};
use crate::geometry::{Bounds, Image};

/// Fewer flashers of one size than this are decoration.
const FEWEST_CHARACTERS: usize = 8;
/// Larger pictures are not parts of a display.
const LARGEST_PICTURE: u32 = 1024 * 256;
/// A display found among the flashers of a table.
#[derive(Debug, Clone)]
pub struct DisplayPanel {
    pub parts: Vec<PanelPart>,
    pub plane: Plane,
    /// The corners of the panel on its plane.
    pub area: Area,
    /// Every picture that could appear on it, by name in lower case. Copies,
    /// because the renderer takes the scene's own.
    pub pictures: HashMap<String, Image>,
}

#[derive(Debug, Clone)]
pub struct PanelPart {
    pub name: String,
    pub size: Vec2,
}

impl DisplayPanel {
    pub fn find(flashers: &[Flasher], playfield: Bounds, images: &[Image]) -> Option<Self> {
        let (parts, plane, area) = find(flashers, playfield)?;
        Some(Self {
            parts: parts
                .into_iter()
                .map(|index| {
                    let outline = outline_area(&flashers[index]);
                    PanelPart {
                        name: flashers[index].name.clone(),
                        size: outline.max - outline.min,
                    }
                })
                .collect(),
            plane,
            area,
            pictures: images
                .iter()
                .filter(|image| !image.redrawn && image.width * image.height <= LARGEST_PICTURE)
                .map(|image| (image.name.to_ascii_lowercase(), image.clone()))
                .collect(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub min: Vec2,
    pub max: Vec2,
}

impl Area {
    pub fn around(center: Vec2, size: Vec2) -> Self {
        Self {
            min: center - size * 0.5,
            max: center + size * 0.5,
        }
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.min.cmplt(other.max).all() && other.min.cmplt(self.max).all()
    }
}

/// The two directions of a panel tilted towards the player.
#[derive(Debug, Clone, Copy)]
pub struct Plane {
    pub across: Vec3,
    pub down: Vec3,
}

impl Plane {
    fn of(state: &State) -> Self {
        let turn = Mat4::from_rotation_x(state.rot[0].to_radians())
            * Mat4::from_rotation_y(state.rot[1].to_radians())
            * Mat4::from_rotation_z(state.rot[2].to_radians());
        Self {
            across: turn.transform_vector3(Vec3::X),
            down: turn.transform_vector3(Vec3::Y),
        }
    }

    pub fn area(self, state: &State, size: Vec2) -> Area {
        let at = Vec3::new(state.x, state.y, state.height);
        Area::around(Vec2::new(at.dot(self.across), at.dot(self.down)), size)
    }
}

fn outline_area(flasher: &Flasher) -> Area {
    let (mut min, mut max) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
    for vertex in &flasher.vertices {
        min = min.min(vertex.pos.into());
        max = max.max(vertex.pos.into());
    }
    Area { min, max }
}

/// The flashers that make up a display, by their place in the scene.
fn find(flashers: &[Flasher], playfield: Bounds) -> Option<(Vec<usize>, Plane, Area)> {
    let beside: Vec<(usize, &Flasher, Vec2)> = flashers
        .iter()
        .enumerate()
        .filter(|(_, flasher)| flasher.mode == RenderMode::Flasher && flasher.light_map.is_none())
        .filter_map(|(index, flasher)| {
            let area = outline_area(flasher);
            let outside = area.max.x < playfield.min.x || area.min.x > playfield.max.x;
            outside.then_some((index, flasher, area.max - area.min))
        })
        .collect();
    let alike = |a: &(usize, &Flasher, Vec2), b: &(usize, &Flasher, Vec2)| {
        a.1.state.rot == b.1.state.rot && a.2.abs_diff_eq(b.2, 0.5)
    };
    let characters = beside
        .iter()
        .map(|one| beside.iter().filter(|other| alike(one, other)).collect())
        .max_by_key(Vec::len)
        .filter(|group: &Vec<_>| group.len() >= FEWEST_CHARACTERS)?;
    let tilt = characters[0].1.state.rot;
    let plane = Plane::of(&characters[0].1.state);
    let text = characters
        .iter()
        .map(|(_, flasher, size)| plane.area(&flasher.state, *size))
        .reduce(Area::union)?;
    // Its background and anything laid over it.
    let (parts, areas): (Vec<_>, Vec<_>) = beside
        .iter()
        .filter(|(_, flasher, _)| flasher.state.rot == tilt)
        .map(|(index, flasher, size)| (*index, plane.area(&flasher.state, *size)))
        .filter(|(_, area)| area.overlaps(text))
        .unzip();
    let area = areas.into_iter().reduce(Area::union)?;
    Some((parts, plane, area))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flasher::BlendMode;

    fn flasher(x: f32, y: f32, height: f32, size: (f32, f32), tilt: f32) -> Flasher {
        let corner = |sx: f32, sy: f32| crate::flasher::FlasherVertex {
            pos: [x + size.0 * sx, y + size.1 * sy],
            uv: [sx + 0.5, sy + 0.5],
        };
        Flasher {
            name: String::new(),
            vertices: vec![
                corner(-0.5, -0.5),
                corner(-0.5, 0.5),
                corner(0.5, 0.5),
                corner(0.5, -0.5),
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
            center: Vec2::new(x, y),
            depth_bias: 0.0,
            mode: RenderMode::Flasher,
            light_map: None,
            state: State {
                visible: true,
                x,
                y,
                height,
                rot: [tilt, 0.0, 0.0],
                color: [1.0; 3],
                alpha: 100.0,
                intensity_scale: 1.0,
                modulate_vs_add: 0.5,
                blend_mode: BlendMode::Painted,
                filter: crate::flasher::Filter::None,
                filter_amount: 0.0,
                image_a: String::new(),
                image_b: String::new(),
            },
        }
    }

    fn playfield() -> Bounds {
        Bounds {
            min: Vec3::ZERO,
            max: Vec3::new(952.0, 2204.0, 0.0),
        }
    }

    #[test]
    fn characters_beside_the_playfield_are_a_display_with_its_background() {
        // Two rows of a tilted panel, as Daft Punk Interstella 5555 has them.
        let mut flashers = vec![
            flasher(-63.0, 1127.0, 230.0, (42.0, 2255.0), -6.5),
            flasher(-661.0, 402.0, 270.0, (768.0, 200.0), -50.0),
        ];
        for column in 0..20 {
            let x = -1003.0 + 36.56 * column as f32;
            flashers.push(flasher(x, 379.0, 305.0, (36.6, 74.0), -50.0));
            flashers.push(flasher(x, 425.4, 230.0, (36.6, 74.0), -50.0));
        }
        let (parts, _, area) = find(&flashers, playfield()).unwrap();
        assert_eq!(parts, (1..42).collect::<Vec<_>>());
        let size = area.max - area.min;
        assert!((size.x - 768.0).abs() < 1.0 && (size.y - 200.0).abs() < 1.0);
    }

    #[test]
    fn flashers_over_the_playfield_are_not_a_display() {
        let flashers: Vec<_> = (0..20)
            .map(|i| flasher(40.0 * i as f32, 900.0, 50.0, (36.0, 74.0), 0.0))
            .collect();
        assert!(find(&flashers, playfield()).is_none());
    }
}
