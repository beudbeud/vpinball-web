//! Playing straight on a screen, without a window system.
//!
//! Recalbox and other consoles run no desktop: whoever holds the DRM device
//! has the screen. Vulkan does the page flipping; this chooses the screen and
//! drives the player, the way [`crate::app`] does from window events.

use std::fs::{File, OpenOptions};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use drm::control::{Device as _, Mode, ModeTypeFlags, connector};
use vpw_math::Vec2;
use vpw_render::TableRenderer;

use crate::display_device;
use crate::files::Folders;
use crate::gamepad::{Gamepads, PadEvent};
use crate::keyboard::Keyboards;
use crate::options::Options;
use crate::player::{Player, Request};
use crate::session;
use crate::settings::Settings;

const IDLE_INTERVAL: Duration = Duration::from_millis(15);
/// How long to wait after a frame that nothing paced.
const UNPACED_INTERVAL: Duration = Duration::from_millis(4);

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Card {}
impl drm::control::Device for Card {}

struct Screen {
    card: Card,
    name: String,
    connector: connector::Handle,
    connected: bool,
    mode: Mode,
}

impl Screen {
    fn size(&self) -> (u32, u32) {
        let (width, height) = self.mode.size();
        (width.into(), height.into())
    }

    /// In thousandths of a hertz, worked out the way Vulkan's drivers do.
    fn refresh_millihertz(&self) -> u32 {
        let pixels = f64::from(self.mode.hsync().2) * f64::from(self.mode.vsync().2);
        (f64::from(self.mode.clock()) * 1_000_000.0 / pixels).round() as u32
    }
}

/// Whether there is no desktop to open a window on.
pub fn is_needed() -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]
        .iter()
        .all(|name| std::env::var_os(name).is_none_or(|value| value.is_empty()))
}

/// Every screen that can show something, the connected ones first. A monitor
/// in standby may report itself gone and keep the mode it had.
fn screens() -> Vec<Screen> {
    let mut screens = Vec::new();
    for index in 0..8 {
        let path = format!("/dev/dri/card{index}");
        let Ok(resources) = open_card(&path).and_then(|card| card.resource_handles()) else {
            continue;
        };
        for &handle in resources.connectors() {
            let Ok(card) = open_card(&path) else {
                continue;
            };
            let Ok(info) = card.get_connector(handle, false) else {
                continue;
            };
            let Some(&mode) = info
                .modes()
                .iter()
                .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
                .or_else(|| info.modes().first())
            else {
                continue;
            };
            screens.push(Screen {
                card,
                name: format!("{:?}-{}", info.interface(), info.interface_id()),
                connector: handle,
                connected: info.state() == connector::State::Connected,
                mode,
            });
        }
    }
    screens.sort_by_key(|screen| !screen.connected);
    screens
}

fn open_card(path: &str) -> std::io::Result<Card> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map(Card)
}

pub fn describe_screens() -> String {
    screens()
        .iter()
        .enumerate()
        .map(|(index, screen)| {
            let (width, height) = screen.size();
            let state = if screen.connected { "" } else { " (standby)" };
            let hertz = f64::from(screen.refresh_millihertz()) / 1000.0;
            format!(
                "{index}: {width}x{height} {hertz:.2} Hz {}{state}\n",
                screen.name
            )
        })
        .collect()
}

pub fn play(options: &Options, settings: Settings, folders: Folders) -> Result<(), String> {
    let index = options.screen.unwrap_or(0);
    let screen = screens()
        .into_iter()
        .nth(index)
        .ok_or_else(|| format!("there is no screen {index}; see --list-screens"))?;
    let (width, height) = screen.size();
    log::info!("screen: {} at {width}x{height}", screen.name);
    if options.dmd.is_some() || options.backglass.is_some() {
        log::warn!("the DMD and backglass windows need a desktop, and are left out");
    }
    let rotation = options.rotation.unwrap_or_default();
    let size = rotation.picture_size(screen.size());
    let target = wgpu::SurfaceTargetUnsafe::Drm {
        fd: screen.card.0.as_raw_fd(),
        // Vulkan's index among the planes of a display, not a DRM plane.
        plane: 0,
        connector_id: screen.connector.into(),
        width,
        height,
        refresh_rate: screen.refresh_millihertz(),
    };
    let device = screen
        .card
        .0
        .metadata()
        .map_err(|error| error.to_string())?;
    let instance = display_device::instance_for(device.rdev())?;
    // SAFETY: the connector and its mode were just read from this device, and
    // `screen` keeps it open for longer than the player.
    let surface = unsafe { instance.create_surface_unsafe(target) }
        .map_err(|error| format!("could not draw on {}: {error}", screen.name))?;
    let (mut player, loading) =
        session::prepare(options, settings, folders, width.max(height), |device| {
            pollster::block_on(TableRenderer::on_surface(
                instance, surface, size.0, size.1, device,
            ))
        })?;
    player.show_loading(
        rotation.picture_extent(Vec2::new(width as f32, height as f32)),
        true,
    );

    let mut loading = Some(loading);
    let mut keyboards = Keyboards::open();
    let mut gamepads = Gamepads::open();
    while !quits(&mut player, &mut keyboards, &mut gamepads) {
        match loading.as_ref().map(|table| table.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => {}
            Some(Ok(table)) => {
                loading = None;
                player.start(table?)?;
            }
            Some(Err(TryRecvError::Disconnected)) => {
                return Err("reading the table failed".into());
            }
        }
        if !player.needs_frame() {
            std::thread::sleep(IDLE_INTERVAL);
        } else if !player.frame() {
            std::thread::sleep(UNPACED_INTERVAL);
        }
    }
    player.save_state();
    // The surface goes before the device it was made on.
    drop(player);
    drop(screen);
    Ok(())
}

/// Hands the controls to the player. Whether it wants to stop.
fn quits(player: &mut Player, keyboards: &mut Keyboards, gamepads: &mut Gamepads) -> bool {
    let mut quit = false;
    let events = keyboards.events();
    let shift = keyboards.shift();
    for event in events {
        quit |= player.key(event.code, event.pressed, shift) == Some(Request::Quit);
    }
    while let Some(event) = gamepads.next_event() {
        match event {
            PadEvent::Button { index, pressed } => {
                quit |= player.pad_button(index, pressed) == Some(Request::Quit);
            }
            PadEvent::Disconnected => player.release_controls(),
        }
    }
    quit
}
