//! The settings menu, in the game.
//!
//! F1 (or, on a pad, the left stick clicked while Back is held) opens the
//! remake's menu over the game's picture: `na_menu`, the same one the
//! `na_settings` window shows. It is worked like the game's own menus, with
//! the arrow keys or W A S D or the pad, Enter or A to flip a switch, and
//! Escape, B or F1 again to close it. While it is open the game is kept
//! from the keyboard, mouse and pad ([`crate::input`]), so nothing that
//! moves the menu moves the character; the game itself carries on, which is
//! the point: a change shows in the picture behind the menu as it is made.
//!
//! Every change is put into force at once and written to the settings file,
//! so it is still there the next time the game starts.
//!
//! F2 (or the right stick clicked while Back is held) opens the mods' menu
//! the same way ([`na_menu::mods`], [`crate::mods`]): the mods in priority
//! order, turned on and off with Enter or A and moved with Shift and the
//! arrows or the shoulder buttons. Each key also goes from the other menu
//! straight to its own.
//!
//! The menus are drawn with egui on the frame the bridge shares with wgpu
//! at `Present`. For the first seconds of a session a one-line notice says
//! which keys open them.
//!
//! Mods' panels ([`na_menu::panel`], from their scripts) are drawn here too,
//! while neither menu is open. A mod that takes the input keeps the game
//! from it the way the menus do; its focused panel is worked with the arrow
//! keys, Enter and Backspace (W A S D are left to the mod: a photo mode's
//! camera).
//!
//! **The input is either the game's or ours.** It is ours while F1 or F2
//! is open or a mod has taken it ([`Overlay::input_is_ours`]): the game
//! then gets none of it, and a pointer of our own, moved by the mouse as
//! [`crate::pointer`] reads it from Windows, works every menu and panel.
//! Whatever the pointer is on has the mouse: a mod is told so
//! (`on_panel`), and isn't told of the wheel there.

use na_config::Settings;
use na_menu::mods::{Asked, ModsMenu};
use na_menu::{style, Keys, Menu};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Which menu is open.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Open {
    Settings,
    Mods,
}

/// How long the notice of the menu's key is shown at the start of a session.
const NOTICE_FOR: Duration = Duration::from_secs(25);
/// The picture's height in points, whatever it is in pixels: the menu is
/// the same share of the screen at any resolution.
const POINTS_TALL: f32 = 900.0;
/// Points our pointer moves for each of Windows' mouse counts.
const POINTER_SPEED: f32 = 1.0;

pub struct Overlay {
    egui: egui::Context,
    painter: egui_wgpu::Renderer,
    menu: Menu,
    mods: ModsMenu,
    keys: Keys,
    open: Option<Open>,
    /// The settings as changed in the menu and not applied yet: put in
    /// force together, when Apply is chosen.
    draft: Option<Settings>,
    started: Instant,
    last: Instant,
    /// What the last [`Overlay::update`] laid out, for [`Overlay::draw`].
    shapes: Option<(Vec<egui::ClippedPrimitive>, egui::TexturesDelta, f32)>,
    /// The mods' panels this frame, by mod folder.
    screens: Vec<(String, na_script::Screen)>,
    /// Whether a mod has the input.
    capturing: bool,
    /// The keys that work a mod's focused panel.
    panel_keys: Keys,
    /// Which item the keys are on, by mod folder and panel.
    chosen: HashMap<(String, String), usize>,
    /// Our pointer, in points, and whether its button was down.
    pointer: egui::Pos2,
    pressed: bool,
    /// The wheel this frame (notches), and whether the pointer was on a
    /// panel or a menu the last frame.
    wheel: f32,
    on_panel: bool,
}

impl Overlay {
    /// `format` is the frame's, which the menu is drawn onto.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Overlay {
        let egui = egui::Context::default();
        style::install_fonts(&egui);
        let painter = egui_wgpu::Renderer::new(device, format, egui_wgpu::RendererOptions { msaa_samples: 1, depth_stencil_format: None, dithering: false, ..Default::default() });
        let mut menu = Menu::new();
        menu.offer(offered(device));
        Overlay {
            egui,
            painter,
            menu,
            mods: ModsMenu::new(),
            keys: Keys::default(),
            open: None,
            draft: None,
            started: Instant::now(),
            last: Instant::now(),
            shapes: None,
            screens: Vec::new(),
            capturing: false,
            panel_keys: Keys::default(),
            chosen: HashMap::new(),
            pointer: egui::pos2(400.0, 300.0),
            pressed: false,
            wheel: 0.0,
            on_panel: false,
        }
    }

    /// One frame of the menu: reads the keys (if the game is in front,
    /// `focused`), and with the menu open lays it out for a picture of
    /// `size` pixels. Changes are made to a draft, and put into `settings`
    /// when Apply is chosen. Returns whether they were.
    pub fn update(&mut self, focused: bool, size: (u32, u32), settings: &mut Settings) -> bool {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(0.25);
        self.last = now;
        let held = if focused { crate::input::poll() } else { Default::default() };
        crate::scripts::set_keys_live(focused && self.open.is_none());
        let steps = self.keys.steps(held, dt);
        // The mods' panels, and whether one of them has the input.
        self.screens = if self.open.is_none() { crate::scripts::screens() } else { Vec::new() };
        self.capturing = self.screens.iter().any(|(_, screen)| screen.capture);
        crate::input::block(self.open.is_some() || self.capturing);
        self.read_mouse(focused, size);
        crate::pointer::start();
        let asked = if steps.open { Some(Open::Settings) } else if steps.mods { Some(Open::Mods) } else { None };
        if let Some(which) = asked.filter(|which| self.open != Some(*which)) {
            crate::input::block(true);
            self.open = Some(which);
            log!("menu opened ({which:?})");
            // The press that opened it mustn't also close it.
            return self.lay_out(size, settings, Default::default());
        }
        if self.open.is_none() {
            // Only the notices: the menus' keys while it lasts, and the
            // mods'.
            self.shapes = None;
            let panels = self.screens.iter().any(|(_, screen)| !screen.panels.is_empty());
            if self.started.elapsed() < NOTICE_FOR || !crate::scripts::notices().is_empty() || panels {
                let held = if focused && self.capturing { crate::input::poll_panel() } else { Default::default() };
                let panel_steps = self.panel_keys.steps(held, dt);
                self.lay_out(size, settings, panel_steps);
            }
            return false;
        }
        self.lay_out(size, settings, steps)
    }

    fn lay_out(&mut self, size: (u32, u32), settings: &mut Settings, steps: na_menu::Steps) -> bool {
        let pixels_per_point = size.1 as f32 / POINTS_TALL;
        let screen = egui::vec2(size.0 as f32, size.1 as f32) / pixels_per_point;
        self.egui.set_pixels_per_point(pixels_per_point);
        // Our pointer, for the mods' panels, while a mod has the input.
        let mut events = Vec::new();
        let ours = self.input_is_ours();
        if ours {
            let (left, _, _) = crate::input::mouse_buttons();
            events.push(egui::Event::PointerMoved(self.pointer));
            if left != self.pressed {
                events.push(egui::Event::PointerButton { pos: self.pointer, button: egui::PointerButton::Primary, pressed: left, modifiers: Default::default() });
                self.pressed = left;
            }
            if self.wheel != 0.0 {
                events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0.0, self.wheel), phase: egui::TouchPhase::Move, modifiers: Default::default() });
            }
        } else {
            self.pressed = false;
        }
        let mut on_panel = false;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
            time: Some(self.started.elapsed().as_secs_f64()),
            focused: true,
            events,
            ..Default::default()
        };
        let (screens, chosen, capturing, pointer) = (&mut self.screens, &mut self.chosen, self.capturing, self.pointer);
        let mut changed: Vec<(String, String, String, na_menu::panel::Change)> = Vec::new();
        let (open, mut outcome) = (self.open, na_menu::Outcome::default());
        let (rows, pending) = if open == Some(Open::Mods) { (crate::mods::listed(), crate::mods::pending()) } else { (Vec::new(), false) };
        let mut asked = None;
        let (menu, mods) = (&mut self.menu, &mut self.mods);
        let draft = self.draft.get_or_insert(*settings);
        let applied_now = *settings;
        let output = self.egui.run_ui(input, |ui| {
            // Docked: along the left edge, the screen's full height.
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(na_menu::SIZE.0, screen.y));
            match open {
                Some(which) => {
                    let mut panel = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    match which {
                        Open::Settings => outcome = menu.ui(&mut panel, draft, steps, true, &[], Some(&applied_now)),
                        Open::Mods => (asked, outcome.close) = mods.ui(&mut panel, &rows, crate::mods::dumping(), pending, steps),
                    }
                    ui.painter().line_segment([rect.right_top(), rect.right_bottom()], egui::Stroke::new(2.0, style::INK));
                    on_panel = rect.contains(pointer);
                    na_menu::panel::pointer(ui.painter(), pointer);
                    if let Some((fps, latency)) = crate::pace::shown() {
                        // With our presenter on, what is on screen, then the
                        // game's own.
                        let rate = match crate::pace::on_screen() {
                            Some(screen) => format!("{screen:.0} FPS        GAME {fps:.0}"),
                            None => format!("{fps:.0} FPS"),
                        };
                        let text = match latency {
                            Some(ms) => format!("{rate}        LATENCY {ms:.1} MS"),
                            None => rate,
                        };
                        style::corner_notice(ui.painter(), egui::pos2(screen.x - 24.0, 24.0), &text);
                    }
                }
                None => {
                    // The mods' panels: the keys work the focused panel of
                    // the first mod that has the input.
                    let keyed = screens.iter().find(|(_, screen)| screen.capture).and_then(|(folder, screen)| screen.focus.clone().map(|focus| (folder.clone(), focus)));
                    for (folder, wanted) in screens.iter_mut() {
                        for panel in wanted.panels.iter_mut() {
                            let key = (folder.clone(), panel.id.clone());
                            let has_keys = keyed.as_ref() == Some(&key);
                            let at = chosen.entry(key).or_insert(0);
                            let (changes, rect) = na_menu::panel::ui(ui, screen, panel, at, has_keys.then_some(steps));
                            on_panel |= capturing && rect.contains(pointer);
                            for (id, change) in changes {
                                changed.push((folder.clone(), panel.id.clone(), id, change));
                            }
                        }
                    }
                    if capturing && screens.iter().any(|(_, wanted)| !wanted.panels.is_empty()) {
                        na_menu::panel::pointer(ui.painter(), pointer);
                    }
                    let mut lines = crate::scripts::notices();
                    if self.started.elapsed() < NOTICE_FOR {
                        lines.insert(0, "F1   REMASTER SETTINGS        F2   MODS".to_owned());
                    }
                    for (i, line) in lines.iter().enumerate() {
                        style::notice(ui.painter(), egui::pos2(24.0, 24.0 + 40.0 * i as f32), line);
                    }
                }
            }
        });
        for (folder, panel, id, change) in changed {
            crate::scripts::panel_changed(&folder, &panel, &id, change);
        }
        self.on_panel = on_panel;
        let primitives = self.egui.tessellate(output.shapes, output.pixels_per_point);
        self.shapes = Some((primitives, output.textures_delta, output.pixels_per_point));
        match asked {
            Some(Asked::Toggle(at)) => crate::mods::toggle(at),
            Some(Asked::Move(at, by)) => {
                crate::mods::move_by(at, by);
            }
            Some(Asked::Dump(on)) => crate::mods::set_dumping(on),
            Some(Asked::AllowNative { at, turn_on }) => crate::mods::allow_native(at, turn_on),
            Some(Asked::RevokeNative(at)) => crate::mods::revoke_native(at),
            Some(Asked::Apply) => crate::mods::apply(),
            Some(Asked::Undo) => crate::mods::undo(),
            Some(Asked::SetOption { at, option, set }) => {
                if let Some(folder) = crate::mods::folder(at) {
                    crate::scripts::set_option(&folder, option, set);
                }
            }
            Some(Asked::OpenFolder) => {
                if let Err(e) = std::process::Command::new("explorer").arg(crate::mods::dir()).spawn() {
                    log!("couldn't open the mods folder: {e}");
                }
            }
            None => {}
        }
        if outcome.close {
            self.open = None;
            crate::input::block(false);
            log!("menu closed");
        }
        let mut applied = false;
        if outcome.apply {
            if let Some(draft) = self.draft {
                log!("menu: changes applied");
                *settings = draft;
                applied = true;
            }
        }
        if outcome.undo {
            self.draft = Some(*settings);
        }
        applied
    }

    /// The settings were changed from outside the menu (the settings file,
    /// a mod): a draft with nothing changed in it follows them.
    pub fn settings_changed(&mut self, before: &Settings, now: &Settings) {
        if self.draft.as_ref() == Some(before) {
            self.draft = Some(*now);
        }
    }

    /// Reads the mouse: while the input is ours our pointer moves with it,
    /// and a mod that has the input is told of it.
    fn read_mouse(&mut self, focused: bool, size: (u32, u32)) {
        let (dx, dy, wheel) = crate::pointer::take();
        self.wheel = 0.0;
        if !(focused && self.input_is_ours()) {
            crate::scripts::set_mouse(na_script::Mouse { x: self.pointer.x as f64, y: self.pointer.y as f64, ..Default::default() });
            return;
        }
        let (left, right, middle) = crate::input::mouse_buttons();
        let pixels_per_point = (size.1 as f32 / POINTS_TALL).max(0.1);
        let screen = egui::vec2(size.0 as f32, size.1 as f32) / pixels_per_point;
        // A point per count of Windows' (a pixel per count felt heavy, user
        // 2026-11-15: at 1440p a point is 1.6 pixels).
        let _ = pixels_per_point;
        self.pointer.x = (self.pointer.x + dx * POINTER_SPEED).clamp(0.0, screen.x - 1.0);
        self.pointer.y = (self.pointer.y + dy * POINTER_SPEED).clamp(0.0, screen.y - 1.0);
        self.wheel = wheel;
        // On a panel or a menu, the wheel is its; dragging there isn't looking
        // about either, but the mod is told where the pointer is and decides.
        let on_panel = self.on_panel;
        crate::scripts::set_mouse(na_script::Mouse {
            x: self.pointer.x as f64,
            y: self.pointer.y as f64,
            dx: dx as f64,
            dy: dy as f64,
            wheel: if on_panel { 0.0 } else { wheel as f64 },
            left,
            right,
            middle,
            on_panel,
        });
    }

    /// Whether the input is ours (a menu is open, or a mod has taken it)
    /// rather than the game's.
    pub fn input_is_ours(&self) -> bool {
        self.open.is_some() || self.capturing
    }

    /// Whether F1's or F2's menu is open.
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// True if [`Overlay::draw`] has something to draw this frame.
    pub fn showing(&self) -> bool {
        self.shapes.is_some()
    }

    /// Draws what the last update laid out onto `view`, the frame.
    pub fn draw(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, size: (u32, u32)) {
        let Some((primitives, textures, pixels_per_point)) = self.shapes.take() else { return };
        for (id, delta) in &textures.set {
            self.painter.update_texture(device, queue, *id, delta);
        }
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [size.0, size.1], pixels_per_point };
        // No callbacks are used, so there are no extra command buffers.
        let _ = self.painter.update_buffers(device, queue, encoder, &primitives, &screen);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    multiview_mask: None,
                    label: Some("menu"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        depth_slice: None,
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            self.painter.render(&mut pass, &primitives, &screen);
        }
        for id in &textures.free {
            self.painter.free_texture(id);
        }
    }
}

/// The game's card, as DXGI names it, and its vendor's number: told by the
/// bridge when it finds it ([`set_card`]).
static CARD: std::sync::Mutex<Option<(String, u32)>> = std::sync::Mutex::new(None);

pub fn set_card(name: &str, vendor: u32) {
    *CARD.lock().unwrap_or_else(|e| e.into_inner()) = Some((name.to_owned(), vendor));
}

/// Whether the card is one DLSS runs on: NVIDIA's (0x10de), and an RTX.
/// (Where this is wrong, DLSS falls back to FSR as it starts.)
fn dlss_card() -> bool {
    CARD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(name, vendor)| *vendor == 0x10de && name.contains("RTX"))
}

/// What the menu can offer here: whether the pack has
/// replacement trees or bushes (without, the menu has no rows for them), whether `device` traces
/// rays, and whether DLSS and FSR can be had (the card, and their libraries
/// beside the game).
fn offered(device: &wgpu::Device) -> na_menu::Offered {
    let game = std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)).unwrap_or_default();
    let beside = |name: &str| game.join(name).exists();
    let dlss = na_render::upscale::DLSS_BUILT && dlss_card() && beside("nvngx_dlss.dll");
    let files: Vec<String> = crate::config::pack_dir()
        .and_then(|pack| std::fs::read_dir(pack.join("flora")).ok())
        .map(|dir| dir.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).filter(|name| name.ends_with(".flora")).collect())
        .unwrap_or_default();
    na_menu::Offered {
        trees: files.iter().any(|name| na_formats::flora::is_tree_file(name)),
        bushes: files.iter().any(|name| !na_formats::flora::is_tree_file(name)),
        rays: na_render::rt::supported(device),
        dlss,
        ray_reconstruction: dlss && beside("nvngx_dlssd.dll"),
        fsr: beside("amd_fidelityfx_loader_dx12.dll") && beside("amd_fidelityfx_upscaler_dx12.dll"),
    }
}
