//! # na_settings — the remake's settings window
//!
//! The remake's settings menu (`na_menu`) in a window of its own: the same
//! menu the bridge draws inside the game when F1 is pressed there, for when
//! the game isn't running or a second screen is handier.
//!
//! It works by writing the settings file beside the game's executable
//! (`na_config`), which the bridge reads again a few times a second. Every
//! change is saved as it is made; nothing needs applying, and the game
//! needn't be running. If the file is changed by something else (a script,
//! a text editor), the window follows.
//!
//! ```text
//! na_settings [game folder]
//! ```
//!
//! The game's folder is the one argument, or `NA_GAME`, or the folder the
//! `data` this was built for is in (`NA_DATA`), or wherever this program is.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use na_config::Settings;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

/// The window's size, in points: the menu's.
const SIZE: (f32, f32) = na_menu::SIZE;
/// Changes are saved at most this often while something is being dragged.
const SAVE_EVERY: Duration = Duration::from_millis(80);
/// How often the file is looked at for changes made elsewhere.
const LOOK_EVERY: Duration = Duration::from_millis(500);

fn game_dir() -> PathBuf {
    if let Some(dir) = std::env::args_os().nth(1).or_else(|| std::env::var_os("NA_GAME")) {
        return dir.into();
    }
    let built_for = option_env!("NA_DATA").and_then(|data| PathBuf::from(data).parent().map(PathBuf::from));
    built_for
        .filter(|dir| dir.is_dir())
        .or_else(|| std::env::current_exe().ok()?.parent().map(PathBuf::from))
        .unwrap_or_default()
}

/// The settings and the file they live in.
struct Panel {
    game: PathBuf,
    path: PathBuf,
    settings: Settings,
    /// What the file holds, as far as this window knows.
    saved: Settings,
    /// When the file was last written, as last seen.
    written: Option<SystemTime>,
    last_save: Instant,
    last_look: Instant,
    menu: na_menu::Menu,
    /// The last thing that went wrong with the file.
    trouble: Option<String>,
}

fn written(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

impl Panel {
    fn new(game: PathBuf) -> Panel {
        let path = game.join(na_config::FILE_NAME);
        let settings = Settings::load(&path);
        Panel {
            written: written(&path),
            game,
            path,
            settings,
            saved: settings,
            last_save: Instant::now(),
            last_look: Instant::now(),
            menu: na_menu::Menu::new(),
            trouble: None,
        }
    }

    /// Saves what has changed, and takes in what something else changed.
    fn keep_in_step(&mut self) {
        if self.settings != self.saved && self.last_save.elapsed() >= SAVE_EVERY {
            self.trouble = self.settings.save(&self.path).err().map(|e| format!("Couldn't save: {e}"));
            self.saved = self.settings;
            self.written = written(&self.path);
            self.last_save = Instant::now();
        } else if self.settings == self.saved && self.last_look.elapsed() >= LOOK_EVERY {
            self.last_look = Instant::now();
            let now = written(&self.path);
            if now != self.written {
                self.written = now;
                self.settings = Settings::load(&self.path);
                self.saved = self.settings;
            }
        }
    }

    fn ui(&mut self, root: &mut egui::Ui) {
        // The menu is worked with the keys as well as the pointer, as it is
        // in the game.
        use egui::Key;
        let steps = root.input(|input| na_menu::Steps {
            open: false,
            up: input.key_pressed(Key::ArrowUp) || input.key_pressed(Key::W),
            down: input.key_pressed(Key::ArrowDown) || input.key_pressed(Key::S),
            left: input.key_pressed(Key::ArrowLeft) || input.key_pressed(Key::A),
            right: input.key_pressed(Key::ArrowRight) || input.key_pressed(Key::D),
            accept: input.key_pressed(Key::Enter) || input.key_pressed(Key::Space),
            ..Default::default()
        });
        let mut notes: Vec<(String, bool)> = Vec::new();
        if !self.game.join("NieRAutomata.exe").is_file() {
            notes.push((format!("NieRAutomata.exe isn't in {}: pass the game's folder.", self.game.display()), true));
        } else if !self.game.join("dinput8.dll").is_file() {
            notes.push(("The remaster isn't installed in the game (tools\\bridge.ps1 install).".to_owned(), true));
        }
        if let Some(trouble) = &self.trouble {
            notes.push((trouble.clone(), true));
        }
        self.menu.ui(root, &mut self.settings, steps, false, &notes, None);
    }
}

/// The window and everything it is drawn with.
struct Stage {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    egui: egui::Context,
    input: egui_winit::State,
    painter: egui_wgpu::Renderer,
}

impl Stage {
    fn new(event_loop: &ActiveEventLoop) -> Result<Stage> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_title("NieR:Automata Remaster - Settings")
                    .with_inner_size(winit::dpi::LogicalSize::new(SIZE.0, SIZE.1))
                    .with_min_inner_size(winit::dpi::LogicalSize::new(520.0, 700.0)),
            )?,
        );
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: Default::default(),
            backend_options: Default::default(),
            display: None,
        });
        let surface = instance.create_surface(Arc::clone(&window))?;
        // A menu doesn't need the fast GPU, and the game is using it.
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .context("no GPU that can draw to a window")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("na-settings"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            experimental_features: Default::default(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .context("opening the GPU device")?;

        let caps = surface.get_capabilities(&adapter);
        // egui does its own sRGB encoding, so it wants a plain format.
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let egui = egui::Context::default();
        na_menu::style::install_fonts(&egui);
        let input = egui_winit::State::new(egui.clone(), egui::ViewportId::ROOT, &window, None, None, None);
        let painter = egui_wgpu::Renderer::new(&device, format, egui_wgpu::RendererOptions { msaa_samples: 1, depth_stencil_format: None, dithering: false, ..Default::default() });
        Ok(Stage { window, surface, config, device, queue, egui, input, painter })
    }

    /// Draws one frame of `panel`. Returns how long egui can wait before it
    /// wants another.
    fn redraw(&mut self, panel: &mut Panel) -> Duration {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return Duration::ZERO;
            }
            _ => return LOOK_EVERY,
        };
        let raw_input = self.input.take_egui_input(&self.window);
        let output = self.egui.run_ui(raw_input, |ui| panel.ui(ui));
        self.input.handle_platform_output(&self.window, output.platform_output);
        let primitives = self.egui.tessellate(output.shapes, output.pixels_per_point);
        for (id, delta) in &output.textures_delta.set {
            self.painter.update_texture(&self.device, &self.queue, *id, delta);
        }
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [self.config.width, self.config.height], pixels_per_point: output.pixels_per_point };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let extra = self.painter.update_buffers(&self.device, &self.queue, &mut encoder, &primitives, &screen);
        let view = frame.texture.create_view(&Default::default());
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    multiview_mask: None,
                    label: Some("settings"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        depth_slice: None,
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            self.painter.render(&mut pass, &primitives, &screen);
        }
        self.queue.submit(extra.into_iter().chain([encoder.finish()]));
        frame.present();
        for id in &output.textures_delta.free {
            self.painter.free_texture(id);
        }
        output.viewport_output.get(&egui::ViewportId::ROOT).map_or(LOOK_EVERY, |viewport| viewport.repaint_delay)
    }
}

struct App {
    panel: Panel,
    stage: Option<Stage>,
    error: Option<anyhow::Error>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.stage.is_some() || self.error.is_some() {
            return;
        }
        match Stage::new(event_loop) {
            Ok(stage) => self.stage = Some(stage),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        // The clock ran out: time to look at the file again, at least.
        if let (StartCause::ResumeTimeReached { .. }, Some(stage)) = (cause, &self.stage) {
            stage.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(stage) = self.stage.as_mut() else { return };
        if stage.input.on_window_event(&stage.window, &event).repaint {
            stage.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => {
                // Whatever was still waiting to be saved.
                if self.panel.settings != self.panel.saved {
                    let _ = self.panel.settings.save(&self.panel.path);
                }
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                stage.config.width = size.width.max(1);
                stage.config.height = size.height.max(1);
                stage.surface.configure(&stage.device, &stage.config);
                stage.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.panel.keep_in_step();
                let wait = stage.redraw(&mut self.panel);
                // A change not yet saved wants another look soon.
                let wait = if self.panel.settings != self.panel.saved { wait.min(SAVE_EVERY) } else { wait.min(LOOK_EVERY) };
                if wait.is_zero() {
                    stage.window.request_redraw();
                } else {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + wait));
                }
            }
            _ => {}
        }
    }
}

fn main() -> Result<()> {
    let event_loop = EventLoop::new()?;
    let mut app = App { panel: Panel::new(game_dir()), stage: None, error: None };
    event_loop.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}
