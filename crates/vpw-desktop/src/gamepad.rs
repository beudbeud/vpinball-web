//! Gamepads, reported with the button numbers browsers use, so that bindings
//! mean the same thing in both players.

use gilrs::{Button, EventType, Gilrs};

pub enum PadEvent {
    Button { index: usize, pressed: bool },
    Disconnected,
}

pub struct Gamepads(Option<Gilrs>);

impl Gamepads {
    pub fn open() -> Self {
        Self(
            Gilrs::new()
                .inspect_err(|error| log::warn!("no gamepad support: {error}"))
                .ok(),
        )
    }

    pub fn next_event(&mut self) -> Option<PadEvent> {
        let gilrs = self.0.as_mut()?;
        while let Some(event) = gilrs.next_event() {
            let (button, pressed) = match event.event {
                EventType::ButtonPressed(button, _) => (button, true),
                EventType::ButtonReleased(button, _) => (button, false),
                EventType::Disconnected => return Some(PadEvent::Disconnected),
                _ => continue,
            };
            if let Some(index) = standard_index(button) {
                return Some(PadEvent::Button { index, pressed });
            }
        }
        None
    }
}

/// The position in the W3C standard gamepad mapping.
fn standard_index(button: Button) -> Option<usize> {
    const ORDER: [Button; 17] = [
        Button::South,
        Button::East,
        Button::West,
        Button::North,
        Button::LeftTrigger,
        Button::RightTrigger,
        Button::LeftTrigger2,
        Button::RightTrigger2,
        Button::Select,
        Button::Start,
        Button::LeftThumb,
        Button::RightThumb,
        Button::DPadUp,
        Button::DPadDown,
        Button::DPadLeft,
        Button::DPadRight,
        Button::Mode,
    ];
    ORDER.iter().position(|known| *known == button)
}
