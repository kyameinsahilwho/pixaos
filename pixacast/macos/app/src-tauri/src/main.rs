//! PixaCast for macOS: a compact Tauri v2 window around the `pixacast` VideoToolbox sender.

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
static SHORTCUT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: String,
    /// "Cmd+Opt+P" (or fallback "Cmd+Opt+Shift+P") when registered.
    shortcut: Option<String>,
    sender_path: Option<String>,
    computer_name: String,
}

#[tauri::command(async)]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        shortcut: SHORTCUT.get().map(|s| s.to_string()),
        sender_path: cast::sender_path().map(|p| p.to_string_lossy().into_owned()),
        computer_name: util::computer_name(),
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

#[tauri::command]
fn app_attention(window: tauri::WebviewWindow) {
    if !window.is_focused().unwrap_or(true) {
        let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    }
}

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
    let opts = cast::options_from_prefs(r.ip.clone(), Some(r.name.clone()));
    if let Err(e) = cast::start(opts, sink) {
        println!("FAIL: cast_start: {e}");
        return 1;
    }
    let stop_at = std::time::Instant::now() + Duration::from_secs(secs);
    let mut stats = 0;
    let mut stopped = false;
    let mut ended: Option<serde_json::Value> = None;
    let hard_deadline = stop_at + Duration::from_secs(10);
    while std::time::Instant::now() < hard_deadline {
        if !stopped && std::time::Instant::now() >= stop_at {
            stopped = true;
            cast::stop_with(Duration::from_secs(3));
        }
        if let Ok((ev, v)) = rx.recv_timeout(Duration::from_millis(100)) {
            println!("[{:6.2}] {ev}: {v}", t0.elapsed().as_secs_f64());
            if ev == "cast-stats" {
                stats += 1;
            }
            if ev == "cast-ended" {
                ended = Some(v);
                break;
            }
        }
    }
    let ok = stats >= (secs as usize).saturating_sub(3).max(1) && ended.is_some() && !cast::is_casting();
    println!("{}: {stats} stats events, ended = {:?}", if ok { "PASS" } else { "FAIL" }, ended);
    if ok { 0 } else { 1 }
}

fn main() {
    perf::init();
    perf::mark("rust:main");
    if let Some(secs) = arg_value("--selftest-cast").and_then(|s| s.parse::<u64>().ok()) {
        std::process::exit(selftest_cast(secs.clamp(3, 20)));
    }
    if !util::claim_single_instance() {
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
            let _window = tauri::WebviewWindowBuilder::from_config(app.handle(), &cfg)?
                .title("PixaCast")
                .visible(false)
                .background_color(if dark { BG_DARK } else { BG_LIGHT })
                .theme(None)
                .zoom_hotkeys_enabled(false)
                .on_page_load(|_, payload| match payload.event() {
                    PageLoadEvent::Started => perf::mark("rust:page-load-started"),
                    PageLoadEvent::Finished => perf::mark("rust:page-load-finished"),
                })
                .build()?;
            perf::mark("rust:window-built");
            show_main(app.handle(), "rust:window-shown");

            // Cmd+Opt+P toggles the cast from anywhere on macOS (fallback Cmd+Opt+Shift+P).
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
                let combos = [
                    (Shortcut::new(Some(Modifiers::SUPER | Modifiers::ALT), Code::KeyP), "Cmd+Opt+P"),
                    (Shortcut::new(Some(Modifiers::SUPER | Modifiers::ALT | Modifiers::SHIFT), Code::KeyP), "Cmd+Opt+Shift+P"),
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
                        if app.global_shortcut().register(combo).is_ok() {
                            let _ = SHORTCUT.set(label);
                            perf::mark(&format!("rust:shortcut {label}"));
                            break;
                        }
                    }
                }
            }
            Ok(())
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
            cast::stop_with(Duration::from_millis(1500));
        }
    });
}
