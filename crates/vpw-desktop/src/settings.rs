//! Player preferences, in the same shape the browser player stores them.
//!
//! They come in layers: the defaults, the player's own file, then a file next
//! to the table with only what that table needs different. The command line
//! goes over them all and is not saved.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::performance::Profile;

/// What a bound key or button asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// A cabinet control, by the key code table scripts listen for.
    Cabinet(&'static str),
    NewBall,
}

const ACTIONS: [(&str, Control); 9] = [
    ("leftFlipper", Control::Cabinet("KeyZ")),
    ("rightFlipper", Control::Cabinet("KeyM")),
    ("plunger", Control::Cabinet("Space")),
    ("nudgeLeft", Control::Cabinet("ArrowLeft")),
    ("nudgeRight", Control::Cabinet("ArrowRight")),
    ("nudgeCenter", Control::Cabinet("ArrowUp")),
    ("coin", Control::Cabinet("Digit5")),
    ("start", Control::Cabinet("Digit1")),
    ("newBall", Control::NewBall),
];

fn defaults() -> Value {
    json!({
        "volume": 0.7, "volumeMachine": 1.0, "volumeTable": 1.0,
        "camera": "perspective", "environment": "bar",
        "scoreSide": "left", "scoreDock": "top",
        "keys": {
            "leftFlipper": "KeyZ", "rightFlipper": "KeyM", "plunger": "Space",
            "nudgeLeft": "ArrowLeft", "nudgeRight": "ArrowRight", "nudgeCenter": "ArrowUp",
            "coin": "Digit5", "start": "Digit1", "newBall": "Enter",
        },
        "pad": {
            "leftFlipper": 4, "rightFlipper": 5, "plunger": 0,
            "nudgeLeft": 14, "nudgeRight": 15, "nudgeCenter": 12,
            "coin": 8, "start": 9, "newBall": 3,
        },
        "launch": {
            "fullscreen": false, "screen": null, "dmd": false, "backglass": false,
            "rotate": 0, "profile": "auto", "maxTexture": null, "pup": true, "grill": true, "rom": null,
            "compressTextures": null, "mipmaps": null,
        },
    })
}

/// The file that holds the preferences of one table.
pub fn beside_table(table: &Path) -> PathBuf {
    table.with_extension("settings.json")
}

pub struct Settings {
    /// Every layer together.
    pub values: Value,
    pub profile: Profile,
    player: Layer,
    table: Option<Layer>,
    /// Where the table's own file is, or would be.
    table_path: PathBuf,
}

/// What belongs to the player rather than to a table. Only a table's file that
/// names one of these is given its changes.
const SAME_FOR_EVERY_TABLE: [&str; 3] = ["keys", "pad", "monitorMode"];

/// One file, and what it says.
struct Layer {
    path: PathBuf,
    values: Value,
}

impl Settings {
    /// `profile` is the one asked for on the command line.
    pub fn load(player: PathBuf, table: PathBuf, profile: Option<Profile>) -> Self {
        let player = Layer {
            values: read(&player).unwrap_or_else(|| {
                let values = defaults();
                // Written out so that there is a file to edit.
                if !player.exists() {
                    write(&player, &values);
                }
                values
            }),
            path: player,
        };
        let layer = read(&table).map(|values| {
            log::info!("this table has its own settings: {}", table.display());
            Layer {
                path: table.clone(),
                values,
            }
        });
        Self {
            table_path: table,
            ..Self::layered(player, layer, profile)
        }
    }

    fn layered(player: Layer, table: Option<Layer>, asked: Option<Profile>) -> Self {
        let mut profile = Profile::detect();
        let mut values = defaults();
        choose_profile(&mut values, profile);
        for layer in [Some(&player), table.as_ref()].into_iter().flatten() {
            // A profile is a set of graphics choices, and the layer's own
            // choices go over it.
            if let Some(chosen) = named_profile(&layer.values["launch"]["profile"]) {
                profile = chosen;
                choose_profile(&mut values, profile);
            }
            merge(&mut values, layer.values.clone());
        }
        if let Some(asked) = asked {
            profile = asked;
            choose_profile(&mut values, profile);
        }
        Self {
            values,
            profile,
            player,
            table,
            table_path: PathBuf::new(),
        }
    }

    /// Whether changes are kept for this table alone.
    pub fn for_table_alone(&self) -> bool {
        self.table.is_some()
    }

    /// Starts a file for the table, or sets it aside and returns to what every
    /// table has.
    pub fn switch_scope(&mut self) -> std::io::Result<()> {
        if let Some(table) = &self.table {
            let mut aside = table.path.as_os_str().to_owned();
            aside.push(".bak");
            std::fs::rename(&table.path, aside)?;
            let player = Layer {
                path: self.player.path.clone(),
                values: self.player.values.clone(),
            };
            let table_path = std::mem::take(&mut self.table_path);
            *self = Self {
                table_path,
                ..Self::layered(player, None, None)
            };
        } else {
            let values = json!({});
            crate::files::write_whole(&self.table_path, format!("{values}\n").as_bytes())?;
            self.table = Some(Layer {
                path: self.table_path.clone(),
                values,
            });
        }
        Ok(())
    }

    /// Saves what the player has just changed: in the table's file if it has
    /// one, or else for every table.
    pub fn store(&mut self, values: Value) {
        let mut changes = Vec::new();
        changed(&self.values, &values, &mut Vec::new(), &mut changes);
        self.values = values;
        let (mut player_changed, mut table_changed) = (false, false);
        for (keys, value) in changes {
            match &mut self.table {
                Some(table)
                    if !SAME_FOR_EVERY_TABLE.contains(&keys[0].as_str())
                        || lookup(&table.values, &keys).is_some() =>
                {
                    set(&mut table.values, &keys, value);
                    table_changed = true;
                }
                _ => {
                    set(&mut self.player.values, &keys, value);
                    player_changed = true;
                }
            }
        }
        if player_changed {
            write(&self.player.path, &self.player.values);
        }
        if let Some(table) = self.table.as_ref().filter(|_| table_changed) {
            write(&table.path, &table.values);
        }
    }

    pub fn control_for_key(&self, code: &str) -> Option<Control> {
        self.control("keys", &json!(code))
    }

    pub fn control_for_button(&self, button: usize) -> Option<Control> {
        self.control("pad", &json!(button))
    }

    fn control(&self, group: &str, input: &Value) -> Option<Control> {
        ACTIONS
            .iter()
            .find(|(action, _)| self.values[group][action] == *input)
            .map(|(_, control)| *control)
    }

    pub fn number(&self, key: &str) -> f32 {
        self.values[key].as_f64().unwrap_or(1.0) as f32
    }
}

/// Left out of the defaults, so that a written file does not pin them.
fn choose_profile(values: &mut Value, profile: Profile) {
    values["graphics"] = json!(profile.graphics());
    values["flat"] = json!(profile.flat());
    values["adaptive"] = json!(profile.adaptive_resolution());
}

fn named_profile(name: &Value) -> Option<Profile> {
    let name = name.as_str().filter(|name| *name != "auto")?;
    name.parse()
        .inspect_err(|error| log::warn!("settings: {error}"))
        .ok()
}

/// The object in a file, or `None` without a usable one.
fn read(path: &Path) -> Option<Value> {
    let text = std::fs::read(path).ok()?;
    match serde_json::from_slice::<Value>(&text) {
        Ok(values) if values.is_object() => return Some(values),
        Ok(_) => log::warn!("ignoring {}: it is not an object", path.display()),
        Err(error) => log::warn!("ignoring {}: {error}", path.display()),
    }
    None
}

/// Every value of `after` that is not the same in `before`, by its keys.
fn changed(
    before: &Value,
    after: &Value,
    keys: &mut Vec<String>,
    changes: &mut Vec<(Vec<String>, Value)>,
) {
    if let (Value::Object(_), Value::Object(fields)) = (before, after) {
        for (key, value) in fields {
            keys.push(key.clone());
            changed(&before[key.as_str()], value, keys, changes);
            keys.pop();
        }
    } else if before != after {
        changes.push((keys.clone(), after.clone()));
    }
}

fn lookup<'a>(values: &'a Value, keys: &[String]) -> Option<&'a Value> {
    keys.iter().try_fold(values, |value, key| value.get(key))
}

fn set(values: &mut Value, keys: &[String], value: Value) {
    let mut place = values;
    for key in keys {
        if !place.is_object() {
            *place = json!({});
        }
        place = &mut place[key.as_str()];
    }
    *place = value;
}

fn write(path: &Path, values: &Value) {
    let text = format!("{values:#}\n");
    if let Err(error) = crate::files::write_whole(path, text.as_bytes()) {
        log::warn!("could not save {}: {error}", path.display());
    }
}

/// Lays stored values over the defaults. A value of another type is somebody
/// else's, except that a binding may be cleared with `null` and that the
/// launch options take several types.
fn merge(base: &mut Value, stored: Value) {
    let (Value::Object(base), Value::Object(stored)) = (base, stored) else {
        return;
    };
    for (key, value) in stored {
        match base.get_mut(&key) {
            Some(Value::Object(known)) if key == "launch" => {
                if let Value::Object(options) = value {
                    known.extend(options);
                }
            }
            Some(known) if known.is_object() => merge(known, value),
            Some(known) => {
                let same_type = std::mem::discriminant(known) == std::mem::discriminant(&value);
                if same_type || value.is_null() {
                    *known = value;
                }
            }
            None => {
                base.insert(key, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_bindings_replace_only_what_they_name() {
        let mut values = defaults();
        merge(
            &mut values,
            json!({"keys": {"leftFlipper": "KeyQ"}, "pad": {"coin": null}, "volume": "loud"}),
        );
        let settings = layered(values, None);
        assert_eq!(
            settings.control_for_key("KeyQ"),
            Some(Control::Cabinet("KeyZ"))
        );
        assert_eq!(settings.control_for_key("KeyZ"), None);
        assert_eq!(settings.control_for_key("Enter"), Some(Control::NewBall));
        assert_eq!(settings.control_for_button(8), None);
        assert_eq!(settings.number("volume"), 0.7);
    }

    fn layered(player: Value, table: Option<Value>) -> Settings {
        let layer = |values| Layer {
            path: PathBuf::new(),
            values,
        };
        Settings::layered(layer(player), table.map(layer), None)
    }

    #[test]
    fn a_table_overrides_only_what_its_file_names() {
        let settings = layered(
            json!({"volume": 0.5, "camera": "front", "launch": {"backglass": 1, "screen": 0}}),
            Some(json!({"volume": 0.9, "launch": {"backglass": false}})),
        );
        assert_eq!(settings.number("volume"), 0.9);
        assert_eq!(settings.values["camera"], "front");
        assert_eq!(settings.values["launch"]["backglass"], false);
        assert_eq!(settings.values["launch"]["screen"], 0);
    }

    #[test]
    fn a_profile_sets_the_graphics_and_the_same_file_adjusts_them() {
        let settings = layered(
            json!({"graphics": {"resolution": 55}}),
            Some(json!({"launch": {"profile": "raspberry-pi"}, "graphics": {"bloom": true}})),
        );
        assert_eq!(settings.profile, Profile::RaspberryPi);
        assert_eq!(settings.values["graphics"]["resolution"], 100);
        assert_eq!(settings.values["graphics"]["bloom"], true);
        assert_eq!(settings.values["graphics"]["shadows"], false);
    }

    #[test]
    fn a_raspberry_pi_draws_flat_unless_told_otherwise() {
        let flat = |mut player: Value| {
            player["launch"]["profile"] = json!("raspberry-pi");
            layered(player, None).values["flat"].clone()
        };
        assert_eq!(flat(defaults()), true);
        assert_eq!(flat(json!({"flat": false})), false);
        let standard = json!({"launch": {"profile": "standard"}});
        assert_eq!(layered(standard, None).values["flat"], false);
    }

    #[test]
    fn a_raspberry_pi_keeps_its_resolution_unless_told_otherwise() {
        let adaptive = |player: Value| layered(player, None).values["adaptive"].clone();
        let raspberry_pi = json!({"launch": {"profile": "raspberry-pi"}});
        assert_eq!(adaptive(raspberry_pi.clone()), false);
        assert_eq!(adaptive(json!({"launch": {"profile": "standard"}})), true);
        let mut told = raspberry_pi;
        told["adaptive"] = json!(true);
        assert_eq!(adaptive(told), true);
    }

    #[test]
    fn a_table_can_be_given_settings_of_its_own() {
        let folder = std::env::temp_dir().join(format!("vpinball-scope-{}", std::process::id()));
        let (player, table) = (folder.join("settings.json"), folder.join("t.settings.json"));
        let mut settings = Settings::load(player.clone(), table.clone(), None);
        assert!(!settings.for_table_alone());
        settings.switch_scope().unwrap();
        assert!(settings.for_table_alone());

        let mut values = settings.values.clone();
        values["launch"]["grill"] = json!(false);
        values["keys"]["start"] = json!("KeyS");
        settings.store(values);
        assert_eq!(read(&table).unwrap(), json!({"launch": {"grill": false}}));
        let for_all = read(&player).unwrap();
        assert_eq!(for_all["launch"]["grill"], true);
        assert_eq!(for_all["keys"]["start"], "KeyS");

        settings.switch_scope().unwrap();
        let set_aside = folder.join("t.settings.json.bak").exists();
        let gone = !table.exists();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(set_aside && gone && !settings.for_table_alone());
        assert_eq!(settings.values["launch"]["grill"], true);
        assert_eq!(settings.values["keys"]["start"], "KeyS");
        assert_eq!(settings.table_path, table);
    }

    #[test]
    fn a_change_is_saved_for_the_table_that_has_a_file() {
        let folder = std::env::temp_dir().join(format!("vpinball-settings-{}", std::process::id()));
        let table = beside_table(&folder.join("My Table 1.2.vpx"));
        assert!(table.ends_with("My Table 1.2.settings.json"));
        write(
            &table,
            &json!({"volume": 0.9, "graphics": {"bloom": false}}),
        );
        let player = folder.join("settings.json");
        let mut settings = Settings::load(player.clone(), table.clone(), None);
        let mut values = settings.values.clone();
        values["volume"] = json!(0.2);
        values["camera"] = json!("front");
        values["monitorMode"] = json!("full");
        values["graphics"]["bloom"] = json!(true);
        settings.store(values);
        let (player, table) = (read(&player).unwrap(), read(&table).unwrap());
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(
            table,
            json!({"volume": 0.2, "camera": "front", "graphics": {"bloom": true}})
        );
        assert_eq!(player["camera"], "perspective");
        assert_eq!(player["monitorMode"], "full");
        assert_eq!(player["volume"], 0.7, "the other tables keep their volume");
        assert!(player["graphics"].is_null());
    }
}
