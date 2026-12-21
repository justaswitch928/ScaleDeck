#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui;
use libloading::Library;
use scaledeck_core::{enumerate_windows, CaptureTarget, CoreConfig, CoreResult};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_F10,
};
use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY};

const HOTKEY_TOGGLE_OVERLAY: i32 = 1;
const HOTKEY_TOGGLE_OVERLAY_F10: i32 = 2;

type StartOverlayFn = unsafe extern "C" fn(CoreConfig) -> u64;
type StopOverlayFn = unsafe extern "C" fn(u64) -> i32;
type WaitOverlayFn = unsafe extern "C" fn(u64) -> CoreResult;

struct CoreApi {
    _library: Library,
    start_overlay: StartOverlayFn,
    stop_overlay: StopOverlayFn,
    wait_overlay: WaitOverlayFn,
}

impl CoreApi {
    fn load() -> Result<Arc<Self>, String> {
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let directory = executable
            .parent()
            .ok_or_else(|| "The executable directory could not be determined.".to_owned())?;
        let path = directory.join("scaledeck_core.dll");
        let library = unsafe { Library::new(&path) }.map_err(|error| {
            format!(
                "Could not load {}: {}",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("scaledeck_core.dll"),
                error
            )
        })?;
        let start_overlay = unsafe {
            *library
                .get::<StartOverlayFn>(b"scaledeck_overlay_start\0")
                .map_err(|error| error.to_string())?
        };
        let stop_overlay = unsafe {
            *library
                .get::<StopOverlayFn>(b"scaledeck_overlay_stop\0")
                .map_err(|error| error.to_string())?
        };
        let wait_overlay = unsafe {
            *library
                .get::<WaitOverlayFn>(b"scaledeck_overlay_wait\0")
                .map_err(|error| error.to_string())?
        };
        Ok(Arc::new(Self {
            _library: library,
            start_overlay,
            stop_overlay,
            wait_overlay,
        }))
    }

    fn start(&self, config: CoreConfig) -> u64 {
        unsafe { (self.start_overlay)(config) }
    }

    fn stop(&self, session_id: u64) {
        unsafe {
            (self.stop_overlay)(session_id);
        }
    }

    fn wait(&self, session_id: u64) -> Result<(), String> {
        let result = unsafe { (self.wait_overlay)(session_id) };
        if result.status == 0 {
            return Ok(());
        }
        let message_length = result
            .message
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(result.message.len());
        let message = String::from_utf8_lossy(&result.message[..message_length]).into_owned();
        if message.is_empty() {
            Err(format!("Render engine returned status {}.", result.status))
        } else {
            Err(message)
        }
    }
}

enum GlobalHotkeyEvent {
    Launch,
    RegistrationFailed(String),
}

fn spawn_global_hotkey_thread(
    ctx: egui::Context,
    events: mpsc::Sender<GlobalHotkeyEvent>,
    shutdown: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
    active_session: Arc<Mutex<Option<(u64, Arc<CoreApi>)>>>,
) -> JoinHandle<()> {
    thread::spawn(move || unsafe {
        let mut message = MSG::default();
        let mut last_hotkey_at: Option<Instant> = None;
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_REMOVE);
        if let Err(error) = RegisterHotKey(
            None,
            HOTKEY_TOGGLE_OVERLAY,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            b'S' as u32,
        ) {
            let _ = events.send(GlobalHotkeyEvent::RegistrationFailed(error.to_string()));
            ctx.request_repaint();
            return;
        }
        if let Err(error) = RegisterHotKey(
            None,
            HOTKEY_TOGGLE_OVERLAY_F10,
            MOD_NOREPEAT,
            VK_F10.0 as u32,
        ) {
            let _ = UnregisterHotKey(None, HOTKEY_TOGGLE_OVERLAY);
            let _ = events.send(GlobalHotkeyEvent::RegistrationFailed(error.to_string()));
            ctx.request_repaint();
            return;
        }

        while !shutdown.load(Ordering::Relaxed) {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).into() {
                if message.message != WM_HOTKEY {
                    continue;
                }
                let hotkey_at = Instant::now();
                if last_hotkey_at.is_some_and(|previous| {
                    hotkey_at.saturating_duration_since(previous) < Duration::from_millis(400)
                }) {
                    continue;
                }
                last_hotkey_at = Some(hotkey_at);
                if active
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    if events.send(GlobalHotkeyEvent::Launch).is_err() {
                        active.store(false, Ordering::Release);
                    }
                } else {
                    stop_requested.store(true, Ordering::Release);
                    if let Ok(session_guard) = active_session.lock() {
                        if let Some((session_id, core_api)) = session_guard.as_ref() {
                            core_api.stop(*session_id);
                        }
                    }
                    active.store(false, Ordering::Release);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                }
                ctx.request_repaint();
            }
            thread::sleep(Duration::from_millis(4));
        }

        let _ = UnregisterHotKey(None, HOTKEY_TOGGLE_OVERLAY);
        let _ = UnregisterHotKey(None, HOTKEY_TOGGLE_OVERLAY_F10);
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpscalingMode {
    Bilinear,
    SharpCas,
}

impl UpscalingMode {
    fn shader_value(self) -> u32 {
        match self {
            Self::Bilinear => 0,
            Self::SharpCas => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct AppConfig {
    mode: UpscalingMode,
    sharpness: f32,
    fps_limit: u32,
    vsync: bool,
    keep_aspect: bool,
    frame_gen: bool,
    show_hud: bool,
    allow_recording: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mode: UpscalingMode::SharpCas,
            sharpness: 0.50,
            fps_limit: 100,
            vsync: true,
            keep_aspect: true,
            frame_gen: false,
            show_hud: true,
            allow_recording: false,
        }
    }
}

impl AppConfig {
    fn load(path: &std::path::Path) -> Self {
        let Ok(contents) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let mut config = Self::default();
        if let Some(mode) = json_scalar(&contents, "mode") {
            config.mode = match mode.trim_matches('"') {
                "bilinear" => UpscalingMode::Bilinear,
                "sharp_cas" | "cas" => UpscalingMode::SharpCas,
                _ => config.mode,
            };
        }
        if let Some(value) =
            json_scalar(&contents, "sharpness").and_then(|value| value.parse::<f32>().ok())
        {
            if value.is_finite() {
                config.sharpness = value.clamp(0.0, 1.0);
            }
        }
        if let Some(value) =
            json_scalar(&contents, "fps_limit").and_then(|value| value.parse::<u32>().ok())
        {
            config.fps_limit = value.min(1000);
        }
        if let Some(value) = json_scalar(&contents, "vsync").and_then(parse_json_bool) {
            config.vsync = value;
        }
        if let Some(value) = json_scalar(&contents, "keep_aspect").and_then(parse_json_bool) {
            config.keep_aspect = value;
        }
        if let Some(value) = json_scalar(&contents, "frame_gen").and_then(parse_json_bool) {
            config.frame_gen = value;
        }
        if let Some(value) = json_scalar(&contents, "show_hud").and_then(parse_json_bool) {
            config.show_hud = value;
        }
        if let Some(value) = json_scalar(&contents, "allow_recording").and_then(parse_json_bool) {
            config.allow_recording = value;
        }
        config
    }

    fn save(self, path: &std::path::Path) -> std::io::Result<()> {
        let mode = match self.mode {
            UpscalingMode::Bilinear => "bilinear",
            UpscalingMode::SharpCas => "sharp_cas",
        };
        let contents = format!(
            "{{\n  \"mode\": \"{}\",\n  \"sharpness\": {:.3},\n  \"fps_limit\": {},\n  \"vsync\": {},\n  \"keep_aspect\": {},\n  \"frame_gen\": {},\n  \"show_hud\": {},\n  \"allow_recording\": {}\n}}\n",
            mode,
            self.sharpness,
            self.fps_limit,
            self.vsync,
            self.keep_aspect,
            self.frame_gen,
            self.show_hud,
            self.allow_recording
        );
        std::fs::write(path, contents)
    }
}

fn json_scalar<'a>(contents: &'a str, key: &str) -> Option<&'a str> {
    let marker = format!("\"{}\"", key);
    let after_key = contents.split_once(&marker)?.1.trim_start();
    let after_colon = after_key.strip_prefix(':')?.trim_start();
    if let Some(quoted) = after_colon.strip_prefix('"') {
        return quoted.split_once('"').map(|(value, _)| value);
    }
    Some(
        after_colon
            .split(|character: char| {
                character == ',' || character == '}' || character.is_whitespace()
            })
            .next()?,
    )
}

fn parse_json_bool(value: &str) -> Option<bool> {
    match value.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn config_path() -> std::path::PathBuf {
    let executable =
        std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("scaledeck.exe"));
    executable
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("scaledeck_config.json")
}

struct ScaleDeckApp {
    targets: Vec<CaptureTarget>,
    selected_hwnd: Option<isize>,
    mode: UpscalingMode,
    sharpness: f32,
    fps_limit: u32,
    keep_aspect_ratio: bool,
    vsync: bool,
    frame_gen: bool,
    show_hud: bool,
    allow_recording: bool,
    running: bool,
    stopping: bool,
    active_session: Option<(u64, Arc<CoreApi>)>,
    completion_rx: Option<Receiver<Result<(), String>>>,
    worker: Option<JoinHandle<()>>,
    hotkey_rx: Receiver<GlobalHotkeyEvent>,
    hotkey_worker: Option<JoinHandle<()>>,
    hotkey_shutdown: Arc<AtomicBool>,
    hotkey_active: Arc<AtomicBool>,
    hotkey_stop_requested: Arc<AtomicBool>,
    active_session_shared: Arc<Mutex<Option<(u64, Arc<CoreApi>)>>>,
    core_api: Option<Arc<CoreApi>>,
    config_path: std::path::PathBuf,
    saved_config: AppConfig,
    status: String,
    error: Option<String>,
}

impl ScaleDeckApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.window_fill = egui::Color32::from_rgb(19, 21, 27);
        style.visuals.panel_fill = egui::Color32::from_rgb(19, 21, 27);
        style.visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(29, 32, 40);
        style.visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(38, 42, 52);
        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(52, 58, 72);
        style.visuals.widgets.active.bg_fill = egui::Color32::from_rgb(72, 103, 224);
        style.visuals.selection.bg_fill = egui::Color32::from_rgb(76, 112, 238);
        cc.egui_ctx.set_style(style);

        let (hotkey_tx, hotkey_rx) = mpsc::channel();
        let hotkey_shutdown = Arc::new(AtomicBool::new(false));
        let hotkey_active = Arc::new(AtomicBool::new(false));
        let hotkey_stop_requested = Arc::new(AtomicBool::new(false));
        let active_session_shared = Arc::new(Mutex::new(None));
        let hotkey_worker = spawn_global_hotkey_thread(
            cc.egui_ctx.clone(),
            hotkey_tx,
            Arc::clone(&hotkey_shutdown),
            Arc::clone(&hotkey_active),
            Arc::clone(&hotkey_stop_requested),
            Arc::clone(&active_session_shared),
        );

        let config_path = config_path();
        let loaded_config = AppConfig::load(&config_path);
        let (core_api, core_error) = match CoreApi::load() {
            Ok(core_api) => (Some(core_api), None),
            Err(message) => (None, Some(message)),
        };
        let config_write_error = loaded_config.save(&config_path).err();
        let targets = enumerate_windows();
        let selected_hwnd = targets.first().map(|target| target.hwnd);
        let mut app = Self {
            targets,
            selected_hwnd,
            mode: loaded_config.mode,
            sharpness: loaded_config.sharpness,
            fps_limit: loaded_config.fps_limit,
            keep_aspect_ratio: loaded_config.keep_aspect,
            vsync: loaded_config.vsync,
            frame_gen: loaded_config.frame_gen,
            show_hud: loaded_config.show_hud,
            allow_recording: loaded_config.allow_recording,
            running: false,
            stopping: false,
            active_session: None,
            completion_rx: None,
            worker: None,
            hotkey_rx,
            hotkey_worker: Some(hotkey_worker),
            hotkey_shutdown,
            hotkey_active,
            hotkey_stop_requested,
            active_session_shared,
            core_api,
            config_path,
            saved_config: loaded_config,
            status: "Ready to scale".to_owned(),
            error: core_error.or_else(|| config_write_error.map(|error| error.to_string())),
        };
        if app.error.is_some() && app.core_api.is_none() {
            app.status = "The render engine is unavailable.".to_owned();
        }
        app
    }

    fn refresh_targets(&mut self) {
        let previous = self.selected_hwnd;
        self.targets = enumerate_windows();
        self.selected_hwnd = previous
            .filter(|hwnd| self.targets.iter().any(|target| target.hwnd == *hwnd))
            .or_else(|| self.targets.first().map(|target| target.hwnd));
    }

    fn start_overlay(&mut self, ctx: &egui::Context) {
        if self.running || self.stopping {
            self.hotkey_active.store(false, Ordering::Release);
            return;
        }
        let Some(target_hwnd) = self.selected_hwnd else {
            self.hotkey_active.store(false, Ordering::Release);
            self.error = Some("Select a target window first.".to_owned());
            return;
        };
        let Some(core_api) = self.core_api.as_ref().cloned() else {
            self.hotkey_active.store(false, Ordering::Release);
            self.error = Some("scaledeck_core.dll is not available.".to_owned());
            return;
        };
        let config = CoreConfig {
            target_hwnd,
            mode: self.mode.shader_value(),
            sharpness: self.sharpness,
            keep_aspect_ratio: u32::from(self.keep_aspect_ratio),
            fps_limit: self.fps_limit,
            vsync: u32::from(self.vsync),
            frame_gen: u32::from(self.frame_gen),
            show_hud: u32::from(self.show_hud),
            allow_recording: u32::from(self.allow_recording),
        };
        let session_id = core_api.start(config);
        if session_id == 0 {
            self.hotkey_active.store(false, Ordering::Release);
            self.error = Some("Could not start the scaledeck_core render session.".to_owned());
            return;
        }
        if let Ok(mut active_session) = self.active_session_shared.lock() {
            *active_session = Some((session_id, Arc::clone(&core_api)));
        }
        self.hotkey_active.store(true, Ordering::Release);
        let worker_api = Arc::clone(&core_api);
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = worker_api.wait(session_id);
            let _ = tx.send(result);
        });
        self.active_session = Some((session_id, core_api));
        self.completion_rx = Some(rx);
        self.worker = Some(worker);
        self.running = true;
        self.stopping = false;
        self.status = "Overlay is active. Press Stop or Ctrl + Alt + S / F10.".to_owned();
        self.error = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    fn request_stop(&mut self) {
        if let Some((session_id, core_api)) = &self.active_session {
            core_api.stop(*session_id);
        }
        self.stopping = true;
        self.status = "Stopping overlay...".to_owned();
    }

    fn current_config(&self) -> AppConfig {
        AppConfig {
            mode: self.mode,
            sharpness: self.sharpness,
            fps_limit: self.fps_limit,
            vsync: self.vsync,
            keep_aspect: self.keep_aspect_ratio,
            frame_gen: self.frame_gen,
            show_hud: self.show_hud,
            allow_recording: self.allow_recording,
        }
    }

    fn save_config_if_changed(&mut self) {
        let current = self.current_config();
        if current == self.saved_config {
            return;
        }
        match current.save(&self.config_path) {
            Ok(()) => {
                self.saved_config = current;
                if self
                    .error
                    .as_ref()
                    .is_some_and(|message| message.starts_with("Could not save settings:"))
                {
                    self.error = None;
                }
            }
            Err(error) => {
                self.error = Some(format!("Could not save settings: {}", error));
            }
        }
    }

    fn finish_worker(&mut self, result: Result<(), String>, ctx: &egui::Context) {
        self.running = false;
        self.stopping = false;
        self.active_session = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.completion_rx = None;
        if let Ok(mut active_session) = self.active_session_shared.lock() {
            *active_session = None;
        }
        self.hotkey_stop_requested.store(false, Ordering::Release);
        self.hotkey_active.store(false, Ordering::Release);
        match result {
            Ok(()) => {
                self.status = "Overlay stopped. Ready to scale again.".to_owned();
                self.error = None;
            }
            Err(message) => {
                self.status = "Overlay could not start or stopped unexpectedly.".to_owned();
                self.error = Some(message);
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn draw_target_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("TARGET WINDOW")
                    .strong()
                    .size(11.0)
                    .color(egui::Color32::from_rgb(154, 164, 185)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Refresh").clicked() {
                    self.refresh_targets();
                }
            });
        });
        let selected_text = self
            .selected_hwnd
            .and_then(|hwnd| self.targets.iter().find(|target| target.hwnd == hwnd))
            .map(target_label)
            .unwrap_or_else(|| "No target window found".to_owned());
        egui::ComboBox::from_id_salt("target_window")
            .selected_text(selected_text)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for target in &self.targets {
                    ui.selectable_value(
                        &mut self.selected_hwnd,
                        Some(target.hwnd),
                        target_label(target),
                    );
                }
            });
    }

    fn draw_fps_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("FPS LIMIT")
                    .strong()
                    .size(11.0)
                    .color(egui::Color32::from_rgb(154, 164, 185)),
            );
            ui.add_space(8.0);
            ui.add(
                egui::DragValue::new(&mut self.fps_limit)
                    .range(0..=1000)
                    .speed(1)
                    .suffix(" fps"),
            );
        });
        ui.horizontal(|ui| {
            for (label, value) in [("60", 60), ("100", 100), ("144", 144), ("Unlimited (0)", 0)] {
                let selected = self.fps_limit == value;
                if ui.selectable_label(selected, label).clicked() {
                    self.fps_limit = value;
                }
            }
        });
    }
}

fn target_label(target: &CaptureTarget) -> String {
    format!("{}  ({}x{})", target.title, target.width, target.height)
}

impl eframe::App for ScaleDeckApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(receiver) = &self.completion_rx {
            match receiver.try_recv() {
                Ok(result) => self.finish_worker(result, ctx),
                Err(mpsc::TryRecvError::Disconnected) => self.finish_worker(
                    Err("Overlay worker exited without a result.".to_owned()),
                    ctx,
                ),
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        while let Ok(event) = self.hotkey_rx.try_recv() {
            match event {
                GlobalHotkeyEvent::Launch => self.start_overlay(ctx),
                GlobalHotkeyEvent::RegistrationFailed(message) => {
                    self.status = "Global hotkeys could not be registered.".to_owned();
                    self.error = Some(message);
                }
            }
        }
        if self.hotkey_stop_requested.swap(false, Ordering::AcqRel) && self.running {
            self.request_stop();
        }
        if self.running {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("ScaleDeck")
                        .size(25.0)
                        .strong()
                        .color(egui::Color32::from_rgb(239, 242, 250)),
                );
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("WINDOW UPSCALER")
                        .size(10.0)
                        .strong()
                        .color(egui::Color32::from_rgb(119, 135, 174)),
                );
            });
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("Real-time GPU scaling for your selected window")
                    .size(12.0)
                    .color(egui::Color32::from_rgb(143, 151, 170)),
            );
            ui.add_space(13.0);

            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(25, 28, 35))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    self.draw_target_row(ui);
                    ui.add_space(13.0);
                    ui.label(
                        egui::RichText::new("UPSCALING MODE")
                            .strong()
                            .size(11.0)
                            .color(egui::Color32::from_rgb(154, 164, 185)),
                    );
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.mode, UpscalingMode::Bilinear, "Bilinear");
                        ui.selectable_value(&mut self.mode, UpscalingMode::SharpCas, "Sharp CAS");
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Sharpness").size(12.0));
                        ui.add(
                            egui::Slider::new(&mut self.sharpness, 0.0..=1.0)
                                .show_value(true)
                                .fixed_decimals(2),
                        );
                    });
                    ui.add_space(8.0);
                    self.draw_fps_controls(ui);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.keep_aspect_ratio, "Keep Aspect Ratio");
                        ui.checkbox(&mut self.vsync, "VSync (Monitor Sync)");
                    });
                    ui.add_space(9.0);
                    ui.label(
                        egui::RichText::new("FRAME GENERATION")
                            .strong()
                            .size(11.0)
                            .color(egui::Color32::from_rgb(154, 164, 185)),
                    );
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.frame_gen, false, "Off");
                        ui.selectable_value(&mut self.frame_gen, true, "x2 (Experimental)");
                    });
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.show_hud, "Show FPS Overlay");
                    ui.checkbox(&mut self.allow_recording, "Allow Screen Recording");
                });

            ui.add_space(9.0);
            ui.horizontal(|ui| {
                let indicator = if self.running {
                    egui::Color32::from_rgb(91, 211, 151)
                } else {
                    egui::Color32::from_rgb(105, 116, 140)
                };
                ui.label(
                    egui::RichText::new(if self.running { "?" } else { "?" })
                        .color(indicator)
                        .size(12.0),
                );
                ui.label(
                    egui::RichText::new(&self.status)
                        .size(11.0)
                        .color(egui::Color32::from_rgb(158, 166, 183)),
                );
            });
            if let Some(message) = &self.error {
                ui.label(
                    egui::RichText::new(message)
                        .size(11.0)
                        .color(egui::Color32::from_rgb(239, 111, 117)),
                );
            }
            ui.add_space(7.0);
            let button_text = if self.stopping {
                "Stopping..."
            } else if self.running {
                "Stop"
            } else {
                "Scale  (Ctrl + Alt + S)"
            };
            let button = egui::Button::new(egui::RichText::new(button_text).strong().size(16.0))
                .fill(if self.running {
                    egui::Color32::from_rgb(167, 62, 70)
                } else {
                    egui::Color32::from_rgb(70, 104, 231)
                })
                .min_size(egui::vec2(ui.available_width(), 43.0));
            let response = ui.add_enabled(!self.stopping, button);
            if response.clicked() {
                if self.running {
                    self.request_stop();
                } else {
                    self.start_overlay(ctx);
                }
            }
            if self.running {
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(
                        "Restore this window from the taskbar to stop the overlay.",
                    )
                    .size(10.0)
                    .color(egui::Color32::from_rgb(123, 133, 153)),
                );
            }
        });
        self.save_config_if_changed();
    }
}

impl Drop for ScaleDeckApp {
    fn drop(&mut self) {
        self.hotkey_shutdown.store(true, Ordering::Release);
        if let Some((session_id, core_api)) = &self.active_session {
            core_api.stop(*session_id);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(hotkey_worker) = self.hotkey_worker.take() {
            let _ = hotkey_worker.join();
        }
    }
}

fn main() -> eframe::Result {
    let icon = image::load_from_memory(include_bytes!("../assets/icon.jpg"))
        .expect("failed to load embedded application icon")
        .to_rgba8();
    let (width, height) = icon.dimensions();
    let icon = egui::IconData {
        rgba: icon.into_raw(),
        width,
        height,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ScaleDeck")
            .with_icon(icon)
            .with_inner_size([460.0, 420.0])
            .with_min_inner_size([440.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ScaleDeck",
        options,
        Box::new(|cc| Ok(Box::new(ScaleDeckApp::new(cc)))),
    )
}
