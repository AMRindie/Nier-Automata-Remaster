//! A line-per-event log file: the only window into the bridge while it runs
//! inside the game. Defaults to `na_bridge.log` next to the executable;
//! `NA_BRIDGE_LOG` overrides the path.

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static FILE: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();

pub fn init() {
    START.get_or_init(Instant::now);
    let path = std::env::var_os("NA_BRIDGE_LOG").map(std::path::PathBuf::from).or_else(|| {
        let exe = std::env::current_exe().ok()?;
        Some(exe.parent()?.join("na_bridge.log"))
    });
    if let Some(path) = path {
        *FILE.lock().unwrap_or_else(|e| e.into_inner()) = File::create(path).ok();
    }
}

pub fn write(args: std::fmt::Arguments) {
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f32();
    let line = format!("[{t:>9.3}] {args}");
    if let Some(file) = FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
    // A diagnostics run keeps all of it beside its own records.
    crate::diag::mirror(&line);
}

/// Puts every panic's message, place and stack in the log. One the bridge
/// catches still comes here first; one that can't be caught (in a function
/// that may not unwind) takes the game down right after, and without this
/// the log just stops (2026-11-03: two crashes, 0xc0000409, nothing said).
/// What Rust writes to stderr as the process dies, such as a failed
/// allocation, goes to `na_bridge_stderr.log` beside the log.
pub fn catch_crashes() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let stack = std::backtrace::Backtrace::force_capture();
        let t = START.get_or_init(Instant::now).elapsed().as_secs_f32();
        let line = format!("[{t:>9.3}] panic on thread {:?}: {info}\n{stack}", thread.name().unwrap_or("unnamed"));
        // Not `lock`: the panic may be inside `write`, holding the file.
        if let Ok(mut file) = FILE.try_lock() {
            if let Some(file) = file.as_mut() {
                let _ = writeln!(file, "{line}");
                let _ = file.flush();
            }
        }
    }));
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_path_buf())) else { return };
    if let Ok(file) = File::create(dir.join("na_bridge_stderr.log")) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE};
        // Rust's stderr asks Windows for the handle on every write. The file
        // stays open for the life of the process.
        if unsafe { SetStdHandle(STD_ERROR_HANDLE, HANDLE(file.as_raw_handle())) }.is_ok() {
            std::mem::forget(file);
        }
    }
}

/// Sends what the crates the bridge is built from say through the `log`
/// crate (the renderer, the format readers, wgpu) to the same file. Warnings
/// and errors only: wgpu is talkative below that.
pub fn forward_crates() {
    struct Forward;
    impl ::log::Log for Forward {
        fn enabled(&self, metadata: &::log::Metadata) -> bool {
            metadata.level() <= ::log::Level::Warn
        }

        fn log(&self, record: &::log::Record) {
            if self.enabled(record.metadata()) {
                write(format_args!("{} from {}: {}", record.level().as_str().to_ascii_lowercase(), record.target(), record.args()));
            }
        }

        fn flush(&self) {}
    }
    static FORWARD: Forward = Forward;
    if ::log::set_logger(&FORWARD).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Warn);
    }
}

macro_rules! log {
    ($($t:tt)*) => { $crate::log::write(format_args!($($t)*)) };
}
