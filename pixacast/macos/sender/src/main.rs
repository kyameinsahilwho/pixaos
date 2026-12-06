//! pixacast: PixaCast v1 macOS sender (PROTOCOL.md).
//!
//! Video: child ffmpeg (AVFoundation screen capture + VideoToolbox H.264/HEVC) -> AUD-split
//! Annex-B access units stamped with CFR slot times on the session clock (av.rs).
//! Audio: bundled ScreenCaptureKit system-audio helper or an explicit AVFoundation input.
//! Network: PXC1 v1.0 handshake, framed media, control back-channel, make-before-break REQ_IDR
//! and REQ_BITRATE encoder switching, backlog ABR, and clean SIGINT/SIGTERM BYE shutdown.
//!
//! Prints the exact `[  3.012] AVF | v ...` `--stats` format consumed by the PixaCast Tauri app.

mod audio;
mod av;
mod clock;
mod encoder;
mod macos;
mod net;

use audio::{AudioSource, AudioStats};
use av::{ParamCache, VideoStamper};
use encoder::{Capture, EncOpts, Encoder};
use net::{Kind, SendQueue};
use pixacast_proto::annexb;
use pixacast_proto::json::{self, Value};
use pixacast_proto::proto::*;

use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub enum Event {
    Au { gen: u32, au: Vec<u8>, arrival: i64 },
    EncExit { gen: u32 },
    Audio(i64, Vec<u8>),
    AudioCaptureFailed,
    Ctl(Frame),
    Preamble(u16, u16),
    Closed(String),
}

const MIN_ABR_KBPS: u32 = 1500;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
}

const USAGE: &str = "pixacast - PixaCast v1 macOS sender (VideoToolbox + PXC1 protocol)

USAGE: pixacast --to IP[:PORT] [options]
  --to ADDR            receiver address (port defaults to 47800)
  --fps N              30 (default) or 60 (CFR)
  --bitrate V          video average bitrate in Mbps (e.g. 8, 12, 16; values > 100 are kbps)
  --hevc               HEVC Main (hevc_videotoolbox) instead of H.264 High (h264_videotoolbox)
  --maxrate K          VBR peak kbps (default 1.5 x bitrate)
  --bufsize K          VBV size in kbit (default 1.0 x bitrate)
  --gop S              IDR interval in seconds (default 4)
  --monitor N          display index (default 0)
  --window TITLE       crop capture to a visible macOS window matching TITLE
  --no-cursor          do not draw the mouse pointer
  --no-audio           video only (CONFIG.audio = null)
  --audio-device IDX   use an explicit AVFoundation input instead of system audio
  --source MODE        avf (default on macOS) | testsrc (synthetic test pattern)
  --stats              print one machine-readable status line per second (used by PixaCast.app)
  --seconds S          stop after S seconds (alias: --duration S)
  --dump FILE          also write the exact sent video elementary stream to FILE
  --name NAME          sender name shown on the projector (default: Mac computer name)
  --ffmpeg PATH        ffmpeg executable (default: ffmpeg on PATH or /opt/homebrew/bin/ffmpeg)
  --no-abr             on backlog only drop until IDR; do not lower the bitrate
  --idr MODE           switch (default: overlapping encoder restart) | ignore
  -v, --verbose        verbose logs (ffmpeg command lines, coalesced requests)
";

struct Opts {
    to: String,
    enc: EncOpts,
    capture: Capture,
    monitor: u32,
    window: Option<String>,
    audio: bool,
    audio_device: Option<u32>,
    stats: bool,
    video_delay_ms: Option<i64>,
    max_backlog_ms: u64,
    idr_switch: bool,
    abr: bool,
    duration: Option<f64>,
    dump: Option<String>,
    name: String,
    verbose: bool,
}

fn default_ffmpeg_path() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bundled = dir.join("ffmpeg");
            if bundled.is_file() {
                return bundled.to_string_lossy().into_owned();
            }
        }
    }
    for p in ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"] {
        if std::path::Path::new(p).is_file() {
            return p.to_string();
        }
    }
    "ffmpeg".to_string()
}

fn default_audio_helper_path() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let bundled = exe.parent()?.join("pixacast-audio");
    if bundled.is_file() {
        Some(bundled.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// Convert `--bitrate` argument to kbps: values <= 100 are Mbps (e.g. 8 -> 8000),
/// values > 100 are already kbps (e.g. 5000 -> 5000).
pub fn parse_bitrate_kbps(raw: &str) -> Result<u32, String> {
    let v: f64 = raw.parse().map_err(|_| format!("bad value for --bitrate: {}", raw))?;
    if !v.is_finite() || v <= 0.0 {
        return Err("--bitrate must be > 0".into());
    }
    let kbps = if v <= 100.0 { (v * 1000.0).round() as u32 } else { v.round() as u32 };
    if !(500..=100_000).contains(&kbps) {
        return Err("--bitrate must be 0.5..100 Mbps (500..100000 kbps)".into());
    }
    Ok(kbps)
}

fn parse_opts() -> Result<Opts, String> {
    let mut to = None;
    let mut fps = 30u32;
    let mut hevc = false;
    let mut kbps = 8000u32;
    let mut maxrate = None;
    let mut bufsize = None;
    let mut gop = 4.0f64;
    let mut monitor = 0u32;
    let mut window = None;
    let mut cursor = true;
    let mut audio = true;
    let mut audio_device = None;
    let mut capture = if cfg!(target_os = "macos") { Capture::AvFoundation } else { Capture::TestSrc };
    let mut stats = false;
    let mut video_delay_ms = None;
    let mut max_backlog_ms = 500u64;
    let mut idr_switch = true;
    let mut abr = true;
    let mut duration = None;
    let mut dump = None;
    let mut name = macos::computer_name();
    let mut ffmpeg = default_ffmpeg_path();
    let mut verbose = false;

    let mut a = std::env::args().skip(1);
    fn num<T: std::str::FromStr>(k: &str, v: Option<String>) -> Result<T, String> {
        v.ok_or_else(|| format!("{} needs a value", k))?.parse().map_err(|_| format!("bad value for {}", k))
    }

    while let Some(k) = a.next() {
        match k.as_str() {
            "--to" => to = Some(a.next().ok_or("--to needs a value")?),
            "--fps" => fps = num(&k, a.next())?,
            "--hevc" => hevc = true,
            "--bitrate" => {
                let v = a.next().ok_or("--bitrate needs a value")?;
                kbps = parse_bitrate_kbps(&v)?;
            }
            "--maxrate" => maxrate = Some(num(&k, a.next())?),
            "--bufsize" => bufsize = Some(num(&k, a.next())?),
            "--gop" | "--gop-s" => gop = num(&k, a.next())?,
            "--monitor" => monitor = num(&k, a.next())?,
            "--window" => window = Some(a.next().ok_or("--window needs a value")?),
            "--no-cursor" => cursor = false,
            "--no-audio" => audio = false,
            "--audio-device" => audio_device = Some(num(&k, a.next())?),
            "--source" => {
                capture = match a.next().as_deref() {
                    Some("avf") | Some("screen") => Capture::AvFoundation,
                    Some("testsrc") => Capture::TestSrc,
                    _ => return Err("--source avf|testsrc".into()),
                }
            }
            "--stats" => stats = true,
            "--video-delay-ms" => video_delay_ms = Some(num(&k, a.next())?),
            "--max-backlog-ms" => max_backlog_ms = num(&k, a.next())?,
            "--idr" => {
                idr_switch = match a.next().as_deref() {
                    Some("switch") => true,
                    Some("ignore") => false,
                    _ => return Err("--idr switch|ignore".into()),
                }
            }
            "--no-abr" => abr = false,
            "--seconds" | "--duration" => duration = Some(num(&k, a.next())?),
            "--dump" => dump = Some(a.next().ok_or("--dump needs a value")?),
            "--name" => name = a.next().ok_or("--name needs a value")?,
            "--ffmpeg" => ffmpeg = a.next().ok_or("--ffmpeg needs a value")?,
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => {
                print!("{}", USAGE);
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {}", k)),
        }
    }

    let to = to.ok_or("--to is required")?;
    let to = if to.contains(':') { to } else { format!("{}:{}", to, TCP_PORT) };
    if !(1..=60).contains(&fps) {
        return Err("--fps must be 1..60 (30 or 60 recommended)".into());
    }
    if gop <= 0.0 {
        return Err("--gop must be > 0".into());
    }
    let enc = EncOpts {
        ffmpeg,
        codec: if hevc { Codec::Hevc } else { Codec::H264 },
        fps,
        kbps,
        maxrate: maxrate.unwrap_or(kbps * 3 / 2).max(kbps),
        bufsize: bufsize.unwrap_or(kbps),
        gop_s: gop,
        screen_index: 1,
        cursor,
        crop: None,
        loglevel: "warning".into(),
    };
    Ok(Opts {
        to,
        enc,
        capture,
        monitor,
        window,
        audio,
        audio_device,
        stats,
        video_delay_ms,
        max_backlog_ms,
        idr_switch,
        abr,
        duration,
        dump,
        name,
        verbose,
    })
}

fn sender_id() -> String {
    let path = macos::sender_id_path();
    if let Some(p) = &path {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim().to_string();
            if s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()) {
                return s;
            }
        }
    }
    let id = pixacast_proto::random_id();
    if let Some(p) = &path {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, &id);
    }
    id
}

fn bye(reason: &str) -> Vec<u8> {
    encode_json(msg::BYE, clock::now_us(), &json::obj(vec![("reason", json::s(reason))]))
}

#[derive(Default)]
struct RxStats {
    vq: i64,
    aq: i64,
    late: i64,
    stalls: i64,
    drop: i64,
    rtt: f64,
    rx_kbps: i64,
    have: bool,
    have_rtt: bool,
}

#[derive(Default)]
struct Win {
    v: u64,
    vbytes: u64,
    keys: u64,
    max_au: usize,
    a_ms: u64,
}

fn merge_carry(codec: Codec, carry: &mut Vec<u8>, au: Vec<u8>) -> Vec<u8> {
    let nals = annexb::nal_units(&au);
    let mut v = Vec::with_capacity(au.len() + carry.len() + 8);
    let mut rest = &nals[..];
    if let Some(first) = nals.first() {
        let t = annexb::nal_type(codec, first);
        let is_aud = match codec {
            Codec::H264 => t == annexb::h264::AUD,
            Codec::Hevc => t == annexb::hevc::AUD,
        };
        if is_aud {
            v.extend_from_slice(&[0, 0, 0, 1]);
            v.extend_from_slice(first);
            rest = &nals[1..];
        }
    }
    v.extend_from_slice(carry);
    for n in rest {
        v.extend_from_slice(&[0, 0, 0, 1]);
        v.extend_from_slice(n);
    }
    carry.clear();
    v
}

fn log_line(msg: &str) {
    println!("[{:7.3}] {}", clock::elapsed_s(), msg);
    let _ = std::io::stdout().flush();
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let mut o = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, USAGE);
            return 2;
        }
    };
    let _ = clock::now_us();
    install_signal_handlers();

    // Probe macOS AVFoundation devices & optional window crop before connecting.
    let mut resolved_audio_source = AudioSource::Silence;
    if o.capture == Capture::AvFoundation {
        let devs = macos::probe_avfoundation_devices(&o.enc.ffmpeg);
        o.enc.screen_index = macos::pick_screen_index(&devs, o.monitor);
        if let Some(win_title) = &o.window {
            let crop = if let Some(helper) = default_audio_helper_path().filter(|_| o.monitor == 0) {
                std::process::Command::new(helper)
                    .args(["--window-bounds", win_title])
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| macos::parse_window_bounds(&String::from_utf8_lossy(&output.stdout), 1.0))
                    .ok_or_else(|| format!("no visible window matching '{win_title}' on the primary display"))
            } else {
                macos::find_window_crop(win_title)
            };
            match crop {
                Ok(crop) => o.enc.crop = Some(crop),
                Err(e) => {
                    eprintln!("{}", e);
                    return 2;
                }
            }
        }
        if o.audio {
            if let Some(idx) = o.audio_device {
                resolved_audio_source = AudioSource::AvFoundation { ffmpeg: o.enc.ffmpeg.clone(), device_index: idx };
            } else if let Some(helper) = default_audio_helper_path() {
                if o.verbose {
                    eprintln!("using bundled ScreenCaptureKit system audio helper: {}", helper);
                }
                resolved_audio_source = AudioSource::NativeHelper { path: helper };
            } else if let Some((idx, name)) = macos::pick_loopback_audio(&devs) {
                if o.verbose {
                    eprintln!("using macOS loopback audio device [{}] {}", idx, name);
                }
                resolved_audio_source = AudioSource::AvFoundation { ffmpeg: o.enc.ffmpeg.clone(), device_index: idx };
            } else if o.verbose {
                eprintln!("no audio helper or loopback device found; sending digital silence for master clock");
            }
        }
    } else if o.audio {
        resolved_audio_source = AudioSource::TestTone;
    }

    // ---------------------------------------------------------------- connect
    let addr: SocketAddr = match o.to.to_socket_addrs().ok().and_then(|mut i| i.next()) {
        Some(a) => a,
        None => {
            eprintln!("bad address: {}", o.to);
            return 2;
        }
    };
    let mut s = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot connect to {}: {}", addr, e);
            return 2;
        }
    };
    s.set_nodelay(true).ok();
    let _ = net::set_sndbuf(&s, 256 * 1024);
    s.set_write_timeout(Some(Duration::from_secs(5))).ok();
    log_line(&format!("connected to {}", addr));

    let (tx, rx) = channel::<Event>();
    let reader = net::spawn_reader(s.try_clone().expect("clone socket"), tx.clone());

    // ---------------------------------------------------------------- handshake
    let hello = json::obj(vec![
        ("name", json::s(&o.name)),
        ("id", json::s(&sender_id())),
        ("video", json::strs(&["h264", "hevc"])),
        ("audio", json::strs(&["pcm_s16le"])),
        ("max", json::obj(vec![("w", json::ni(1280)), ("h", json::ni(720)), ("fps", json::ni(60))])),
    ]);
    let mut hs = encode_preamble().to_vec();
    hs.extend(encode_json(msg::HELLO, clock::now_us(), &hello));
    if let Err(e) = s.write_all(&hs) {
        eprintln!("cannot send HELLO: {}", e);
        return 2;
    }
    let deadline = Instant::now() + Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    let ack = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Event::Preamble(major, minor)) => {
                if major != VERSION_MAJOR {
                    eprintln!("receiver speaks PXC1 v{}.{}, need v{}", major, minor, VERSION_MAJOR);
                    let _ = s.write_all(&bye("version"));
                    return 2;
                }
            }
            Ok(Event::Ctl(f)) if f.typ == msg::HELLO_ACK => break json::parse_bytes(&f.payload).unwrap_or(Value::Null),
            Ok(Event::Ctl(f)) if f.typ == msg::BYE => {
                eprintln!("receiver BYE: {}", String::from_utf8_lossy(&f.payload));
                return 2;
            }
            Ok(Event::Ctl(_)) => {}
            Ok(Event::Closed(r)) => {
                eprintln!("connection closed during handshake: {}", r);
                return 2;
            }
            Ok(_) => {}
            Err(_) => {
                eprintln!("no HELLO_ACK within 5 s");
                let _ = s.write_all(&bye("handshake timeout"));
                return 2;
            }
        }
    };
    if ack.get("accept").and_then(|v| v.as_bool()) != Some(true) {
        eprintln!("receiver refused: {}", ack.str_or("reason", "?"));
        return 2;
    }
    let codec = o.enc.codec;
    let mut rx_ok = false;
    if let Some(arr) = ack.get("video").and_then(|v| v.as_arr()) {
        for c in arr {
            if c.str_or("codec", "") == codec.name() {
                let (mw, mh, mf) = (c.i64_or("max_w", 1920), c.i64_or("max_h", 1080), c.i64_or("max_fps", 60));
                rx_ok = 1280 <= mw && 720 <= mh && (o.enc.fps as i64) <= mf;
            }
        }
    }
    if !rx_ok {
        eprintln!("receiver cannot decode {} 1280x720@{}", codec.name(), o.enc.fps);
        let _ = s.write_all(&bye("no common video codec"));
        return 2;
    }
    let audio_on = o.audio && ack.str_list("audio").iter().any(|a| a == "pcm_s16le");
    let rx_cap = ack.i64_or("max_kbps", 0).max(0) as u32;
    let mut target_kbps = if rx_cap > 0 { rx_cap.min(o.enc.kbps) } else { o.enc.kbps };

    // ---------------------------------------------------------------- streaming setup
    let queue = SendQueue::new();
    let writer = queue.spawn_writer(s.try_clone().expect("clone socket"));
    let mut seq = 1u32;
    let mk_cfg = |seq: u32, kbps: u32| StreamConfig {
        seq,
        video: Some(VideoConfig { codec, w: 1280, h: 720, fps: o.enc.fps, kbps }),
        audio: if audio_on { Some(AudioConfig::pcm_default()) } else { None },
    };
    let mut cfg_kbps = target_kbps;
    queue.push(Kind::Ctl, encode_json(msg::CONFIG, clock::now_us(), &mk_cfg(seq, cfg_kbps).to_json()));

    let mut gen = 1u32;
    let mut active: Encoder = match encoder::spawn(&o.enc, o.capture, target_kbps, gen, tx.clone(), o.verbose) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{}", e);
            queue.push(Kind::Ctl, bye(&format!("error: {}", e)));
            queue.close();
            let _ = writer.join();
            return 2;
        }
    };
    let mut pending: Option<Encoder> = None;

    let audio_stop = Arc::new(AtomicBool::new(false));
    let astats = Arc::new(AudioStats::default());
    let audio_thread = if audio_on {
        Some(audio::spawn(resolved_audio_source, tx.clone(), audio_stop.clone(), astats.clone()))
    } else {
        None
    };

    let delay_us = o.video_delay_ms.map(|d| d * 1000).unwrap_or(2 * 1_000_000 / o.enc.fps as i64 + 10_000);
    let mut stamper = VideoStamper::new(o.enc.fps, delay_us);
    let mut pcache = ParamCache::new(codec);
    let mut dump = o.dump.as_ref().and_then(|p| std::fs::File::create(p).ok().map(std::io::BufWriter::new));

    // ---------------------------------------------------------------- main loop
    let t0 = Instant::now();
    let mut need_key = true;
    let mut last_vpts = i64::MIN;
    let mut last_ping = Instant::now();
    let mut last_rx = Instant::now();
    let mut last_report = Instant::now();
    let mut last_key_sent: Option<Instant> = None;
    let mut win = Win::default();
    let mut rxs = RxStats::default();
    let mut tot_v = 0u64;
    let mut tot_drop_backlog = 0u64;
    let mut last_congestion = Instant::now();
    let mut last_step_down: Option<Instant> = None;
    let mut enc_failures: Vec<Instant> = Vec::new();
    let mut carry: Vec<u8> = Vec::new();
    let mut end_reason = String::from("done");
    let mut exit_code = 0;

    macro_rules! start_switch {
        ($kbps:expr) => {{
            let k: u32 = $kbps;
            if let Some(p) = &pending {
                if p.kbps != k {
                    pending = None;
                    gen += 1;
                    if let Ok(e) = encoder::spawn(&o.enc, active.cap, k, gen, tx.clone(), o.verbose) {
                        pending = Some(e);
                    }
                }
            } else {
                gen += 1;
                if let Ok(e) = encoder::spawn(&o.enc, active.cap, k, gen, tx.clone(), o.verbose) {
                    pending = Some(e);
                }
            }
        }};
    }

    'main: loop {
        if STOP.load(Ordering::SeqCst) {
            end_reason = "user".into();
            break;
        }
        if let Some(d) = o.duration {
            if t0.elapsed().as_secs_f64() >= d {
                end_reason = "done".into();
                break;
            }
        }
        if let Some(e) = queue.dead() {
            end_reason = e;
            exit_code = 2;
            break;
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Event::AudioCaptureFailed) => {
                end_reason = "audio capture stopped".into();
                break;
            }
            Ok(Event::Au { gen: g, au, arrival }) => {
                if pending.as_ref().map(|p| p.gen) == Some(g) {
                    let p = pending.as_mut().unwrap();
                    p.aus += 1;
                    if !annexb::analyze(codec, &au).has_idr {
                        continue;
                    }
                    let newe = pending.take().unwrap();
                    let old = std::mem::replace(&mut active, newe);
                    drop(old);
                    stamper.reanchor();
                    if active.kbps != cfg_kbps {
                        cfg_kbps = active.kbps;
                        seq += 1;
                        queue.push(Kind::Ctl, encode_json(msg::CONFIG, clock::now_us(), &mk_cfg(seq, cfg_kbps).to_json()));
                    }
                }
                if g != active.gen {
                    continue;
                }
                let au = if annexb::analyze(codec, &au).vcl_count == 0 {
                    for n in annexb::nal_units(&au) {
                        let t = annexb::nal_type(codec, n);
                        let is_aud = match codec {
                            Codec::H264 => t == annexb::h264::AUD,
                            Codec::Hevc => t == annexb::hevc::AUD,
                        };
                        if !n.is_empty() && !is_aud {
                            carry.extend_from_slice(&[0, 0, 0, 1]);
                            carry.extend_from_slice(n);
                        }
                    }
                    continue;
                } else if !carry.is_empty() {
                    merge_carry(codec, &mut carry, au)
                } else {
                    au
                };
                active.aus += 1;
                let (au, key) = pcache.process(au);
                if key {
                    active.got_key = true;
                }
                let (_, age) = queue.backlog();
                if !key && !need_key && age > o.max_backlog_ms {
                    need_key = true;
                    if o.idr_switch {
                        let may_step = last_step_down.map(|t| t.elapsed() > Duration::from_secs(4)).unwrap_or(true);
                        let k = if o.abr && may_step {
                            ((active.kbps as f64 * 0.7) as u32).max(MIN_ABR_KBPS).min(target_kbps)
                        } else {
                            active.kbps
                        };
                        if k != active.kbps {
                            last_step_down = Some(Instant::now());
                        }
                        last_congestion = Instant::now();
                        start_switch!(k);
                    }
                }
                if need_key && !key {
                    if last_key_sent.is_some() {
                        tot_drop_backlog += 1;
                    }
                    continue;
                }
                need_key = false;
                let mut pts = stamper.stamp(arrival);
                if pts <= last_vpts {
                    pts = last_vpts + 1;
                }
                last_vpts = pts;
                if key {
                    win.keys += 1;
                    last_key_sent = Some(Instant::now());
                }
                win.v += 1;
                win.vbytes += au.len() as u64;
                win.max_au = win.max_au.max(au.len());
                tot_v += 1;
                if let Some(d) = dump.as_mut() {
                    let _ = d.write_all(&au);
                }
                queue.push(Kind::Video, encode_frame(msg::VIDEO, if key { flags::KEY } else { 0 }, pts, &au));
            }
            Ok(Event::EncExit { gen: g }) => {
                if pending.as_ref().map(|p| p.gen) == Some(g) {
                    pending = None;
                } else if g == active.gen && !STOP.load(Ordering::SeqCst) {
                    let stderr_s = active.stderr_summary();
                    let lower = stderr_s.to_ascii_lowercase();
                    if lower.contains("not authorized") || lower.contains("operation not permitted") || lower.contains("screen recording") {
                        end_reason = "capture permission denied".into();
                        exit_code = 2;
                        break 'main;
                    }
                    enc_failures.retain(|t| t.elapsed() < Duration::from_secs(30));
                    enc_failures.push(Instant::now());
                    if enc_failures.len() > 3 {
                        end_reason = "encoder failed".into();
                        exit_code = 2;
                        break 'main;
                    }
                    let kb = active.kbps;
                    gen += 1;
                    match encoder::spawn(&o.enc, active.cap, kb, gen, tx.clone(), o.verbose) {
                        Ok(e) => {
                            active = e;
                            stamper.reanchor();
                            need_key = true;
                        }
                        Err(e) => {
                            end_reason = format!("encoder: {}", e);
                            exit_code = 2;
                            break 'main;
                        }
                    }
                }
            }
            Ok(Event::Audio(pts, pcm)) => {
                win.a_ms += 10;
                queue.push(Kind::Audio, encode_frame(msg::AUDIO, 0, pts, &pcm));
            }
            Ok(Event::Ctl(f)) => {
                last_rx = Instant::now();
                match f.typ {
                    msg::PING => queue.push(Kind::Ctl, encode_frame(msg::PONG, 0, clock::now_us(), &f.payload)),
                    msg::PONG => {
                        if f.payload.len() >= 8 {
                            let t = i64::from_be_bytes(f.payload[..8].try_into().unwrap());
                            rxs.rtt = (clock::now_us() - t) as f64 / 1000.0;
                            rxs.have_rtt = true;
                        }
                    }
                    msg::STATS => {
                        if let Ok(j) = json::parse_bytes(&f.payload) {
                            rxs.have = true;
                            rxs.vq = j.i64_or("vq_ms", rxs.vq);
                            rxs.aq = j.i64_or("aq_ms", rxs.aq);
                            rxs.late = j.i64_or("late", rxs.late);
                            rxs.stalls = j.i64_or("stalls", rxs.stalls);
                            rxs.drop = j.i64_or("drop", rxs.drop);
                            rxs.rx_kbps = j.i64_or("rx_kbps", rxs.rx_kbps);
                        }
                    }
                    msg::REQ_IDR => {
                        if o.idr_switch && !last_key_sent.map(|t| t.elapsed() < Duration::from_millis(300)).unwrap_or(false) {
                            start_switch!(active.kbps);
                        }
                    }
                    msg::REQ_BITRATE => {
                        if f.payload.len() >= 4 {
                            let cap = u32::from_be_bytes(f.payload[..4].try_into().unwrap());
                            let eff = if cap == 0 { o.enc.kbps } else { cap.min(o.enc.kbps).max(300) };
                            if eff != target_kbps {
                                target_kbps = eff;
                                start_switch!(eff);
                            }
                        }
                    }
                    msg::BYE => {
                        end_reason = format!("receiver BYE {}", String::from_utf8_lossy(&f.payload));
                        break 'main;
                    }
                    _ => {}
                }
            }
            Ok(Event::Preamble(..)) => {}
            Ok(Event::Closed(r)) => {
                end_reason = format!("receiver closed: {}", r);
                exit_code = 2;
                break 'main;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if let Some(p) = &pending {
            if p.started.elapsed() > Duration::from_secs(5) {
                pending = None;
            }
        }
        if last_rx.elapsed() > Duration::from_millis(DEAD_PEER_MS) {
            end_reason = "timeout".into();
            exit_code = 2;
            break;
        }
        if last_ping.elapsed() >= Duration::from_millis(KEEPALIVE_INTERVAL_MS) {
            last_ping = Instant::now();
            let now = clock::now_us();
            queue.push(Kind::Ctl, encode_frame(msg::PING, 0, now, &(now as u64).to_be_bytes()));
        }
        if o.abr && o.idr_switch && pending.is_none() && active.kbps < target_kbps && last_congestion.elapsed() > Duration::from_secs(20) {
            let k = (active.kbps * 5 / 4).max(active.kbps + 250).min(target_kbps);
            last_congestion = Instant::now();
            start_switch!(k);
        }

        if o.stats && last_report.elapsed() >= Duration::from_secs(1) {
            let dt = last_report.elapsed().as_secs_f64();
            last_report = Instant::now();
            let fps = win.v as f64 / dt;
            let mbps = (win.vbytes as f64 * 8.0) / (dt * 1_000_000.0);
            let max_kb = win.max_au as f64 / 1024.0;
            let age_ms = queue.take_max_age();
            let _peak = astats.take_peak_dbfs();
            let rtt_s = if rxs.have_rtt { format!("{:.1}", rxs.rtt) } else { "NaN".to_string() };
            let rx_s = if rxs.have {
                format!(
                    "rx {} kbps vq {} aq {} late {} drop {} stall {}",
                    rxs.rx_kbps, rxs.vq, rxs.aq, rxs.late, rxs.drop, rxs.stalls
                )
            } else {
                String::new()
            };
            let src_label = if o.window.is_some() { "window" } else { active.cap.name() };
            log_line(&format!(
                "{} | v {:.1} fps {:.2} Mbps key {} max {:.1} KB | new {} rep 0 skip 0 drop {}/0/0 | age {} ms | a {} | rtt {} ms | {}",
                src_label, fps, mbps, win.keys, max_kb, tot_v, tot_drop_backlog, age_ms, win.a_ms, rtt_s, rx_s
            ));
            win = Win::default();
        }
    }

    // ---------------------------------------------------------------- clean shutdown
    audio_stop.store(true, Ordering::SeqCst);
    drop(pending);
    drop(active);
    if let Some(t) = audio_thread {
        let _ = t.join();
    }
    if let Some(mut d) = dump {
        let _ = d.flush();
    }
    let _ = active_pid_unused();
    if !end_reason.starts_with("receiver ") && !end_reason.starts_with("send failed") {
        let bye_r = if end_reason == "user" || end_reason == "done" || end_reason == "timeout" {
            end_reason.as_str()
        } else {
            "error"
        };
        queue.push(Kind::Ctl, bye(bye_r));
    }
    queue.close();
    let _ = writer.join();
    let _ = s.shutdown(Shutdown::Write);
    let wait_end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < wait_end {
        if matches!(rx.recv_timeout(Duration::from_millis(50)), Ok(Event::Closed(_)) | Err(RecvTimeoutError::Disconnected)) {
            break;
        }
    }
    let _ = s.shutdown(Shutdown::Both);
    let _ = reader.join();
    log_line(&format!("end: {}", end_reason));
    exit_code
}

fn active_pid_unused() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_accepts_mbps_and_kbps() {
        assert_eq!(parse_bitrate_kbps("8").unwrap(), 8000);
        assert_eq!(parse_bitrate_kbps("12").unwrap(), 12000);
        assert_eq!(parse_bitrate_kbps("16").unwrap(), 16000);
        assert_eq!(parse_bitrate_kbps("5.5").unwrap(), 5500);
        assert_eq!(parse_bitrate_kbps("5000").unwrap(), 5000);
        assert!(parse_bitrate_kbps("0").is_err());
        assert!(parse_bitrate_kbps("-4").is_err());
    }
}
