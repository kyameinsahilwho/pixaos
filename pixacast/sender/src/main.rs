//! pixacast: native PixaCast v1 sender (PROTOCOL.md). No ffmpeg.
//!
//!   capture (WGC, DDA fallback) -> ID3D11VideoProcessor (NV12 1280x720 BT.709 limited)
//!   -> Intel Quick Sync MF MFT (H.264 High / HEVC Main, async, D3D11 zero copy)
//!   + WASAPI loopback (s16le 48 kHz stereo, 10 ms) -> TCP to the receiver on :47800.

mod audio;
mod capture;
mod clock;
mod encoder;
mod gpu;
mod media;
mod vui;

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pixacast_proto::annexb;
use pixacast_proto::json::{self, Value};
use pixacast_proto::proto::*;

use capture::{Grab, Source, Target};
use clock::now_us;
use encoder::{EncMsg, EncSettings, EncodedAu, Encoder, RcMode, SendBox};

const USAGE: &str = "pixacast - PixaCast v1 native sender (WGC/DDA + Quick Sync MF + WASAPI loopback)

USAGE: pixacast --to <ip>[:port] [options]
  --to ADDR          receiver address (port 47800 if omitted)
  --fps N            30 (default) or 60; constant frame rate (last frame repeated when idle)
  --bitrate MBPS     mean video bitrate in Mbps (default 8, fractions allowed)
  --peak PCT         peak bitrate as % of mean for peak-constrained VBR (default 150)
  --vbv-ms MS        encoder buffer (VBV) in ms of mean bitrate (default 1000)
  --gop-s S          IDR interval in seconds (default 4)
  --rc MODE          pcvbr (default, peak-constrained VBR) | vbr (unconstrained VBR)
  --quality Q        CODECAPI QualityVsSpeed 0..100 (default 66 = balanced)
  --hevc             HEVC Main via the Intel H.265 MFT instead of H.264 High
  --window TITLE     capture one window (exact title, else case-insensitive substring)
  --capture C        wgc (default, falls back to dda) | dda
  --no-cursor        do not draw the mouse pointer (WGC)
  --no-audio         video only
  --seconds S        stop after S seconds (default: run until Ctrl+C)
  --dump FILE        also write the exact sent video elementary stream to FILE
  --stats            print one status line per second
";

#[derive(Clone)]
struct Opts {
    to: String,
    fps: u32,
    kbps: u32,
    peak_pct: u32,
    vbv_ms: u32,
    gop_s: u32,
    rc: RcMode,
    quality: u32,
    hevc: bool,
    window: Option<String>,
    force_dda: bool,
    cursor: bool,
    audio: bool,
    seconds: Option<f64>,
    dump: Option<String>,
    stats: bool,
    /// debug: behave as if REQ_BITRATE(kbps) arrived at t seconds
    bitrate_step: Option<(f64, u32)>,
}

fn parse_opts() -> std::result::Result<Opts, String> {
    let mut o = Opts {
        to: String::new(),
        fps: 30,
        kbps: 8000,
        peak_pct: 150,
        vbv_ms: 1000,
        gop_s: 4,
        rc: RcMode::PeakVbr,
        quality: 66,
        hevc: false,
        window: None,
        force_dda: false,
        cursor: true,
        audio: true,
        seconds: None,
        dump: None,
        stats: false,
        bitrate_step: None,
    };
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut val = || a.next().ok_or_else(|| format!("{} needs a value", k));
        match k.as_str() {
            "--to" => o.to = val()?,
            "--fps" => o.fps = val()?.parse().map_err(|_| "bad --fps")?,
            "--bitrate" => o.kbps = (val()?.parse::<f64>().map_err(|_| "bad --bitrate")? * 1000.0) as u32,
            "--peak" => o.peak_pct = val()?.parse().map_err(|_| "bad --peak")?,
            "--vbv-ms" => o.vbv_ms = val()?.parse().map_err(|_| "bad --vbv-ms")?,
            "--gop-s" => o.gop_s = val()?.parse().map_err(|_| "bad --gop-s")?,
            "--rc" => {
                o.rc = match val()?.as_str() {
                    "pcvbr" => RcMode::PeakVbr,
                    "vbr" => RcMode::UnconstrainedVbr,
                    _ => return Err("--rc pcvbr|vbr".into()),
                }
            }
            "--quality" => o.quality = val()?.parse().map_err(|_| "bad --quality")?,
            "--hevc" => o.hevc = true,
            "--window" => o.window = Some(val()?),
            "--capture" => {
                o.force_dda = match val()?.as_str() {
                    "wgc" => false,
                    "dda" => true,
                    _ => return Err("--capture wgc|dda".into()),
                }
            }
            "--no-cursor" => o.cursor = false,
            "--no-audio" => o.audio = false,
            "--seconds" => o.seconds = Some(val()?.parse().map_err(|_| "bad --seconds")?),
            "--dump" => o.dump = Some(val()?),
            "--stats" => o.stats = true,
            "--debug-bitrate-step" => {
                let v = val()?;
                let (a, b) = v.split_once(':').ok_or("--debug-bitrate-step SEC:KBPS")?;
                o.bitrate_step = Some((a.parse().map_err(|_| "bad SEC")?, b.parse().map_err(|_| "bad KBPS")?));
            }
            "-h" | "--help" => {
                print!("{}", USAGE);
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {}", k)),
        }
    }
    if o.to.is_empty() {
        return Err("--to is required".into());
    }
    if !o.to.contains(':') {
        o.to = format!("{}:{}", o.to, TCP_PORT);
    }
    if o.fps != 30 && o.fps != 60 {
        return Err("--fps must be 30 or 60".into());
    }
    if !(300..=50_000).contains(&o.kbps) {
        return Err("--bitrate must be 0.3..50 Mbps".into());
    }
    if o.window.is_some() && o.force_dda {
        return Err("--window needs WGC (not --capture dda)".into());
    }
    o.peak_pct = o.peak_pct.clamp(100, 400);
    o.quality = o.quality.min(100);
    Ok(o)
}

/// State shared by the capture, encoder, audio and network threads.
pub struct Shared {
    pub stop: AtomicBool,
    pub force_idr: AtomicBool,
    pub target_kbps: AtomicU32,
    /// backlog control: drop frames before encode while set
    pub skip_encode: AtomicBool,
    pub ticks: AtomicU64,
    pub new_frames: AtomicU64,
    pub repeats: AtomicU64,
    pub cap_superseded: AtomicU64,
    pub pre_drops: AtomicU64,
    pub enc_in: AtomicU64,
    pub enc_q_drops: AtomicU64,
    pub enc_out: AtomicU64,
    pub idr_forced: AtomicU64,
    pub late_ticks: AtomicU64,
    pub max_tick_late_us: AtomicI64,
    pub audio_chunks: AtomicU64,
    pub audio_resyncs: AtomicU32,
    pub audio_reopen: AtomicU32,
    pub enc_lat_us_sum: AtomicI64,
    pub enc_lat_n: AtomicU64,
    pub source: Mutex<String>,
    pub end_reason: Mutex<Option<String>>,
    t0: Instant,
}

impl Shared {
    pub fn log(&self, s: String) {
        println!("[{:7.3}] {}", self.t0.elapsed().as_secs_f64(), s);
    }
    fn end(&self, why: String) {
        let mut g = self.end_reason.lock().unwrap();
        if g.is_none() {
            *g = Some(why);
        }
        self.stop.store(true, Ordering::SeqCst);
    }
}

enum Out {
    Video(EncodedAu),
    Audio(i64, Vec<u8>),
    Ctl(Frame),
    Closed(String),
}

static CTRL_C: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(_t: u32) -> windows::core::BOOL {
    CTRL_C.store(true, Ordering::SeqCst);
    true.into()
}

// ---------------------------------------------------------------------------------------------
// capture + CFR pacing thread
// ---------------------------------------------------------------------------------------------

fn video_thread(sh: Arc<Shared>, gpu: Arc<gpu::Gpu>, o: Opts, target: Target, enc_tx: Sender<EncMsg>) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let mut conv = match gpu::Converter::new(&gpu, 1280, 720, o.fps) {
        Ok(c) => c,
        Err(e) => return sh.end(format!("video processor: {}", e)),
    };
    let mon = capture::primary_monitor();
    let open_dda = |sh: &Shared| -> Option<Source> {
        match capture::Dda::new(&gpu, mon) {
            Ok(d) => Some(Source::Dda(d)),
            Err(e) => {
                sh.log(format!("capture: DDA failed: {}", e));
                None
            }
        }
    };
    let mut src = if o.force_dda {
        open_dda(&sh)
    } else {
        match capture::Wgc::new(&gpu, target, o.cursor) {
            Ok(w) => {
                sh.log(format!(
                    "capture: WGC item {}x{}, cursor {}, border {}",
                    w.item_size.0,
                    w.item_size.1,
                    if o.cursor { "on" } else { "off" },
                    if w.border_off { "off" } else { "required (could not disable)" }
                ));
                Some(Source::Wgc(w))
            }
            Err(e) => {
                sh.log(format!("capture: WGC failed ({}), falling back to DXGI Desktop Duplication", e));
                if o.window.is_some() {
                    None
                } else {
                    open_dda(&sh)
                }
            }
        }
    };
    let Some(mut s) = src.take() else { return sh.end("no capture source".into()) };
    *sh.source.lock().unwrap() = s.name().into();
    if let Source::Dda(_) = s {
        sh.log("capture: DDA on primary output (mouse pointer not drawn in DDA mode)".into());
    }

    // Frame-driven CFR pacing. Output frames sit on a CFR slot grid (one per 1/fps):
    //  - a newly captured picture is emitted as soon as its slot is open (up to E early), with
    //    pts = its capture time, so source frames are never dropped or doubled by beat against
    //    the grid (a fixed tick racing a ~60 Hz compositor drops/doubles several frames per second);
    //  - if a slot passes by L (= period/2) without a new picture, the last picture is repeated
    //    (pts = now), so the encoder always sees fps frames per second (rate control budgets
    //    bits per frame);
    //  - pictures arriving faster than fps replace the held one (fps cap).
    let period = 1_000_000 / o.fps as i64;
    let early = (period / 3).min(5_000);
    let slack = period / 2;
    let mut slot: Option<i64> = None;
    let mut held: Option<i64> = None; // capture ts of a picture not yet emitted
    let mut last_pts = i64::MIN;
    let mut have = false;
    let mut logged_colour = false;
    let mut dda_lost_seen = 0u32;
    let mut last_loop = now_us();
    while !sh.stop.load(Ordering::Relaxed) {
        let now = now_us();
        // wake-up latency of the 1 ms poll (diagnostic)
        let late = now - last_loop - 1_000;
        sh.max_tick_late_us.fetch_max(late, Ordering::Relaxed);
        if late > period / 4 {
            sh.late_ticks.fetch_add(1, Ordering::Relaxed);
        }
        match s.grab(&gpu, &mut conv) {
            Ok(Grab::New { ts_us }) => {
                have = true;
                if held.is_some() {
                    sh.cap_superseded.fetch_add(1, Ordering::Relaxed);
                }
                held = Some(ts_us);
                sh.new_frames.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Grab::Same) => {}
            Ok(Grab::Closed) => {
                if o.window.is_some() {
                    return sh.end("captured window closed".into());
                }
                sh.log("capture: WGC item closed -> switching to DDA".into());
                match open_dda(&sh) {
                    Some(d) => s = d,
                    None => return sh.end("capture lost".into()),
                }
                *sh.source.lock().unwrap() = s.name().into();
            }
            Err(e) => {
                if let Source::Wgc(_) = s {
                    if o.window.is_none() {
                        sh.log(format!("capture: WGC error {} -> switching to DDA", e));
                        if let Some(d) = open_dda(&sh) {
                            s = d;
                            *sh.source.lock().unwrap() = s.name().into();
                        }
                    } else {
                        sh.log(format!("capture: WGC error {}", e));
                    }
                } else {
                    sh.log(format!("capture: {}", e));
                }
            }
        }
        sh.cap_superseded.fetch_add(s.take_superseded(), Ordering::Relaxed);
        if let Source::Dda(d) = &s {
            if d.lost_count != dda_lost_seen {
                dda_lost_seen = d.lost_count;
                sh.log(format!("capture: DDA access lost ({}) -> re-creating every 500 ms, repeating last frame", d.last_err));
            }
        }

        let now = now_us();
        let sl = *slot.get_or_insert(now);
        let emit_pts = if !have {
            None
        } else if let (Some(ts), true) = (held, now >= sl - early) {
            Some(ts.min(now))
        } else if held.is_none() && now >= sl + slack {
            sh.repeats.fetch_add(1, Ordering::Relaxed);
            Some(now)
        } else {
            None
        };
        if let Some(p) = emit_pts {
            held = None;
            sh.ticks.fetch_add(1, Ordering::Relaxed);
            // next slot; re-anchor after a stall instead of bursting to catch up
            slot = Some(if now - sl > 2 * period { now + period } else { sl + period });
            if sh.skip_encode.load(Ordering::Relaxed) {
                sh.pre_drops.fetch_add(1, Ordering::Relaxed);
            } else {
                let pts = p.max(last_pts.saturating_add(1));
                match conv.convert().and_then(|(tex, _slot)| encoder::make_sample(&tex, pts, period)) {
                    Ok(sample) => {
                        if !logged_colour {
                            logged_colour = true;
                            sh.log(format!("convert: ID3D11VideoProcessor -> NV12 1280x720, {}", conv.colour_api));
                        }
                        last_pts = pts;
                        if enc_tx.send(EncMsg::Frame(SendBox(sample), now_us())).is_err() {
                            return;
                        }
                    }
                    Err(e) => sh.log(format!("convert: {}", e)),
                }
            }
        }
        last_loop = now_us();
        thread::sleep(Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------------------------------------
// encoder thread (owns the MFT)
// ---------------------------------------------------------------------------------------------

fn param_sets_of(hevc: bool, au: &[u8]) -> Vec<u8> {
    let codec = if hevc { Codec::Hevc } else { Codec::H264 };
    let mut v = Vec::new();
    for nal in annexb::nal_units(au) {
        let t = annexb::nal_type(codec, nal);
        let ps = if hevc { (32..=34).contains(&t) } else { t == 7 || t == 8 };
        if ps {
            v.extend_from_slice(&[0, 0, 0, 1]);
            v.extend_from_slice(nal);
        }
    }
    v
}

fn encoder_thread(sh: Arc<Shared>, mut enc: Encoder, hevc: bool, rx: Receiver<EncMsg>, out: Sender<Out>) {
    let codec = if hevc { Codec::Hevc } else { Codec::H264 };
    let mut need = 0u32;
    let mut pending: VecDeque<(SendBox<windows::Win32::Media::MediaFoundation::IMFSample>, i64)> = VecDeque::new();
    let mut in_times: VecDeque<(i64, i64)> = VecDeque::new(); // (sample pts, enqueue time)
    let mut cached_ps = enc.param_sets.clone();
    let mut warned_ps = false;
    let mut vui = vui::VuiFixer::new(codec);
    let mut vui_logged = false;
    loop {
        let m = rx.recv_timeout(Duration::from_millis(100));
        match m {
            Ok(EncMsg::Frame(s, t_enq)) => {
                pending.push_back((s, t_enq));
                while pending.len() > 2 {
                    pending.pop_front();
                    sh.enc_q_drops.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(EncMsg::NeedInput) => need += 1,
            Ok(EncMsg::HaveOutput) => match enc.process_output() {
                Ok(Some(mut au)) => {
                    let info = annexb::analyze(codec, &au.data);
                    if info.has_sps {
                        cached_ps = param_sets_of(hevc, &au.data);
                    }
                    if info.has_idr && !info.has_sps {
                        if !warned_ps {
                            warned_ps = true;
                            sh.log("encode: IDR without in-band parameter sets -> prepending cached SPS/PPS".into());
                        }
                        let mut v = cached_ps.clone();
                        v.extend_from_slice(&au.data);
                        au.data = v;
                    }
                    au.key = info.has_idr;
                    if let Some(fixed) = vui.fix_au(&au.data) {
                        if !vui_logged {
                            vui_logged = true;
                            sh.log(if vui.failed {
                                "vui: SPS parse failed, colour description left as the encoder wrote it".into()
                            } else {
                                "vui: SPS rewritten with colour_primaries/transfer/matrix = BT.709, video_full_range_flag = 0".into()
                            });
                        }
                        au.data = fixed;
                    }
                    while let Some(&(p, t)) = in_times.front() {
                        if p <= au.pts_us {
                            in_times.pop_front();
                            if p == au.pts_us {
                                sh.enc_lat_us_sum.fetch_add(now_us() - t, Ordering::Relaxed);
                                sh.enc_lat_n.fetch_add(1, Ordering::Relaxed);
                            }
                        } else {
                            break;
                        }
                    }
                    sh.enc_out.fetch_add(1, Ordering::Relaxed);
                    if out.send(Out::Video(au)).is_err() {
                        break;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    sh.end(format!("encoder ProcessOutput: {}", e));
                    break;
                }
            },
            Ok(EncMsg::Event(_)) => {}
            Ok(EncMsg::EventError(e)) => {
                if !sh.stop.load(Ordering::Relaxed) {
                    sh.end(format!("encoder event: {}", e));
                }
                break;
            }
            Ok(EncMsg::Stop) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        for l in enc.log.drain(..) {
            sh.log(format!("encode: {}", l));
        }
        if sh.stop.load(Ordering::Relaxed) {
            break;
        }
        while need > 0 && !pending.is_empty() {
            if sh.force_idr.swap(false, Ordering::SeqCst) {
                if enc.force_key() {
                    sh.idr_forced.fetch_add(1, Ordering::Relaxed);
                } else {
                    sh.log("encode: ForceKeyFrame rejected".into());
                }
            }
            let k = sh.target_kbps.load(Ordering::Relaxed);
            if k != enc.cur_kbps {
                let ok = enc.set_bitrate(k);
                sh.log(format!("encode: MeanBitRate -> {} kbps {}", k, if ok { "applied" } else { "REJECTED" }));
                enc.cur_kbps = k;
            }
            let (s, t_enq) = pending.pop_front().unwrap();
            let sample = &s.0;
            let pts = unsafe { sample.GetSampleTime() }.unwrap_or(0) / 10;
            match enc.process_input(sample) {
                Ok(()) => {
                    need -= 1;
                    sh.enc_in.fetch_add(1, Ordering::Relaxed);
                    in_times.push_back((pts, t_enq));
                    if in_times.len() > 64 {
                        in_times.pop_front();
                    }
                }
                Err(e) => {
                    sh.log(format!("encode: ProcessInput {}", e));
                    need = 0;
                }
            }
        }
    }
    enc.shutdown();
}

// ---------------------------------------------------------------------------------------------
// network
// ---------------------------------------------------------------------------------------------

fn reader(mut s: TcpStream, tx: Sender<Out>) {
    let mut p = FrameParser::new(true);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) => {
                let _ = tx.send(Out::Closed("EOF".into()));
                return;
            }
            Ok(n) => {
                p.push(&buf[..n]);
                loop {
                    match p.next() {
                        Ok(Some(Event::Frame(f))) => {
                            if tx.send(Out::Ctl(f)).is_err() {
                                return;
                            }
                        }
                        Ok(Some(Event::Preamble { major, .. })) => {
                            if major != VERSION_MAJOR {
                                let _ = tx.send(Out::Closed(format!("receiver protocol major {}", major)));
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(Out::Closed(format!("framing error: {}", e)));
                            return;
                        }
                    }
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => {
                let _ = tx.send(Out::Closed(format!("read error: {}", e)));
                return;
            }
        }
    }
}

fn set_sndbuf(s: &TcpStream, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_SNDBUF};
    unsafe {
        let _ = setsockopt(SOCKET(s.as_raw_socket() as usize), SOL_SOCKET, SO_SNDBUF, Some(&bytes.to_ne_bytes()));
    }
}

fn sender_id() -> String {
    let dir = std::env::var("APPDATA").map(|a| std::path::PathBuf::from(a).join("PixaCast")).ok();
    if let Some(d) = &dir {
        if let Ok(s) = std::fs::read_to_string(d.join("sender_id")) {
            let s = s.trim().to_string();
            if s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()) {
                return s;
            }
        }
    }
    let id = pixacast_proto::random_id();
    if let Some(d) = &dir {
        let _ = std::fs::create_dir_all(d);
        let _ = std::fs::write(d.join("sender_id"), &id);
    }
    id
}

fn cpu_time_100ns() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let f = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    f(k) + f(u)
}

fn bye(s: &mut TcpStream, reason: &str) {
    let _ = s.write_all(&encode_json(msg::BYE, now_us(), &json::obj(vec![("reason", json::s(reason))])));
    let _ = s.flush();
    let _ = s.shutdown(Shutdown::Write);
}

struct Pacing {
    last: Option<i64>,
    deltas: Vec<i64>,
}

impl Pacing {
    fn summary(&self, period: i64) -> String {
        if self.deltas.is_empty() {
            return "no frames".into();
        }
        let n = self.deltas.len() as f64;
        let mean = self.deltas.iter().sum::<i64>() as f64 / n;
        let var = self.deltas.iter().map(|&d| (d as f64 - mean).powi(2)).sum::<f64>() / n;
        let mut s = self.deltas.clone();
        s.sort_unstable();
        let pct = |p: f64| s[((n - 1.0) * p) as usize] as f64 / 1000.0;
        let long = s.iter().filter(|&&d| d > period * 3 / 2).count();
        format!(
            "{} intervals: mean {:.2} ms, sd {:.2} ms, p1 {:.2} / p50 {:.2} / p99 {:.2} / max {:.2} ms, {} > 1.5x period",
            s.len(),
            mean / 1000.0,
            var.sqrt() / 1000.0,
            pct(0.01),
            pct(0.5),
            pct(0.99),
            pct(1.0),
            long
        )
    }
}

fn main() {
    // Per-monitor DPI awareness first, so capture sees physical pixels (1920x1080, not 1536x864).
    unsafe {
        use windows::Win32::UI::HiDpi::*;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let o = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, USAGE);
            std::process::exit(1);
        }
    };
    let code = run(o);
    std::process::exit(code);
}

fn run(o: Opts) -> i32 {
    unsafe {
        use windows::Win32::Media::MediaFoundation::*;
        use windows::Win32::System::Com::*;
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            eprintln!("MFStartup failed: {}", e);
            return 1;
        }
        let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }
    let sh = Arc::new(Shared {
        stop: AtomicBool::new(false),
        force_idr: AtomicBool::new(false),
        target_kbps: AtomicU32::new(o.kbps),
        skip_encode: AtomicBool::new(false),
        ticks: AtomicU64::new(0),
        new_frames: AtomicU64::new(0),
        repeats: AtomicU64::new(0),
        cap_superseded: AtomicU64::new(0),
        pre_drops: AtomicU64::new(0),
        enc_in: AtomicU64::new(0),
        enc_q_drops: AtomicU64::new(0),
        enc_out: AtomicU64::new(0),
        idr_forced: AtomicU64::new(0),
        late_ticks: AtomicU64::new(0),
        max_tick_late_us: AtomicI64::new(0),
        audio_chunks: AtomicU64::new(0),
        audio_resyncs: AtomicU32::new(0),
        audio_reopen: AtomicU32::new(0),
        enc_lat_us_sum: AtomicI64::new(0),
        enc_lat_n: AtomicU64::new(0),
        source: Mutex::new(String::new()),
        end_reason: Mutex::new(None),
        t0: Instant::now(),
    });
    let codec = if o.hevc { Codec::Hevc } else { Codec::H264 };

    // capture target
    let target = match &o.window {
        None => Target::Monitor(capture::primary_monitor()),
        Some(t) => match capture::find_window(t) {
            Some(h) => {
                sh.log(format!("window: \"{}\"", capture::window_title(h)));
                Target::Window(h)
            }
            None => {
                eprintln!("no visible window matches \"{}\"", t);
                return 1;
            }
        },
    };

    // GPU + encoder first: fail fast before talking to the receiver
    let gpu = match gpu::create_gpu() {
        Ok(g) => Arc::new(g),
        Err(e) => {
            eprintln!("D3D11 device: {}", e);
            return 1;
        }
    };
    sh.log(format!("gpu: {}", gpu.adapter_name));
    let es = EncSettings {
        hevc: o.hevc,
        w: 1280,
        h: 720,
        fps: o.fps,
        kbps: o.kbps,
        peak_pct: o.peak_pct,
        vbv_ms: o.vbv_ms,
        gop_frames: o.fps * o.gop_s.max(1),
        quality: o.quality,
        rc: o.rc,
    };
    let mut enc = match Encoder::create(&gpu, &es) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("encoder: {}", e);
            return 1;
        }
    };
    for l in enc.log.drain(..) {
        sh.log(format!("encode: {}", l));
    }
    sh.log(format!(
        "encode: {} 1280x720@{} {:?} mean {} kbps peak {}% VBV {} ms GOP {} frames, B=0, low-latency off, QualityVsSpeed {}",
        if o.hevc { "HEVC Main" } else { "H.264 High" },
        o.fps,
        o.rc,
        o.kbps,
        o.peak_pct,
        o.vbv_ms,
        es.gop_frames,
        o.quality
    ));

    // connect + handshake
    let addr = match o.to.to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) => a,
        None => {
            eprintln!("bad address {}", o.to);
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
    set_sndbuf(&s, 256 * 1024);
    s.set_write_timeout(Some(Duration::from_secs(5))).ok();
    sh.log(format!("connected to {}", addr));
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PIXACAST-SENDER".into());
    let hello = json::obj(vec![
        ("name", json::s(&name)),
        ("id", json::s(&sender_id())),
        ("video", json::strs(&["h264", "hevc"])),
        ("audio", json::strs(&["pcm_s16le"])),
        ("media_control", Value::Bool(true)),
        ("media_control_long_seek", Value::Bool(true)),
        ("max", json::obj(vec![("w", json::ni(1280)), ("h", json::ni(720)), ("fps", json::ni(60))])),
    ]);
    let mut hs = encode_preamble().to_vec();
    hs.extend(encode_json(msg::HELLO, now_us(), &hello));
    if let Err(e) = s.write_all(&hs) {
        eprintln!("send HELLO: {}", e);
        return 1;
    }
    let (out_tx, out_rx) = channel::<Out>();
    {
        let rs = s.try_clone().expect("socket clone");
        let tx = out_tx.clone();
        thread::spawn(move || reader(rs, tx));
    }
    let deadline = Instant::now() + Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    let ack = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match out_rx.recv_timeout(left) {
            Ok(Out::Ctl(f)) if f.typ == msg::HELLO_ACK => break json::parse_bytes(&f.payload).unwrap_or(Value::Null),
            Ok(Out::Ctl(f)) if f.typ == msg::BYE => {
                eprintln!("receiver BYE: {}", String::from_utf8_lossy(&f.payload));
                return 1;
            }
            Ok(Out::Closed(r)) => {
                eprintln!("connection closed during handshake: {}", r);
                return 1;
            }
            Ok(_) => continue,
            Err(_) => {
                eprintln!("no HELLO_ACK within 5 s");
                bye(&mut s, "handshake timeout");
                return 1;
            }
        }
    };
    if ack.get("accept").and_then(|v| v.as_bool()) != Some(true) {
        eprintln!("receiver refused: {}", ack.str_or("reason", "?"));
        return 1;
    }
    sh.log(format!("receiver \"{}\" accepted; jitter {} ms", ack.str_or("name", "?"), ack.i64_or("jitter_ms", 0)));
    let rx_ok = ack
        .get("video")
        .and_then(|v| v.as_arr())
        .map(|a| {
            a.iter().any(|c| {
                c.str_or("codec", "") == codec.name()
                    && c.i64_or("max_w", 1920) >= 1280
                    && c.i64_or("max_h", 1080) >= 720
                    && c.i64_or("max_fps", 60) >= o.fps as i64
            })
        })
        .unwrap_or(false);
    if !rx_ok {
        eprintln!("receiver cannot decode {} 1280x720@{}", codec.name(), o.fps);
        bye(&mut s, "no common video codec");
        return 1;
    }
    let audio_ok = o.audio && ack.str_list("audio").iter().any(|a| a == "pcm_s16le");
    let mut cap_kbps = ack.i64_or("max_kbps", 0).max(0) as u32;
    let eff = |cap: u32| if cap == 0 { o.kbps } else { cap.min(o.kbps) };
    let mut seq = 1u32;
    let mk_cfg = |seq: u32, kbps: u32| StreamConfig {
        seq,
        video: Some(VideoConfig { codec, w: 1280, h: 720, fps: o.fps, kbps }),
        audio: if audio_ok { Some(AudioConfig::pcm_default()) } else { None },
    };
    sh.target_kbps.store(eff(cap_kbps), Ordering::SeqCst);
    if let Err(e) = s.write_all(&encode_json(msg::CONFIG, now_us(), &mk_cfg(seq, eff(cap_kbps)).to_json())) {
        eprintln!("send CONFIG: {}", e);
        return 1;
    }
    sh.log(format!("CONFIG {}", mk_cfg(seq, eff(cap_kbps)).to_json()));

    // threads
    let media_tx = media::start(Arc::clone(&sh));
    let (enc_tx, enc_rx) = channel::<EncMsg>();
    {
        let ev = SendBox(enc.events.clone());
        let tx = enc_tx.clone();
        thread::spawn(move || encoder::event_thread(ev, tx));
    }
    let enc_handle = {
        let sh2 = sh.clone();
        let tx = out_tx.clone();
        let encb = SendBox(enc);
        let hevc = o.hevc;
        thread::spawn(move || {
            let e = encb;
            encoder_thread(sh2, e.0, hevc, enc_rx, tx)
        })
    };
    let vid_handle = {
        let sh2 = sh.clone();
        let g = gpu.clone();
        let o2 = o.clone();
        let tx = enc_tx.clone();
        thread::spawn(move || video_thread(sh2, g, o2, target, tx))
    };
    let aud_handle = if audio_ok {
        let sh2 = sh.clone();
        let tx = out_tx.clone();
        Some(thread::spawn(move || audio::run(sh2, move |pts, data| tx.send(Out::Audio(pts, data)).is_ok())))
    } else {
        None
    };
    drop(out_tx);

    // main send loop
    // --dump FILE: exact sent video ES, plus FILE.pts.csv (video index/pts/key, first audio pts)
    // and FILE.pcm (sent audio, s16le 48 kHz stereo) for offline A/V-sync and pacing analysis
    let mut dump = o.dump.as_ref().and_then(|p| std::fs::File::create(p).ok());
    let mut dump_csv = o.dump.as_ref().and_then(|p| std::fs::File::create(format!("{}.pts.csv", p)).ok());
    let mut dump_pcm = o.dump.as_ref().and_then(|p| std::fs::File::create(format!("{}.pcm", p)).ok());
    let period = 1_000_000 / o.fps as i64;
    let t_start = Instant::now();
    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut last_stat = Instant::now();
    let mut cpu0 = (cpu_time_100ns(), Instant::now());
    let cpu_start = cpu0;
    let ncpu = thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let mut sent_key = false;
    let mut drop_until_key = false;
    let (mut vframes, mut vkeys, mut vbytes, mut abytes, mut achunks) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut sec_bytes, mut sec_frames, mut sec_keys, mut sec_maxau) = (0u64, 0u64, 0u64, 0usize);
    let mut post_drops = 0u64;
    let mut last_vpts = i64::MIN;
    let mut last_apts_end: Option<i64> = None;
    let mut rtt_ms = f64::NAN;
    let mut rx_stats = String::new();
    let mut last_req_idr: Option<Instant> = None;
    let mut idr_lat: Vec<f64> = Vec::new();
    let mut cpu_samples: Vec<f64> = Vec::new();
    let mut max_age_ms = 0f64;
    let mut pacing = Pacing { last: None, deltas: Vec::new() };
    let mut age_sum = 0f64;
    let mut age_n = 0u64;

    let fail = |sh: &Shared, why: String| sh.end(why);
    while !sh.stop.load(Ordering::Relaxed) {
        if CTRL_C.load(Ordering::Relaxed) {
            fail(&sh, "user".into());
            break;
        }
        if let Some(sec) = o.seconds {
            if t_start.elapsed().as_secs_f64() >= sec {
                fail(&sh, "done".into());
                break;
            }
        }
        match out_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Out::Video(au)) => {
                let age = (now_us() - au.pts_us) as f64 / 1000.0;
                max_age_ms = max_age_ms.max(age);
                age_sum += age;
                age_n += 1;
                // backlog control (PROTOCOL: sender keeps its own queue measurable)
                if age > 400.0 {
                    sh.skip_encode.store(true, Ordering::Relaxed);
                } else if age < 150.0 {
                    sh.skip_encode.store(false, Ordering::Relaxed);
                }
                if age > 1500.0 && !au.key {
                    // hopeless backlog: drop encoded frames, ask for an IDR to resume
                    if !drop_until_key {
                        sh.log(format!("net: backlog {:.0} ms -> dropping until next IDR", age));
                        sh.force_idr.store(true, Ordering::SeqCst);
                    }
                    drop_until_key = true;
                }
                if (!sent_key || drop_until_key) && !au.key {
                    post_drops += 1;
                    continue;
                }
                if au.pts_us <= last_vpts {
                    post_drops += 1;
                    continue;
                }
                drop_until_key = false;
                sent_key = true;
                if au.key {
                    vkeys += 1;
                    sec_keys += 1;
                    if let Some(t) = last_req_idr.take() {
                        let ms = t.elapsed().as_secs_f64() * 1000.0;
                        idr_lat.push(ms);
                        sh.log(format!("net: IDR sent {:.1} ms after REQ_IDR ({} B)", ms, au.data.len()));
                    }
                }
                if let Some(p) = pacing.last {
                    pacing.deltas.push(au.pts_us - p);
                }
                pacing.last = Some(au.pts_us);
                last_vpts = au.pts_us;
                let fl = if au.key { flags::KEY } else { 0 };
                if let Err(e) = s.write_all(&encode_frame(msg::VIDEO, fl, au.pts_us, &au.data)) {
                    fail(&sh, format!("send failed: {}", e));
                    break;
                }
                if let Some(f) = dump.as_mut() {
                    let _ = f.write_all(&au.data);
                }
                if let Some(f) = dump_csv.as_mut() {
                    let _ = writeln!(f, "v,{},{},{}", vframes, au.pts_us, au.key as u8);
                }
                vframes += 1;
                vbytes += au.data.len() as u64;
                sec_bytes += au.data.len() as u64;
                sec_frames += 1;
                sec_maxau = sec_maxau.max(au.data.len());
            }
            Ok(Out::Audio(pts, data)) => {
                if let Some(end) = last_apts_end {
                    if (pts - end).abs() > 2000 {
                        sh.log(format!("audio: timeline jump {} us", pts - end));
                    }
                }
                last_apts_end = Some(pts + data.len() as i64 / 4 * 1_000_000 / 48_000);
                if let Err(e) = s.write_all(&encode_frame(msg::AUDIO, 0, pts, &data)) {
                    fail(&sh, format!("send failed: {}", e));
                    break;
                }
                if let Some(f) = dump_pcm.as_mut() {
                    if abytes == 0 {
                        if let Some(c) = dump_csv.as_mut() {
                            let _ = writeln!(c, "a,0,{},0", pts);
                        }
                    }
                    let _ = f.write_all(&data);
                }
                abytes += data.len() as u64;
                achunks += 1;
            }
            Ok(Out::Ctl(f)) => {
                last_rx = Instant::now();
                match f.typ {
                    msg::PING => {
                        let _ = s.write_all(&encode_frame(msg::PONG, 0, now_us(), &f.payload));
                    }
                    msg::PONG => {
                        if f.payload.len() >= 8 {
                            let t = i64::from_be_bytes(f.payload[..8].try_into().unwrap());
                            rtt_ms = (now_us() - t) as f64 / 1000.0;
                        }
                    }
                    msg::STATS => {
                        if let Ok(v) = json::parse_bytes(&f.payload) {
                            rx_stats = format!(
                                "rx {} kbps vq {} aq {} late {} drop {} stall {}",
                                v.i64_or("rx_kbps", -1),
                                v.i64_or("vq_ms", -1),
                                v.i64_or("aq_ms", -1),
                                v.i64_or("late", -1),
                                v.i64_or("drop", -1),
                                v.i64_or("stalls", -1)
                            );
                        }
                    }
                    msg::REQ_IDR => {
                        if last_req_idr.is_none() {
                            last_req_idr = Some(Instant::now());
                        }
                        sh.force_idr.store(true, Ordering::SeqCst);
                        sh.log("net: REQ_IDR".into());
                    }
                    msg::REQ_BITRATE => {
                        if f.payload.len() >= 4 {
                            cap_kbps = u32::from_be_bytes(f.payload[..4].try_into().unwrap());
                            let k = eff(cap_kbps);
                            sh.target_kbps.store(k, Ordering::SeqCst);
                            seq += 1;
                            let _ = s.write_all(&encode_json(msg::CONFIG, now_us(), &mk_cfg(seq, k).to_json()));
                            sh.log(format!("net: REQ_BITRATE {} kbps -> effective {} kbps, CONFIG seq {}", cap_kbps, k, seq));
                        }
                    }
                    msg::MEDIA_CONTROL if f.flags == 0 => {
                        if let Some(action) = MediaControl::decode(&f.payload) {
                            let _ = media_tx.try_send(action);
                        }
                    }
                    msg::BYE => {
                        fail(&sh, format!("receiver BYE {}", String::from_utf8_lossy(&f.payload)));
                        break;
                    }
                    _ => {}
                }
            }
            Ok(Out::Closed(r)) => {
                fail(&sh, format!("receiver closed: {}", r));
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                fail(&sh, "all producers stopped".into());
                break;
            }
        }
        if let Some((t, k)) = o.bitrate_step {
            if t_start.elapsed().as_secs_f64() >= t && cap_kbps != k {
                cap_kbps = k;
                let k = eff(cap_kbps);
                sh.target_kbps.store(k, Ordering::SeqCst);
                seq += 1;
                let _ = s.write_all(&encode_json(msg::CONFIG, now_us(), &mk_cfg(seq, k).to_json()));
                sh.log(format!("debug: bitrate step to {} kbps, CONFIG seq {}", k, seq));
            }
        }
        if last_ping.elapsed() >= Duration::from_millis(KEEPALIVE_INTERVAL_MS) {
            last_ping = Instant::now();
            let now = now_us();
            let _ = s.write_all(&encode_frame(msg::PING, 0, now, &(now as u64).to_be_bytes()));
        }
        if last_rx.elapsed() >= Duration::from_millis(DEAD_PEER_MS) {
            fail(&sh, "timeout".into());
            break;
        }
        if last_stat.elapsed() >= Duration::from_secs(1) {
            let dt = last_stat.elapsed().as_secs_f64();
            last_stat = Instant::now();
            let c = cpu_time_100ns();
            let cpu = (c - cpu0.0) as f64 / 1e7 / cpu0.1.elapsed().as_secs_f64() * 100.0;
            cpu0 = (c, Instant::now());
            cpu_samples.push(cpu);
            if o.stats {
                let el = sh.enc_lat_n.swap(0, Ordering::Relaxed);
                let es_ = sh.enc_lat_us_sum.swap(0, Ordering::Relaxed);
                sh.log(format!(
                    "{} | v {:4.1} fps {:5.2} Mbps key {} max {:5.1} KB | new {} rep {} skip {} drop {}/{}/{} | enc {:4.1} ms | age {:5.1} ms | a {} | cpu {:4.1}% ({:.2}% of {} threads) | rtt {:.1} ms | {}",
                    sh.source.lock().unwrap(),
                    sec_frames as f64 / dt,
                    sec_bytes as f64 * 8.0 / 1e6 / dt,
                    sec_keys,
                    sec_maxau as f64 / 1024.0,
                    sh.new_frames.load(Ordering::Relaxed),
                    sh.repeats.load(Ordering::Relaxed),
                    sh.cap_superseded.load(Ordering::Relaxed),
                    sh.pre_drops.load(Ordering::Relaxed),
                    sh.enc_q_drops.load(Ordering::Relaxed),
                    post_drops,
                    if el > 0 { es_ as f64 / el as f64 / 1000.0 } else { f64::NAN },
                    if age_n > 0 { age_sum / age_n as f64 } else { f64::NAN },
                    achunks,
                    cpu,
                    cpu / ncpu,
                    ncpu as u32,
                    rtt_ms,
                    rx_stats
                ));
            }
            age_sum = 0.0;
            age_n = 0;
            sec_bytes = 0;
            sec_frames = 0;
            sec_keys = 0;
            sec_maxau = 0;
        }
    }

    // shutdown
    let reason = sh.end_reason.lock().unwrap().clone().unwrap_or_else(|| "done".into());
    sh.stop.store(true, Ordering::SeqCst);
    let _ = enc_tx.send(EncMsg::Stop);
    let _ = vid_handle.join();
    let _ = enc_handle.join();
    if let Some(h) = aud_handle {
        let _ = h.join();
    }
    let wire_reason = if reason.starts_with("receiver") || reason.starts_with("send failed") { "done".to_string() } else { reason.clone() };
    bye(&mut s, &wire_reason);
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        match out_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Out::Closed(_)) | Err(RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
    let el = t_start.elapsed().as_secs_f64().max(0.001);
    let cpu_total = (cpu_time_100ns() - cpu_start.0) as f64 / 1e7 / cpu_start.1.elapsed().as_secs_f64() * 100.0;
    sh.log(format!("end: {}", reason));
    sh.log(format!(
        "summary: {:.1} s, video {} AUs ({} IDR, {} forced), {:.2} Mbps avg; audio {} chunks ({:.1} s, {} kbps); capture {} new ({} superseded before encode = fps cap) + {} repeated, {} frames emitted (poll wake-ups late >1/4 period: {}, max {:.1} ms); drops: pre-encode {} enc-queue {} post-encode {}; audio resyncs {} reopen {}",
        el,
        vframes,
        vkeys,
        sh.idr_forced.load(Ordering::Relaxed),
        vbytes as f64 * 8.0 / 1e6 / el,
        achunks,
        abytes as f64 / 192_000.0,
        (abytes as f64 * 8.0 / 1000.0 / el) as u64,
        sh.new_frames.load(Ordering::Relaxed),
        sh.cap_superseded.load(Ordering::Relaxed),
        sh.repeats.load(Ordering::Relaxed),
        sh.ticks.load(Ordering::Relaxed),
        sh.late_ticks.load(Ordering::Relaxed),
        sh.max_tick_late_us.load(Ordering::Relaxed) as f64 / 1000.0,
        sh.pre_drops.load(Ordering::Relaxed),
        sh.enc_q_drops.load(Ordering::Relaxed),
        post_drops,
        sh.audio_resyncs.load(Ordering::Relaxed),
        sh.audio_reopen.load(Ordering::Relaxed),
    ));
    sh.log(format!("pacing (video pts): {}", pacing.summary(period)));
    sh.log(format!("latency capture->send: max {:.1} ms", max_age_ms));
    if !idr_lat.is_empty() {
        sh.log(format!("REQ_IDR -> KEY sent: {:?} ms", idr_lat.iter().map(|x| (x * 10.0).round() / 10.0).collect::<Vec<_>>()));
    }
    let mut cs = cpu_samples.clone();
    cs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    sh.log(format!(
        "cpu: {:.1}% of one core avg over the run ({:.2}% of all {} threads); per-second median {:.1}%, max {:.1}%",
        cpu_total,
        cpu_total / ncpu,
        ncpu as u32,
        cs.get(cs.len() / 2).copied().unwrap_or(f64::NAN),
        cs.last().copied().unwrap_or(f64::NAN)
    ));
    unsafe {
        let _ = windows::Win32::Media::MediaFoundation::MFShutdown();
    }
    let ok = matches!(reason.as_str(), "done" | "user") || reason.starts_with("receiver BYE") || reason.starts_with("receiver closed");
    if ok {
        0
    } else {
        2
    }
}
