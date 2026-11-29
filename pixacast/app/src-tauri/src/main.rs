//! PixaCast: a small Tauri v2 window around the native sender `pixacast.exe`.
//!
//! Startup order (from the rusty-apps template, without elevation): `--send-ctrl-c` helper mode ->
//! perf timeline -> debug `--selftest-cast` -> single instance (a second launch brings the first forward)
//! -> Tauri, main window built hidden in setup() in the OS theme's colours and shown right after build.
//! Modules own their commands: hotspot (WinRT Mobile Hotspot), discovery (UDP 47801 + TCP probe),
//! cast (child process + stats + end reasons), prefs (prefs.json), winlist (window titles).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cast;
mod discovery;
mod hotspot;
mod perf;
mod prefs;
mod util;
mod winlist;

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{Emitter, Manager};

const BG_LIGHT: Color = Color(0xF1, 0xEF, 0xF4, 0xFF);
const BG_DARK: Color = Color(0x15, 0x12, 0x1A, 0xFF);

static SHOWN: AtomicBool = AtomicBool::new(false);
/// The global shortcut that was registered ("Ctrl+Alt+P" or the fallback), if any.
static SHORTCUT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: String,
    /// "Ctrl+Alt+P" (or the fallback "Ctrl+Alt+Shift+P") when registered, None when other apps hold both.
    shortcut: Option<String>,
    sender_path: Option<String>,
    computer_name: String,
}

// async: runs off the main thread (sender_path touches the disk).
#[tauri::command(async)]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        shortcut: SHORTCUT.get().map(|s| s.to_string()),
        sender_path: cast::sender_path().map(|p| p.to_string_lossy().into_owned()),
        computer_name: std::env::var("COMPUTERNAME").unwrap_or_default(),
    }
}

fn show_main(app: &tauri::AppHandle, mark: &str) {
    if SHOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
    }
    perf::mark(mark);
}

/// Bring the main window forward (shortcut failures: the message must be seen).
fn attention(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_minimized().unwrap_or(false) {
            let _ = w.unminimize();
        }
        let _ = w.show();
        let _ = w.set_focus();
        if !w.is_focused().unwrap_or(true) {
            let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
    }
}

/// The UI calls this when a cast ended in a way the user must act on: flash the taskbar button if the
/// window isn't in front (never steals focus).
#[tauri::command]
fn app_attention(window: tauri::WebviewWindow) {
    if !window.is_focused().unwrap_or(true) {
        let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    }
}

/// Called by the UI after its first paint (safety net: the window is normally shown right after build).
#[tauri::command]
fn app_ready(app: tauri::AppHandle) {
    perf::mark("rust:app-ready");
    show_main(&app, "rust:window-shown-late");
}

fn with_first_ipc_mark<F>(handler: F) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static
where
    F: Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static,
{
    static FIRST_IPC: AtomicBool = AtomicBool::new(false);
    move |invoke| {
        perf::mark_once(&FIRST_IPC, "rust:first-ipc");
        handler(invoke)
    }
}

fn arg_value(name: &str) -> Option<String> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == name {
            return it.next();
        }
    }
    None
}

/// `pixacast-app --selftest-cast 15 > log.txt` runs the real backend without a window (release builds too;
/// stdout must be redirected there, the GUI exe has no console): hotspot status -> discovery -> cast_start
/// with the saved options -> N seconds -> cast_stop, printing every event. Proves the child process, stats
/// parsing, the Ctrl+Break stop, end reasons and event ordering end to end.
fn selftest_cast(secs: u64) -> i32 {
    use std::sync::mpsc;
    let t0 = std::time::Instant::now();
    let (tx, rx) = mpsc::channel::<(String, serde_json::Value)>();
    let tx = std::sync::Mutex::new(tx);
    let sink: cast::Sink = Arc::new(move |ev: &str, v: serde_json::Value| {
        let _ = tx.lock().unwrap().send((ev.to_string(), v));
    });
    println!("[{:6.2}] hotspot: {:?}", t0.elapsed().as_secs_f64(), hotspot::status());
    let d = discovery::run(prefs::load().last_ip);
    println!("[{:6.2}] discovery ({} ms): {:?}", t0.elapsed().as_secs_f64(), d.took_ms, d.found);
    let Some(r) = d.found else {
        println!("FAIL: no projector found");
        return 1;
    };
    println!("[{:6.2}] sender: {:?}", t0.elapsed().as_secs_f64(), cast::sender_path());
    let opts = cast::options_from_prefs(r.ip.clone(), Some(r.name.clone()));
    println!("[{:6.2}] args: {:?}", t0.elapsed().as_secs_f64(), cast::build_args(&opts));
    if let Err(e) = cast::start(opts, sink) {
        println!("FAIL: cast_start: {e}");
        return 1;
    }
    let stop_at = std::time::Instant::now() + Duration::from_secs(secs);
    let mut stats = 0;
    let mut started_gen: Option<u64> = None;
    let mut order_ok = true;
    let mut stop_ms: Option<u128> = None;
    let mut stopped = false;
    let mut ended: Option<serde_json::Value> = None;
    let hard_deadline = stop_at + Duration::from_secs(10);
    while std::time::Instant::now() < hard_deadline {
        if !stopped && std::time::Instant::now() >= stop_at {
            stopped = true;
            println!("[{:6.2}] cast_stop()", t0.elapsed().as_secs_f64());
            let ts = std::time::Instant::now();
            cast::stop_with(Duration::from_secs(3));
            println!("[{:6.2}] sender exited {} ms after stop", t0.elapsed().as_secs_f64(), ts.elapsed().as_millis());
            stop_ms = Some(ts.elapsed().as_millis());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((ev, v)) => {
                println!("[{:6.2}] {ev}: {v}", t0.elapsed().as_secs_f64());
                let gen = v.get("gen").and_then(serde_json::Value::as_u64);
                if ev == "cast-started" {
                    started_gen = gen;
                } else if gen.is_none() || gen != started_gen {
                    order_ok = false; // stats/end before cast-started, or of another cast
                }
                if ev == "cast-stats" {
                    stats += 1;
                }
                if ev == "cast-ended" {
                    ended = Some(v);
                    break;
                }
            }
            Err(_) => {}
        }
    }
    let clean = ended.as_ref().and_then(|e| e.get("kind")).and_then(serde_json::Value::as_str) == Some("user")
        && ended.as_ref().and_then(|e| e.get("code")).and_then(serde_json::Value::as_i64) == Some(0);
    let ok = stats >= (secs as usize).saturating_sub(3).max(1) && ended.is_some() && !cast::is_casting() && order_ok;
    println!(
        "{}: {stats} stats events, events in order = {order_ok}, clean BYE exit = {clean}, stop took {:?} ms, ended = {:?}",
        if ok { "PASS" } else { "FAIL" },
        stop_ms,
        ended
    );
    if ok {
        0
    } else {
        1
    }
}

/// Debug builds only: Stop's Ctrl+Break path against a harmless console child (this exe in
/// `--selftest-ctrl-child` mode, which handles control events like the sender), started exactly like the
/// sender (CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP, in the job).
#[cfg(debug_assertions)]
fn selftest_ctrlc() -> i32 {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().expect("current exe");
    let mut c = match std::process::Command::new(exe)
        .arg("--selftest-ctrl-child")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .creation_flags(util::CREATE_NO_WINDOW | util::CREATE_NEW_PROCESS_GROUP)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL: spawn child: {e}");
            return 1;
        }
    };
    util::assign_to_job(c.as_raw_handle());
    std::thread::sleep(Duration::from_millis(500));
    let t = std::time::Instant::now();
    let sent = util::request_ctrl_c(c.id(), t + Duration::from_secs(3));
    for _ in 0..100 {
        if let Ok(Some(s)) = c.try_wait() {
            let ok = sent && s.code() == Some(0);
            println!("{}: helper ok={sent}, child exited {:?} after {} ms", if ok { "PASS" } else { "FAIL" }, s.code(), t.elapsed().as_millis());
            return if ok { 0 } else { 1 };
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let _ = c.kill();
    println!("FAIL: helper ok={sent}, child still running after 3 s");
    1
}

/// `--selftest-job`: start a harmless child (this exe, `--selftest-ctrl-child`, waits 30 s) in the
/// kill-on-close job, print its pid and exit at once without stopping it. The child must be gone right
/// after: proves a sender can't outlive PixaCast. Check with `tasklist /FI "PID eq <pid>"`.
fn selftest_job() -> i32 {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().expect("current exe");
    match std::process::Command::new(exe)
        .arg("--selftest-ctrl-child")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .creation_flags(util::CREATE_NO_WINDOW | util::CREATE_NEW_PROCESS_GROUP)
        .spawn()
    {
        Ok(c) => {
            let in_job = util::assign_to_job(c.as_raw_handle());
            println!("child pid={} in_job={in_job}", c.id());
            std::mem::forget(c);
            if in_job {
                0
            } else {
                1
            }
        }
        Err(e) => {
            println!("FAIL: spawn child: {e}");
            1
        }
    }
}

fn main() {
    // Helper mode: raise Ctrl+C in the sender's hidden console (see util::request_ctrl_c).
    if let Some(pid) = arg_value(util::SEND_CTRL_C_ARG).and_then(|p| p.parse::<u32>().ok()) {
        std::process::exit(util::send_ctrl_c_mode(pid));
    }
    if std::env::args().any(|a| a == "--selftest-ctrl-child") {
        #[cfg(debug_assertions)]
        std::process::exit(util::ctrl_child_mode());
        #[cfg(not(debug_assertions))]
        {
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(0);
        }
    }
    perf::init();
    perf::mark("rust:main");
    // "Ignore Ctrl+C" is inherited by child processes. If whatever started PixaCast set it (shells, some
    // launchers), the sender would inherit it and ignore our Stop. Clear it before any child starts.
    util::allow_ctrl_c_in_children();
    if let Some(secs) = arg_value("--selftest-cast").and_then(|s| s.parse::<u64>().ok()) {
        std::process::exit(selftest_cast(secs.clamp(3, 20)));
    }
    if std::env::args().any(|a| a == "--selftest-job") {
        std::process::exit(selftest_job());
    }
    #[cfg(debug_assertions)]
    if std::env::args().any(|a| a == "--selftest-ctrlc") {
        std::process::exit(selftest_ctrlc());
    }
    if !util::claim_single_instance() && util::defer_to_existing_instance() {
        perf::mark("rust:already-running");
        return;
    }

    let app = tauri::Builder::default()
        .setup(|app| {
            perf::mark("rust:setup");
            let handle = app.handle().clone();
            cast::set_sink(Arc::new(move |ev: &str, v: serde_json::Value| {
                let _ = handle.emit(ev, v);
            }));
            let handle = app.handle().clone();
            cast::set_attention(Arc::new(move || attention(&handle)));
            let cfg = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .cloned()
                .ok_or("tauri.conf.json has no \"main\" window")?;
            let dark = util::system_uses_light_theme() != Some(true);
            let window = tauri::WebviewWindowBuilder::from_config(app.handle(), &cfg)?
                .title("PixaCast")
                .visible(false)
                .window_classname(util::MAIN_WINDOW_CLASS)
                .background_color(if dark { BG_DARK } else { BG_LIGHT })
                .theme(None)
                // No Ctrl+wheel / Ctrl+Plus zoom, and no browser keys (Ctrl+P print, Ctrl+F find, Ctrl+S
                // save, F5 reload...) in the shipped app; the UI handles F5 / Ctrl+R itself.
                .zoom_hotkeys_enabled(false)
                .browser_accelerator_keys(cfg!(debug_assertions))
                .on_page_load(|_, payload| match payload.event() {
                    PageLoadEvent::Started => perf::mark("rust:page-load-started"),
                    PageLoadEvent::Finished => perf::mark("rust:page-load-finished"),
                })
                .build()?;
            perf::mark("rust:window-built");
            if let Ok(h) = window.hwnd() {
                util::install_activation_handler(h.0 as usize);
            }
            show_main(app.handle(), "rust:window-shown");

            // Ctrl+Alt+P toggles the cast from anywhere. On this laptop another app already owns Ctrl+Alt+P
            // (RegisterHotKey -> ERROR_HOTKEY_ALREADY_REGISTERED, checked 2026-11-30), so Ctrl+Alt+Shift+P
            // is the fallback. The UI shows whichever one is active, or no hint when both are taken.
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
                let combos = [
                    (Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyP), "Ctrl+Alt+P"),
                    (Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT), Code::KeyP), "Ctrl+Alt+Shift+P"),
                ];
                let ids: Vec<u32> = combos.iter().map(|(c, _)| c.id()).collect();
                let plugin = tauri_plugin_global_shortcut::Builder::new()
                    .with_handler(move |_app, sc, ev| {
                        if ids.contains(&sc.id()) && ev.state() == ShortcutState::Pressed {
                            let _ = std::thread::Builder::new().name("pixacast-toggle".into()).spawn(cast::toggle);
                        }
                    })
                    .build();
                if app.handle().plugin(plugin).is_ok() {
                    for (combo, label) in combos {
                        match app.global_shortcut().register(combo) {
                            Ok(()) => {
                                let _ = SHORTCUT.set(label);
                                perf::mark(&format!("rust:shortcut {label}"));
                                break;
                            }
                            Err(e) => perf::mark(&format!("rust:shortcut-taken {label}: {e}")),
                        }
                    }
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { .. } = event {
                    util::note_main_window_closing();
                }
            }
        })
        .invoke_handler(with_first_ipc_mark(tauri::generate_handler![
            app_info,
            app_ready,
            app_attention,
            perf::perf_mark,
            perf::perf_enabled,
            prefs::get_prefs,
            prefs::set_prefs,
            hotspot::hotspot_status,
            hotspot::hotspot_set,
            discovery::discover,
            winlist::list_windows,
            cast::cast_start,
            cast::cast_stop,
            cast::cast_status,
        ]))
        .build(tauri::generate_context!())
        .expect("error while building PixaCast");
    app.run(|_, event| {
        if let tauri::RunEvent::Exit = event {
            // Say BYE to the projector if we can (Ctrl+Break, at most 1.5 s in all); the job object kills
            // it in any case.
            cast::stop_with(Duration::from_millis(1500));
        }
    });
}
