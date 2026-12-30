//! Plays a Visual Pinball table in a native window, without a browser.

mod app;
mod audio;
mod backglass;
mod directb2s;
#[cfg(target_os = "linux")]
mod display_device;
mod display_window;
mod files;
mod gamepad;
#[cfg(target_os = "linux")]
mod keyboard;
#[cfg(target_os = "linux")]
mod kms;
mod light;
mod lit_backglass;
mod loading;
mod memory;
mod options;
mod performance;
mod picture_window;
mod placement;
mod player;
mod pup;
mod rotation;
mod session;
mod settings;
mod video;

use std::process::ExitCode;

use options::Command;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::WindowId;

fn main() -> ExitCode {
    // `RUST_LOG=vpw=debug` says more. The graphics stack is noisy at `info`.
    let filter = env_logger::Env::default().default_filter_or("warn,vpinball=info");
    env_logger::Builder::from_env(filter)
        .format_timestamp(None)
        .init();

    let result = match options::parse(std::env::args_os().skip(1)) {
        Ok(Command::Help) => {
            println!("{}", options::USAGE);
            Ok(())
        }
        Ok(Command::ListScreens) => list_screens(),
        Ok(Command::Play(options)) => play(options),
        Err(mistake) => {
            eprintln!("vpinball: {mistake}\n\n{}", options::USAGE);
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("vpinball: {reason}");
            ExitCode::FAILURE
        }
    }
}

fn play(mut options: options::Options) -> Result<(), String> {
    // Checked here so that a mistyped name does not flash a window first.
    if let Err(error) = std::fs::File::open(&options.table) {
        return Err(format!("{}: {error}", options.table.display()));
    }
    let folders = files::Folders::locate();
    let settings = settings::Settings::load(
        folders.settings(),
        settings::beside_table(&options.table),
        options.profile,
    );
    for mistake in options.complete(&settings.values["launch"]) {
        log::warn!("settings: {mistake}");
    }
    if let Some(rom) = options.rom.as_ref().filter(|rom| !rom.exists()) {
        return Err(format!("{}: no such ROM file or folder", rom.display()));
    }
    #[cfg(target_os = "linux")]
    if kms::is_needed() {
        return kms::play(&options, settings, folders);
    }
    let mut app = app::App::new(options, settings, folders);
    run(&mut app)?;
    app.failure.map_or(Ok(()), Err)
}

fn run(app: &mut impl ApplicationHandler) -> Result<(), String> {
    EventLoop::new()
        .and_then(|event_loop| event_loop.run_app(app))
        .map_err(|error| format!("could not reach the desktop: {error}"))
}

/// Screens can only be enumerated from inside a running event loop.
fn list_screens() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if kms::is_needed() {
        print!("{}", kms::describe_screens());
        return Ok(());
    }
    struct Listing;
    impl ApplicationHandler for Listing {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            print!("{}", placement::describe_screens(event_loop));
            event_loop.exit();
        }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }
    run(&mut Listing)
}
