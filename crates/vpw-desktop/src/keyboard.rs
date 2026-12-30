//! Keyboards read from the kernel, for a screen without a window system.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

const EVENT_KEY: u16 = 1;
/// `struct input_event`: a `timeval`, then type, code and value.
const EVENT_BYTES: usize = TIME_BYTES + 8;
const TIME_BYTES: usize = 2 * std::mem::size_of::<libc::time_t>();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    /// The W3C name of the physical key.
    pub code: &'static str,
    pub pressed: bool,
}

pub struct Keyboards {
    devices: Vec<File>,
    shifts: [bool; 2],
}

impl Keyboards {
    pub fn open() -> Self {
        let listing = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
        let devices = keyboard_nodes(&listing)
            .into_iter()
            .filter_map(|node| {
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&node)
                    .inspect_err(|error| log::warn!("{node}: {error}"))
                    .ok()
            })
            .collect();
        Self {
            devices,
            shifts: [false; 2],
        }
    }

    pub fn shift(&self) -> bool {
        self.shifts.contains(&true)
    }

    /// Everything typed since the last call.
    pub fn events(&mut self) -> Vec<KeyEvent> {
        let mut events = Vec::new();
        let mut bytes = [0; EVENT_BYTES * 32];
        for device in &mut self.devices {
            while let Ok(read @ 1..) = device.read(&mut bytes) {
                events.extend(
                    bytes[..read]
                        .as_chunks::<EVENT_BYTES>()
                        .0
                        .iter()
                        .filter_map(|event| decode(event)),
                );
            }
        }
        for event in &events {
            match event.code {
                "ShiftLeft" => self.shifts[0] = event.pressed,
                "ShiftRight" => self.shifts[1] = event.pressed,
                _ => {}
            }
        }
        events
    }
}

/// The devices the kernel itself treats as keyboards, which leaves gamepads out.
fn keyboard_nodes(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| line.strip_prefix("H: Handlers="))
        .filter(|handlers| handlers.split_whitespace().any(|name| name == "kbd"))
        .filter_map(|handlers| {
            handlers
                .split_whitespace()
                .find(|name| name.starts_with("event"))
        })
        .map(|name| format!("/dev/input/{name}"))
        .collect()
}

fn decode(event: &[u8]) -> Option<KeyEvent> {
    let event = event.get(TIME_BYTES..)?;
    let kind = u16::from_ne_bytes(event[0..2].try_into().ok()?);
    let key = u16::from_ne_bytes(event[2..4].try_into().ok()?);
    let value = i32::from_ne_bytes(event[4..8].try_into().ok()?);
    // A value of two is the keyboard repeating itself.
    if kind != EVENT_KEY || !(0..=1).contains(&value) {
        return None;
    }
    Some(KeyEvent {
        code: code_name(key)?,
        pressed: value == 1,
    })
}

/// From the numbers of `linux/input-event-codes.h`.
fn code_name(key: u16) -> Option<&'static str> {
    const FIRST: [&str; 89] = [
        "",
        "Escape",
        "Digit1",
        "Digit2",
        "Digit3",
        "Digit4",
        "Digit5",
        "Digit6",
        "Digit7",
        "Digit8",
        "Digit9",
        "Digit0",
        "Minus",
        "Equal",
        "Backspace",
        "Tab",
        "KeyQ",
        "KeyW",
        "KeyE",
        "KeyR",
        "KeyT",
        "KeyY",
        "KeyU",
        "KeyI",
        "KeyO",
        "KeyP",
        "BracketLeft",
        "BracketRight",
        "Enter",
        "ControlLeft",
        "KeyA",
        "KeyS",
        "KeyD",
        "KeyF",
        "KeyG",
        "KeyH",
        "KeyJ",
        "KeyK",
        "KeyL",
        "Semicolon",
        "Quote",
        "Backquote",
        "ShiftLeft",
        "Backslash",
        "KeyZ",
        "KeyX",
        "KeyC",
        "KeyV",
        "KeyB",
        "KeyN",
        "KeyM",
        "Comma",
        "Period",
        "Slash",
        "ShiftRight",
        "NumpadMultiply",
        "AltLeft",
        "Space",
        "CapsLock",
        "F1",
        "F2",
        "F3",
        "F4",
        "F5",
        "F6",
        "F7",
        "F8",
        "F9",
        "F10",
        "NumLock",
        "ScrollLock",
        "Numpad7",
        "Numpad8",
        "Numpad9",
        "NumpadSubtract",
        "Numpad4",
        "Numpad5",
        "Numpad6",
        "NumpadAdd",
        "Numpad1",
        "Numpad2",
        "Numpad3",
        "Numpad0",
        "NumpadDecimal",
        "",
        "",
        "IntlBackslash",
        "F11",
        "F12",
    ];
    let name = match key {
        96 => "NumpadEnter",
        97 => "ControlRight",
        98 => "NumpadDivide",
        100 => "AltRight",
        102 => "Home",
        103 => "ArrowUp",
        104 => "PageUp",
        105 => "ArrowLeft",
        106 => "ArrowRight",
        107 => "End",
        108 => "ArrowDown",
        109 => "PageDown",
        110 => "Insert",
        111 => "Delete",
        _ => FIRST.get(usize::from(key))?,
    };
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gamepad_is_not_a_keyboard() {
        let listing = "N: Name=\"Pad\"\nH: Handlers=event5 js0 \n\n\
                       N: Name=\"Keys\"\nH: Handlers=sysrq kbd event6 rfkill \n";
        assert_eq!(keyboard_nodes(listing), ["/dev/input/event6"]);
    }

    #[test]
    fn keys_are_named_after_their_place() {
        let event = |kind: u16, key: u16, value: i32| {
            let mut bytes = vec![0; TIME_BYTES];
            bytes.extend(kind.to_ne_bytes());
            bytes.extend(key.to_ne_bytes());
            bytes.extend(value.to_ne_bytes());
            decode(&bytes).map(|event| (event.code, event.pressed))
        };
        assert_eq!(event(1, 42, 1), Some(("ShiftLeft", true)));
        assert_eq!(event(1, 54, 0), Some(("ShiftRight", false)));
        assert_eq!(event(1, 57, 1), Some(("Space", true)));
        assert_eq!(event(1, 86, 1), Some(("IntlBackslash", true)));
        assert_eq!(event(1, 88, 1), Some(("F12", true)));
        assert_eq!(event(1, 57, 2), None, "a repeat");
        assert_eq!(event(0, 0, 0), None, "the end of a report");
    }
}
