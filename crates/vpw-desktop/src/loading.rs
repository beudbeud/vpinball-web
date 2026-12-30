//! Reading a table off the window's thread, so the window keeps answering.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use vpin::vpx::VPX;
use vpw_table::{EmbeddedRom, ParsedTable, RomRequirement, Scene};

use vpw_render::prepared::{PictureStore, PreparedPictures};

use crate::backglass;
use crate::lit_backglass::LitBackglass;
use crate::pup;

/// A table read from disk, ready for its script to be started.
pub struct ReadTable {
    pub vpx: VPX,
    pub scene: Scene,
    pub embedded_rom: Option<EmbeddedRom>,
    pub rom: RomRequirement,
    /// For the backglass window.
    pub window_backglass: Option<LitBackglass>,
    /// The window for the score in that picture.
    pub window_display: Option<[f32; 4]>,
    /// For the head, when its artwork has lamps behind it.
    pub head_backglass: Option<LitBackglass>,
    /// The window for the score in the artwork on the head.
    pub backglass_display: Option<[f32; 4]>,
    /// A video in place of the backglass picture, which is its first frame.
    pub backglass_video: Option<PathBuf>,
    pub pictures: PreparedPictures,
}

/// `with_backglass` also decodes the picture for the backglass window.
/// `pup_libraries` are the folders to look for a PuP pack in.
pub fn read(
    path: PathBuf,
    with_backglass: bool,
    pup_libraries: Vec<PathBuf>,
    head_video_width: u32,
    store: PictureStore,
) -> Receiver<Result<ReadTable, String>> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let result = ParsedTable::from_path(&path)
            .map(|mut parsed| {
                let embedded_rom = parsed.embedded_rom.take();
                let mut backglass_display = None;
                let mut head_backglass = None;
                let mut window_backglass = None;
                let mut window_display = None;
                let mut backglass_video = vpw_table::rom::game_name(parsed.script())
                    .and_then(|game| pup::backglass_video(&game, &pup_libraries));
                let from_video = backglass_video.as_deref().and_then(|video| {
                    backglass::from_video(video, with_backglass, head_video_width)
                });
                if from_video.is_none() {
                    backglass_video = None;
                }
                if let Some(glass) =
                    from_video.or_else(|| backglass::beside_table(&path, with_backglass))
                {
                    backglass_display = glass.supplied.display;
                    head_backglass = Some(glass.on_head);
                    window_backglass = glass.in_window;
                    window_display = glass.supplied.display;
                    parsed.supply_backglass(glass.supplied);
                }
                let (mut vpx, mut scene, _) = parsed.into_scene(None);
                let rom = vpw_table::rom::detect(&vpx.gamedata.code.string);
                if with_backglass && window_backglass.is_none() {
                    window_backglass = backglass::on_machine(&scene).map(LitBackglass::new);
                }
                // A table that models its own head shows its own artwork.
                let scene_has_built_head = scene.built_head;
                log::info!("table read after {:.1?}", started.elapsed());
                // The scene has its own copy of the artwork.
                vpx.images = Vec::new();
                let pictures = store.prepare(&mut scene);
                log::info!("pictures ready after {:.1?}", started.elapsed());
                ReadTable {
                    vpx,
                    scene,
                    embedded_rom,
                    rom,
                    backglass_display: backglass_display.filter(|_| scene_has_built_head),
                    head_backglass: head_backglass.filter(|_| scene_has_built_head),
                    window_backglass,
                    window_display,
                    backglass_video,
                    pictures,
                }
            })
            .map_err(|error| format!("could not read {}: {error}", path.display()));
        // The window may have been closed in the meantime.
        let _ = sender.send(result);
    });
    receiver
}
