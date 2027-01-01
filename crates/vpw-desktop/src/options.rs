//! The command line.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::Value;

use crate::performance::Profile;
use crate::rotation::Rotation;

pub const USAGE: &str = "\
Usage: vpinball [options] <table.vpx | table.vpw>

Options:
  --rom <path>            ROM archive, or a folder of ROM archives
  --fullscreen            Fill the screen with the playfield
  --screen <n>            Screen for the playfield (see --list-screens)
  --dmd[=<where>]         Show the score display in a window of its own
  --backglass[=<where>]   Show the table's backglass in a window of its own
  --no-pup                Leave out the backglass video of a PuP pack
  --no-grill              Leave the speaker panel out of a .directb2s backglass,
                          and show the score below it, as wide as the artwork
  --max-texture <pixels>  Shrink larger textures to this side, 2048 or more
                          (default: 2048 below 6 GB of memory, else 4096)
  --compress-textures     Hold textures compressed, in far less memory, for a
                          slight loss of quality (always on a Raspberry Pi)
  --mipmaps               Add smaller copies of the textures, for a calmer and
                          softer picture; takes a little more memory
  --profile <name>        Picture quality: auto, standard or raspberry-pi
                          (default: the menu's choice, else auto)
  --view <name>           front, perspective, overhead, or cabinet: the
                          table alone, as its author framed it for a cabinet
  --rotate <degrees>      Turn the playfield clockwise by 90, 180 or 270, for a
                          screen that stands on its side
  --list-screens          Print the connected screens and exit
  -h, --help              Print this help

<where> is a screen number, which fills that screen, or an area of the
desktop written as <width>x<height>+<x>+<y>.

ROM archives are looked up next to the table, in a roms folder next to it,
in ~/.local/share/vpinball-web/roms and in ~/.pinmame/roms.

Settings are read from ~/.config/vpinball-web/settings.json, then from
<table>.settings.json next to the table, which only needs what differs.

A PuP pack is a folder with the game's name, in a pupvideos folder next to the
table or in ~/.local/share/vpinball-web/pupvideos. Its video needs ffmpeg.";

/// The renderer's own passes need textures this large.
pub const SMALLEST_TEXTURE_CAP: u32 = 2048;

/// Where a secondary window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// An ordinary window, placed by the window manager.
    Floating,
    /// Filling one screen, counted from zero.
    Screen(usize),
    /// A borderless area of the desktop, in physical pixels.
    Area {
        width: u32,
        height: u32,
        x: i32,
        y: i32,
    },
}

impl FromStr for Placement {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if let Ok(screen) = text.parse() {
            return Ok(Self::Screen(screen));
        }
        parse_area(text).ok_or_else(|| {
            format!("'{text}' is neither a screen number nor <width>x<height>+<x>+<y>")
        })
    }
}

fn parse_area(text: &str) -> Option<Placement> {
    let (size, position) = text.split_once('+')?;
    let (width, height) = size.split_once('x')?;
    let (x, y) = position.split_once('+')?;
    let (width, height) = (width.parse().ok()?, height.parse().ok()?);
    (width > 0 && height > 0).then_some(Placement::Area {
        width,
        height,
        x: x.parse().ok()?,
        y: y.parse().ok()?,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub table: PathBuf,
    pub rom: Option<PathBuf>,
    pub fullscreen: bool,
    pub screen: Option<usize>,
    pub dmd: Option<Placement>,
    pub backglass: Option<Placement>,
    pub without_pup: bool,
    pub without_grill: bool,
    pub rotation: Option<Rotation>,
    pub view: Option<String>,
    pub max_texture: Option<u32>,
    pub compress_textures: Option<bool>,
    pub mipmaps: Option<bool>,
    pub profile: Option<Profile>,
}

impl Options {
    /// Fills in what the command line left open from the `launch` section of
    /// the settings. Says which of its entries make no sense.
    pub fn complete(&mut self, launch: &Value) -> Vec<String> {
        let mut mistakes = Vec::new();
        let Some(launch) = launch.as_object() else {
            return mistakes;
        };
        for (name, value) in launch {
            // An entry left empty stays with the default.
            if !value.is_null()
                && let Err(mistake) = self.complete_one(name, value)
            {
                mistakes.push(format!("launch.{name}: {mistake}"));
            }
        }
        mistakes
    }

    fn complete_one(&mut self, name: &str, value: &Value) -> Result<(), String> {
        let switch = || value.as_bool().ok_or("true or false is expected");
        let number = || {
            value
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
                .ok_or("a whole number is expected")
        };
        match name {
            "fullscreen" => self.fullscreen |= switch()?,
            "pup" => self.without_pup |= !switch()?,
            "grill" => self.without_grill |= !switch()?,
            "screen" => {
                let screen = number()? as usize;
                self.screen.get_or_insert(screen);
            }
            "compressTextures" => {
                let compress = switch()?;
                self.compress_textures.get_or_insert(compress);
            }
            "mipmaps" => {
                let mipmaps = switch()?;
                self.mipmaps.get_or_insert(mipmaps);
            }
            "maxTexture" => {
                let side = number()?;
                if side < SMALLEST_TEXTURE_CAP {
                    return Err(format!("{SMALLEST_TEXTURE_CAP} or more is expected"));
                }
                self.max_texture.get_or_insert(side);
            }
            "rotate" => {
                let rotation = number()?.to_string().parse()?;
                self.rotation.get_or_insert(rotation);
            }
            "dmd" => self.dmd = self.dmd.or(saved_placement(value)?),
            "backglass" => self.backglass = self.backglass.or(saved_placement(value)?),
            "rom" => {
                let rom = value.as_str().ok_or("a path is expected")?;
                let beside = self.table.parent().unwrap_or(Path::new(""));
                let rom = beside.join(rom);
                self.rom.get_or_insert(rom);
            }
            // The settings themselves follow the profile.
            "profile" if value.is_string() => {}
            "profile" => return Err("a name is expected".into()),
            _ => return Err("there is no such option".into()),
        }
        Ok(())
    }
}

/// `false`, `true` for an ordinary window, a screen number, or text as on the
/// command line.
fn saved_placement(value: &Value) -> Result<Option<Placement>, String> {
    match value {
        Value::Bool(shown) => Ok(shown.then_some(Placement::Floating)),
        Value::Number(screen) => screen.to_string().parse().map(Some),
        Value::String(text) => text.parse().map(Some),
        _ => Err("true, false, a screen number or an area is expected".into()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Play(Options),
    ListScreens,
    Help,
}

pub fn parse(arguments: impl IntoIterator<Item = std::ffi::OsString>) -> Result<Command, String> {
    let mut options = Options::default();
    let mut table = None;
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        // A path need not be valid Unicode, but every option is.
        let text = argument.to_str().unwrap_or_default();
        if !text.starts_with('-') {
            if table.replace(PathBuf::from(&argument)).is_some() {
                return Err("only one table can be played at a time".into());
            }
            continue;
        }
        let (name, attached) = match text.split_once('=') {
            Some((name, value)) => (name, Some(std::ffi::OsString::from(value))),
            None => (text, None),
        };
        let mut value = || {
            attached
                .clone()
                .or_else(|| arguments.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match name {
            "-h" | "--help" => return Ok(Command::Help),
            "--list-screens" => return Ok(Command::ListScreens),
            "--fullscreen" => options.fullscreen = true,
            "--compress-textures" => options.compress_textures = Some(true),
            "--mipmaps" => options.mipmaps = Some(true),
            "--no-pup" => options.without_pup = true,
            "--no-grill" => options.without_grill = true,
            "--rom" => options.rom = Some(value()?.into()),
            "--screen" => {
                let screen = value()?;
                options.screen = Some(
                    screen
                        .to_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or("--screen needs a screen number")?,
                );
            }
            "--rotate" => options.rotation = Some(value()?.to_string_lossy().parse()?),
            "--view" => {
                let view = value()?.to_string_lossy().into_owned();
                if !["front", "perspective", "overhead", "cabinet"].contains(&view.as_str()) {
                    return Err(format!("unknown view '{view}'"));
                }
                options.view = Some(view);
            }
            "--max-texture" => {
                let side = value()?;
                options.max_texture = Some(
                    side.to_str()
                        .and_then(|s| s.parse().ok())
                        .filter(|side| *side >= SMALLEST_TEXTURE_CAP)
                        .ok_or("--max-texture needs a number of pixels, 2048 or more")?,
                );
            }
            "--profile" => {
                options.profile = Some(value()?.to_string_lossy().parse()?);
            }
            "--dmd" => options.dmd = Some(placement(attached)?),
            "--backglass" => options.backglass = Some(placement(attached)?),
            _ => return Err(format!("unknown option '{name}'")),
        }
    }
    options.table = table.ok_or("no table was given")?;
    Ok(Command::Play(options))
}

/// The value is optional, so it has to be attached with `=`: a separate word
/// could just as well be the table.
fn placement(attached: Option<std::ffi::OsString>) -> Result<Placement, String> {
    attached.map_or(Ok(Placement::Floating), |v| v.to_string_lossy().parse())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(words: &[&str]) -> Result<Command, String> {
        parse(words.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn a_table_alone_plays_in_one_window() {
        let Ok(Command::Play(options)) = parse_words(&["f14.vpx"]) else {
            panic!("expected a table to play");
        };
        assert_eq!(options.table, PathBuf::from("f14.vpx"));
        assert_eq!((options.dmd, options.backglass), (None, None));
    }

    #[test]
    fn secondary_windows_take_an_attached_placement() {
        let words = [
            "--dmd=512x128+1920+-40",
            "--backglass=1",
            "--rom",
            "roms",
            "t.vpx",
        ];
        let Ok(Command::Play(options)) = parse_words(&words) else {
            panic!("expected a table to play");
        };
        assert_eq!(
            options.dmd,
            Some(Placement::Area {
                width: 512,
                height: 128,
                x: 1920,
                y: -40
            })
        );
        assert_eq!(options.backglass, Some(Placement::Screen(1)));
        assert_eq!(options.rom, Some("roms".into()));
        // Without `=` the next word stays the table.
        let Ok(Command::Play(options)) = parse_words(&["--dmd", "t.vpx"]) else {
            panic!("expected a table to play");
        };
        assert_eq!(options.dmd, Some(Placement::Floating));
    }

    #[test]
    fn settings_fill_in_what_the_command_line_leaves_open() {
        let Ok(Command::Play(mut options)) = parse_words(&["--dmd=2", "tables/t.vpx"]) else {
            panic!("expected a table to play");
        };
        let mistakes = options.complete(&serde_json::json!({
            "fullscreen": true, "screen": 0, "dmd": 1, "backglass": "800x600+0+0",
            "maxTexture": 100, "pup": false, "grill": false, "rom": "my.zip", "profile": "auto", "rotate": 270,
            "compressTextures": false, "mipmaps": true,
            "backgalss": true,
        }));
        assert_eq!(options.dmd, Some(Placement::Screen(2)));
        assert!(matches!(options.backglass, Some(Placement::Area { .. })));
        assert!(options.fullscreen && options.without_pup && options.without_grill);
        assert_eq!(options.screen, Some(0));
        assert_eq!(options.rom, Some("tables/my.zip".into()));
        assert_eq!(options.rotation.map(|rotation| rotation.quarters), Some(3));
        assert_eq!(options.max_texture, None);
        assert_eq!(options.compress_textures, Some(false));
        assert_eq!(options.mipmaps, Some(true));
        assert_eq!(mistakes.len(), 2, "{mistakes:?}");
    }

    #[test]
    fn mistakes_are_reported() {
        for words in [
            &["--dmd=big", "t.vpx"][..],
            &["--dmd=0x10+0+0", "t.vpx"],
            &["--view", "side", "t.vpx"],
            &["--rom"],
            &["--max-texture", "512", "t.vpx"],
            &["--profile", "fast", "t.vpx"],
            &["--rotate", "45", "t.vpx"],
            &["--unknown", "t.vpx"],
            &["a.vpx", "b.vpx"],
            &[],
        ] {
            assert!(parse_words(words).is_err(), "{words:?}");
        }
    }
}
