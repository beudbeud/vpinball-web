//! Everything the player reads from and keeps on disk.

use std::path::{Path, PathBuf};

use vpw_game::ScriptLibrary;
use vpw_game::controller::RomSource;
use vpw_table::EmbeddedRom;

const APPLICATION: &str = "vpinball-web";

/// Visual Pinball's scripts, by lowercase file name.
static SCRIPTS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/script_library.rs"));

/// The script library built into the executable.
pub struct EmbeddedScripts;

impl ScriptLibrary for EmbeddedScripts {
    fn read(&self, name: &str) -> Option<String> {
        SCRIPTS
            .iter()
            .find(|(file, _)| file.eq_ignore_ascii_case(name))
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
    }
}

/// The player's own folders, following the XDG base directory rules.
#[derive(Clone)]
pub struct Folders {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl Folders {
    pub fn locate() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        let folder = |variable: &str, fallback: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join(APPLICATION)
        };
        Self {
            config: folder("XDG_CONFIG_HOME", ".config"),
            data: folder("XDG_DATA_HOME", ".local/share"),
            cache: folder("XDG_CACHE_HOME", ".cache"),
        }
    }

    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    fn machine_state(&self, set: &str) -> PathBuf {
        let set = set.to_ascii_lowercase();
        self.data.join("nvram").join(format!("{set}.nv"))
    }

    /// What a table's script put away with `SaveValue`.
    pub fn table_values(&self, table: &Path) -> PathBuf {
        let mut name = table.file_stem().unwrap_or_default().to_owned();
        name.push(".json");
        self.data.join("values").join(name)
    }

    pub fn save_machine_state(&self, set: &str, memory: &[u8]) -> std::io::Result<()> {
        write_whole(&self.machine_state(set), memory)
    }
}

/// Writes a file so that a crash leaves either the old one or the new one.
pub fn write_whole(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".part");
    std::fs::write(&partial, contents)?;
    std::fs::rename(&partial, path)
}

/// Where ROM archives are looked for. Shared with the light tracing thread.
#[derive(Clone)]
pub struct RomFiles {
    pub folders: Vec<PathBuf>,
    player: Folders,
}

impl RomFiles {
    pub fn new(table: &Path, chosen: Option<&Path>, player: Folders) -> Self {
        let beside = table.parent().unwrap_or(Path::new("")).to_owned();
        let mut folders = Vec::new();
        if let Some(path) = chosen {
            // An archive answers for the set it is named after, like any
            // other: a script may ask for several.
            let folder = if path.is_dir() {
                Some(path)
            } else {
                path.parent()
            };
            folders.extend(folder.map(Path::to_owned));
        }
        folders.push(beside.join("roms"));
        folders.push(beside);
        folders.push(player.data.join("roms"));
        if let Some(home) = std::env::home_dir() {
            folders.push(home.join(".pinmame/roms"));
        }
        Self { folders, player }
    }

    fn find(&self, set: &str) -> Option<PathBuf> {
        let wanted = format!("{set}.zip");
        self.folders.iter().find_map(|folder| {
            // Scripts and archives rarely agree on capitals. A bare file name
            // has an empty parent, which stands for the current folder.
            let folder = if folder.as_os_str().is_empty() {
                Path::new(".")
            } else {
                folder
            };
            std::fs::read_dir(folder)
                .ok()?
                .flatten()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&wanted))
                })
                .map(|entry| entry.path())
        })
    }
}

/// The ROMs a table can reach: the one packed with it, or the ones on disk.
pub struct Firmware {
    pub embedded: Option<EmbeddedRom>,
    pub files: RomFiles,
}

impl RomSource for Firmware {
    fn read(&self, set: &str) -> Option<Vec<u8>> {
        if let Some(rom) = &self.embedded {
            return rom.read(set);
        }
        let path = self.files.find(set)?;
        match std::fs::read(&path) {
            Ok(archive) => Some(archive),
            Err(error) => {
                log::error!("could not read {}: {error}", path.display());
                None
            }
        }
    }

    fn cmos(&self, set: &str) -> Option<Vec<u8>> {
        std::fs::read(self.files.player.machine_state(set)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_library_is_built_in_and_ignores_case() {
        assert!(EmbeddedScripts.read("Core.VBS").is_some());
        assert!(EmbeddedScripts.read("wpc.vbs").is_some());
        assert!(EmbeddedScripts.read("missing.vbs").is_none());
    }

    #[test]
    fn roms_and_machine_memory_are_found_on_disk() {
        let root = std::env::temp_dir().join(format!("vpw-files-{}", std::process::id()));
        let folders = Folders {
            config: root.join("config"),
            data: root.join("data"),
            cache: root.join("cache"),
        };
        std::fs::create_dir_all(root.join("tables/roms")).unwrap();
        std::fs::write(root.join("tables/roms/F14_L1.zip"), b"rom").unwrap();
        folders.save_machine_state("f14_l1", b"scores").unwrap();
        let firmware = Firmware {
            embedded: None,
            files: RomFiles::new(&root.join("tables/f14.vpx"), None, folders),
        };
        assert_eq!(firmware.read("f14_l1").as_deref(), Some(&b"rom"[..]));
        assert_eq!(firmware.cmos("F14_L1").as_deref(), Some(&b"scores"[..]));
        assert!(firmware.read("taf_l7").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
}
