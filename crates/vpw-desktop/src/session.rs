//! What a window and a bare screen have in common: a player on its way to a
//! table.

use std::sync::mpsc::Receiver;

use vpw_render::prepared::{PictureLayout, PictureStore};
use vpw_render::{DeviceOptions, GpuInitError, TableRenderer};

use crate::backglass;
use crate::files::{Folders, RomFiles};
use crate::loading::{self, ReadTable};
use crate::memory;
use crate::options::Options;
use crate::player::Player;
use crate::pup;
use crate::settings::Settings;

/// What prepared textures may take on disk: a handful of large tables.
const PICTURE_CACHE_BYTES: u64 = 4 << 30;

pub type Loading = Receiver<Result<ReadTable, String>>;

/// Builds the player and starts reading its table. `largest_screen` is the
/// longest side its picture can grow to, which is a texture as well.
pub fn prepare(
    options: &Options,
    mut settings: Settings,
    folders: Folders,
    largest_screen: u32,
    renderer: impl FnOnce(DeviceOptions) -> Result<TableRenderer, GpuInitError>,
) -> Result<(Player, Loading), String> {
    let largest_picture = memory::texture_cap(options.max_texture);
    let profile = settings.profile;
    log::info!("picture profile: {profile:?}");
    let renderer = renderer(DeviceOptions {
        quarter_turns: options.rotation.unwrap_or_default().quarters,
        depth_first: true,
        compressed_pictures: options
            .compress_textures
            .unwrap_or(profile.compressed_pictures()),
        small_memory_blocks: true,
        compact_color: profile.compact_color(),
        // A narrow picture may be twice as long.
        texture_cap: Some(largest_picture.saturating_mul(2).max(largest_screen)),
        multisampling: profile.multisampling(),
        adaptive_sync: profile.adaptive_sync(),
    })
    .map_err(|error| error.to_string())?;

    let layout = PictureLayout {
        compression: renderer.picture_compression(),
        smaller_copies: options.mipmaps.unwrap_or(profile.mipmaps()),
    };
    log::info!("picture layout: {layout:?}");
    if let Some(view) = &options.view {
        settings.values["camera"] = view.as_str().into();
    }
    let roms = RomFiles::new(&options.table, options.rom.as_deref(), folders.clone());
    let pup_libraries = if options.without_pup {
        Vec::new()
    } else {
        pup::libraries(&options.table, &folders.data)
    };
    let pictures = PictureStore {
        folder: folders.cache.join("pictures"),
        largest_side: largest_picture,
        layout,
        memory_budget: memory::decoding_budget(),
        disk_budget: PICTURE_CACHE_BYTES,
    };
    let player = Player::new(renderer, settings, folders, options.table.clone(), roms);
    let loading = loading::read(
        options.table.clone(),
        backglass::Wanted {
            window: options.backglass.is_some(),
            window_without_score: options.dmd.is_some(),
            without_grill: options.without_grill,
        },
        pup_libraries,
        profile.head_video_width(),
        pictures,
    );
    Ok((player, loading))
}
