//! The table's traced light: from the cache, or traced on a thread of its own.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};

use serde::{Deserialize, Serialize};
use vpw_game::Resources;
use vpw_presentation::bake::{self, TracedLight};
use vpw_render::bake::GiBakeSet;

use crate::files::{EmbeddedScripts, Firmware, RomFiles, write_whole};

/// Raised whenever the tracer's output changes, which retires older caches.
const CACHE_VERSION: u32 = 1;
/// How long the machine is watched, in table seconds. Long enough for the
/// attract mode's light shows to make one full round.
const OBSERVE_SECONDS: f32 = 30.0;

/// The first line of a cache file. The texels follow it.
#[derive(Serialize, Deserialize)]
struct Header {
    width: u32,
    height: u32,
    groups: Vec<Vec<String>>,
}

/// Starts looking for the table's light. The answer is `None` when the table
/// has no light to trace. `machine` is the ROM set the table is running: the
/// tracer watches it to learn which lamps switch together.
pub fn request(
    table: PathBuf,
    machine: Option<String>,
    roms: RomFiles,
    cache: PathBuf,
) -> Receiver<Option<TracedLight>> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let file = cache_file(&table, machine.as_deref(), &cache);
        let cached = file.as_deref().and_then(read);
        let light = cached.unwrap_or_else(|| {
            let light = trace(&table, machine.is_some(), roms);
            if let Some(file) = &file
                && let Err(error) = write(file, light.as_ref())
            {
                log::warn!("could not cache the traced light: {error}");
            }
            light
        });
        // The player may have quit in the meantime.
        let _ = sender.send(light);
    });
    receiver
}

fn trace(table: &Path, has_machine: bool, files: RomFiles) -> Option<TracedLight> {
    let mut parsed = vpw_table::ParsedTable::from_path(table)
        .inspect_err(|error| log::warn!("could not read the table for its light: {error}"))
        .ok()?;
    let firmware = Firmware {
        embedded: parsed.embedded_rom.take(),
        files,
    };
    let resources = Resources::new(Rc::new(EmbeddedScripts)).with_roms(Rc::new(firmware));
    let observe_seconds = if has_machine { OBSERVE_SECONDS } else { 0.0 };
    bake::trace(parsed, resources, observe_seconds)
}

/// Named after everything the result depends on, so that an edited table, or
/// one that has since found its ROM, is traced again.
fn cache_file(table: &Path, machine: Option<&str>, cache: &Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(table).ok()?;
    let mut hasher = DefaultHasher::new();
    table.canonicalize().ok()?.hash(&mut hasher);
    machine.hash(&mut hasher);
    metadata.len().hash(&mut hasher);
    metadata.modified().ok()?.hash(&mut hasher);
    let name = format!("{:016x}-v{CACHE_VERSION}.light", hasher.finish());
    Some(cache.join("light").join(name))
}

fn write(path: &Path, light: Option<&TracedLight>) -> std::io::Result<()> {
    let header = light.map(|light| Header {
        width: light.maps.width,
        height: light.maps.height,
        groups: light.groups.clone(),
    });
    let mut contents = serde_json::to_vec(&header)?;
    contents.push(b'\n');
    for texel in light
        .iter()
        .flat_map(|light| light.maps.layers.iter().flatten())
    {
        contents.extend(texel.to_le_bytes());
    }
    write_whole(path, &contents)
}

/// The outer `None` is a missing or damaged cache, the inner one a table that
/// is known to have nothing to trace.
fn read(path: &Path) -> Option<Option<TracedLight>> {
    let contents = std::fs::read(path).ok()?;
    let end = contents.iter().position(|byte| *byte == b'\n')?;
    let header: Option<Header> = serde_json::from_slice(&contents[..end]).ok()?;
    let Some(header) = header else {
        return Some(None);
    };
    let layer_texels = header.width as usize * header.height as usize * 4;
    let bytes = &contents[end + 1..];
    if header.groups.is_empty() || bytes.len() != layer_texels * 2 * header.groups.len() {
        return None;
    }
    let layers = bytes
        .chunks_exact(layer_texels * 2)
        .map(|layer| {
            let (texels, _) = layer.as_chunks::<2>();
            texels.iter().map(|t| u16::from_le_bytes(*t)).collect()
        })
        .collect();
    Some(Some(TracedLight {
        maps: GiBakeSet {
            width: header.width,
            height: header.height,
            layers,
        },
        groups: header.groups,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traced_light_survives_the_cache() {
        let path = std::env::temp_dir().join(format!("vpw-light-{}", std::process::id()));
        let light = TracedLight {
            maps: GiBakeSet {
                width: 2,
                height: 1,
                layers: vec![(0..8).collect(), (10..18).collect()],
            },
            groups: vec![vec!["Gi1".into()], vec!["Gi2".into(), "Gi3".into()]],
        };
        write(&path, Some(&light)).unwrap();
        let restored = read(&path).flatten().expect("a complete cache");
        assert_eq!(restored.maps.layers, light.maps.layers);
        assert_eq!(restored.groups, light.groups);

        let complete = std::fs::read(&path).unwrap();
        std::fs::write(&path, &complete[..complete.len() - 1]).unwrap();
        assert!(read(&path).is_none(), "a truncated cache is not usable");

        write(&path, None).unwrap();
        assert!(matches!(read(&path), Some(None)));
        std::fs::remove_file(path).unwrap();
    }
}
