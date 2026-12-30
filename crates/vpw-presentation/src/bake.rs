//! Tracing a table's GI lightmaps, away from any player.

use vpw_game::{Game, Resources};
use vpw_render::bake::GiBakeSet;

/// The traced maps, and each layer's lamp names, which is how a bake finds its
/// lamps again in a scene it has never met.
pub struct TracedLight {
    pub maps: GiBakeSet,
    pub groups: Vec<Vec<String>>,
}

/// Traces the table's GI strings, or answers `None` when it has none to trace.
///
/// Tens of millions of rays, so a host runs this off the game's thread.
/// `observe_seconds` of table time are spent watching which lamps the machine
/// switches together. At zero the grouping falls back to names and colours.
pub fn trace(
    parsed: vpw_table::ParsedTable,
    resources: Resources,
    observe_seconds: f32,
) -> Option<TracedLight> {
    let (vpx, mut scene, _) = parsed.into_player_scene();
    // Ray tracing uses the image names and alpha flags only.
    for image in &mut scene.images {
        image.encoded = None;
        image.rgba = None;
    }

    // The machine's own answer first: run it and watch what switches
    // together. Names and colours only when there is nothing to watch —
    // no ROM handed over, or a game that will not start.
    let candidates = vpw_render::bake::field_scale_candidates(&scene);
    let observed = observe_groups(&vpx, resources, &scene, &candidates, observe_seconds);
    drop(vpx);
    let groups = if observed.is_empty() {
        log::trace!("bake: grouping by names and colours (no machine to watch)");
        vpw_render::bake::gi_groups(&scene)
    } else {
        log::trace!(
            "bake: the machine grouped {} lamps into {} groups",
            observed.iter().map(Vec::len).sum::<usize>(),
            observed.len()
        );
        vpw_render::bake::gi_groups_from_names(&scene, &observed)
    };
    if groups.is_empty() {
        return None;
    }
    let maps = vpw_render::bake::bake_gi_set(&scene, &groups, vpw_render::bake::INDIRECT_SAMPLES);
    Some(TracedLight {
        maps,
        groups: groups.into_iter().map(|group| group.names).collect(),
    })
}

/// Boots the game headless and asks the machine which lamps switch together.
///
/// `observe_seconds` of table time, after a warm-up long enough for attract
/// to get going. Needs the script libraries and — for a table with one — the
/// ROM to already be in this instance's registries, exactly as `loadTable`
/// does. Empty when the game will not run, which is the caller's cue to fall
/// back to guessing from names and colours.
fn observe_groups(
    vpx: &vpin::vpx::VPX,
    resources: Resources,
    scene: &vpw_table::geometry::Scene,
    candidates: &[String],
    observe_seconds: f32,
) -> Vec<Vec<String>> {
    if observe_seconds <= 0.0 || candidates.is_empty() {
        return Vec::new();
    }
    let Ok(mut game) = Game::load_headless(vpx, scene, resources) else {
        return Vec::new();
    };
    if game.start().is_err() {
        return Vec::new();
    }
    // Attract needs a moment to begin saying anything.
    const WARMUP_S: f32 = 10.0;
    for _ in 0..(WARMUP_S * 1000.0) as u32 {
        game.step();
    }
    game.game_sync();
    vpw_game::grouping::observe_lamp_groups(&mut game, candidates, observe_seconds)
}
