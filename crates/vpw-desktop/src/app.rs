//! The windows and their events.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use image::RgbaImage;
use vpw_math::Vec2;
use vpw_presentation::ScorePanel;
use vpw_render::{DeviceOptions, TableRenderer};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{ModifiersState, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use vpw_render::prepared::{PictureLayout, PictureStore};

use crate::files::{Folders, RomFiles};
use crate::gamepad::{Gamepads, PadEvent};
use crate::lit_backglass::LitBackglass;
use crate::loading::{self, ReadTable};
use crate::memory;
use crate::options::{Options, Placement};
use crate::performance::Profile;
use crate::picture_window::{Picture, PictureWindow};
use crate::placement::{place, screen, screens};
use crate::player::{Player, Request};
use crate::pup;
use crate::rotation::Rotation;
use crate::settings::Settings;
use crate::video::{PixelOrder, Video};

/// How often menus and gamepads are looked at while no game is running.
const IDLE_INTERVAL: Duration = Duration::from_millis(15);
/// What prepared textures may take on disk: a handful of large tables.
const PICTURE_CACHE_BYTES: u64 = 4 << 30;
const DMD_INTERVAL: Duration = Duration::from_millis(33);
const BACKGLASS_INTERVAL: Duration = Duration::from_millis(33);
/// The shape of a score display, and the smallest size it is drawn at.
const DMD_SIZE: (u32, u32) = (512, 128);
/// How long a window keeps its size before its video is decoded for it.
const RESIZE_PAUSE: Duration = Duration::from_millis(250);
/// Where the score goes in a backglass without a place for it, as fractions of
/// the picture: left, top, width and height.
const DISPLAY_OVER_ARTWORK: [f32; 4] = [0.2, 0.76, 0.6, 0.22];

pub struct App {
    options: Options,
    /// Until the player takes them.
    settings: Option<Settings>,
    folders: Folders,
    main: Option<MainWindow>,
    dmd: Option<DmdWindow>,
    backglass: Option<BackglassWindow>,
    gamepads: Gamepads,
    /// Why the program has to stop, once it does.
    pub failure: Option<String>,
}

struct MainWindow {
    window: Arc<Window>,
    rotation: Rotation,
    player: Player,
    loading: Option<Receiver<Result<ReadTable, String>>>,
    cursor: Vec2,
    dragging: bool,
    modifiers: ModifiersState,
    occluded: bool,
}

struct DmdWindow {
    window: PictureWindow,
    panel: ScorePanel,
    drawn_size: (u32, u32),
    next: Instant,
}

struct BackglassWindow {
    window: PictureWindow,
    glass: Option<LitBackglass>,
    video: WindowVideo,
    /// Where the score goes in the picture, unless it has a window of its own.
    display: [f32; 4],
    panel: ScorePanel,
    drawn_place: [u32; 4],
    next: Instant,
}

impl App {
    pub fn new(options: Options, settings: Settings, folders: Folders) -> Self {
        Self {
            options,
            settings: Some(settings),
            folders,
            main: None,
            dmd: None,
            backglass: None,
            gamepads: Gamepads::open(),
            failure: None,
        }
    }

    fn open_windows(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let options = &self.options;
        let title = options.table.file_stem().unwrap_or_default();
        let title = title.to_string_lossy();
        let mut attributes = Window::default_attributes()
            .with_title(&*title)
            .with_inner_size(LogicalSize::new(1280, 800));
        let target = options.screen.and_then(|index| screen(event_loop, index));
        if let Some(target) = &target {
            attributes = attributes.with_position(target.position());
        }
        if options.fullscreen {
            attributes = attributes.with_fullscreen(Some(Fullscreen::Borderless(target)));
        }
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("could not open a window: {error}"))?;
        let window = Arc::new(window);
        let rotation = options.rotation.unwrap_or_default();
        let size = rotation.picture_size(window.inner_size().into());
        // The window is a texture as well, and may grow to fill any screen.
        let largest_picture = memory::texture_cap(options.max_texture);
        let largest_screen = screens(event_loop)
            .into_iter()
            .map(|screen| screen.size().width.max(screen.size().height))
            .max();
        let profile = self
            .settings
            .as_ref()
            .map_or_else(Profile::detect, |settings| settings.profile);
        log::info!("picture profile: {profile:?}");
        let compressed_pictures = options
            .compress_textures
            .unwrap_or(profile.compressed_pictures());
        let renderer = pollster::block_on(TableRenderer::with_options(
            window.clone(),
            size.0,
            size.1,
            DeviceOptions {
                quarter_turns: rotation.quarters,
                depth_first: true,
                compressed_pictures,
                small_memory_blocks: true,
                texture_cap: Some(largest_picture.max(largest_screen.unwrap_or(0))),
                multisampling: profile.multisampling(),
                adaptive_sync: profile.adaptive_sync(),
            },
        ))
        .map_err(|error| error.to_string())?;

        let layout = PictureLayout {
            compression: renderer.picture_compression(),
            smaller_copies: options.mipmaps,
        };
        log::info!("picture layout: {layout:?}");

        let folders = self.folders.clone();
        let mut settings = self.settings.take().ok_or("the windows are already open")?;
        if let Some(view) = &options.view {
            settings.values["camera"] = view.as_str().into();
        }
        let roms = RomFiles::new(&options.table, options.rom.as_deref(), folders.clone());
        let pup_libraries = if options.without_pup {
            Vec::new()
        } else {
            pup::libraries(&options.table, &folders.data)
        };
        let picture_folder = folders.cache.join("pictures");
        let mut player = Player::new(renderer, settings, folders, options.table.clone(), roms);
        player.show_loading(
            rotation.picture_extent(logical_size(&window)),
            options.fullscreen,
        );
        window.request_redraw();
        self.main = Some(MainWindow {
            window,
            rotation,
            player,
            loading: Some(loading::read(
                options.table.clone(),
                options.backglass.is_some(),
                pup_libraries,
                PictureStore {
                    folder: picture_folder,
                    largest_side: largest_picture,
                    layout,
                    memory_budget: memory::decoding_budget(),
                    disk_budget: PICTURE_CACHE_BYTES,
                },
            )),
            cursor: Vec2::ZERO,
            dragging: false,
            modifiers: ModifiersState::empty(),
            occluded: false,
        });

        if let Some(placement) = options.dmd {
            let window = open_picture(event_loop, "DMD", DMD_SIZE, placement)?;
            self.dmd = Some(DmdWindow {
                window,
                panel: ScorePanel::default(),
                drawn_size: (0, 0),
                next: Instant::now(),
            });
        }
        if let Some(placement) = options.backglass {
            let window = open_picture(event_loop, "Backglass", (800, 600), placement)?;
            self.backglass = Some(BackglassWindow {
                window,
                glass: None,
                video: WindowVideo::default(),
                display: DISPLAY_OVER_ARTWORK,
                panel: ScorePanel::default(),
                drawn_place: [0; 4],
                next: Instant::now(),
            });
        }
        Ok(())
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, reason: String) {
        self.failure = Some(reason);
        event_loop.exit();
    }

    /// Starts the game once the table has been read.
    fn finish_loading(&mut self, event_loop: &ActiveEventLoop) {
        let Some(main) = &mut self.main else {
            return;
        };
        let result = match main.loading.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Ok(result)) => result,
            Some(Err(TryRecvError::Disconnected)) => Err("reading the table failed".into()),
        };
        main.loading = None;
        let started = result.and_then(|mut table| {
            if let Some(backglass) = &mut self.backglass {
                if let Some(glass) = table.window_backglass.take() {
                    backglass.show(glass);
                    backglass.video.path.clone_from(&table.backglass_video);
                    backglass.display = table.window_display.unwrap_or(DISPLAY_OVER_ARTWORK);
                } else {
                    log::warn!("this table brings no backglass picture");
                    let black = image::Rgba([0, 0, 0, 255]);
                    let blank = RgbaImage::from_pixel(DMD_SIZE.0, DMD_SIZE.1, black);
                    backglass.show(LitBackglass::new(blank));
                    backglass.display = [0.0, 0.0, 1.0, 1.0];
                }
            }
            main.player.start(table)
        });
        if let Err(reason) = started {
            self.fail(event_loop, reason);
        }
    }

    fn poll_gamepads(&mut self, event_loop: &ActiveEventLoop) {
        while let Some(event) = self.gamepads.next_event() {
            let Some(main) = &mut self.main else {
                continue;
            };
            let request = match event {
                PadEvent::Button { index, pressed } => main.player.pad_button(index, pressed),
                PadEvent::Disconnected => {
                    main.player.release_controls();
                    None
                }
            };
            main.carry_out(request, event_loop);
        }
    }

    fn picture_window_event(&mut self, id: WindowId, event: &WindowEvent) -> bool {
        let windows = [
            self.dmd.as_mut().map(|dmd| &mut dmd.window),
            self.backglass.as_mut().map(|glass| &mut glass.window),
        ];
        let Some(window) = windows.into_iter().flatten().find(|w| w.id() == id) else {
            return false;
        };
        match event {
            WindowEvent::RedrawRequested => {
                if let Err(error) = window.draw() {
                    log::warn!("a secondary window was not drawn: {error}");
                }
            }
            WindowEvent::Resized(_) => window.request_redraw(),
            // Whichever window has the focus, the keys are the cabinet's.
            WindowEvent::KeyboardInput { .. } | WindowEvent::ModifiersChanged(_) => return false,
            WindowEvent::CloseRequested => {
                if self.dmd.as_ref().is_some_and(|dmd| dmd.window.id() == id) {
                    self.dmd = None;
                } else {
                    self.backglass = None;
                }
            }
            _ => {}
        }
        true
    }
}

impl DmdWindow {
    fn refresh(&mut self, player: &Player) {
        let now = Instant::now();
        if now < self.next {
            return;
        }
        self.next = now + DMD_INTERVAL;
        let Some(game) = player.game() else {
            return;
        };
        let size = raster_size(self.window.size());
        let resized = size != self.drawn_size;
        if let Some(rgba) = self.panel.redraw(game, size, resized) {
            self.drawn_size = size;
            self.window.show(Picture {
                width: size.0,
                height: size.1,
                rgba,
            });
        }
    }
}

/// The video of a window, decoded at the size it is shown.
#[derive(Default)]
struct WindowVideo {
    path: Option<PathBuf>,
    playing: Option<Video>,
    /// The size to decode for, and since when the window has had it.
    wanted: Option<((u32, u32), Instant)>,
}

impl WindowVideo {
    fn refresh(&mut self, window: &mut PictureWindow, now: Instant) {
        let (Some(path), Some(size)) = (&self.path, window.picture_size()) else {
            return;
        };
        if let Some(video) = self.playing.as_ref().filter(|video| video.size == size) {
            if let Some(frame) = video.next_frame()
                && let Some(shown) = window.show_frame(size, frame)
            {
                video.recycle(shown);
            }
            return;
        }
        self.playing = None;
        match self.wanted {
            Some((wanted, since)) if wanted == size => {
                if now < since + RESIZE_PAUSE {
                    return;
                }
                match Video::play(path, size, PixelOrder::Bgr0) {
                    Ok(video) => self.playing = Some(video),
                    Err(error) => {
                        log::warn!("the backglass video does not play: {error}");
                        self.path = None;
                    }
                }
            }
            _ => self.wanted = Some((size, now)),
        }
    }
}

impl BackglassWindow {
    fn show(&mut self, glass: LitBackglass) {
        self.window.show(glass.picture().clone().into());
        self.glass = Some(glass);
    }

    fn refresh(&mut self, player: &Player, with_score: bool) {
        let now = Instant::now();
        let (Some(glass), Some(game)) = (&mut self.glass, player.game()) else {
            return;
        };
        self.video.refresh(&mut self.window, now);
        if now < self.next {
            return;
        }
        self.next = now + BACKGLASS_INTERVAL;
        if let Some(changed) = glass.follow(game.machine()) {
            self.window.update(glass.picture(), &changed);
        }
        let Some(place) = self.window.place_of(self.display).filter(|_| with_score) else {
            return;
        };
        let (width, height) = display_size((place[2], place[3]));
        if width == 0 || height == 0 {
            return;
        }
        let moved = place != self.drawn_place;
        if let Some(rgba) = self.panel.redraw(game, (width, height), moved) {
            self.drawn_place = place;
            let picture = Picture {
                width,
                height,
                rgba,
            };
            let left = place[0] + (place[2] - width) / 2;
            let top = place[1] + (place[3] - height) / 2;
            self.window.show_inset(picture, (left, top));
        }
    }
}

/// The largest score display that fits an area of the window.
fn display_size((width, height): (u32, u32)) -> (u32, u32) {
    let aspect = DMD_SIZE.0 / DMD_SIZE.1;
    let width = width.min(height * aspect);
    (width, width / aspect)
}

/// The largest display of the right shape that fits the window, so that its
/// dots are drawn at the size they are seen.
fn raster_size((width, height): (u32, u32)) -> (u32, u32) {
    let height = (width / 4).min(height).clamp(DMD_SIZE.1, 512);
    (height * 4, height)
}

fn open_picture(
    event_loop: &ActiveEventLoop,
    title: &str,
    size: (u32, u32),
    placement: Placement,
) -> Result<PictureWindow, String> {
    let attributes = Window::default_attributes()
        .with_title(title)
        .with_active(false)
        .with_inner_size(LogicalSize::new(size.0, size.1));
    let window = event_loop
        .create_window(place(attributes, placement, event_loop))
        .map_err(|error| format!("could not open the {title} window: {error}"))?;
    window.set_cursor(CursorIcon::Default);
    PictureWindow::new(window)
        .map_err(|error| format!("could not draw in the {title} window: {error}"))
}

fn logical_size(window: &Window) -> Vec2 {
    let size = window.inner_size().to_logical::<f32>(window.scale_factor());
    Vec2::new(size.width, size.height)
}

impl MainWindow {
    fn carry_out(&mut self, request: Option<Request>, event_loop: &ActiveEventLoop) {
        match request {
            Some(Request::ToggleFullscreen) => {
                let fullscreen = self.window.fullscreen().is_none();
                self.window
                    .set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
                self.player.dispatch("fullscreen", fullscreen.into());
            }
            Some(Request::Quit) => event_loop.exit(),
            None => {}
        }
    }

    fn event(&mut self, event: WindowEvent, event_loop: &ActiveEventLoop) {
        let request = match event {
            WindowEvent::CloseRequested => Some(Request::Quit),
            WindowEvent::RedrawRequested => {
                self.draw();
                None
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    self.player.resize(
                        self.rotation.picture_size(size.into()),
                        self.rotation.picture_extent(logical_size(&self.window)),
                    );
                }
                None
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                None
            }
            WindowEvent::Focused(false) => {
                self.player.release_controls();
                self.dragging = false;
                None
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                None
            }
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                // winit names its keys after the W3C codes the player uses.
                let code = format!("{code:?}");
                let pressed = event.state == ElementState::Pressed;
                self.player.key(&code, pressed, self.modifiers.shift_key())
            }
            WindowEvent::CursorMoved { position, .. } => {
                let position = position.to_logical::<f32>(self.window.scale_factor());
                self.cursor = self.rotation.point_in_picture(
                    Vec2::new(position.x, position.y),
                    logical_size(&self.window),
                );
                if self.dragging {
                    self.player.point(self.cursor, true)
                } else {
                    self.player.hover(self.cursor);
                    None
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                self.dragging = state == ElementState::Pressed;
                if self.dragging {
                    self.player.point(self.cursor, false)
                } else {
                    None
                }
            }
            _ => None,
        };
        self.carry_out(request, event_loop);
    }

    fn visible(&self) -> bool {
        let size = self.window.inner_size();
        !self.occluded && size.width > 0 && size.height > 0
    }

    fn draw(&mut self) {
        if !self.visible() {
            self.player.hold_clock();
            return;
        }
        if !self.player.frame() {
            // Nothing paced this frame, so do not spin on the next one.
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.main.is_none()
            && let Err(reason) = self.open_windows(event_loop)
        {
            self.fail(event_loop, reason);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.picture_window_event(id, &event) {
            return;
        }
        if let Some(main) = &mut self.main {
            main.event(event, event_loop);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_gamepads(event_loop);
        self.finish_loading(event_loop);
        let Some(main) = &mut self.main else {
            return;
        };
        if let Some(dmd) = &mut self.dmd {
            dmd.refresh(&main.player);
        }
        if let Some(backglass) = &mut self.backglass {
            backglass.refresh(&main.player, self.dmd.is_none());
        }
        // The score is in the playfield's window only when that is the only one.
        let score_elsewhere = self.dmd.is_some() || self.backglass.is_some();
        main.player.set_score_elsewhere(score_elsewhere);
        let visible = main.visible();
        if !visible {
            main.player.hold_clock();
        } else if main.player.needs_frame() {
            main.window.request_redraw();
        }
        event_loop.set_control_flow(if visible && main.player.is_playing() {
            ControlFlow::Wait
        } else {
            ControlFlow::WaitUntil(Instant::now() + IDLE_INTERVAL)
        });
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(main) = &self.main {
            main.player.save_state();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{display_size, raster_size};

    #[test]
    fn the_display_keeps_its_shape_in_any_window() {
        assert_eq!(raster_size((1024, 768)), (1024, 256));
        assert_eq!(raster_size((1920, 200)), (800, 200));
        assert_eq!(raster_size((10, 10)), (512, 128));
        assert_eq!(raster_size((8000, 8000)), (2048, 512));
        assert_eq!(display_size((500, 100)), (400, 100));
        assert_eq!(display_size((200, 100)), (200, 50));
    }
}
