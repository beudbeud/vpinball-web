//! The layers of light a baked table carries, by the lamp they belong to.
//!
//! Each is a copy of the geometry its lamp reaches, and together they are most
//! of such a table's triangles. Where that geometry never moves, neither does
//! the light on it: all the layers of one lamp become one picture, shown at
//! that lamp's level like the photograph of any other.

use crate::dynamic::DynamicParts;
use vpw_math::{Mat4, Vec3};

/// What the layers of one group have in common.
type Alike<'a> = (Option<&'a str>, [f32; 3]);

struct Member {
    piece: usize,
    place: Mat4,
    image: String,
}

/// The layers photographed together.
pub(super) struct LightGroup {
    members: Vec<Member>,
}

impl LightGroup {
    /// The layers that can be photographed as they are now, by their lamp and
    /// by the color a table may have given some of them.
    pub fn of(dynamic: &DynamicParts, ball_shadows: bool) -> Vec<Self> {
        let mut groups: Vec<(Alike<'_>, Self)> = Vec::new();
        for (piece, lamp) in dynamic.layers_on_still_ground(ball_shadows) {
            let (place, image) = dynamic.layer_looks(piece);
            let member = Member {
                piece,
                place,
                image: image.to_owned(),
            };
            // A layer without a lamp follows nothing the others do.
            let alike = (lamp, dynamic.layer_color(piece));
            let same = lamp.and_then(|_| groups.iter_mut().find(|(other, _)| *other == alike));
            match same {
                Some((_, group)) => group.members.push(member),
                None => groups.push((
                    alike,
                    Self {
                        members: vec![member],
                    },
                )),
            }
        }
        groups.into_iter().map(|(_, group)| group).collect()
    }

    pub fn pieces(&self) -> impl Iterator<Item = usize> + '_ {
        self.members.iter().map(|member| member.piece)
    }

    pub fn boxes<'a>(
        &'a self,
        dynamic: &'a DynamicParts,
    ) -> impl Iterator<Item = (Vec3, Vec3)> + 'a {
        self.pieces().map(|piece| dynamic.drawn_box(piece))
    }

    /// How much of its picture the group shows now, or `None` when its layers
    /// no longer look like the photograph and have to be drawn themselves.
    pub fn level(&self, dynamic: &DynamicParts) -> Option<[f32; 3]> {
        let mut levels = self.members.iter().map(|member| {
            let (place, image) = dynamic.layer_looks(member.piece);
            let same = place == member.place && image == member.image;
            same.then(|| dynamic.layer_level(member.piece)).flatten()
        });
        let first = levels.next()??;
        levels.all(|level| level == Some(first)).then_some(first)
    }
}
