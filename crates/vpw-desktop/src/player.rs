//! The game loop and the interface around it, for one window.
//!
//! The desktop counterpart of the browser's `vpw-player`: the same game,
//! renderer and interface, with files, sound and input from the system.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use serde_json::{Value, json};
use vpw_game::{Game, Resources};
use vpw_math::Vec2;
use vpw_physics::FixedStep;
use vpw_presentation::bake::TracedLight;
use vpw_presentation::{QualityGovernor, ScorePanel, draw_display, sync};
use vpw_render::TableRenderer;
use vpw_render::camera::View;
use vpw_table::RomRequirement;
use vpw_ui::graphics::Graphics;
use vpw_ui::interface::{Runtime, Screen};

use crate::audio::AudioOutput;
use crate::files::{EmbeddedScripts, Firmware, Folders, RomFiles, write_whole};
use crate::light;
use crate::lit_backglass::LitBackglass;
use crate::loading::ReadTable;
use crate::settings::{Control, Settings};
use crate::video::{PixelOrder, Video};

/// The room the machine stands in when the player does not want the table's.
static BAR_ENVIRONMENT: &[u8] = include_bytes!("../../../web/public/env/bar.hdr");

const SCORE_INTERVAL_MS: f64 = 100.0;
const STATS_INTERVAL_MS: f64 = 250.0;
/// The guide button in the standard gamepad mapping.
const GUIDE_BUTTON: usize = 16;
const START_BUTTON: usize = 9;
const SCORE_SIZE: (u32, u32) = (512, 128);

/// What the interface asks of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    ToggleFullscreen,
    Quit,
}

/// Averages over the last second, for the monitor and the governor.
#[derive(Default)]
struct Pace {
    started_ms: f64,
    frames: u32,
    ticks: u32,
    cost: FrameCost,
    last: PaceSummary,
}

/// What the processor spent on a frame, in milliseconds.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct FrameCost {
    /// Physics, script and ROM.
    step: f64,
    /// Copying the game's state to the renderer.
    sync: f64,
    /// Drawing, which includes waiting for the display.
    render: f64,
    /// The part of `render` spent waiting for a free image to draw into.
    wait: f64,
}

impl FrameCost {
    fn combine(self, other: Self, with: impl Fn(f64, f64) -> f64) -> Self {
        Self {
            step: with(self.step, other.step),
            sync: with(self.sync, other.sync),
            render: with(self.render, other.render),
            wait: with(self.wait, other.wait),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct PaceSummary {
    fps: f64,
    ticks_per_second: f64,
    cost: FrameCost,
}

impl Pace {
    /// Adds a frame, and says whether that completed a second.
    fn add(&mut self, now_ms: f64, ticks: u32, cost: FrameCost) -> bool {
        if self.frames == 0 {
            self.started_ms = now_ms;
        }
        self.frames += 1;
        self.ticks += ticks;
        self.cost = self.cost.combine(cost, |total, frame| total + frame);
        let elapsed = (now_ms - self.started_ms) / 1000.0;
        if elapsed < 1.0 {
            return false;
        }
        // The first frame opens the window, so its cost is counted and the
        // interval before it is not.
        let frames = f64::from(self.frames);
        self.last = PaceSummary {
            fps: (frames - 1.0) / elapsed,
            ticks_per_second: f64::from(self.ticks) / elapsed,
            cost: self.cost.combine(self.cost, |total, _| total / frames),
        };
        self.interrupt();
        true
    }

    /// Discards the partial second, so a pause cannot count as slowness.
    fn interrupt(&mut self) {
        let last = self.last;
        *self = Self {
            last,
            ..Self::default()
        };
    }
}

pub struct Player {
    renderer: TableRenderer,
    interface: Runtime,
    settings: Settings,
    folders: Folders,
    table_path: PathBuf,
    roms: RomFiles,
    game: Option<Game>,
    needs_rom: bool,
    guide_held: bool,
    audio: Option<AudioOutput>,
    clock: FixedStep,
    governor: QualityGovernor,
    pace: Pace,
    display_segments: Vec<u16>,
    head_backglass: Option<LitBackglass>,
    backglass_video: Option<PathBuf>,
    /// While the backglass is in this window.
    head_video: Option<Video>,
    score_overlay: ScorePanel,
    /// Zero asks for a redraw even when the score has not changed.
    next_score_ms: f64,
    next_stats_ms: f64,
    light: Option<Receiver<Option<TracedLight>>>,
    /// The table brings its own traced light, which is better than ours.
    prebaked_light: bool,
    epoch: Instant,
    last_ms: f64,
}

impl Player {
    pub fn new(
        renderer: TableRenderer,
        settings: Settings,
        folders: Folders,
        table_path: PathBuf,
        roms: RomFiles,
    ) -> Self {
        Self {
            renderer,
            interface: Runtime::default(),
            settings,
            folders,
            table_path,
            roms,
            game: None,
            needs_rom: false,
            guide_held: false,
            audio: AudioOutput::open()
                .inspect_err(|error| log::warn!("playing without sound: {error}"))
                .ok(),
            clock: FixedStep::default(),
            governor: QualityGovernor::default(),
            pace: Pace::default(),
            display_segments: Vec::new(),
            head_backglass: None,
            backglass_video: None,
            head_video: None,
            score_overlay: ScorePanel::default(),
            next_score_ms: 0.0,
            next_stats_ms: 0.0,
            light: None,
            prebaked_light: false,
            epoch: Instant::now(),
            last_ms: 0.0,
        }
    }

    fn now_ms(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64() * 1000.0
    }

    pub fn is_playing(&self) -> bool {
        self.game.is_some() && self.interface.state.screen == Screen::Game
    }

    pub fn game(&self) -> Option<&Game> {
        self.game.as_ref()
    }

    /// Opens the interface on its loading screen. `size` is in logical pixels.
    pub fn show_loading(&mut self, size: Vec2, fullscreen: bool) {
        self.dispatch(
            "init",
            json!({
                "settings": self.settings.values, "touch": false,
                "fullscreen": fullscreen, "width": size.x, "height": size.y,
            }),
        );
        self.interface.state.model.settings_for_table = Some(self.settings.for_table_alone());
        self.interface.state.model.occlusion_unavailable =
            !self.renderer.supports_ambient_occlusion();
        let title = self.table_path.file_stem().unwrap_or_default();
        self.dispatch("debug", json!(title.to_string_lossy()));
    }

    /// Starts the table's script and machine, and hands the scene to the GPU.
    pub fn start(&mut self, table: ReadTable) -> Result<(), String> {
        let ReadTable {
            vpx,
            mut scene,
            embedded_rom,
            rom,
            window_backglass: _,
            window_display: _,
            head_backglass,
            backglass_display,
            backglass_video,
            pictures,
        } = table;
        let started = Instant::now();
        let firmware = Firmware {
            embedded: embedded_rom,
            files: self.roms.clone(),
        };
        let resources = Resources::new(Rc::new(EmbeddedScripts))
            .with_roms(Rc::new(firmware))
            .with_sound_thread();
        let mut game = Game::load(&vpx, &mut scene, resources)
            .map_err(|error| format!("the table's script failed: {error}"))?;
        // Before `Init`, which is where a table goes looking for them.
        if let Ok(stored) = std::fs::read(self.folders.table_values(&self.table_path)) {
            match serde_json::from_slice::<Vec<String>>(&stored) {
                Ok(values) => game.restore_table_values(&values),
                Err(error) => log::warn!("ignoring the table's saved values: {error}"),
            }
        }
        if let Err(error) = game.start() {
            log::error!("the table's Init failed: {error}");
        }
        game.apply_material_changes(&mut scene);
        game.apply_visibility_changes(&mut scene);
        game.serve_first_ball(vpw_table::rom::script_serves_balls(
            &vpx.gamedata.code.string,
        ));
        self.needs_rom = rom != RomRequirement::NotNeeded;
        if self.needs_rom && !game.machine().is_running() {
            self.explain_missing_rom(&rom);
        }

        self.prebaked_light = vpw_render::bake::prebaked(&scene);
        log::info!("script started after {:.1?}", started.elapsed());
        self.interface.state.model.backglass_display = backglass_display;
        self.head_backglass = head_backglass;
        self.backglass_video = backglass_video;
        self.interface.state.model.backglass_aspect =
            self.renderer
                .load_prepared_game(scene, game.parts(), &pictures);
        log::info!("table uploaded after {:.1?}", started.elapsed());
        sync(&mut game, &mut self.renderer, 0.0);
        self.game = Some(game);
        self.apply_all_settings();
        self.dispatch("game", Value::Null);
        Ok(())
    }

    fn explain_missing_rom(&self, rom: &RomRequirement) {
        let archive = rom.zip_file_name().unwrap_or("its ROM".into());
        log::warn!("the machine is not running: this table needs {archive}, looked for in:");
        for folder in &self.roms.folders {
            log::warn!("  {}", folder.display());
        }
    }

    /// Saves what the machine and the table's script want kept.
    pub fn save_state(&self) {
        let Some(game) = &self.game else {
            return;
        };
        let machine = game.machine();
        if machine.is_running()
            && let Some(set) = machine.game_name()
            && let Err(error) = self.folders.save_machine_state(&set, &machine.cmos())
        {
            log::error!("could not save the machine's memory: {error}");
        }
        let values = game.table_values();
        if !values.is_empty() {
            let path = self.folders.table_values(&self.table_path);
            if let Err(error) = write_whole(&path, json!(values).to_string().as_bytes()) {
                log::error!("could not save the table's values: {error}");
            }
        }
    }

    // -- the interface --------------------------------------------------------

    /// Hands an event to the interface and carries out what it asks for.
    pub fn dispatch(&mut self, kind: &str, data: Value) -> Option<Request> {
        let was_playing = self.is_playing();
        let response = match self.interface.dispatch(kind, data) {
            Ok(response) => response,
            Err(error) => {
                log::error!("interface event '{kind}': {error}");
                return None;
            }
        };
        if was_playing != self.is_playing() {
            self.play_state_changed();
        }
        let page: Value = serde_json::from_str(&response).unwrap_or_default();
        if page["bakeIndirect"] == true {
            self.request_light();
        }
        if let Some(measure) = page["measureGpu"].as_bool() {
            // The log reports GPU time even while the on-screen monitor is off.
            self.renderer
                .set_performance_monitor(measure || log::log_enabled!(log::Level::Debug));
        }
        match page["effect"][0].as_str()? {
            "settings" => {
                self.change_settings(page["effect"][1].clone());
                None
            }
            "scope" => {
                self.switch_settings_scope();
                None
            }
            "fullscreen" => Some(Request::ToggleFullscreen),
            "quit" => Some(Request::Quit),
            other => {
                log::debug!("nothing to do for '{other}' on the desktop");
                None
            }
        }
    }

    fn play_state_changed(&mut self) {
        self.next_score_ms = 0.0;
        self.pace.interrupt();
        // The time spent in the menu belongs to nobody.
        self.last_ms = self.now_ms();
        if !self.is_playing() {
            self.release_controls();
            self.save_state();
        }
    }

    fn change_settings(&mut self, values: Value) {
        let previous = self.settings.values.clone();
        self.settings.store(values);
        self.apply_changes(&previous);
    }

    /// Keeps the settings for this table alone, or for every table again.
    fn switch_settings_scope(&mut self) {
        let previous = self.settings.values.clone();
        if let Err(error) = self.settings.switch_scope() {
            log::error!("the table's own settings file could not be changed: {error}");
            self.interface.state.model.notice = "Settings file not writable".into();
            return;
        }
        self.interface.state.model.settings_for_table = Some(self.settings.for_table_alone());
        self.apply_changes(&previous);
        self.dispatch("settings", self.settings.values.clone());
    }

    fn apply_changes(&mut self, previous: &Value) {
        let values = &self.settings.values;
        if previous["camera"] != values["camera"] {
            self.apply_view();
        }
        if previous["graphics"] != self.settings.values["graphics"]
            || previous["adaptive"] != self.settings.values["adaptive"]
            || previous["flat"] != self.settings.values["flat"]
        {
            self.apply_graphics();
        }
        if previous["environment"] != self.settings.values["environment"] {
            self.apply_environment();
        }
        self.apply_volume();
    }

    fn apply_all_settings(&mut self) {
        self.apply_view();
        self.apply_graphics();
        self.apply_volume();
        self.apply_environment();
    }

    fn apply_environment(&mut self) {
        let bar = self.settings.values["environment"] == "bar";
        self.renderer
            .set_environment(bar.then_some(BAR_ENVIRONMENT));
    }

    fn apply_view(&mut self) {
        self.renderer
            .set_view(match self.settings.values["camera"].as_str() {
                Some("front") => View::Front,
                Some("overhead") => View::Overhead,
                Some("cabinet") => View::Cabinet,
                _ => View::Perspective,
            });
        self.interface.rebuild = true;
    }

    fn apply_graphics(&mut self) {
        let graphics = Graphics::read(&self.settings.values);
        self.renderer.set_flat(self.settings.values["flat"] == true);
        self.renderer.set_graphics(graphics);
        self.governor.adaptive = graphics.adaptive;
        self.governor.restart(&mut self.renderer);
        self.interface.rebuild = true;
    }

    fn apply_volume(&mut self) {
        if let Some(game) = &mut self.game {
            game.set_volume(self.settings.number("volume"));
            game.set_machine_volume(self.settings.number("volumeMachine"));
            game.set_table_volume(self.settings.number("volumeTable"));
        }
    }

    // -- input ----------------------------------------------------------------

    /// A key, by its W3C code: the physical position, whatever the layout.
    pub fn key(&mut self, code: &str, pressed: bool, shift: bool) -> Option<Request> {
        if !self.is_playing() {
            return pressed.then(|| self.menu_key(code, shift)).flatten();
        }
        let control = self.settings.control_for_key(code);
        if pressed && control.is_none() {
            match code {
                "Escape" | "KeyP" => return self.dispatch("togglePause", Value::Null),
                "KeyF" | "F11" => return self.dispatch("toggleFullscreen", Value::Null),
                "KeyC" => return self.dispatch("camera", Value::Null),
                _ => {}
            }
        }
        match control {
            Some(control) => self.control(control, pressed),
            // A table's script may listen for keys nothing is bound to.
            None => {
                if let Some(game) = &mut self.game {
                    game.key(code, pressed);
                }
            }
        }
        None
    }

    /// Gives an input to the control that is waiting for one in the settings,
    /// and says whether there was.
    fn bind(&mut self, source: &str, input: Value) -> bool {
        let waiting = |player: &Self| {
            let page = player.interface.page.as_ref();
            page.is_some_and(|page| page.capture)
        };
        if !waiting(self) {
            return false;
        }
        self.dispatch("bind", json!([source, input]));
        !waiting(self)
    }

    fn menu_key(&mut self, code: &str, shift: bool) -> Option<Request> {
        if code != "Escape" && self.bind("keys", json!(code)) {
            return None;
        }
        let (kind, data) = match code {
            "Escape" => ("back", Value::Null),
            "KeyP" => ("togglePause", Value::Null),
            "KeyF" | "F11" => ("toggleFullscreen", Value::Null),
            "ArrowUp" => ("previous", Value::Null),
            "Tab" if shift => ("previous", Value::Null),
            "ArrowDown" | "Tab" => ("next", Value::Null),
            "ArrowLeft" => return self.nudge_slider(-0.05),
            "ArrowRight" => return self.nudge_slider(0.05),
            "Enter" | "NumpadEnter" | "Space" => ("submit", Value::Null),
            _ => return None,
        };
        self.dispatch(kind, data)
    }

    pub fn pad_button(&mut self, index: usize, pressed: bool) -> Option<Request> {
        if quits_with(&mut self.guide_held, index, pressed) {
            return Some(Request::Quit);
        }
        if self.is_playing() {
            return match self.settings.control_for_button(index) {
                Some(control) => {
                    self.control(control, pressed);
                    None
                }
                // The way to the menu, and out, for a cabinet with no keyboard.
                None if index == GUIDE_BUTTON && pressed => {
                    self.dispatch("togglePause", Value::Null)
                }
                None => None,
            };
        }
        if !pressed || self.bind("pad", json!(index)) {
            return None;
        }
        match index {
            0 => self.dispatch("submit", Value::Null),
            1 | GUIDE_BUTTON => self.dispatch("back", Value::Null),
            12 => self.dispatch("previous", Value::Null),
            13 => self.dispatch("next", Value::Null),
            14 => self.nudge_slider(-0.05),
            15 => self.nudge_slider(0.05),
            _ => None,
        }
    }

    fn control(&mut self, control: Control, pressed: bool) {
        let Some(game) = &mut self.game else {
            return;
        };
        match control {
            Control::Cabinet(code) => {
                game.key(code, pressed);
            }
            Control::NewBall if pressed => game.request_new_ball(),
            Control::NewBall => {}
        }
    }

    /// Lets go of everything, for when the releases will go somewhere else.
    pub fn release_controls(&mut self) {
        if let Some(game) = &mut self.game {
            game.controls.release_all(&mut game.engine.borrow_mut());
        }
    }

    /// A press or a drag of the mouse, in logical pixels.
    pub fn point(&mut self, at: Vec2, dragging: bool) -> Option<Request> {
        let node = self.interface.page.as_ref()?.hit(at)?;
        let (id, role, bounds) = (node.id.clone(), node.role, node.bounds());
        match role {
            "button" if !dragging => self.dispatch("activate", json!([id])),
            "range" => {
                // The meter sits 18 pixels inside the row it belongs to.
                let track = (bounds.size.x - 36.0).max(1.0);
                let fraction = ((at.x - bounds.origin.x - 18.0) / track).clamp(0.0, 1.0);
                let (_, max) = slider_range(node.value.as_deref())?;
                self.dispatch("activate", json!([id, f64::from(fraction) * max]))
            }
            _ => None,
        }
    }

    pub fn hover(&mut self, at: Vec2) {
        if self.is_playing() {
            return;
        }
        let Some(page) = &self.interface.page else {
            return;
        };
        if let Some(node) = page.hit(at)
            && node.id != page.focus
        {
            let id = node.id.clone();
            self.dispatch("focus", json!(id));
        }
    }

    fn nudge_slider(&mut self, amount: f64) -> Option<Request> {
        let page = self.interface.page.as_ref()?;
        let node = page
            .nodes
            .iter()
            .find(|node| node.role == "range" && node.id == page.focus)?;
        let (value, max) = slider_range(node.value.as_deref())?;
        let id = node.id.clone();
        self.dispatch("activate", json!([id, (value + amount).clamp(0.0, max)]))
    }

    // -- frames ---------------------------------------------------------------

    /// `size` is in physical pixels and `logical` in the interface's.
    pub fn resize(&mut self, size: (u32, u32), logical: Vec2) {
        self.renderer.resize(size.0, size.1);
        self.dispatch("resize", json!({"width": logical.x, "height": logical.y}));
    }

    /// Whether a frame would show anything new.
    pub fn needs_frame(&self) -> bool {
        self.is_playing() || self.interface.needs_frame(self.now_ms())
    }

    /// Forgets the time that passed while nobody could see the table.
    pub fn hold_clock(&mut self) {
        self.last_ms = self.now_ms();
        self.pace.interrupt();
        self.interface.state.model.frame_history.interrupt();
    }

    /// Draws a frame, and says whether it reached the screen.
    pub fn frame(&mut self) -> bool {
        if self.is_playing() {
            self.play_frame()
        } else {
            self.menu_frame()
        }
    }

    fn menu_frame(&mut self) -> bool {
        let now_ms = self.now_ms();
        self.last_ms = now_ms;
        let paused = self.interface.state.screen == Screen::Pause;
        let rebuild = self.interface.rebuild;
        let Some(frame) = self.interface.frame_at(now_ms) else {
            return false;
        };
        let presented = if paused {
            self.renderer.present_ui(frame, rebuild)
        } else {
            self.renderer.present_screen(frame)
        };
        let presented = presented
            .inspect_err(|error| log::warn!("the interface was not drawn: {error}"))
            .unwrap_or(false);
        self.interface.dirty = !presented;
        self.interface.rebuild = rebuild && !presented;
        presented
    }

    fn play_frame(&mut self) -> bool {
        self.install_light();
        let now_ms = self.now_ms();
        let elapsed =
            ((now_ms - self.last_ms) / 1000.0).clamp(0.0, self.clock.max_catch_up_seconds());
        self.last_ms = now_ms;
        let ticks = self.clock.advance(elapsed);
        self.advance_game(ticks);
        let stepped_ms = self.now_ms();
        self.show_game(ticks);
        let synced_ms = self.now_ms();

        self.refresh_score_overlay(now_ms);
        self.refresh_stats(now_ms);
        let overlay = self.interface.page.as_ref().map(|page| &page.frame);
        if self.renderer.photograph(overlay) {
            // The loading screen stays up, and the game waits with it.
            self.hold_clock();
            return false;
        }
        let presented = self
            .renderer
            .render_frame(overlay)
            .inspect_err(|error| log::error!("the frame was not drawn: {error}"))
            .unwrap_or(false);
        if presented {
            self.interface.state.model.frame_history.present(now_ms);
        }

        let cost = FrameCost {
            step: stepped_ms - now_ms,
            sync: synced_ms - stepped_ms,
            render: self.now_ms() - synced_ms,
            wait: self.renderer.display_wait().as_secs_f64() * 1000.0,
        };
        if self.pace.add(now_ms, ticks, cost) {
            let fps = self.pace.last.fps;
            self.log_pace();
            // Drawing waits for the display here, so only the frame rate says
            // whether the GPU keeps up.
            self.governor.judge(&mut self.renderer, 0.0, fps);
        }
        presented
    }

    /// One line a second, to tell which of the processor and the GPU is short.
    fn log_pace(&mut self) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let PaceSummary { fps, cost, .. } = self.pace.last;
        let gpu = self.renderer.gpu_times().map_or_else(
            || "not measured".to_owned(),
            |t| {
                format!(
                    "{:.1} ms (reflection {:.1}, scene {:.1}, effects {:.1})",
                    t.total_ms, t.reflection_ms, t.scene_ms, t.post_ms
                )
            },
        );
        let (width, height) = self.renderer.scene_size();
        log::debug!(
            "{fps:.1} fps | CPU game {:.1} sync {:.1} draw {:.1} ms, display wait {:.1} ms | \
             GPU {gpu} | {width}x{height} x{} tier {}",
            cost.step,
            cost.sync,
            cost.render - cost.wait,
            cost.wait,
            self.renderer.samples(),
            self.governor.tier(),
        );
    }

    fn advance_game(&mut self, ticks: u32) {
        let Some(game) = &mut self.game else {
            return;
        };
        // One tick is one millisecond of table time.
        for _ in 0..ticks {
            game.step();
        }
        game.game_sync();
        game.controls.check_tilt(&mut game.engine.borrow_mut());
        // The machine's flipper relay has the last word.
        let powered = game.machine().flippers_enabled();
        game.controls
            .set_flippers_powered(&mut game.engine.borrow_mut(), powered);
        game.new_frame();
        // Nobody else drains the record of what was played.
        game.take_sounds();
        if let Some(audio) = &mut self.audio {
            audio.pump(game);
        }
    }

    /// Copies the state of the game into the renderer.
    fn show_game(&mut self, ticks: u32) {
        self.play_head_video();
        let Some(game) = &mut self.game else {
            return;
        };
        sync(game, &mut self.renderer, ticks as f32);
        draw_display(game, &mut self.renderer, &mut self.display_segments);
        if let Some(glass) = &mut self.head_backglass
            && let Some(changed) = glass.follow(game.machine())
        {
            let picture = glass.picture();
            self.renderer.redraw_backglass(
                picture.dimensions(),
                picture.as_raw(),
                changed.columns,
                changed.rows,
            );
        }
    }

    /// Shows the video of a PuP pack on the head, unless a second window has
    /// the backglass.
    fn play_head_video(&mut self) {
        if self.interface.state.model.score_elsewhere {
            self.head_video = None;
            return;
        }
        let (Some(path), Some(glass)) = (&self.backglass_video, &self.head_backglass) else {
            return;
        };
        let Some(video) = &self.head_video else {
            let size = glass.picture().dimensions();
            match Video::play(path, size, PixelOrder::Rgba) {
                Ok(video) => self.head_video = Some(video),
                Err(error) => {
                    log::warn!("the backglass video does not play: {error}");
                    self.backglass_video = None;
                }
            }
            return;
        };
        if let Some(frame) = video.next_frame() {
            let (width, height) = video.size;
            self.renderer
                .redraw_backglass(video.size, &frame, 0..width, 0..height);
            video.recycle(frame);
        }
    }

    /// Leaves the score to another window, or takes it back.
    pub fn set_score_elsewhere(&mut self, elsewhere: bool) {
        let model = &mut self.interface.state.model;
        if model.score_elsewhere != elsewhere {
            model.score_elsewhere = elsewhere;
            self.interface.rebuild = true;
        }
    }

    fn refresh_score_overlay(&mut self, now_ms: f64) {
        let shown = self
            .interface
            .page
            .as_ref()
            .is_some_and(|page| page.score.is_some());
        // One display is enough, and any other is easier to read.
        let elsewhere = self.interface.state.model.score_elsewhere;
        self.renderer.show_machine_display(!shown && !elsewhere);
        if !shown {
            self.next_score_ms = 0.0;
            return;
        }
        if now_ms < self.next_score_ms {
            return;
        }
        let refresh = self.next_score_ms == 0.0;
        self.next_score_ms = now_ms + SCORE_INTERVAL_MS;
        if let Some(game) = &self.game
            && let Some(pixels) = self.score_overlay.redraw(game, SCORE_SIZE, refresh)
        {
            self.renderer
                .ui_image("@score", SCORE_SIZE.0, SCORE_SIZE.1, &pixels);
        }
    }

    fn refresh_stats(&mut self, now_ms: f64) {
        if now_ms < self.next_stats_ms {
            return;
        }
        self.next_stats_ms = now_ms + STATS_INTERVAL_MS;
        let Some(game) = &self.game else {
            return;
        };
        let backbox = self.renderer.backbox_screen_rect();
        let gpu = self.renderer.gpu_times();
        let (width, height) = self.renderer.scene_size();
        let pace = self.pace.last;
        let mut stats = json!({
            "fps": pace.fps, "tps": pace.ticks_per_second,
            "stepMs": pace.cost.step + pace.cost.sync, "renderMs": pace.cost.render,
            "gpuMs": gpu.map(|t| t.total_ms), "gpuSceneMs": gpu.map(|t| t.scene_ms),
            "gpuReflectionMs": gpu.map(|t| t.reflection_ms), "gpuPostMs": gpu.map(|t| t.post_ms),
            "sceneWidth": width, "sceneHeight": height, "msaa": self.renderer.samples(),
            "qualityTier": self.governor.tier(),
            "physicsProfile": game.engine.borrow().physics_profile().label(),
            "balls": game.engine.borrow().balls.len(),
            "tilt": game.engine.borrow().is_tilted(),
            "romRunning": game.machine().is_running(), "needsRom": self.needs_rom,
            "backbox": backbox.is_some(), "backboxRect": backbox,
            "playfield": self.renderer.playfield_screen_rect(),
        });
        let messages = game.take_messages();
        if !messages.is_empty() {
            stats["notice"] = json!(messages.join(" · "));
        }
        self.dispatch("stats", stats);
    }

    // -- traced light ---------------------------------------------------------

    fn request_light(&mut self) {
        let Some(game) = &self.game else {
            return;
        };
        // Tracing reads the whole table a second time, so not without a use.
        if self.light.is_none() && !self.prebaked_light {
            let machine = game.machine();
            let set = machine.is_running().then(|| machine.game_name()).flatten();
            self.light = Some(light::request(
                self.table_path.clone(),
                set,
                self.roms.clone(),
                self.folders.cache.clone(),
            ));
        }
    }

    /// Installs the traced light once it is ready. The receiver is kept, which
    /// is what says that it has been asked for.
    fn install_light(&mut self) {
        let Some(Ok(Some(light))) = self.light.as_ref().map(Receiver::try_recv) else {
            return;
        };
        log::debug!("traced light on: {} groups", light.groups.len());
        self.renderer.apply_gi_bake(&light.maps, &light.groups);
    }
}

/// A slider's value and maximum, as the interface describes them.
fn slider_range(value: Option<&str>) -> Option<(f64, f64)> {
    let (value, max) = value?.split_once(',')?;
    Some((value.parse().ok()?, max.parse().ok()?))
}

/// Whether a button completes guide and start, the way out of a game on the
/// front ends that launch the player.
fn quits_with(guide_held: &mut bool, index: usize, pressed: bool) -> bool {
    if index == GUIDE_BUTTON {
        *guide_held = pressed;
    }
    *guide_held && index == START_BUTTON && pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_quits_only_while_the_guide_button_is_held() {
        let mut guide_held = false;
        assert!(!quits_with(&mut guide_held, START_BUTTON, true));
        assert!(!quits_with(&mut guide_held, GUIDE_BUTTON, true));
        assert!(!quits_with(&mut guide_held, START_BUTTON, false));
        assert!(quits_with(&mut guide_held, START_BUTTON, true));
        assert!(!quits_with(&mut guide_held, GUIDE_BUTTON, false));
        assert!(!quits_with(&mut guide_held, START_BUTTON, true));
    }

    #[test]
    fn pace_measures_whole_seconds_and_forgets_pauses() {
        let cost = FrameCost {
            step: 2.0,
            render: 4.0,
            ..FrameCost::default()
        };
        let mut pace = Pace::default();
        for frame in 0..100 {
            assert!(!pace.add(f64::from(frame) * 10.0, 10, cost));
        }
        assert!(pace.add(1000.0, 10, cost));
        assert_eq!(pace.last.fps, 100.0);
        assert_eq!(pace.last.cost, cost);

        pace.add(1010.0, 10, cost);
        pace.interrupt();
        assert!(!pace.add(60_000.0, 10, cost));
        assert_eq!(pace.last.fps, 100.0);
    }

    #[test]
    fn slider_descriptions_are_understood() {
        assert_eq!(slider_range(Some("0.7,1.2")), Some((0.7, 1.2)));
        assert_eq!(slider_range(Some("0.7")), None);
        assert_eq!(slider_range(None), None);
    }
}
