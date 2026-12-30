//! Turning a requested placement into window attributes.

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, WindowAttributes};

use crate::options::Placement;

/// The screens from left to right, so that their numbers match the desk
/// rather than the order the driver found them in.
pub fn screens(event_loop: &ActiveEventLoop) -> Vec<MonitorHandle> {
    let mut screens: Vec<_> = event_loop.available_monitors().collect();
    screens.sort_by_key(|screen| (screen.position().x, screen.position().y));
    screens
}

pub fn screen(event_loop: &ActiveEventLoop, index: usize) -> Option<MonitorHandle> {
    let found = screens(event_loop).into_iter().nth(index);
    if found.is_none() {
        log::warn!("there is no screen {index}; see --list-screens");
    }
    found
}

pub fn describe_screens(event_loop: &ActiveEventLoop) -> String {
    screens(event_loop)
        .iter()
        .enumerate()
        .map(|(index, screen)| {
            let (size, at) = (screen.size(), screen.position());
            let name = screen.name().unwrap_or_default();
            format!(
                "{index}: {}x{}+{}+{} {name}\n",
                size.width, size.height, at.x, at.y
            )
        })
        .collect()
}

pub fn place(
    attributes: WindowAttributes,
    placement: Placement,
    event_loop: &ActiveEventLoop,
) -> WindowAttributes {
    match placement {
        Placement::Floating => attributes,
        Placement::Screen(index) => match screen(event_loop, index) {
            Some(screen) => attributes
                .with_position(screen.position())
                .with_fullscreen(Some(Fullscreen::Borderless(Some(screen)))),
            None => attributes,
        },
        Placement::Area {
            width,
            height,
            x,
            y,
        } => attributes
            .with_decorations(false)
            .with_inner_size(PhysicalSize::new(width, height))
            .with_position(PhysicalPosition::new(x, y)),
    }
}
