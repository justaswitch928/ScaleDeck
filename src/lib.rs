pub mod overlay;
pub use overlay::{enumerate_windows, CaptureTarget};

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use overlay::OverlayConfig;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CoreConfig {
    pub target_hwnd: isize,
    pub mode: u32,
    pub sharpness: f32,
    pub keep_aspect_ratio: u32,
    pub fps_limit: u32,
    pub vsync: u32,
    pub frame_gen: u32,
    pub show_hud: u32,
    pub allow_recording: u32,
}

impl From<CoreConfig> for OverlayConfig {
    fn from(config: CoreConfig) -> Self {
        Self {
            target_hwnd: config.target_hwnd,
            mode: config.mode.min(1),
            sharpness: if config.sharpness.is_finite() {
                config.sharpness.clamp(0.0, 1.0)
            } else {
                0.5
            },
            keep_aspect_ratio: config.keep_aspect_ratio != 0,
            fps_limit: config.fps_limit.min(1000),
            vsync: config.vsync != 0,
            frame_gen: config.frame_gen != 0,
            show_hud: config.show_hud != 0,
            allow_recording: config.allow_recording != 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CoreResult {
    pub status: i32,
    pub message: [u8; 256],
}

impl CoreResult {
    fn success() -> Self {
        Self {
            status: 0,
            message: [0; 256],
        }
    }

    fn error(status: i32, message: &str) -> Self {
        let mut result = Self {
            status,
            message: [0; 256],
        };
        let bytes = message.as_bytes();
        let length = bytes.len().min(result.message.len() - 1);
        result.message[..length].copy_from_slice(&bytes[..length]);
        result
    }
}

struct CoreSession {
    stop: Arc<AtomicBool>,
    worker: JoinHandle<Result<(), String>>,
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static SESSIONS: OnceLock<Mutex<HashMap<u64, CoreSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<u64, CoreSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[no_mangle]
pub extern "C" fn scaledeck_overlay_start(config: CoreConfig) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            return 0;
        }
        overlay::reset_stop_requested();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let worker = match thread::Builder::new()
            .name("scaledeck-render".to_owned())
            .spawn(move || overlay::run_overlay(config.into(), &thread_stop))
        {
            Ok(worker) => worker,
            Err(_) => return 0,
        };
        let session = CoreSession { stop, worker };
        match sessions().lock() {
            Ok(mut active) => {
                active.insert(id, session);
                id
            }
            Err(_) => {
                session.stop.store(true, Ordering::Release);
                let _ = session.worker.join();
                0
            }
        }
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn scaledeck_overlay_stop(session_id: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(active) = sessions().lock() else {
            return 0;
        };
        let Some(session) = active.get(&session_id) else {
            return 0;
        };
        overlay::request_stop();
        session.stop.store(true, Ordering::Release);
        1
    }))
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn scaledeck_overlay_wait(session_id: u64) -> CoreResult {
    catch_unwind(AssertUnwindSafe(|| {
        let session = match sessions().lock() {
            Ok(mut active) => active.remove(&session_id),
            Err(_) => return CoreResult::error(3, "Core session registry is unavailable."),
        };
        let Some(session) = session else {
            return CoreResult::error(2, "Overlay session was not found.");
        };
        match session.worker.join() {
            Ok(Ok(())) => CoreResult::success(),
            Ok(Err(message)) => CoreResult::error(1, &message),
            Err(_) => CoreResult::error(4, "Overlay worker panicked."),
        }
    }))
    .unwrap_or_else(|_| CoreResult::error(4, "Core wait operation panicked."))
}
