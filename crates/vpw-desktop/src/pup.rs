//! PuP packs: folders of videos for the screens around the playfield.
//!
//! Only the video a pack keeps running on the backglass is used: the
//! background of its screen, or what starts together with the pack. Videos
//! that follow events of the game, sounds, overlays and the other screens
//! are not played.

use std::path::{Path, PathBuf};

const BACKGLASS_SCREEN: &str = "2";
/// The trigger that fires once, when the pack starts.
const STARTUP_TRIGGER: &str = "D0";
const VIDEO_EXTENSIONS: [&str; 8] = ["mp4", "mov", "mkv", "m4v", "avi", "webm", "wmv", "f4v"];

/// The background video for the backglass, from the pack of this game.
/// `libraries` are folders that hold packs, named after their games.
pub fn backglass_video(game: &str, libraries: &[PathBuf]) -> Option<PathBuf> {
    let pack = libraries
        .iter()
        .filter_map(|library| entry(library, game))
        .find(|pack| entry(pack, "screens.pup").is_some())?;
    let video = background(&pack);
    match &video {
        Some(video) => log::info!("backglass video: {}", video.display()),
        None => log::info!("no backglass video in {}", pack.display()),
    }
    video
}

/// Where packs are looked for: around the table, then the player's own.
pub fn libraries(table: &Path, data: &Path) -> Vec<PathBuf> {
    let beside = table.parent().unwrap_or(Path::new(""));
    let mut folders: Vec<PathBuf> = ["pupvideos", "pup"]
        .iter()
        .filter_map(|name| entry(beside, name))
        .collect();
    folders.push(beside.to_owned());
    folders.push(data.join("pupvideos"));
    folders
}

fn background(pack: &Path) -> Option<PathBuf> {
    let screens = rows(pack, "screens.pup");
    let screen = screens
        .iter()
        .find(|row| field(row, 0) == BACKGLASS_SCREEN)?;
    // Everything else puts the screen on show, some of them behind others.
    let hidden = ["", "off", "disable", "javascript", "musiconly", "forcehide"];
    if hidden.contains(&field(screen, 5).to_ascii_lowercase().as_str()) {
        return None;
    }
    playlist_file(pack, field(screen, 2), field(screen, 3)).or_else(|| {
        rows(pack, "triggers.pup")
            .iter()
            .filter(|row| field(row, 1) == "1" && field(row, 4) == BACKGLASS_SCREEN)
            .filter(|row| field(row, 3).eq_ignore_ascii_case(STARTUP_TRIGGER))
            .find_map(|row| playlist_file(pack, field(row, 5), field(row, 6)))
    })
}

/// The named file of a playlist, or its first video.
fn playlist_file(pack: &Path, playlist: &str, file: &str) -> Option<PathBuf> {
    if playlist.is_empty() {
        return None;
    }
    let folder = entry(pack, playlist)?;
    let chosen = if file.is_empty() {
        let mut files: Vec<PathBuf> = entries(&folder).filter(|path| is_video(path)).collect();
        files.sort();
        files.into_iter().next()
    } else {
        entry(&folder, file)
    };
    chosen.filter(|path| is_video(path) && path.is_file())
}

fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

fn entries(folder: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
}

/// Something in a folder, by its name. Packs come from Windows, where the case
/// does not matter, and the name is never a path out of the folder.
fn entry(folder: &Path, name: &str) -> Option<PathBuf> {
    entries(folder).find(|path| {
        path.file_name()
            .and_then(|known| known.to_str())
            .is_some_and(|known| known.eq_ignore_ascii_case(name))
    })
}

/// The rows of one of the pack's tables, without the column titles.
fn rows(pack: &Path, file: &str) -> Vec<Vec<String>> {
    let Some(bytes) = entry(pack, file).and_then(|path| std::fs::read(path).ok()) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(split_row)
        .collect()
}

fn field(row: &[String], column: usize) -> &str {
    row.get(column).map_or("", |value| value.trim())
}

/// Splits at commas outside quotes.
fn split_row(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quoted = false;
    for character in line.chars() {
        match character {
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(String::new()),
            _ => fields.last_mut().expect("never empty").push(character),
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLES: &str =
        "ScreenNum,ScreenDes,PlayList,PlayFile,Loopit,Active,Priority,CustomPos\r\n";

    struct Pack(PathBuf);

    impl Pack {
        fn new(name: &str, screens: &str, triggers: &str) -> Self {
            let library =
                std::env::temp_dir().join(format!("vpinball-pup-{}-{name}", std::process::id()));
            let pack = library.join("My_Game");
            std::fs::create_dir_all(pack.join("Loops")).unwrap();
            std::fs::write(pack.join("Screens.PUP"), format!("{TITLES}{screens}")).unwrap();
            std::fs::write(pack.join("triggers.pup"), format!("ID\r\n{triggers}")).unwrap();
            for file in ["b.mp4", "a.MOV", "0.txt"] {
                std::fs::write(pack.join("Loops").join(file), []).unwrap();
            }
            Self(library)
        }

        fn video(&self) -> Option<String> {
            let video = backglass_video("my_game", std::slice::from_ref(&self.0))?;
            Some(video.file_name()?.to_str()?.to_owned())
        }
    }

    impl Drop for Pack {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_background_of_the_backglass_is_found_whatever_the_case() {
        let pack = Pack::new("first", "2,\"Back,glass\",loops,,0,ForceOn,,\r\n", "");
        assert_eq!(pack.video().as_deref(), Some("a.MOV"));
        let pack = Pack::new("named", "2,Backglass,loops,B.mp4,0,Show,,\r\n", "");
        assert_eq!(pack.video().as_deref(), Some("b.mp4"));
    }

    #[test]
    fn a_startup_trigger_stands_in_for_a_background() {
        let trigger = "1,1,Start,D0,2,Loops,b.mp4,,,,,,,0\r\n";
        let pack = Pack::new("startup", "2,Backglass,,,0,ForceBack,,\r\n", trigger);
        assert_eq!(pack.video().as_deref(), Some("b.mp4"));
    }

    #[test]
    fn a_screen_that_is_off_shows_nothing() {
        let pack = Pack::new("off", "2,Backglass,loops,,0,off,,\r\n", "");
        assert_eq!(pack.video(), None);
        let pack = Pack::new("escape", "2,Backglass,../..,,0,ForceOn,,\r\n", "");
        assert_eq!(pack.video(), None);
    }
}
