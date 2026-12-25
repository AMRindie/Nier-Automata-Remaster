//! The installer's window, in the remaster's menu style (`na_menu::style`),
//! worked with the pointer or the keys.
//!
//! ```text
//! na_installer [--game <folder>] [--go] [--uninstall] [--keep-settings]
//! ```
//!
//! The arguments are for itself, when it starts again with administrator
//! rights (`--go` begins at once), and for Windows' Apps list
//! (`--uninstall`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use na_config::Settings;
use na_installer::game;
use na_installer::install::{self, Progress, Record};
use na_installer::payload::Payload;
use na_menu::style;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

/// The window's size, in points.
const SIZE: (f32, f32) = (600.0, 460.0);
const MARGIN: (i8, i8) = (28, 18);
/// The lines under the rows: their size, and the room each takes beyond it.
const TEXT: f32 = 14.0;
const LINE_GAP: f32 = 4.0;

/// What a row does when it is chosen.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Browse,
    Next,
    Back,
    Install,
    Uninstall,
    KeepSettings,
    Launch,
    Close,
}

enum Item {
    Toggle { label: &'static str, on: bool, act: Act },
    Action { label: &'static str, act: Act },
}

enum Page {
    Locate,
    /// Ready to install.
    Ready,
    Working { removing: bool },
    /// Installed, with anything to tell the player.
    Done(Vec<String>),
    /// The remaster is already there: update or uninstall it.
    Installed,
    Removed,
    Failed(String),
    /// An installer with no files on it (a plain `cargo build`).
    Bare,
}

/// What a page shows: its heading, its rows, and a few lines under them.
struct View {
    heading: &'static str,
    items: Vec<Item>,
    lines: Vec<(String, bool)>,
    progress: Option<(f32, String)>,
}

type Outcome = Arc<Mutex<Option<Result<Vec<String>, String>>>>;

struct Args {
    game: Option<PathBuf>,
    go: bool,
    uninstall: bool,
    keep_settings: bool,
}

fn args() -> Args {
    let mut args = Args { game: None, go: false, uninstall: false, keep_settings: false };
    let mut given = std::env::args_os().skip(1);
    while let Some(arg) = given.next() {
        match arg.to_str() {
            Some("--game") => args.game = given.next().map(PathBuf::from),
            Some("--go") => args.go = true,
            Some("--uninstall") => args.uninstall = true,
            Some("--keep-settings") => args.keep_settings = true,
            _ => {}
        }
    }
    args
}

struct Setup {
    payload: Option<Arc<Payload>>,
    game: Option<PathBuf>,
    check: game::Check,
    record: Option<Record>,
    /// The bridge is there with no record (put there by its own script).
    unrecorded: bool,
    /// What the install leaves in the settings file: what is there, or the
    /// defaults.
    settings: Settings,
    keep_settings: bool,
    page: Page,
    chosen: usize,
    /// The first row shown: the list scrolls where they don't all fit.
    first: usize,
    job: Option<(Arc<Progress>, Outcome)>,
    close: bool,
}

impl Setup {
    fn new() -> Setup {
        let args = args();
        let mut setup = Setup {
            payload: None,
            game: None,
            check: game::Check::default(),
            record: None,
            unrecorded: false,
            settings: Settings::default(),
            keep_settings: args.keep_settings || !args.uninstall,
            page: Page::Locate,
            chosen: 0,
            first: 0,
            job: None,
            close: false,
        };
        let exe = std::env::current_exe().ok();
        let mut damaged = None;
        match exe.as_ref().map(|exe| std::fs::read(exe).map_err(anyhow::Error::from).and_then(Payload::read)) {
            Some(Ok(payload)) => setup.payload = payload.map(Arc::new),
            Some(Err(e)) => damaged = Some(format!("This installer is damaged ({e:#}). Download it again.")),
            None => {}
        }
        // The uninstaller is a copy without files, beside the game's exe.
        let beside = exe.as_ref().and_then(|exe| Some(exe.parent()?.to_owned())).filter(|_| setup.payload.is_none());
        if let Some(dir) = args.game.or(beside).filter(|dir| dir.join(game::EXE).is_file()).or_else(game::find) {
            setup.set_game(dir);
        }
        setup.page = match (damaged, &setup.payload, setup.installed()) {
            (Some(why), _, _) => Page::Failed(why),
            (None, None, true) => Page::Installed,
            (None, None, false) => Page::Bare,
            (None, Some(_), true) if args.uninstall => Page::Installed,
            _ => Page::Locate,
        };
        if args.go && args.uninstall && setup.installed() {
            setup.start(true);
        } else if args.go && setup.payload.is_some() && setup.check.ok() {
            setup.start(false);
        }
        setup
    }

    fn installed(&self) -> bool {
        self.record.is_some() || self.unrecorded
    }

    fn set_game(&mut self, picked: PathBuf) {
        let dir = game::resolve(&picked);
        self.check = game::check(&dir);
        self.record = Record::read(&dir);
        self.unrecorded = install::unrecorded(&dir);
        self.settings = install::settings_in(&dir);
        self.game = Some(dir);
    }

    fn go_to(&mut self, page: Page) {
        self.page = page;
        self.chosen = 0;
        self.first = 0;
    }

    /// Installs, or (`removing`) uninstalls, on a thread of its own; or
    /// starts again with administrator rights where the game's folder needs
    /// them.
    fn start(&mut self, removing: bool) {
        let Some(game) = self.game.clone() else { return };
        if !game::writable(&game) {
            let mut args = format!("--game \"{}\" --go", game.display());
            if removing {
                args += " --uninstall";
                if self.keep_settings {
                    args += " --keep-settings";
                }
            }
            match install::run_as_administrator(&args) {
                Ok(()) => self.close = true,
                Err(e) => self.go_to(Page::Failed(format!("The game's folder needs administrator rights, and {e}."))),
            }
            return;
        }
        let progress = Arc::new(Progress::default());
        let outcome: Outcome = Arc::default();
        let (job_progress, job_outcome) = (progress.clone(), outcome.clone());
        let (payload, settings, keep) = (self.payload.clone(), self.settings, self.keep_settings);
        std::thread::spawn(move || {
            let result = match (removing, payload) {
                (true, _) => install::uninstall(&game, keep, &job_progress).map(|()| Vec::new()),
                (false, Some(payload)) => install::install(&game, &payload, &settings, &job_progress),
                (false, None) => Err(anyhow::anyhow!("this installer has no files")),
            };
            *job_outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.map_err(|e| format!("{e:#}")));
        });
        self.job = Some((progress, outcome));
        self.go_to(Page::Working { removing });
    }

    /// Takes in a finished job.
    fn poll(&mut self) {
        let Some((_, outcome)) = &self.job else { return };
        let Some(result) = outcome.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        self.job = None;
        let removing = matches!(self.page, Page::Working { removing: true });
        if let Some(game) = self.game.clone() {
            self.record = Record::read(&game);
            self.unrecorded = install::unrecorded(&game);
        }
        self.go_to(match result {
            Ok(_) if removing => Page::Removed,
            Ok(notes) => Page::Done(notes),
            Err(e) => Page::Failed(e),
        });
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::Browse => {
                if let Some(dir) = pick_folder() {
                    self.set_game(dir);
                    self.chosen = 0;
                }
            }
            Act::Next => self.go_to(if self.installed() { Page::Installed } else { Page::Ready }),
            Act::Back => self.go_to(match (self.installed(), &self.payload) {
                (true, _) => Page::Installed,
                (false, None) => Page::Bare,
                (false, Some(_)) => Page::Locate,
            }),
            Act::KeepSettings => self.keep_settings = !self.keep_settings,
            Act::Install => self.start(false),
            Act::Uninstall => self.start(true),
            Act::Launch => {
                install::launch_game();
                self.close = true;
            }
            Act::Close => self.close = true,
        }
    }

    fn view(&self) -> View {
        let folder = self.game.as_ref().map(|dir| dir.display().to_string());
        let close = Item::Action { label: "Close", act: Act::Close };
        let line = |text: &str| (text.to_owned(), false);
        let mut view = View { heading: "", items: Vec::new(), lines: Vec::new(), progress: None };
        match &self.page {
            Page::Locate => {
                view.heading = "GAME FOLDER";
                view.lines.push(line(folder.as_deref().unwrap_or("Not found. Choose the folder NieRAutomata.exe is in.")));
                view.lines.extend(self.check.problems.iter().map(|problem| (problem.clone(), true)));
                view.lines.extend(self.check.warnings.iter().map(|warning| line(warning)));
                if self.installed() {
                    view.lines.push(line("The remaster is already installed here."));
                }
                if folder.is_some() && self.check.ok() {
                    view.items.push(Item::Action { label: "Next", act: Act::Next });
                }
                view.items.push(Item::Action { label: "Change folder", act: Act::Browse });
                view.items.push(close);
            }
            Page::Ready => {
                view.heading = "INSTALL";
                view.lines.extend(folder.as_deref().map(line));
                view.lines.push(line("You can change the settings in game with F1."));
                view.items = vec![Item::Action { label: "Install", act: Act::Install }, Item::Action { label: "Back", act: Act::Back }];
            }
            Page::Working { removing } => {
                view.heading = if *removing { "UNINSTALLING" } else { "INSTALLING" };
                if let Some((progress, _)) = &self.job {
                    let doing = progress.doing.lock().unwrap_or_else(|e| e.into_inner()).rsplit('/').next().unwrap_or_default().to_owned();
                    view.lines.push(line(&doing));
                    view.progress = Some((progress.done.load(Ordering::Relaxed) as f32 / 1000.0, doing));
                }
            }
            Page::Done(notes) => {
                view.heading = "INSTALLED";
                view.lines.push(line("Press F1 in game for settings, F2 for mods."));
                view.lines.extend(notes.iter().map(|note| line(note)));
                view.items = vec![Item::Action { label: "Launch game", act: Act::Launch }, close];
            }
            Page::Installed => {
                view.heading = "INSTALLED";
                view.lines.push(line(&match &self.record {
                    Some(record) => format!("Remaster {}", record.version),
                    None => "Installed without this installer.".to_owned(),
                }));
                view.lines.extend(folder.as_deref().map(line));
                if let Some(payload) = &self.payload {
                    let same = self.record.as_ref().is_some_and(|record| record.version == payload.version);
                    if !same {
                        view.lines.push(line(&format!("This installer: {}", payload.version)));
                    }
                    view.items.push(Item::Action { label: if same { "Repair" } else { "Update" }, act: Act::Install });
                }
                view.items.push(Item::Action { label: "Uninstall", act: Act::Uninstall });
                view.items.push(Item::Toggle { label: "Keep settings", on: self.keep_settings, act: Act::KeepSettings });
                view.items.push(close);
            }
            Page::Removed => {
                view.heading = "UNINSTALLED";
                view.lines.push(line("The game is back to how it was."));
                view.items.push(close);
            }
            Page::Failed(why) => {
                view.heading = "ERROR";
                view.lines.push((why.clone(), true));
                view.items = vec![Item::Action { label: "Back", act: Act::Back }, close];
            }
            Page::Bare => {
                view.heading = "ERROR";
                view.lines.push(("This installer has no files.".to_owned(), true));
                view.items.push(close);
            }
        }
        view
    }

    fn ui(&mut self, root: &mut egui::Ui) {
        self.poll();
        use egui::Key;
        let (up, down, left, right, accept) = root.input(|input| {
            (
                input.key_pressed(Key::ArrowUp) || input.key_pressed(Key::W),
                input.key_pressed(Key::ArrowDown) || input.key_pressed(Key::S),
                input.key_pressed(Key::ArrowLeft) || input.key_pressed(Key::A),
                input.key_pressed(Key::ArrowRight) || input.key_pressed(Key::D),
                input.key_pressed(Key::Enter) || input.key_pressed(Key::Space),
            )
        });
        style::paper(root.painter(), root.max_rect());
        let view = self.view();
        let mut act = None;
        egui::Frame::NONE.inner_margin(egui::Margin::symmetric(MARGIN.0, MARGIN.1)).show(root, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            style::title(ui, "REMASTER");
            if let Some(payload) = &self.payload {
                let at = egui::pos2(ui.max_rect().right(), ui.min_rect().top() + 22.0);
                ui.painter().text(at, egui::Align2::RIGHT_CENTER, format!("v{}", payload.version), egui::FontId::proportional(12.0), style::INK.gamma_multiply(0.6));
            }
            style::heading(ui, view.heading);

            // The lines at the bottom, laid out first to know their room.
            let width = ui.available_width();
            let galleys: Vec<_> = view
                .lines
                .iter()
                .map(|(text, alert)| {
                    let color = if *alert { style::ALERT } else { style::INK };
                    (ui.painter().layout(text.clone(), egui::FontId::proportional(TEXT), color, width - 4.0), color)
                })
                .collect();
            let bar = if view.progress.is_some() { 24.0 } else { 0.0 };
            let below = if galleys.is_empty() && bar == 0.0 { 0.0 } else { 10.0 + bar + galleys.iter().map(|(g, _)| g.size().y + LINE_GAP).sum::<f32>() };

            // As many rows as fit above them, from the first that keeps the
            // chosen one in sight.
            let items = &view.items;
            let fit = (((ui.available_height() - below - 8.0) / style::ROW_STEP).floor() as usize).max(1);
            if !items.is_empty() {
                let count = items.len();
                let mut chosen = self.chosen.min(count - 1);
                if down {
                    chosen = (chosen + 1) % count;
                }
                if up {
                    chosen = (chosen + count - 1) % count;
                }
                self.chosen = chosen;
                self.first = self.first.min(chosen).max((chosen + 1).saturating_sub(fit)).min(count.saturating_sub(fit));
            }
            let (top, edge) = (ui.cursor().top(), ui.max_rect().right());
            let shown = self.first..(self.first + fit).min(items.len());
            for (i, item) in items.iter().enumerate().skip(shown.start).take(shown.len()) {
                let chosen = i == self.chosen;
                let response = match item {
                    Item::Toggle { label, on, act: does } => {
                        let response = style::toggle(ui, label, *on, chosen, true);
                        if response.clicked() || (chosen && (accept || left || right)) {
                            act = Some(*does);
                        }
                        response
                    }
                    Item::Action { label, act: does } => {
                        let response = style::action(ui, label, chosen);
                        if response.clicked() || (chosen && accept) {
                            act = Some(*does);
                        }
                        response
                    }
                };
                if response.hovered() && ui.input(|input| input.pointer.is_moving()) {
                    self.chosen = i;
                }
            }
            // Where there are more rows than fit, a bar beside them.
            if shown.len() < items.len() {
                let beside = egui::Rect::from_min_max(egui::pos2(edge + 8.0, top + 4.0), egui::pos2(edge + 12.0, ui.cursor().top() - 4.0));
                style::scroll_bar(ui.painter(), beside, shown.start as f32 / items.len() as f32, shown.end as f32 / items.len() as f32);
            }

            if below > 0.0 {
                ui.add_space((ui.available_height() - below).max(8.0));
                let (rule, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
                ui.painter().line_segment([rule.left_top(), rule.right_top()], egui::Stroke::new(1.0, style::INK));
                if let Some((share, _)) = &view.progress {
                    progress_bar(ui, *share);
                }
                for (galley, color) in galleys {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, galley.size().y + LINE_GAP), egui::Sense::hover());
                    ui.painter().galley(rect.left_top() + egui::vec2(2.0, 0.0), galley, color);
                }
            }
        });
        if let Some(act) = act {
            self.act(act);
        }
    }
}

/// A flat bar, filled to `share`.
fn progress_bar(ui: &mut egui::Ui, share: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 16.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, egui::CornerRadius::ZERO, style::BAR);
    let filled = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * share.clamp(0.0, 1.0), rect.height()));
    ui.painter().rect_filled(filled, egui::CornerRadius::ZERO, style::INK);
    ui.add_space(8.0);
}

/// Windows' own folder picker.
fn pick_folder() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dialog.SetTitle(w!("Choose NieR:Automata's folder (the one NieRAutomata.exe is in)"));
        // Err when the player cancels.
        dialog.Show(None).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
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
                    .with_title("NieR:Automata Remaster - Setup")
                    .with_inner_size(winit::dpi::LogicalSize::new(SIZE.0, SIZE.1))
                    .with_resizable(false),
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
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .context("no GPU that can draw to a window")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("na-installer"),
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
        style::install_fonts(&egui);
        let input = egui_winit::State::new(egui.clone(), egui::ViewportId::ROOT, &window, None, None, None);
        let painter = egui_wgpu::Renderer::new(&device, format, egui_wgpu::RendererOptions { msaa_samples: 1, depth_stencil_format: None, dithering: false, ..Default::default() });
        Ok(Stage { window, surface, config, device, queue, egui, input, painter })
    }

    /// Draws one frame. Returns how long egui can wait before it wants
    /// another.
    fn redraw(&mut self, setup: &mut Setup) -> Duration {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return Duration::ZERO;
            }
            _ => return Duration::from_millis(100),
        };
        let raw_input = self.input.take_egui_input(&self.window);
        let output = self.egui.run_ui(raw_input, |ui| setup.ui(ui));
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
                    label: Some("installer"),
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
        output.viewport_output.get(&egui::ViewportId::ROOT).map_or(Duration::from_secs(1), |viewport| viewport.repaint_delay)
    }
}

struct App {
    setup: Setup,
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

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(stage) = self.stage.as_mut() else { return };
        if stage.input.on_window_event(&stage.window, &event).repaint {
            stage.window.request_redraw();
        }
        match event {
            // Not while files are being written.
            WindowEvent::CloseRequested if self.setup.job.is_none() => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                let mut wait = stage.redraw(&mut self.setup);
                if self.setup.close && self.setup.job.is_none() {
                    return event_loop.exit();
                }
                if self.setup.job.is_some() {
                    wait = wait.min(Duration::from_millis(33));
                }
                if wait.is_zero() {
                    stage.window.request_redraw();
                } else if wait < Duration::from_secs(60) {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + wait));
                } else {
                    event_loop.set_control_flow(ControlFlow::Wait);
                }
            }
            _ => {}
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        if let (winit::event::StartCause::ResumeTimeReached { .. }, Some(stage)) = (cause, &self.stage) {
            stage.window.request_redraw();
        }
    }
}

fn main() {
    let run = || -> Result<()> {
        let event_loop = EventLoop::new()?;
        let mut app = App { setup: Setup::new(), stage: None, error: None };
        event_loop.run_app(&mut app)?;
        app.error.map_or(Ok(()), Err)
    };
    let ran = run();
    install::remove_self_later();
    if let Err(e) = ran {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        unsafe {
            MessageBoxW(None, &HSTRING::from(format!("{e:#}")), &HSTRING::from("NieR:Automata Remaster - Setup"), MB_OK | MB_ICONERROR);
        }
    }
}
