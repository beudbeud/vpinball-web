//! What every host does to put a running game on screen.
//!
//! The browser player and the desktop player differ in where their window,
//! sound and files come from. How a [`vpw_game::Game`] reaches a
//! [`vpw_render::TableRenderer`] is the same for both and lives here.

pub mod bake;
mod display;
mod governor;
mod sync;

pub use display::{ScorePanel, draw_display};
pub use governor::QualityGovernor;
pub use sync::sync;
