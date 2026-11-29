//! Running the native sender (`pixacast.exe --to IP --stats ...`) as a hidden child process.
//!
//! - Spawned with CREATE_NO_WINDOW and stdin = null, stdout/stderr piped. Its Rust stdout is line
//!   buffered, so one `--stats` line arrives per second and becomes a `cast-stats` event.
//! - Put in a kill-on-close job object (util::assign_to_job): it can't outlive PixaCast.
//! - Started in its own process group, so Stop = Ctrl+Break into its hidden console (util::request_ctrl_c):
//!   it sends BYE to the projector and exits; if it hasn't exited by the deadline it is killed.
//! - Every cast has a generation number (`gen`) carried by `cast-started`, `cast-stats` and `cast-ended`,
//!   so the UI can tell events of an old cast from the current one. `cast-started` is emitted before the
//!   reader thread exists and `cast-ended` while CAST is still held, so the two always arrive in order.
//! - When it exits, one `cast-ended` event carries a one-sentence reason built from its `end:` line,
//!   its stderr and its exit code (`classify`).
//!
//! Events go through a `Sink` so the same code runs under Tauri (app.emit) and in `--selftest-cast`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Sink = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Debug builds only: the sender's own build output (`../../sender/target/release`, relative to this crate),
/// used when no copy sits next to the app. Release builds look next to the app only.
#[cfg(debug_assertions)]
const DEV_SENDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\sender\target\release\pixacast.exe");

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CastOptions {
    pub ip: String,
    pub name: Option<String>,
    pub quality: String,
    pub fps: u32,
    pub hevc: bool,
    pub audio: bool,
    pub window: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CastInfo {
    pub gen: u64,
    pub ip: String,
    pub name: String,
    pub started_at_ms: u64,
    pub mbps: f64,
    pub fps: u32,
    pub hevc: bool,
    pub audio: bool,
    pub window: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub gen: u64,
    /// "WGC" | "DDA" | "window" ...
    pub source: String,
    pub fps: f64,
    pub mbps: f64,
    /// Frames the laptop dropped (before encode + encoder queue + after encode), cumulative.
    pub sender_drops: u64,
    pub rtt_ms: Option<f64>,
    /// Receiver STATS (None until the projector reports).
    pub rx_kbps: Option<i64>,
    /// Video buffered on the projector ahead of playout (`vq_ms`).
    pub buffer_ms: Option<i64>,
    pub audio_buffer_ms: Option<i64>,
    pub rx_drops: Option<i64>,
    pub late: Option<i64>,
    pub stalls: Option<i64>,
    pub cpu_pct: Option<f64>,
    /// sender_drops + rx_drops
    pub drops: u64,
    pub elapsed_s: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Ended {
    pub gen: u64,
    /// "user" (stopped here) | "projector" (ended on the projector) | "done" | "error"
    pub kind: String,
    /// The user has to do something (wake the projector, check the Wi-Fi...): shown as an error.
    pub actionable: bool,
    /// One sentence for the UI.
    pub message: String,
    /// The sender's own words, for the curious.
    pub detail: String,
    pub code: Option<i32>,
    pub elapsed_s: u64,
}

struct Running {
    gen: u64,
    pid: u32,
    child: Arc<Mutex<Child>>,
    stop_requested: Arc<AtomicBool>,
    info: CastInfo,
    last_stats: Arc<Mutex<Option<Stats>>>,
}

static CAST: Mutex<Option<Running>> = Mutex::new(None);
static GEN: AtomicU64 = AtomicU64::new(0);

fn lock() -> std::sync::MutexGuard<'static, Option<Running>> {
    CAST.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn is_casting() -> bool {
    lock().is_some()
}

/// The sender exe: next to this app first (the installer and the portable zip put it there; `cargo build`
/// copies it there from `bundle.resources`), then `resources\pixacast.exe`, then (debug builds) the dev build.
pub fn sender_path() -> Option<PathBuf> {
    let me = std::env::current_exe().ok();
    let dir = me.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(d) = &dir {
        cands.push(d.join("pixacast.exe"));
        cands.push(d.join("resources").join("pixacast.exe"));
    }
    #[cfg(debug_assertions)]
    cands.push(PathBuf::from(DEV_SENDER));
    // Windows file names ignore case: an app renamed "PixaCast.exe" must not pick itself as "pixacast.exe".
    let same = |a: &PathBuf, b: &PathBuf| a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase();
    cands.into_iter().find(|p| p.is_file() && !me.as_ref().is_some_and(|m| same(p, m)))
}

pub fn mbps_for(quality: &str) -> f64 {
    match quality {
        "high" => 12.0,
        "max" => 16.0,
        _ => 8.0,
    }
}

pub fn build_args(o: &CastOptions) -> Vec<String> {
    let mut a = vec![
        "--to".to_string(),
        o.ip.clone(),
        "--fps".into(),
        (if o.fps == 60 { 60 } else { 30 }).to_string(),
        "--bitrate".into(),
        format!("{}", mbps_for(&o.quality)),
        "--stats".into(),
    ];
    if o.hevc {
        a.push("--hevc".into());
    }
    if !o.audio {
        a.push("--no-audio".into());
    }
    if let Some(w) = o.window.as_ref().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        a.push("--window".into());
        a.push(w.to_string());
    }
    a
}

/// "192.168.137.50" or "192.168.137.50:47800"
fn valid_target(ip: &str) -> bool {
    let host = ip.rsplit_once(':').map(|(h, p)| if p.parse::<u16>().is_ok() { h } else { "" }).unwrap_or(ip);
    host.parse::<std::net::Ipv4Addr>().is_ok()
}

fn token_after<'a>(seg: &'a str, key: &str) -> Option<&'a str> {
    let mut it = seg.split_whitespace();
    while let Some(t) = it.next() {
        if t == key {
            return it.next();
        }
    }
    None
}

fn token_before<'a>(seg: &'a str, key: &str) -> Option<&'a str> {
    let toks: Vec<&str> = seg.split_whitespace().collect();
    toks.iter().position(|t| *t == key).filter(|&i| i > 0).map(|i| toks[i - 1])
}

fn num<T: std::str::FromStr>(s: Option<&str>) -> Option<T> {
    s.and_then(|v| v.trim_end_matches('%').parse().ok())
}

/// Parse one `--stats` line:
/// `[  3.012] WGC | v 30.9 fps 6.61 Mbps key 1 max 137.1 KB | new 389 rep 0 skip 88 drop 0/0/0 | enc 41.6 ms | age 48.9 ms | a 1006 | cpu 12.5% (0.78% of 16 threads) | rtt 0.2 ms | rx 7977 kbps vq 58 aq 153 late 0 drop 0 stall 0`
pub fn parse_stats(line: &str) -> Option<Stats> {
    let body = line.trim_start();
    let body = if body.starts_with('[') { body.split_once("] ")?.1 } else { body };
    let segs: Vec<&str> = body.split(" | ").map(str::trim).collect();
    if segs.len() < 3 || !segs[1].starts_with("v ") {
        return None;
    }
    let mut s = Stats { source: segs[0].to_string(), ..Default::default() };
    s.fps = num::<f64>(token_after(segs[1], "v")).filter(|v| v.is_finite())?;
    s.mbps = num::<f64>(token_before(segs[1], "Mbps")).filter(|v| v.is_finite())?;
    for seg in &segs[2..] {
        if seg.starts_with("new ") {
            if let Some(d) = token_after(seg, "drop") {
                s.sender_drops = d.split('/').filter_map(|x| x.parse::<u64>().ok()).sum();
            }
        } else if seg.starts_with("cpu ") {
            s.cpu_pct = num::<f64>(token_after(seg, "cpu")).filter(|v| v.is_finite());
        } else if seg.starts_with("rtt ") {
            s.rtt_ms = num::<f64>(token_after(seg, "rtt")).filter(|v| v.is_finite());
        } else if seg.starts_with("rx ") {
            let pos = |v: Option<i64>| v.filter(|x| *x >= 0);
            s.rx_kbps = pos(num(token_after(seg, "rx")));
            s.buffer_ms = pos(num(token_after(seg, "vq")));
            s.audio_buffer_ms = pos(num(token_after(seg, "aq")));
            s.late = pos(num(token_after(seg, "late")));
            s.rx_drops = pos(num(token_after(seg, "drop")));
            s.stalls = pos(num(token_after(seg, "stall")));
        }
    }
    s.drops = s.sender_drops + s.rx_drops.unwrap_or(0).max(0) as u64;
    Some(s)
}

/// The `reason` of a receiver BYE payload (`{"reason":"user"}`), or the raw text.
fn bye_reason(payload: &str) -> String {
    serde_json::from_str::<Value>(payload.trim())
        .ok()
        .and_then(|v| v.get("reason").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| payload.trim().to_string())
}

/// One sentence for a receiver BYE `reason`, and whether the user has to act on it.
/// `connected_s` = seconds since the TCP connection was made (0 during the handshake).
fn bye_message(reason: &str, connected_s: u64) -> (String, bool) {
    match reason {
        // The PixaOS cast screen also says "user" when it is covered: seen 2026-11-30 when the
        // projector's screensaver (DreamActivity) was up, BYE came 1.3 s after connecting.
        "user" if connected_s <= 3 => (
            "The projector closed the cast at once, probably because its screensaver is on. Wake it with the remote and cast again.".into(),
            true,
        ),
        "user" => ("Stopped on the projector (BACK pressed).".into(), false),
        "busy" => ("The projector is busy with another cast. Stop that one first, then cast again.".into(), true),
        "timeout" => ("The projector stopped hearing from the laptop. Check that both are still on the hotspot and cast again.".into(), true),
        "version" => ("The projector runs a different PixaCast version. Update PixaOS on the projector.".into(), true),
        "done" | "" => ("The projector ended the cast.".into(), false),
        r if r.starts_with("unsupported config") || r.contains("codec") => {
            ("The projector can't play this format. Turn HEVC off or pick 30 fps, then cast again.".into(), true)
        }
        r => (format!("The projector ended the cast ({r})."), false),
    }
}

/// Turn how the sender ended into one sentence. `end` = the text after its `end: ` log line (absent when
/// it failed before streaming or was killed), `stderr` = its error lines, `stopped_here` = we asked it to
/// stop, `elapsed_s` = since the sender started, `connected_s` = since it reported "connected" (if it did).
pub fn classify(end: Option<&str>, stderr: &[String], code: Option<i32>, stopped_here: bool, elapsed_s: u64, connected_s: Option<u64>) -> Ended {
    let err = stderr.iter().map(|l| l.trim()).find(|l| !l.is_empty()).unwrap_or("").to_string();
    let mk = |kind: &str, message: String, detail: String| Ended {
        gen: 0,
        actionable: kind == "error",
        kind: kind.into(),
        message,
        detail,
        code,
        elapsed_s,
    };
    let bye = |payload: &str, detail: String| {
        let (msg, act) = bye_message(&bye_reason(payload), connected_s.unwrap_or(0));
        Ended { actionable: act, ..mk("projector", msg, detail) }
    };
    if let Some(e) = end {
        let e = e.trim();
        if let Some(p) = e.strip_prefix("receiver BYE") {
            return bye(p, e.to_string());
        }
        if e.starts_with("receiver closed") {
            let m = mk("projector", "The projector closed the connection. Check that the PixaPlay is still on, then cast again.".into(), e.into());
            return Ended { actionable: true, ..m };
        }
        if e == "user" {
            return mk("user", if stopped_here { "Cast stopped.".into() } else { "The sender was stopped from outside PixaCast.".into() }, e.into());
        }
        if e == "done" {
            return mk("done", "Cast finished.".into(), e.into());
        }
        if e == "timeout" {
            return mk("error", "The projector stopped answering. Check that it is still on the laptop hotspot, then cast again.".into(), e.into());
        }
        if e.starts_with("send failed") {
            return mk("error", "The Wi-Fi link to the projector dropped. Move closer to the projector or pick a lower quality, then cast again.".into(), e.into());
        }
        if e == "captured window closed" {
            return mk("error", "The window you were casting was closed. Pick another window or cast the whole screen.".into(), e.into());
        }
        if e.starts_with("capture") || e.starts_with("no capture") {
            return mk("error", "Windows stopped sharing the screen. Cast again; if it keeps happening, restart the laptop.".into(), e.into());
        }
        if e.starts_with("encoder") || e.starts_with("video processor") {
            return mk("error", "The laptop's video encoder failed. Close other screen-recording apps and cast again.".into(), e.into());
        }
        return mk("error", format!("The cast stopped unexpectedly ({e}). Cast again."), e.into());
    }
    if stopped_here {
        return mk("user", "Cast stopped.".into(), err);
    }
    // BYE during the handshake (`receiver BYE: {"reason":...}` on stderr): same sentences as while streaming.
    if let Some(p) = err.strip_prefix("receiver BYE:") {
        return bye(p, err.clone());
    }
    let l = err.to_ascii_lowercase();
    let msg = if l.starts_with("cannot connect") {
        "Couldn't reach the projector. Open PixaCast on the PixaPlay, check it is on the laptop hotspot, then cast again."
    } else if l.starts_with("receiver refused") && l.contains("busy") {
        "The projector is busy with another cast. Stop that one first, then cast again."
    } else if l.starts_with("receiver refused") {
        "The projector refused the cast. Restart PixaCast on the PixaPlay, then cast again."
    } else if l.starts_with("no hello_ack") || l.contains("during handshake") {
        "The projector didn't answer. Open PixaCast on the PixaPlay, then cast again."
    } else if l.starts_with("receiver cannot decode") {
        "The projector can't play this format. Turn HEVC off or pick 30 fps, then cast again."
    } else if l.starts_with("no visible window") {
        "That window isn't open any more. Pick another window or cast the whole screen."
    } else if l.starts_with("encoder") || l.starts_with("d3d11") || l.starts_with("mfstartup") {
        "The laptop's video encoder couldn't start. Close other screen-recording apps and cast again."
    } else if l.starts_with("bad address") || l.starts_with("error:") {
        "PixaCast passed the sender a bad setting. Reset the options and cast again."
    } else if code == Some(0) {
        return mk("done", "Cast finished.".into(), err);
    } else {
        return mk(
            "error",
            if err.is_empty() {
                format!("The sender stopped unexpectedly (exit code {}). Cast again.", code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()))
            } else {
                format!("The cast stopped unexpectedly ({err}). Cast again.")
            },
            err,
        );
    };
    mk("error", msg.into(), err)
}

/// Read `r` line by line until EOF. Bytes that aren't UTF-8 are replaced; read errors are retried a few
/// times: the pipe must be drained to the end, or the sender's next print fails and it dies without BYE.
fn for_each_line(r: impl std::io::Read, mut f: impl FnMut(&str)) {
    let mut r = BufReader::new(r);
    let mut buf = Vec::with_capacity(512);
    let mut errors = 0;
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) => return,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                f(line.trim_end_matches(['\r', '\n']));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => {
                errors += 1;
                if errors > 20 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Start casting. Fails with one sentence when it can't even start; later failures arrive as `cast-ended`.
pub fn start(o: CastOptions, sink: Sink) -> Result<CastInfo, String> {
    if !valid_target(&o.ip) {
        return Err("No projector address yet. Wait until PixaCast finds the projector, then cast.".into());
    }
    if is_casting() {
        return Err("PixaCast is already casting. Stop it first.".into());
    }
    let exe = sender_path().ok_or("The PixaCast sender (pixacast.exe) is missing. Put it next to PixaCast or reinstall.")?;
    // Spawned without holding CAST (a first-run antivirus scan can take a while), then re-checked.
    // Own process group: Stop sends it Ctrl+Break, which no inherited "ignore Ctrl+C" flag can block.
    let mut child = Command::new(&exe)
        .args(build_args(&o))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(crate::util::CREATE_NO_WINDOW | crate::util::CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|_| "Windows couldn't start the PixaCast sender. Reinstall PixaCast and try again.".to_string())?;
    crate::util::assign_to_job(child.as_raw_handle());
    let mut g = lock();
    if g.is_some() {
        drop(g);
        let _ = child.kill();
        let _ = child.wait();
        return Err("PixaCast is already casting. Stop it first.".into());
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let pid = child.id();
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let info = CastInfo {
        gen,
        ip: o.ip.clone(),
        name: o.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "PixaPlay".into()),
        started_at_ms: crate::util::now_ms(),
        mbps: mbps_for(&o.quality),
        fps: if o.fps == 60 { 60 } else { 30 },
        hevc: o.hevc,
        audio: o.audio,
        window: o.window.clone().filter(|w| !w.trim().is_empty()),
    };
    let child = Arc::new(Mutex::new(child));
    let stop_requested = Arc::new(AtomicBool::new(false));
    let last_stats = Arc::new(Mutex::new(None));
    *g = Some(Running {
        gen,
        pid,
        child: child.clone(),
        stop_requested: stop_requested.clone(),
        info: info.clone(),
        last_stats: last_stats.clone(),
    });
    // Before the reader thread exists, so `cast-started` always precedes this cast's stats and end.
    sink("cast-started", serde_json::to_value(&info).unwrap_or(Value::Null));

    let err_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let err_thread = stderr.map(|e| {
        let err_lines = err_lines.clone();
        std::thread::Builder::new()
            .name("pixacast-stderr".into())
            .spawn(move || {
                for_each_line(e, |line| {
                    let mut v = err_lines.lock().unwrap_or_else(|e| e.into_inner());
                    if v.len() < 40 {
                        v.push(line.to_string());
                    }
                })
            })
            .ok()
    });

    let started = Instant::now();
    let sink2 = sink.clone();
    let _ = std::thread::Builder::new().name("pixacast-cast".into()).spawn(move || {
        let mut end_reason: Option<String> = None;
        let mut connected_at: Option<Instant> = None;
        if let Some(out) = stdout {
            for_each_line(out, |line| {
                if let Some(mut s) = parse_stats(line) {
                    s.gen = gen;
                    s.elapsed_s = started.elapsed().as_secs();
                    *last_stats.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
                    sink2("cast-stats", serde_json::to_value(&s).unwrap_or(Value::Null));
                } else if let Some((_, r)) = line.split_once("] end: ") {
                    end_reason = Some(r.to_string());
                } else if connected_at.is_none() && line.contains("] connected to ") {
                    connected_at = Some(Instant::now());
                }
            });
        }
        if let Some(Some(t)) = err_thread {
            let _ = t.join();
        }
        // stdout closed: the process is exiting. Collect its code (kill it if it hangs around).
        let deadline = Instant::now() + Duration::from_secs(5);
        let code = loop {
            let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
            match c.try_wait() {
                Ok(Some(st)) => break st.code(),
                Ok(None) if Instant::now() < deadline => {}
                _ => {
                    let _ = c.kill();
                    break c.wait().ok().and_then(|s| s.code());
                }
            }
            drop(c);
            std::thread::sleep(Duration::from_millis(50));
        };
        let errs = err_lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut ended = classify(
            end_reason.as_deref(),
            &errs,
            code,
            stop_requested.load(Ordering::SeqCst),
            started.elapsed().as_secs(),
            connected_at.map(|t| t.elapsed().as_secs()),
        );
        ended.gen = gen;
        // Emitted while CAST is held, so a new cast (shortcut) can't announce itself before this end.
        let mut g = lock();
        sink2("cast-ended", serde_json::to_value(&ended).unwrap_or(Value::Null));
        if g.as_ref().is_some_and(|r| r.gen == gen) {
            *g = None;
        }
    });
    drop(g);
    Ok(info)
}

/// Stop the cast: Ctrl+Break (clean BYE), then kill when `grace` (counted from now, helper included)
/// runs out. Returns when the sender has exited.
pub fn stop_with(grace: Duration) {
    let deadline = Instant::now() + grace;
    let (child, pid, flag) = {
        let g = lock();
        match g.as_ref() {
            Some(r) => (r.child.clone(), r.pid, r.stop_requested.clone()),
            None => return,
        }
    };
    if flag.swap(true, Ordering::SeqCst) {
        // A stop is already under way; just wait for it below.
    } else if !crate::util::request_ctrl_c(pid, deadline) {
        let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
    loop {
        {
            let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(c.try_wait(), Ok(Some(_))) {
                return;
            }
            if Instant::now() >= deadline {
                let _ = c.kill();
                let _ = c.wait();
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CastStatus {
    pub casting: bool,
    pub info: Option<CastInfo>,
    pub stats: Option<Stats>,
}

pub fn status() -> CastStatus {
    let g = lock();
    match g.as_ref() {
        Some(r) => CastStatus {
            casting: true,
            info: Some(r.info.clone()),
            stats: r.last_stats.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        },
        None => CastStatus { casting: false, info: None, stats: None },
    }
}

// ------------------------------------------------------------------------------- commands

static SINK: std::sync::OnceLock<Sink> = std::sync::OnceLock::new();

pub fn set_sink(s: Sink) {
    let _ = SINK.set(s);
}

pub fn sink() -> Sink {
    SINK.get().cloned().unwrap_or_else(|| Arc::new(|_: &str, _: Value| {}))
}

/// Options from the saved prefs for the projector found last (used by the global shortcut).
pub fn options_from_prefs(ip: String, name: Option<String>) -> CastOptions {
    let p = crate::prefs::load();
    CastOptions { ip, name, quality: p.quality, fps: p.fps, hevc: p.hevc, audio: p.audio, window: p.window }
}

static ATTENTION: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// What the shortcut does when it fails: bring the PixaCast window forward so the message is seen.
pub fn set_attention(f: Arc<dyn Fn() + Send + Sync>) {
    let _ = ATTENTION.set(f);
}

fn shortcut_error(s: &Sink, msg: String) {
    if let Some(f) = ATTENTION.get() {
        f();
    }
    s("cast-error", Value::String(msg));
}

/// Ctrl+Alt+P: stop when casting, else find the projector and cast with the saved options.
/// Presses that arrive while one is still being handled are dropped (no start-then-stop on a double press).
pub fn toggle() {
    static BUSY: Mutex<()> = Mutex::new(());
    let Ok(_busy) = BUSY.try_lock() else { return };
    if is_casting() {
        stop_with(Duration::from_secs(3));
        return;
    }
    let s = sink();
    let found = crate::discovery::last().or_else(|| {
        let d = crate::discovery::run(crate::prefs::load().last_ip);
        s("discovery", serde_json::to_value(&d).unwrap_or(Value::Null));
        d.found
    });
    match found {
        Some(r) => {
            let mut o = options_from_prefs(r.ip, Some(r.name));
            if r.via == "udp" && !r.hevc {
                o.hevc = false;
            }
            // A window remembered from an earlier session may be gone: cast the whole screen then.
            if o.window.as_ref().is_some_and(|w| !crate::winlist::list().contains(w)) {
                o.window = None;
            }
            if let Err(e) = start(o, s.clone()) {
                shortcut_error(&s, e);
            }
        }
        None => shortcut_error(&s, "No projector found. Connect the PixaPlay to the laptop hotspot, then try again.".into()),
    }
}

#[tauri::command]
pub async fn cast_start(options: CastOptions) -> Result<CastInfo, String> {
    tauri::async_runtime::spawn_blocking(move || start(options, sink()))
        .await
        .map_err(|_| "Starting the cast stopped unexpectedly. Try again.".to_string())?
}

#[tauri::command]
pub async fn cast_stop() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| stop_with(Duration::from_secs(3)))
        .await
        .map_err(|_| "Stopping the cast failed. Close PixaCast to end it.".to_string())
}

#[tauri::command(async)]
pub fn cast_status() -> CastStatus {
    status()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "[  3.012] WGC | v 30.9 fps 6.61 Mbps key 1 max 137.1 KB | new 389 rep 0 skip 88 drop 1/2/3 | enc 41.6 ms | age 48.9 ms | a 1006 | cpu 12.5% (0.78% of 16 threads) | rtt 5.7 ms | rx 7977 kbps vq 58 aq 153 late 0 drop 4 stall 0";

    #[test]
    fn parses_stats_line() {
        let s = parse_stats(LINE).unwrap();
        assert_eq!(s.source, "WGC");
        assert_eq!(s.fps, 30.9);
        assert_eq!(s.mbps, 6.61);
        assert_eq!(s.sender_drops, 6);
        assert_eq!(s.rtt_ms, Some(5.7));
        assert_eq!(s.rx_kbps, Some(7977));
        assert_eq!(s.buffer_ms, Some(58));
        assert_eq!(s.audio_buffer_ms, Some(153));
        assert_eq!(s.rx_drops, Some(4));
        assert_eq!(s.drops, 10);
        assert_eq!(s.cpu_pct, Some(12.5));
    }

    #[test]
    fn stats_before_receiver_reports() {
        let l = "[  1.001] WGC | v 30.0 fps 7.10 Mbps key 1 max 120.0 KB | new 30 rep 0 skip 0 drop 0/0/0 | enc  NaN ms | age   NaN ms | a 100 | cpu 10.0% (0.62% of 16 threads) | rtt NaN ms | ";
        let s = parse_stats(l).unwrap();
        assert_eq!(s.buffer_ms, None);
        assert_eq!(s.rtt_ms, None);
        assert_eq!(s.drops, 0);
        // Not stats lines
        assert!(parse_stats("[  0.010] connected to 192.168.137.50:47800").is_none());
        assert!(parse_stats("[  9.000] end: receiver BYE {\"reason\":\"user\"}").is_none());
        assert!(parse_stats("").is_none());
        // Non-finite numbers would serialize as null and break the UI.
        assert!(parse_stats("[  1.0] WGC | v NaN fps 7.10 Mbps key 1 | new 1").is_none());
        assert!(parse_stats("[  1.0] WGC | v 30.0 fps inf Mbps key 1 | new 1").is_none());
    }

    #[test]
    fn classifies_endings() {
        let c = classify(Some(r#"receiver BYE {"reason":"user"}"#), &[], Some(0), false, 9, Some(8));
        assert_eq!((c.kind.as_str(), c.message.as_str()), ("projector", "Stopped on the projector (BACK pressed)."));
        assert!(!c.actionable);
        // 6 s after spawn but 1 s after connecting (slow connect): still the screensaver case.
        let c = classify(Some(r#"receiver BYE {"reason":"user"}"#), &[], Some(0), false, 6, Some(1));
        assert!(c.message.contains("screensaver") && c.actionable);
        assert_eq!(classify(Some("user"), &[], Some(0), true, 1, Some(1)).message, "Cast stopped.");
        assert_eq!(classify(None, &[], None, true, 1, None).kind, "user");
        let c = classify(None, &["cannot connect to 192.168.137.50:47800: refused".into()], Some(2), false, 0, None);
        assert!(c.message.starts_with("Couldn't reach the projector") && c.actionable);
        let c = classify(None, &["receiver refused: busy".into()], Some(2), false, 0, None);
        assert!(c.message.contains("busy"));
        // BYE during the handshake keeps its reason.
        let c = classify(None, &[r#"receiver BYE: {"reason":"version"}"#.into()], Some(2), false, 0, Some(0));
        assert!(c.message.contains("different PixaCast version") && c.kind == "projector" && c.actionable, "{c:?}");
        assert_eq!(classify(Some("timeout"), &[], Some(2), false, 30, Some(29)).kind, "error");
        assert!(classify(None, &[], Some(-1), false, 0, None).message.contains("exit code -1"));
        for e in [&classify(Some("weird"), &[], Some(2), false, 0, None), &classify(None, &["x".into()], Some(2), false, 0, None)] {
            assert!(e.message.ends_with('.'), "{}", e.message);
        }
    }

    #[test]
    fn args_and_targets() {
        let o = CastOptions {
            ip: "192.168.137.50".into(),
            name: None,
            quality: "high".into(),
            fps: 60,
            hevc: true,
            audio: false,
            window: Some(" Notepad ".into()),
        };
        assert_eq!(
            build_args(&o),
            ["--to", "192.168.137.50", "--fps", "60", "--bitrate", "12", "--stats", "--hevc", "--no-audio", "--window", "Notepad"]
        );
        assert!(valid_target("192.168.137.50") && valid_target("10.0.0.2:47800"));
        assert!(!valid_target("") && !valid_target("projector") && !valid_target("1.2.3.4:x") && !valid_target("-e cmd"));
        assert_eq!(mbps_for("nonsense"), 8.0);
    }
}
