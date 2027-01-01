//! The options a host reads when it starts a table: the `launch` section of the
//! settings, which only the desktop player has.
use super::model::Model;
use serde_json::{Value, json};

pub const OPTIONS: [(&str, &str); 12] = [
    ("fullscreen", "Full screen"),
    ("screen", "Playfield screen"),
    ("rotate", "Rotation"),
    ("backglass", "Backglass window"),
    ("dmd", "Score window"),
    ("grill", "Backglass speaker grill"),
    ("pup", "PuP pack video"),
    ("profile", "Performance profile"),
    ("maxTexture", "Largest texture"),
    ("compressTextures", "Compressed textures"),
    ("mipmaps", "Smaller texture copies"),
    ("rom", "ROM archive"),
];

pub fn available(settings: &Value) -> bool {
    settings["launch"].is_object()
}

/// What an option steps through. `null` leaves the choice to the player. A path
/// cannot be stepped through, so a ROM is only shown.
fn choices(id: &str) -> Vec<Value> {
    match id {
        "fullscreen" | "pup" | "grill" => vec![json!(true), json!(false)],
        "compressTextures" | "mipmaps" => vec![Value::Null, json!(true), json!(false)],
        "screen" => vec![Value::Null, json!(0), json!(1), json!(2)],
        "backglass" | "dmd" => vec![json!(false), json!(true), json!(0), json!(1), json!(2)],
        "rotate" => vec![json!(0), json!(90), json!(180), json!(270)],
        "profile" => vec![json!("auto"), json!("standard"), json!("raspberry-pi")],
        "maxTexture" => vec![Value::Null, json!(2048), json!(4096), json!(8192)],
        _ => Vec::new(),
    }
}

pub fn can_change(id: &str) -> bool {
    !choices(id).is_empty()
}

pub fn change(settings: &mut Value, id: &str) {
    let choices = choices(id);
    if !available(settings) || choices.is_empty() {
        return;
    }
    let value = &mut settings["launch"][id];
    let next = choices
        .iter()
        .position(|choice| choice == value)
        .map_or(0, |at| (at + 1) % choices.len());
    *value = choices[next].clone();
}

/// Set for the options that are either on or off.
pub fn switch(m: &Model, id: &str) -> Option<bool> {
    matches!(id, "fullscreen" | "pup" | "grill")
        .then(|| m.settings["launch"][id].as_bool())
        .flatten()
}

pub fn text(m: &Model, id: &str) -> String {
    let value = &m.settings["launch"][id];
    match value {
        Value::Bool(true) if matches!(id, "backglass" | "dmd") => "WINDOW".into(),
        Value::Bool(on) => if *on { "ON" } else { "OFF" }.into(),
        Value::Number(screen) if matches!(id, "screen" | "backglass" | "dmd") => {
            format!("SCREEN {screen}")
        }
        Value::Number(turn) if id == "rotate" => format!("{turn} DEG"),
        Value::Number(side) => format!("{side} PX"),
        // A path and an area are shown as they are written.
        Value::String(name) if id == "profile" => name.to_uppercase(),
        Value::String(text) => text.clone(),
        _ => "AUTO".into(),
    }
}
