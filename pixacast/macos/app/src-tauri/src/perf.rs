//! Startup/interaction timeline for measuring performance. Off unless `PIXACAST_PERF`
//! names a log file; then every mark appends "<ms since main() started>\t<name>".

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static LOG: OnceLock<Option<std::sync::Mutex<std::fs::File>>> = OnceLock::new();

pub fn init() {
    START.get_or_init(Instant::now);
    LOG.get_or_init(|| {
        let path = std::env::var_os("PIXACAST_PERF")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(std::sync::Mutex::new)
    });
}

fn write_line(ms: f64, name: &str) {
    let Some(Some(log)) = LOG.get() else { return };
    if let Ok(mut f) = log.lock() {
        let _ = writeln!(f, "{ms:.1}\t{name}");
    }
}

pub fn mark(name: &str) {
    if !enabled() {
        return;
    }
    let ms = START.get().map(|s| s.elapsed().as_secs_f64() * 1000.0).unwrap_or(0.0);
    write_line(ms, name);
}

pub fn mark_once(once: &AtomicBool, name: &str) {
    if enabled() && !once.swap(true, Ordering::Relaxed) {
        mark(name);
    }
}

pub fn enabled() -> bool {
    matches!(LOG.get(), Some(Some(_)))
}

#[tauri::command]
pub fn perf_mark(name: String) {
    mark(&name);
}

#[tauri::command]
pub fn perf_enabled() -> bool {
    enabled()
}
