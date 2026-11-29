//! pixacast-ff: the quick PixaCast v1 sender (PROTOCOL.md).
//!
//! Video: child ffmpeg (Quick Sync, see encoder.rs) -> AUD-split Annex-B access units,
//! stamped with CFR slot times on the session QPC clock (av.rs).
//! Audio: WASAPI loopback (audio.rs) -> continuous 10 ms s16le chunks on the same clock.
//! Network: connect to the receiver, PXC1 handshake, framed media, control back-channel.
//! REQ_IDR / REQ_BITRATE: "make-before-break" encoder switch - a second ffmpeg is started
//! while the first keeps streaming, and the stream switches over at the new one's first IDR.

mod audio;
mod av;
mod clock;
mod encoder;
mod keepalive;
mod net;

use av::{ParamCache, VideoStamper};
use encoder::{Capture, EncOpts, Encoder, Job};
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

use windows::core::BOOL;
use windows::Win32::System::Console::SetConsoleCtrlHandler;

pub enum Event {
    Au { gen: u32, au: Vec<u8>, arrival: i64 },
    EncExit { gen: u32 },
    Audio(i64, Vec<u8>),
    Ctl(Frame),
    Preamble(u16, u16),
    Closed(String),
}

/// ABR never goes below this video rate.
const MIN_ABR_KBPS: u32 = 1500;

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl(_t: u32) -> BOOL {
    STOP.store(true, Ordering::SeqCst);
    BOOL(1)
}

const USAGE: &str = "pixacast-ff - PixaCast v1 quick sender (ffmpeg Quick Sync + WASAPI loopback)

USAGE: pixacast-ff --to IP[:PORT] [options]
  --to ADDR            receiver address (port defaults to 47800)
  --fps N              30 (default) or 60 (CFR)
  --hevc               HEVC Main (hevc_qsv) instead of H.264 High (h264_qsv)
  --bitrate K          video average kbps (default 8000)
  --maxrate K          VBR peak kbps (default 1.75 x bitrate)
  --bufsize K          VBV size in kbit (default 1.5 x bitrate, i.e. ~1.5 s)
  --gop S              IDR interval in seconds (default 4)
  --preset P           QSV preset (default medium)
  --capture C          auto (default: WGC, falls back to DDA) | wgc | dda
  --monitor N          monitor / output index (default 0)
  --no-cursor          do not draw the mouse pointer
  --no-keepalive       WGC: do not run the invisible 2x2 px repaint window that keeps WGC
                       delivering frames on a static screen (without it a slide change can
                       be held back until the next screen change)
  --no-audio           video only (CONFIG.audio = null)
  --video-delay-ms D   capture->pipe delay subtracted from video pts
                       (default 2 frames + 10 ms; calibrate with a clap test)
  --max-backlog-ms M   send-queue age that triggers drop-until-IDR (default 500)
  --no-abr             on backlog only drop until IDR; do not lower the bitrate
                       (default: each backlog event restarts the encoder at 70 % of the
                       rate, floor 1500 kbps; +25 % again after 20 s without backlog)
  --idr MODE           switch (default: overlapping encoder restart) | ignore
  --duration S         stop after S seconds (default: run until Ctrl+C)
  --dump FILE          also write the exact sent video elementary stream to FILE
  --name NAME          sender name shown on the projector (default %COMPUTERNAME%)
  --ffmpeg PATH        ffmpeg executable (default: ffmpeg on PATH)
  -v                   verbose (print ffmpeg command lines, per-event logs)
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum CapMode {
    Auto,
    Wgc,
    Dda,
}

struct Opts {
    to: String,
    enc: EncOpts,
    cap: CapMode,
    keepalive: bool,
    audio: bool,
    video_delay_ms: Option<i64>,
    max_backlog_ms: u64,
    idr_switch: bool,
    abr: bool,
    duration: Option<f64>,
    dump: Option<String>,
    name: String,
    verbose: bool,
}

fn parse_opts() -> Result<Opts, String> {
    let mut to = None;
    let mut fps = 30u32;
    let mut hevc = false;
    let mut kbps = 8000u32;
    let mut maxrate = None;
    let mut bufsize = None;
    let mut gop = 4.0f64;
    let mut preset = "medium".to_string();
    let mut cap = CapMode::Auto;
    let mut monitor = 0u32;
    let mut cursor = true;
    let mut keepalive = true;
    let mut audio = true;
    let mut video_delay_ms = None;
    let mut max_backlog_ms = 500u64;
    let mut idr_switch = true;
    let mut abr = true;
    let mut duration = None;
    let mut dump = None;
    let mut name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PixaCast-PC".into());
    let mut ffmpeg = "ffmpeg".to_string();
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
            "--bitrate" => kbps = num(&k, a.next())?,
            "--maxrate" => maxrate = Some(num(&k, a.next())?),
            "--bufsize" => bufsize = Some(num(&k, a.next())?),
            "--gop" => gop = num(&k, a.next())?,
            "--preset" => preset = a.next().ok_or("--preset needs a value")?,
            "--capture" => {
                cap = match a.next().as_deref() {
                    Some("auto") => CapMode::Auto,
                    Some("wgc") => CapMode::Wgc,
                    Some("dda") => CapMode::Dda,
                    _ => return Err("--capture auto|wgc|dda".into()),
                }
            }
            "--monitor" => monitor = num(&k, a.next())?,
            "--no-cursor" => cursor = false,
            "--no-keepalive" => keepalive = false,
            "--no-audio" => audio = false,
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
            "--duration" => duration = Some(num(&k, a.next())?),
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
    if !(500..=100_000).contains(&kbps) {
        return Err("--bitrate must be 500..100000 kbps".into());
    }
    if gop <= 0.0 {
        return Err("--gop must be > 0".into());
    }
    let enc = EncOpts {
        ffmpeg,
        codec: if hevc { Codec::Hevc } else { Codec::H264 },
        fps,
        kbps,
        maxrate: maxrate.unwrap_or(kbps * 7 / 4).max(kbps),
        bufsize: bufsize.unwrap_or(kbps * 3 / 2),
        gop_s: gop,
        monitor,
        cursor,
        preset,
        loglevel: "warning".into(),
    };
    Ok(Opts { to, enc, cap, keepalive, audio, video_delay_ms, max_backlog_ms, idr_switch, abr, duration, dump, name, verbose })
}

/// Random 128-bit sender id, persisted next to the executable.
fn sender_id() -> String {
    let path = std::env::current_exe().ok().map(|p| p.with_file_name("pixacast-ff.id"));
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
}

#[derive(Default)]
struct Win {
    v: u64,
    vbytes: u64,
    keys: u64,
    intra: u64,
    max_au: usize,
    a_ms: u64,
}

/// Insert carried NALs after the AU's leading AUD (if any), then empty `carry`.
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

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let o = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, USAGE);
            return 1;
        }
    };
    let _ = clock::now_us();
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_ctrl), true);
    }

    // ---------------------------------------------------------------- connect
    let addr: SocketAddr = match o.to.to_socket_addrs().ok().and_then(|mut i| i.next()) {
        Some(a) => a,
        None => {
            eprintln!("cannot resolve {}", o.to);
            return 1;
        }
    };
    let mut s = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot connect to {}: {}", addr, e);
            return 1;
        }
    };
    s.set_nodelay(true).ok();
    let sndbuf_ok = net::set_sndbuf(&s, 256 * 1024);
    s.set_write_timeout(Some(Duration::from_secs(5))).ok();
    println!("connected to {} (TCP_NODELAY, SO_SNDBUF 256 KB {})", addr, if sndbuf_ok { "ok" } else { "not set" });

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
        return 1;
    }
    let deadline = Instant::now() + Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    let ack = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Event::Preamble(major, minor)) => {
                if major != VERSION_MAJOR {
                    eprintln!("receiver speaks PXC1 v{}.{}, need v{}", major, minor, VERSION_MAJOR);
                    let _ = s.write_all(&bye("version"));
                    return 1;
                }
            }
            Ok(Event::Ctl(f)) if f.typ == msg::HELLO_ACK => break json::parse_bytes(&f.payload).unwrap_or(Value::Null),
            Ok(Event::Ctl(f)) if f.typ == msg::BYE => {
                eprintln!("receiver BYE during handshake: {}", String::from_utf8_lossy(&f.payload));
                return 1;
            }
            Ok(Event::Ctl(_)) => {}
            Ok(Event::Closed(r)) => {
                eprintln!("connection closed during handshake: {}", r);
                return 1;
            }
            Ok(_) => {}
            Err(_) => {
                eprintln!("no HELLO_ACK within 5 s");
                let _ = s.write_all(&bye("handshake timeout"));
                return 1;
            }
        }
    };
    if ack.get("accept").and_then(|v| v.as_bool()) != Some(true) {
        eprintln!("receiver refused: {}", ack.str_or("reason", "?"));
        return 1;
    }
    let rx_name = ack.str_or("name", "?").to_string();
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
        eprintln!("receiver '{}' cannot decode {} 1280x720@{}", rx_name, codec.name(), o.enc.fps);
        let _ = s.write_all(&bye("no common video codec"));
        return 1;
    }
    let audio_on = o.audio && ack.str_list("audio").iter().any(|a| a == "pcm_s16le");
    let jitter_ms = ack.i64_or("jitter_ms", 150);
    let rx_cap = ack.i64_or("max_kbps", 0).max(0) as u32;
    let mut target_kbps = if rx_cap > 0 { rx_cap.min(o.enc.kbps) } else { o.enc.kbps };
    println!(
        "HELLO_ACK from '{}': accept, jitter {} ms, max_kbps {}, audio {}",
        rx_name,
        jitter_ms,
        rx_cap,
        if audio_on { "pcm_s16le" } else { "off" }
    );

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
    println!("CONFIG {}", mk_cfg(seq, cfg_kbps).to_json());

    let job = Job::new();
    let mut gen = 1u32;
    let first_cap = if o.cap == CapMode::Dda { Capture::Dda } else { Capture::Wgc };
    let mut active: Encoder = match encoder::spawn(&o.enc, first_cap, target_kbps, gen, tx.clone(), job.as_ref(), o.verbose) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{}", e);
            queue.push(Kind::Ctl, bye(&format!("error: {}", e)));
            queue.close();
            let _ = writer.join();
            return 1;
        }
    };
    println!(
        "encoder g{}: {} -> {} 1280x720@{} CFR, {} kbps (max {} / VBV {} kbit), GOP {} s, pid {}",
        gen,
        first_cap.name(),
        if codec == Codec::H264 { "h264_qsv High" } else { "hevc_qsv Main" },
        o.enc.fps,
        target_kbps,
        o.enc.maxrate,
        o.enc.bufsize,
        o.enc.gop_s,
        active.pid()
    );
    let mut pending: Option<Encoder> = None;

    let audio_stop = Arc::new(AtomicBool::new(false));
    let astats = Arc::new(audio::AudioStats::default());
    let ka_thread = if o.keepalive && o.cap != CapMode::Dda { Some(keepalive::spawn(audio_stop.clone())) } else { None };
    let audio_thread = if audio_on { Some(audio::spawn(tx.clone(), audio_stop.clone(), astats.clone())) } else { None };

    let delay_us = o.video_delay_ms.map(|d| d * 1000).unwrap_or(2 * 1_000_000 / o.enc.fps as i64 + 10_000);
    let mut stamper = VideoStamper::new(o.enc.fps, delay_us);
    let mut pcache = ParamCache::new(codec);
    let mut dump = o.dump.as_ref().and_then(|p| match std::fs::File::create(p) {
        Ok(f) => Some(std::io::BufWriter::new(f)),
        Err(e) => {
            eprintln!("cannot create dump file {}: {}", p, e);
            None
        }
    });

    // Optional per-AU timing trace (PXC_TRACE=file): for A/V calibration against QPC events.
    let mut trace = std::env::var_os("PXC_TRACE").and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
    if let Some(t) = trace.as_mut() {
        let (q, f) = clock::epoch();
        let _ = writeln!(t, "# epoch_qpc {} qpc_freq {} video_delay_us {}", q, f, delay_us);
        let _ = writeln!(t, "# idx pts_us arrival_us key bytes");
    }

    // ---------------------------------------------------------------- main loop state
    let t0 = Instant::now();
    let mut need_key = true; // drop until the first KEY (and after a backlog drop)
    let mut last_vpts = i64::MIN;
    let mut last_apts_end: Option<i64> = None;
    let mut last_ping = Instant::now();
    let mut last_rx = Instant::now();
    let mut last_report = Instant::now();
    let mut last_key_sent: Option<Instant> = None;
    let mut win = Win::default();
    let mut rxs = RxStats::default();
    let (mut tot_v, mut tot_vbytes, mut tot_keys, mut tot_drop_backlog, mut tot_drop_prekey) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut tot_a, mut switches, mut idr_reqs) = (0u64, 0u32, 0u32);
    let mut idr_req_at: Option<Instant> = None;
    let mut last_congestion = Instant::now();
    let mut last_step_down: Option<Instant> = None;
    let mut idr_latencies: Vec<u128> = Vec::new();
    let mut enc_failures: Vec<Instant> = Vec::new();
    let mut carry: Vec<u8> = Vec::new();
    let mut empty_aus = 0u64;
    let mut end_reason = String::from("done");
    let mut exit_code = 0;

    // Start an overlapping encoder (make-before-break). Returns false if coalesced.
    macro_rules! start_switch {
        ($kbps:expr, $why:expr) => {{
            let k: u32 = $kbps;
            if let Some(p) = &pending {
                if p.kbps == k {
                    if o.verbose {
                        println!("{}: coalesced (switch to g{} in progress)", $why, p.gen);
                    }
                    false
                } else {
                    pending = None; // kill and restart with the new rate
                    gen += 1;
                    match encoder::spawn(&o.enc, active.cap, k, gen, tx.clone(), job.as_ref(), o.verbose) {
                        Ok(e) => {
                            pending = Some(e);
                            true
                        }
                        Err(e) => {
                            eprintln!("cannot start encoder: {}", e);
                            false
                        }
                    }
                }
            } else {
                gen += 1;
                if o.verbose {
                    println!("{}: starting encoder g{} ({} kbps) alongside g{}", $why, gen, k, active.gen);
                }
                match encoder::spawn(&o.enc, active.cap, k, gen, tx.clone(), job.as_ref(), o.verbose) {
                    Ok(e) => {
                        pending = Some(e);
                        true
                    }
                    Err(e) => {
                        eprintln!("cannot start encoder: {}", e);
                        false
                    }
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
            exit_code = 1;
            break;
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Event::Au { gen: g, au, arrival }) => {
                // ---- encoder switch: promote the pending encoder at its first IDR
                if pending.as_ref().map(|p| p.gen) == Some(g) {
                    let p = pending.as_mut().unwrap();
                    p.aus += 1;
                    if !annexb::analyze(codec, &au).has_idr {
                        continue;
                    }
                    let newe = pending.take().unwrap();
                    let old = std::mem::replace(&mut active, newe);
                    let took = active.started.elapsed().as_millis();
                    drop(old); // kills the previous ffmpeg
                    stamper.reanchor();
                    switches += 1;
                    if let Some(t) = idr_req_at.take() {
                        idr_latencies.push(t.elapsed().as_millis());
                    }
                    println!("switched to encoder g{} ({} kbps) after {} ms", active.gen, active.kbps, took);
                    if active.kbps != cfg_kbps {
                        cfg_kbps = active.kbps;
                        seq += 1;
                        queue.push(Kind::Ctl, encode_json(msg::CONFIG, clock::now_us(), &mk_cfg(seq, cfg_kbps).to_json()));
                        println!("CONFIG {}", mk_cfg(seq, cfg_kbps).to_json());
                    }
                }
                if g != active.gen {
                    continue; // stale output of a killed encoder
                }
                // An "AU" without any slice (e.g. a doubled AUD) is not a picture: carry its
                // non-AUD NALs (SEI / parameter sets) into the next AU instead of sending it.
                let au = if annexb::analyze(codec, &au).vcl_count == 0 {
                    empty_aus += 1;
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
                // ---- backlog control: drop until the next IDR, and ask for one
                let (_, age) = queue.backlog();
                if !key && !need_key && age > o.max_backlog_ms {
                    need_key = true;
                    println!("send backlog {} ms > {} ms: dropping video until next IDR", age, o.max_backlog_ms);
                    if o.idr_switch {
                        idr_req_at = Some(Instant::now());
                        // ABR step-down: the new encoder starts at 70 % of the current rate
                        // (at most one step per 4 s: the previous step's backlog is still draining)
                        let may_step = last_step_down.map(|t| t.elapsed() > Duration::from_secs(4)).unwrap_or(true);
                        let k = if o.abr && may_step {
                            ((active.kbps as f64 * 0.7) as u32).max(MIN_ABR_KBPS).min(target_kbps)
                        } else {
                            active.kbps
                        };
                        if k != active.kbps {
                            last_step_down = Some(Instant::now());
                        }
                        if k != active.kbps {
                            println!("ABR: {} -> {} kbps", active.kbps, k);
                        }
                        last_congestion = Instant::now();
                        start_switch!(k, "backlog");
                    }
                }
                if need_key && !key {
                    if last_key_sent.is_none() {
                        tot_drop_prekey += 1;
                    } else {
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
                let info = annexb::analyze(codec, &au);
                if key {
                    win.keys += 1;
                    tot_keys += 1;
                    last_key_sent = Some(Instant::now());
                } else if info.non_idr_intra {
                    win.intra += 1;
                }
                win.v += 1;
                win.vbytes += au.len() as u64;
                win.max_au = win.max_au.max(au.len());
                tot_v += 1;
                tot_vbytes += au.len() as u64;
                if let Some(d) = dump.as_mut() {
                    let _ = d.write_all(&au);
                }
                if let Some(t) = trace.as_mut() {
                    let _ = writeln!(t, "{} {} {} {} {}", tot_v - 1, pts, arrival, key as u8, au.len());
                }
                queue.push(Kind::Video, encode_frame(msg::VIDEO, if key { flags::KEY } else { 0 }, pts, &au));
            }
            Ok(Event::EncExit { gen: g }) => {
                if pending.as_ref().map(|p| p.gen) == Some(g) {
                    eprintln!("encoder g{} exited before its first IDR; keeping g{}", g, active.gen);
                    pending = None;
                } else if g == active.gen && !STOP.load(Ordering::SeqCst) {
                    let produced = active.aus;
                    let cap = active.cap;
                    eprintln!("encoder g{} ({}) exited after {} AUs", g, cap.name(), produced);
                    enc_failures.retain(|t| t.elapsed() < Duration::from_secs(30));
                    enc_failures.push(Instant::now());
                    if enc_failures.len() > 3 {
                        end_reason = "error: encoder keeps failing".into();
                        exit_code = 1;
                        break 'main;
                    }
                    let next_cap = if produced == 0 && cap == Capture::Wgc && o.cap == CapMode::Auto {
                        eprintln!("falling back to Desktop Duplication (ddagrab)");
                        Capture::Dda
                    } else {
                        cap
                    };
                    let kb = active.kbps;
                    gen += 1;
                    match encoder::spawn(&o.enc, next_cap, kb, gen, tx.clone(), job.as_ref(), o.verbose) {
                        Ok(e) => {
                            active = e; // the old Encoder is dropped (already dead)
                            stamper.reanchor();
                            need_key = true;
                        }
                        Err(e) => {
                            end_reason = format!("error: {}", e);
                            exit_code = 1;
                            break 'main;
                        }
                    }
                }
            }
            Ok(Event::Audio(pts, pcm)) => {
                if let Some(end) = last_apts_end {
                    if (pts - end).abs() > 2000 && o.verbose {
                        eprintln!("audio discontinuity {} us", pts - end);
                    }
                }
                last_apts_end = Some(pts + 10_000);
                win.a_ms += 10;
                tot_a += 1;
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
                        idr_reqs += 1;
                        if !o.idr_switch {
                            println!("REQ_IDR ignored (--idr ignore); next periodic IDR within {} s", o.enc.gop_s);
                        } else if last_key_sent.map(|t| t.elapsed() < Duration::from_millis(300)).unwrap_or(false) {
                            println!("REQ_IDR coalesced (IDR sent < 300 ms ago)");
                        } else {
                            if start_switch!(active.kbps, "REQ_IDR") {
                                idr_req_at = Some(Instant::now());
                            }
                            println!("REQ_IDR -> encoder switch");
                        }
                    }
                    msg::REQ_BITRATE => {
                        if f.payload.len() >= 4 {
                            let cap = u32::from_be_bytes(f.payload[..4].try_into().unwrap());
                            let eff = if cap == 0 { o.enc.kbps } else { cap.min(o.enc.kbps).max(300) };
                            println!("REQ_BITRATE cap {} kbps -> effective {} kbps", cap, eff);
                            if eff != target_kbps {
                                target_kbps = eff;
                                start_switch!(eff, "REQ_BITRATE");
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
                exit_code = 1;
                break 'main;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        // ---- watchdogs
        if active.aus == 0 && active.cap == Capture::Wgc && o.cap == CapMode::Auto && active.started.elapsed() > Duration::from_secs(6) {
            eprintln!("WGC produced no frames in 6 s; falling back to Desktop Duplication (ddagrab)");
            gen += 1;
            match encoder::spawn(&o.enc, Capture::Dda, active.kbps, gen, tx.clone(), job.as_ref(), o.verbose) {
                Ok(e) => {
                    active = e;
                    stamper.reanchor();
                    need_key = true;
                }
                Err(e) => {
                    end_reason = format!("error: {}", e);
                    exit_code = 1;
                    break;
                }
            }
        }
        if let Some(p) = &pending {
            if p.started.elapsed() > Duration::from_secs(5) {
                eprintln!("encoder g{} gave no IDR within 5 s; keeping g{}", p.gen, active.gen);
                pending = None;
            }
        }
        if last_rx.elapsed() > Duration::from_millis(DEAD_PEER_MS) {
            end_reason = "timeout".into();
            exit_code = 1;
            break;
        }
        if last_ping.elapsed() >= Duration::from_millis(KEEPALIVE_INTERVAL_MS) {
            last_ping = Instant::now();
            let now = clock::now_us();
            queue.push(Kind::Ctl, encode_frame(msg::PING, 0, now, &(now as u64).to_be_bytes()));
        }
        // ABR step-up: after 20 s without congestion, +25 % (one encoder switch) up to target
        if o.abr && o.idr_switch && pending.is_none() && active.kbps < target_kbps && last_congestion.elapsed() > Duration::from_secs(20) {
            let k = (active.kbps * 5 / 4).max(active.kbps + 250).min(target_kbps);
            println!("ABR: {} -> {} kbps (20 s without backlog)", active.kbps, k);
            last_congestion = Instant::now();
            start_switch!(k, "abr");
        }
        if last_report.elapsed() >= Duration::from_secs(1) {
            let dt = last_report.elapsed().as_secs_f64();
            last_report = Instant::now();
            let (qb, _) = queue.backlog();
            let qage = queue.take_max_age();
            let peak = astats.peak.swap(0, Ordering::Relaxed);
            let peak_db = if peak == 0 { "-inf".to_string() } else { format!("{:.0}", 20.0 * (peak as f64 / 32767.0).log10()) };
            let rx_part = if rxs.have {
                format!(
                    "rx {:>5} kbps vq {:+4} aq {:+4} late {} stall {} drop {} rtt {:.1} ms",
                    rxs.rx_kbps, rxs.vq, rxs.aq, rxs.late, rxs.stalls, rxs.drop, rxs.rtt
                )
            } else {
                "rx (no STATS yet)".into()
            };
            println!(
                "[{:4}s] {} g{} | v {:4.1} fps {:5.2} Mbps key {} I {} max {:5.1} KB | a {:4} ms peak {:>4} dBFS | txq {:3} ms {:4} KB | {}",
                t0.elapsed().as_secs(),
                active.cap.name(),
                active.gen,
                win.v as f64 / dt,
                win.vbytes as f64 * 8.0 / 1e6 / dt,
                win.keys,
                win.intra,
                win.max_au as f64 / 1024.0,
                win.a_ms,
                if audio_on { peak_db } else { "off".into() },
                qage,
                qb / 1024,
                rx_part
            );
            win = Win::default();
        }
    }

    // ---------------------------------------------------------------- shutdown
    let elapsed = t0.elapsed().as_secs_f64().max(0.001);
    drop(pending.take());
    drop(active); // kills ffmpeg
    audio_stop.store(true, Ordering::SeqCst);
    if let Some(t) = audio_thread {
        let _ = t.join();
    }
    if let Some(t) = ka_thread {
        let _ = t.join();
    }
    if let Some(mut d) = dump.take() {
        let _ = d.flush();
    }
    if let Some(mut t) = trace.take() {
        let _ = t.flush();
    }
    let peer_closed = end_reason.starts_with("receiver");
    if !peer_closed {
        queue.push(Kind::Ctl, bye(&end_reason));
    }
    queue.close();
    let _ = writer.join();
    let _ = s.shutdown(Shutdown::Write);
    // read (bounded) until the receiver closes
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Closed(_)) | Err(RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
    let _ = s.shutdown(Shutdown::Both);
    drop(reader);
    let lat = if idr_latencies.is_empty() {
        String::new()
    } else {
        format!(", request->IDR {:?} ms", idr_latencies)
    };
    println!(
        "end ({}): {:.1} s, video {} AUs ({:.1} fps, {} IDR, {:.2} Mbps), dropped {} pre-IDR + {} backlog, audio {:.1} s \
         (captured {:.1} s, silence {:.1} s, trimmed {} ms), {} REQ_IDR, {} encoder switches{}, sent {:.1} MB",
        end_reason,
        elapsed,
        tot_v,
        tot_v as f64 / elapsed,
        tot_keys,
        tot_vbytes as f64 * 8.0 / 1e6 / elapsed,
        tot_drop_prekey,
        tot_drop_backlog,
        tot_a as f64 / 100.0,
        astats.captured_frames.load(Ordering::Relaxed) as f64 / 48_000.0,
        astats.silence_frames.load(Ordering::Relaxed) as f64 / 48_000.0,
        astats.trimmed_frames.load(Ordering::Relaxed) / 48,
        idr_reqs,
        switches,
        lat,
        queue.sent_bytes() as f64 / 1e6
    );
    if empty_aus > 0 {
        println!("note: {} slice-less AUs from ffmpeg were merged into the next AU", empty_aus);
    }
    if pcache.inserted > 0 {
        println!("note: parameter sets were re-inserted into {} IDR AUs", pcache.inserted);
    }
    exit_code
}
