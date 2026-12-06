//! pixacast-refrecv: PC reference receiver for the PixaCast v1 protocol (PROTOCOL.md).
//! Listens on TCP 47800, completes the handshake, validates framing, writes elementary
//! streams (out.h264 / out.hevc / out.wav), optionally pipes video to ffplay, prints
//! per-second stats and sends STATS / PING / REQ_IDR / REQ_BITRATE back to the sender.

use pixacast_proto::json::{self, Value};
use pixacast_proto::proto::*;
use pixacast_proto::sync::{playout_pts, BaseOffset};
use pixacast_proto::validate::{Issue, Sev, Validator};
use pixacast_proto::wav::WavWriter;
use pixacast_proto::{mono_us, random_id};

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
mod ctrlc {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(h: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }
    unsafe extern "system" fn handler(_ctrl: u32) -> i32 {
        super::STOP.store(true, std::sync::atomic::Ordering::SeqCst);
        1
    }
    pub fn install() {
        unsafe {
            SetConsoleCtrlHandler(Some(handler), 1);
        }
    }
}
#[cfg(not(windows))]
mod ctrlc {
    pub fn install() {}
}

const USAGE: &str = "pixacast-refrecv - PixaCast v1 reference receiver (see PROTOCOL.md)

USAGE: pixacast-refrecv [options]
  --bind ADDR            listen address (default 127.0.0.1:47800; use 0.0.0.0:47800 for LAN,
                         which makes Windows Firewall ask once)
  --out DIR              output directory for out.h264|out.hevc + out.wav (default .)
  --no-files             do not write elementary streams
  --play                 pipe video into 'ffplay -' for viewing
  --jitter-ms J          jitter target used for the vq/aq/late model (default 150)
  --request-idr-every N  send REQ_IDR every N seconds (default 0 = off)
  --request-bitrate K    send REQ_BITRATE K kbps once after the first CONFIG
  --duration S           end each session (BYE) after S seconds (default 0 = no limit)
  --once                 exit after the first session (exit code 2 if it had errors)
  --name NAME            receiver name in HELLO_ACK / discovery (default PixaCast-RefRecv)
  --codecs LIST          advertised decoders, e.g. h264,hevc (default h264,hevc)
  --max WxH@FPS          advertised max video (default 1920x1080@60)
  --discovery            answer UDP 47801 discovery queries (and beacon if bound to 0.0.0.0)
  --verbose              print every validation issue (default: first 3 per kind)
";

#[derive(Clone)]
struct Opts {
    bind: String,
    out: PathBuf,
    files: bool,
    play: bool,
    jitter_ms: u32,
    idr_every: u64,
    req_kbps: Option<u32>,
    duration: u64,
    once: bool,
    name: String,
    codecs: Vec<Codec>,
    max_w: u32,
    max_h: u32,
    max_fps: u32,
    discovery: bool,
    verbose: bool,
}

fn parse_opts() -> Result<Opts, String> {
    let mut o = Opts {
        bind: format!("127.0.0.1:{}", TCP_PORT),
        out: PathBuf::from("."),
        files: true,
        play: false,
        jitter_ms: 150,
        idr_every: 0,
        req_kbps: None,
        duration: 0,
        once: false,
        name: "PixaCast-RefRecv".into(),
        codecs: vec![Codec::H264, Codec::Hevc],
        max_w: 1920,
        max_h: 1080,
        max_fps: 60,
        discovery: false,
        verbose: false,
    };
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut val = || a.next().ok_or_else(|| format!("{} needs a value", k));
        match k.as_str() {
            "--bind" => o.bind = val()?,
            "--out" => o.out = PathBuf::from(val()?),
            "--no-files" => o.files = false,
            "--play" => o.play = true,
            "--jitter-ms" => o.jitter_ms = val()?.parse().map_err(|_| "bad --jitter-ms")?,
            "--request-idr-every" => o.idr_every = val()?.parse().map_err(|_| "bad --request-idr-every")?,
            "--request-bitrate" => o.req_kbps = Some(val()?.parse().map_err(|_| "bad --request-bitrate")?),
            "--duration" => o.duration = val()?.parse().map_err(|_| "bad --duration")?,
            "--once" => o.once = true,
            "--name" => o.name = val()?,
            "--codecs" => {
                o.codecs = val()?
                    .split(',')
                    .map(|c| Codec::parse(c.trim()).ok_or_else(|| format!("unknown codec {}", c)))
                    .collect::<Result<_, _>>()?
            }
            "--max" => {
                let v = val()?;
                let (wh, f) = v.split_once('@').ok_or("--max wants WxH@FPS")?;
                let (w, h) = wh.split_once('x').ok_or("--max wants WxH@FPS")?;
                o.max_w = w.parse().map_err(|_| "bad --max")?;
                o.max_h = h.parse().map_err(|_| "bad --max")?;
                o.max_fps = f.parse().map_err(|_| "bad --max")?;
            }
            "--discovery" => o.discovery = true,
            "--verbose" => o.verbose = true,
            "-h" | "--help" => {
                print!("{}", USAGE);
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {}", k)),
        }
    }
    Ok(o)
}

fn main() {
    let o = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, USAGE);
            std::process::exit(1);
        }
    };
    ctrlc::install();
    let _ = mono_us();
    let caps = ReceiverCaps {
        name: o.name.clone(),
        id: random_id(),
        codecs: o.codecs.clone(),
        max_w: o.max_w,
        max_h: o.max_h,
        max_fps: o.max_fps,
        audio: vec!["pcm_s16le".into()],
        jitter_ms: o.jitter_ms,
        max_kbps: 0,
        stats_ms: 1000,
    };
    if o.files {
        if let Err(e) = std::fs::create_dir_all(&o.out) {
            eprintln!("error: cannot create {}: {}", o.out.display(), e);
            std::process::exit(1);
        }
    }
    let listener = match TcpListener::bind(&o.bind) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: cannot listen on {}: {}", o.bind, e);
            std::process::exit(1);
        }
    };
    listener.set_nonblocking(true).expect("nonblocking");
    let local = listener.local_addr().unwrap();
    println!("pixacast-refrecv: listening on {} (protocol PXC1 v{}.{}), name '{}'", local, VERSION_MAJOR, VERSION_MINOR, caps.name);
    let busy = Arc::new(AtomicBool::new(false));
    if o.discovery {
        let (c, b, ip) = (caps.clone(), busy.clone(), local.ip());
        thread::spawn(move || discovery(ip, local.port(), c, b));
    }

    let mut session: Option<thread::JoinHandle<i32>> = None;
    let mut sid = 0u32;
    let mut exit_code = 0;
    loop {
        if let Some(h) = &session {
            if h.is_finished() {
                let code = session.take().unwrap().join().unwrap_or(2);
                busy.store(false, SeqCst);
                if o.once {
                    exit_code = code;
                    break;
                }
            }
        }
        if STOP.load(SeqCst) && session.is_none() {
            break;
        }
        match listener.accept() {
            Ok((s, peer)) => {
                let _ = s.set_nonblocking(false);
                if session.is_some() {
                    println!("[{}] busy: rejecting second sender", peer);
                    let c = caps.clone();
                    thread::spawn(move || reject_busy(s, &c));
                    continue;
                }
                sid += 1;
                busy.store(true, SeqCst);
                let (oc, cc) = (o.clone(), caps.clone());
                session = Some(thread::spawn(move || run_session(s, peer, &oc, &cc, sid)));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                eprintln!("accept error: {}", e);
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    std::process::exit(exit_code);
}

fn reject_busy(mut s: TcpStream, caps: &ReceiverCaps) {
    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
    let mut out = encode_preamble().to_vec();
    out.extend(encode_json(msg::HELLO_ACK, mono_us(), &caps.hello_ack(false, "busy")));
    out.extend(encode_json(msg::BYE, mono_us(), &json::obj(vec![("reason", json::s("busy"))])));
    let _ = s.write_all(&out);
    let _ = s.shutdown(Shutdown::Write);
    thread::sleep(Duration::from_millis(200));
}

// ---------------------------------------------------------------------------
// ffplay viewer
// ---------------------------------------------------------------------------

struct Player {
    child: Child,
    tx: Option<SyncSender<Vec<u8>>>,
    dropped: u64,
}

impl Player {
    fn start(codec: Codec, fps: u32) -> Option<Player> {
        let mut child = Command::new("ffplay")
            .args(["-hide_banner", "-loglevel", "error", "-fflags", "nobuffer", "-flags", "low_delay", "-framedrop"])
            .args(["-probesize", "32768", "-analyzeduration", "0", "-window_title", "PixaCast refrecv"])
            .args(["-framerate", &fps.max(1).to_string(), "-f", codec.name(), "-i", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| eprintln!("--play: cannot start ffplay: {}", e))
            .ok()?;
        let mut stdin = child.stdin.take()?;
        let (tx, rx) = sync_channel::<Vec<u8>>(240);
        thread::spawn(move || {
            for buf in rx {
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        });
        Some(Player { child, tx: Some(tx), dropped: 0 })
    }
    fn send(&mut self, au: &[u8]) {
        if let Some(tx) = &self.tx {
            match tx.try_send(au.to_vec()) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => self.dropped += 1,
                Err(TrySendError::Disconnected(_)) => self.tx = None,
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.tx = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Sec {
    vframes: u64,
    vbytes: u64,
    keys: u64,
    intra: u64,
    max_frame: usize,
    abytes: u64,
    aus: i64,
    vmin_off: Option<i64>,
    amin_off: Option<i64>,
    pad_bytes: u64,
}

#[derive(Default)]
struct Totals {
    vframes: u64,
    vbytes: u64,
    keys: u64,
    intra: u64,
    max_frame: usize,
    fed: u64,
    not_fed: u64,
    late: u64,
    stalls: u64,
    abytes: u64,
    aus: i64,
    agaps: u64,
    idr_reqs: u64,
    idr_resp_ms: Vec<f64>,
    rtt_ms: Option<f64>,
}

struct Session<'a> {
    s: TcpStream,
    o: &'a Opts,
    caps: &'a ReceiverCaps,
    tag: String,
    t0: Instant,
    val: Validator,
    issues: BTreeMap<&'static str, (Sev, u64)>,
    vfile: Option<BufWriter<File>>,
    vfile_codec: Option<Codec>,
    wav: Option<WavWriter>,
    player: Option<Player>,
    sec: Sec,
    tot: Totals,
    base_v: BaseOffset,
    base_a: BaseOffset,
    last_vpts: Option<i64>,
    last_aend: Option<i64>,
    last_v_arrival: Option<i64>,
    idr_req_at: Option<i64>,
    sent_bitrate_req: bool,
    hello: bool,
    configured: bool,
    fatal: bool,
}

fn ms(us: i64) -> f64 {
    us as f64 / 1000.0
}

impl<'a> Session<'a> {
    fn send(&mut self, bytes: &[u8]) -> bool {
        match self.s.write_all(bytes) {
            Ok(()) => true,
            Err(e) => {
                println!("{} send failed: {}", self.tag, e);
                false
            }
        }
    }
    fn send_json(&mut self, typ: u8, v: &Value) -> bool {
        let f = encode_json(typ, mono_us(), v);
        self.send(&f)
    }
    fn bye(&mut self, reason: &str) {
        let v = json::obj(vec![("reason", json::s(reason))]);
        self.send_json(msg::BYE, &v);
        let _ = self.s.shutdown(Shutdown::Write);
    }
    fn issue(&mut self, i: Issue) {
        let e = self.issues.entry(i.kind).or_insert((i.sev, 0));
        e.1 += 1;
        if self.o.verbose || e.1 <= 3 {
            let lvl = if i.sev == Sev::Error { "ERROR" } else { "warn" };
            println!("{} {} [{}] {}{}", self.tag, lvl, i.kind, i.detail, if !self.o.verbose && e.1 == 3 { " (further ones counted silently)" } else { "" });
        }
    }
    fn errors(&self) -> u64 {
        self.issues.values().filter(|(s, _)| *s == Sev::Error).map(|(_, n)| n).sum()
    }
    fn warns(&self) -> u64 {
        self.issues.values().filter(|(s, _)| *s == Sev::Warn).map(|(_, n)| n).sum()
    }
    fn master_base(&self) -> Option<i64> {
        let audio = self.val.cfg.as_ref().map(|c| c.audio.is_some()).unwrap_or(false);
        if audio {
            self.base_a.base().or(self.base_v.base())
        } else {
            self.base_v.base()
        }
    }

    fn on_hello(&mut self, f: &Frame) {
        let v = match json::parse_bytes(&f.payload) {
            Ok(v) => v,
            Err(e) => {
                self.issue(Issue { sev: Sev::Error, kind: "hello_json", detail: e });
                self.bye("error: bad HELLO");
                self.fatal = true;
                return;
            }
        };
        if self.hello {
            self.issue(Issue { sev: Sev::Warn, kind: "hello_twice", detail: "second HELLO ignored".into() });
            return;
        }
        self.hello = true;
        let svid = v.str_list("video");
        let saud = v.str_list("audio");
        println!(
            "{} HELLO from '{}' id={} video={:?} audio={:?} max={}",
            self.tag,
            v.str_or("name", "?"),
            v.str_or("id", "?"),
            svid,
            saud,
            v.get("max").map(|m| m.to_string()).unwrap_or_default()
        );
        let common = svid.iter().any(|c| Codec::parse(c).map(|c| self.caps.codecs.contains(&c)).unwrap_or(false));
        let ack = if common { self.caps.hello_ack(true, "") } else { self.caps.hello_ack(false, "no common video codec") };
        self.send_json(msg::HELLO_ACK, &ack);
        if !common {
            self.bye("no common video codec");
            self.fatal = true;
        }
    }

    fn on_config(&mut self, f: &Frame) {
        if !self.hello {
            self.issue(Issue { sev: Sev::Error, kind: "config_before_hello", detail: "CONFIG before HELLO".into() });
        }
        let c = match json::parse_bytes(&f.payload).and_then(|v| StreamConfig::from_json(&v)) {
            Ok(c) => c,
            Err(e) => {
                self.issue(Issue { sev: Sev::Error, kind: "config_invalid", detail: e.clone() });
                self.bye(&format!("unsupported config: {}", e));
                self.fatal = true;
                return;
            }
        };
        if let Some(v) = &c.video {
            if !self.caps.supports(v) {
                let why = format!("unsupported config: {} {}x{}@{}", v.codec.name(), v.w, v.h, v.fps);
                self.issue(Issue { sev: Sev::Error, kind: "config_unsupported", detail: why.clone() });
                self.bye(&why);
                self.fatal = true;
                return;
            }
        }
        println!("{} CONFIG {}", self.tag, c.to_json());
        for i in self.val.on_config(c.clone()) {
            self.issue(i);
        }
        self.configured = true;
        if let Some(v) = &c.video {
            if self.vfile_codec != Some(v.codec) {
                self.vfile_codec = Some(v.codec);
                if self.o.files {
                    let p = self.o.out.join(format!("out.{}", v.codec.name()));
                    match File::create(&p) {
                        Ok(f) => {
                            println!("{} writing video to {}", self.tag, p.display());
                            self.vfile = Some(BufWriter::with_capacity(1 << 20, f));
                        }
                        Err(e) => println!("{} cannot create {}: {}", self.tag, p.display(), e),
                    }
                }
                if self.o.play {
                    self.player = None;
                    self.player = Player::start(v.codec, v.fps);
                }
            }
        }
        if let Some(a) = &c.audio {
            if self.wav.is_none() && self.o.files {
                let p = self.o.out.join("out.wav");
                match WavWriter::create(&p, a.rate, a.ch as u16) {
                    Ok(w) => {
                        println!("{} writing audio to {}", self.tag, p.display());
                        self.wav = Some(w);
                    }
                    Err(e) => println!("{} cannot create {}: {}", self.tag, p.display(), e),
                }
            }
        }
        if let (Some(k), false) = (self.o.req_kbps, self.sent_bitrate_req) {
            self.sent_bitrate_req = true;
            println!("{} -> REQ_BITRATE {} kbps", self.tag, k);
            let fr = encode_frame(msg::REQ_BITRATE, 0, mono_us(), &k.to_be_bytes());
            self.send(&fr);
        }
    }

    fn on_video(&mut self, f: &Frame, arrival: i64) {
        let v = self.val.on_video(f.flags, f.pts, &f.payload);
        for i in v.issues {
            self.issue(i);
        }
        if f.flags & flags::DISCONT != 0 {
            self.base_v.reset();
            self.base_a.reset();
        }
        let n = f.payload.len();
        self.sec.vframes += 1;
        self.sec.vbytes += n as u64;
        self.sec.max_frame = self.sec.max_frame.max(n);
        self.tot.vframes += 1;
        self.tot.vbytes += n as u64;
        self.tot.max_frame = self.tot.max_frame.max(n);
        let key = f.flags & flags::KEY != 0 && v.info.has_idr;
        if key {
            self.sec.keys += 1;
            self.tot.keys += 1;
            if let Some(t) = self.idr_req_at.take() {
                let d = ms(arrival - t);
                self.tot.idr_resp_ms.push(d);
                println!("{} KEY arrived {:.0} ms after REQ_IDR ({} B)", self.tag, d, n);
            }
        }
        if v.info.non_idr_intra {
            self.sec.intra += 1;
            self.tot.intra += 1;
        }
        // stall: > max(100 ms, 3 frame intervals) since the previous video frame
        let fps = self.val.cfg.as_ref().and_then(|c| c.video.as_ref()).map(|v| v.fps).unwrap_or(30).max(1) as i64;
        if let Some(la) = self.last_v_arrival {
            if arrival - la > (3_000_000 / fps).max(100_000) {
                self.tot.stalls += 1;
            }
        }
        self.last_v_arrival = Some(arrival);
        let off = arrival - f.pts;
        self.sec.vmin_off = Some(self.sec.vmin_off.map_or(off, |m: i64| m.min(off)));
        self.base_v.observe(arrival, f.pts);
        if let Some(b) = self.master_base() {
            if f.pts < playout_pts(arrival, b, self.o.jitter_ms as i64 * 1000) {
                self.tot.late += 1;
            }
        }
        self.last_vpts = Some(f.pts);
        if v.feed {
            self.tot.fed += 1;
            if let Some(w) = &mut self.vfile {
                let _ = w.write_all(&f.payload);
            }
            if let Some(p) = &mut self.player {
                p.send(&f.payload);
            }
        } else {
            self.tot.not_fed += 1;
        }
    }

    fn on_audio(&mut self, f: &Frame, arrival: i64) {
        let a = self.val.on_audio(f.flags, f.pts, &f.payload);
        let ok = a.dur_us > 0;
        for i in a.issues {
            if i.kind == "audio_discontinuity" {
                self.tot.agaps += 1;
            }
            self.issue(i);
        }
        if !ok {
            return;
        }
        self.sec.abytes += f.payload.len() as u64;
        self.sec.aus += a.dur_us;
        self.tot.abytes += f.payload.len() as u64;
        self.tot.aus += a.dur_us;
        let off = arrival - f.pts;
        self.sec.amin_off = Some(self.sec.amin_off.map_or(off, |m: i64| m.min(off)));
        self.base_a.observe(arrival, f.pts);
        self.last_aend = Some(f.pts + a.dur_us);
        if let Some(w) = &mut self.wav {
            let _ = w.write(&f.payload);
        }
    }

    fn tick(&mut self, secs: u64) {
        let now = mono_us();
        let j = self.o.jitter_ms as i64 * 1000;
        let (vq, aq) = match self.master_base() {
            Some(b) => {
                let p = playout_pts(now, b, j);
                (self.last_vpts.map(|x| ms(x - p)), self.last_aend.map(|x| ms(x - p)))
            }
            None => (None, None),
        };
        let drift = match (self.sec.vmin_off, self.sec.amin_off) {
            (Some(v), Some(a)) => Some(ms(v - a)),
            _ => None,
        };
        let s = std::mem::take(&mut self.sec);
        let mbps = s.vbytes as f64 * 8.0 / 1e6;
        let fmt_opt = |x: Option<f64>| x.map(|v| format!("{:+.0}", v)).unwrap_or_else(|| "-".into());
        println!(
            "{} [{:4}s] v {:3}fps {:6.2}Mbps key {} I {} max {:6.1}KB | a {:4}ms {:4.0}kbps | vq {}ms aq {}ms late {} stall {} | avdrift {}ms | rtt {} | err {} warn {}{}",
            self.tag,
            secs,
            s.vframes,
            mbps,
            s.keys,
            s.intra,
            s.max_frame as f64 / 1024.0,
            s.aus / 1000,
            s.abytes as f64 * 8.0 / 1000.0,
            fmt_opt(vq),
            fmt_opt(aq),
            self.tot.late,
            self.tot.stalls,
            drift.map(|d| format!("{:+.1}", d)).unwrap_or_else(|| "-".into()),
            self.tot.rtt_ms.map(|r| format!("{:.1}ms", r)).unwrap_or_else(|| "-".into()),
            self.errors(),
            self.warns(),
            if s.pad_bytes > 0 { format!(" | pad {:.2}Mbps", s.pad_bytes as f64 * 8.0 / 1e6) } else { String::new() }
        );
        if let Some(w) = &mut self.wav {
            let _ = w.update();
        }
        if let Some(w) = &mut self.vfile {
            let _ = w.flush();
        }
        if !self.configured {
            return;
        }
        let mut st = vec![
            ("t", json::ni(self.t0.elapsed().as_millis() as i64)),
            ("rx_kbps", json::ni(((s.vbytes + s.abytes) * 8 / 1000) as i64)),
            ("vrx", json::ni(self.tot.vframes as i64)),
            ("dec", json::ni(self.tot.fed as i64)),
            ("ren", json::ni(self.tot.fed.saturating_sub(self.tot.late) as i64)),
            ("drop", json::ni((self.tot.not_fed + self.tot.late) as i64)),
            ("late", json::ni(self.tot.late as i64)),
            ("stalls", json::ni(self.tot.stalls as i64)),
        ];
        if let Some(v) = vq {
            st.push(("vq_ms", json::ni(v as i64)));
        }
        if let Some(a) = aq {
            st.push(("aq_ms", json::ni(a as i64)));
        }
        if let Some(r) = self.tot.rtt_ms {
            st.push(("rtt_ms", json::n(r)));
        }
        if let Some(d) = drift {
            st.push(("av_ms", json::n(d)));
        }
        if s.pad_bytes > 0 {
            st.push(("pad_kbps", json::ni((s.pad_bytes * 8 / 1000) as i64)));
        }
        let stv = json::obj(st);
        self.send_json(msg::STATS, &stv);
        let now = mono_us();
        self.send(&encode_frame(msg::PING, 0, now, &(now as u64).to_be_bytes()));
        if self.o.idr_every > 0 && secs % self.o.idr_every == 0 {
            self.tot.idr_reqs += 1;
            if self.idr_req_at.is_none() {
                self.idr_req_at = Some(now);
            }
            println!("{} -> REQ_IDR", self.tag);
            self.send(&encode_frame(msg::REQ_IDR, 0, now, &[]));
        }
    }

    fn summary(&self, reason: &str) -> i32 {
        let dur = self.t0.elapsed().as_secs_f64().max(0.001);
        println!("{} ===== session end ({}) after {:.1} s =====", self.tag, reason, dur);
        println!(
            "{}   video: {} AUs ({} fed, {} dropped pre-key), {} keyframes, {} non-IDR intra, avg {:.2} Mbps, max AU {:.1} KB, late {} (J={} ms), stalls {}",
            self.tag,
            self.tot.vframes,
            self.tot.fed,
            self.tot.not_fed,
            self.tot.keys,
            self.tot.intra,
            self.tot.vbytes as f64 * 8.0 / 1e6 / dur,
            self.tot.max_frame as f64 / 1024.0,
            self.tot.late,
            self.o.jitter_ms,
            self.tot.stalls
        );
        println!(
            "{}   audio: {:.2} s of PCM ({:.0}% of wall time), {} discontinuities",
            self.tag,
            self.tot.aus as f64 / 1e6,
            self.tot.aus as f64 / 1e6 / dur * 100.0,
            self.tot.agaps
        );
        if self.tot.idr_reqs > 0 {
            let n = self.tot.idr_resp_ms.len();
            let avg = if n > 0 { self.tot.idr_resp_ms.iter().sum::<f64>() / n as f64 } else { 0.0 };
            println!("{}   REQ_IDR sent {}, answered {} (avg {:.0} ms)", self.tag, self.tot.idr_reqs, n, avg);
        }
        for (k, (sev, n)) in &self.issues {
            println!("{}   {} {} x{}", self.tag, if *sev == Sev::Error { "ERROR" } else { "warn " }, k, n);
        }
        let errs = self.errors();
        let video_ok = self.tot.vframes == 0 || self.tot.fed > 0;
        if !video_ok {
            println!("{}   no decodable video: never received a valid KEY access unit", self.tag);
        }
        let pass = errs == 0 && self.configured && video_ok;
        println!("{}   result: {}", self.tag, if pass { "PASS" } else { "FAIL" });
        if pass {
            0
        } else {
            2
        }
    }
}

fn run_session(s: TcpStream, peer: SocketAddr, o: &Opts, caps: &ReceiverCaps, sid: u32) -> i32 {
    let tag = format!("#{}", sid);
    println!("{} connection from {}", tag, peer);
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(Duration::from_millis(20)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    let mut se = Session {
        s,
        o,
        caps,
        tag,
        t0: Instant::now(),
        val: Validator::new(),
        issues: BTreeMap::new(),
        vfile: None,
        vfile_codec: None,
        wav: None,
        player: None,
        sec: Sec::default(),
        tot: Totals::default(),
        base_v: BaseOffset::new(10),
        base_a: BaseOffset::new(10),
        last_vpts: None,
        last_aend: None,
        last_v_arrival: None,
        idr_req_at: None,
        sent_bitrate_req: false,
        hello: false,
        configured: false,
        fatal: false,
    };
    se.send(&encode_preamble());
    let mut parser = FrameParser::new(true);
    let mut buf = vec![0u8; 256 * 1024];
    let mut last_rx = Instant::now();
    let mut next_tick = Duration::from_secs(1);
    let mut secs = 0u64;
    let mut warned_unknown = false;
    let reason: String;
    'outer: loop {
        if STOP.load(SeqCst) {
            se.bye("user");
            reason = "receiver stopped (Ctrl+C)".into();
            break;
        }
        if o.duration > 0 && se.t0.elapsed() >= Duration::from_secs(o.duration) {
            se.bye("duration");
            reason = format!("--duration {} reached", o.duration);
            break;
        }
        match se.s.read(&mut buf) {
            Ok(0) => {
                reason = "peer closed without BYE".into();
                se.issue(Issue { sev: Sev::Warn, kind: "eof_without_bye", detail: "TCP closed without BYE".into() });
                break;
            }
            Ok(n) => {
                parser.push(&buf[..n]);
                last_rx = Instant::now();
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => {
                reason = format!("read error: {}", e);
                break;
            }
        }
        loop {
            let ev = match parser.next() {
                Ok(Some(ev)) => ev,
                Ok(None) => break,
                Err(e) => {
                    se.issue(Issue { sev: Sev::Error, kind: "framing", detail: e.to_string() });
                    se.bye(&format!("error: {}", e));
                    reason = format!("fatal framing error: {}", e);
                    break 'outer;
                }
            };
            let arrival = mono_us();
            match ev {
                Event::Preamble { major, minor } => {
                    println!("{} preamble PXC1 v{}.{}", se.tag, major, minor);
                    if major != VERSION_MAJOR {
                        se.bye("version");
                        reason = format!("unsupported major version {}", major);
                        se.issue(Issue { sev: Sev::Error, kind: "version", detail: reason.clone() });
                        break 'outer;
                    }
                }
                Event::Frame(f) => {
                    if f.typ != msg::HELLO && !se.hello && f.typ != msg::BYE {
                        se.issue(Issue { sev: Sev::Error, kind: "before_hello", detail: format!("{} before HELLO", type_name(f.typ)) });
                    }
                    match f.typ {
                        msg::HELLO => se.on_hello(&f),
                        msg::CONFIG => se.on_config(&f),
                        msg::VIDEO => se.on_video(&f, arrival),
                        msg::AUDIO => se.on_audio(&f, arrival),
                        msg::PING => {
                            let fr = encode_frame(msg::PONG, 0, mono_us(), &f.payload);
                            se.send(&fr);
                        }
                        msg::PONG => {
                            if f.payload.len() >= 8 {
                                let t = i64::from_be_bytes(f.payload[..8].try_into().unwrap());
                                se.tot.rtt_ms = Some(ms(mono_us() - t));
                            }
                        }
                        msg::PAD => se.sec.pad_bytes += f.payload.len() as u64,
                        msg::BYE => {
                            let r = json::parse_bytes(&f.payload).map(|v| v.str_or("reason", "").to_string()).unwrap_or_default();
                            reason = format!("sender BYE '{}'", r);
                            let _ = se.s.shutdown(Shutdown::Write);
                            break 'outer;
                        }
                        msg::HELLO_ACK | msg::STATS | msg::REQ_IDR | msg::REQ_BITRATE => {
                            se.issue(Issue { sev: Sev::Warn, kind: "wrong_direction", detail: format!("{} is receiver->sender only", type_name(f.typ)) });
                        }
                        t => {
                            if !warned_unknown {
                                warned_unknown = true;
                                println!("{} skipping unknown message type 0x{:02x} ({} B)", se.tag, t, f.payload.len());
                            }
                        }
                    }
                    if se.fatal {
                        reason = "fatal handshake/config error".into();
                        break 'outer;
                    }
                }
            }
        }
        if !se.hello && se.t0.elapsed() > Duration::from_millis(HANDSHAKE_TIMEOUT_MS) {
            se.issue(Issue { sev: Sev::Error, kind: "handshake_timeout", detail: "no HELLO within 5 s".into() });
            se.bye("handshake timeout");
            reason = "handshake timeout".into();
            break;
        }
        if last_rx.elapsed() > Duration::from_millis(DEAD_PEER_MS) {
            se.issue(Issue { sev: Sev::Error, kind: "peer_dead", detail: "nothing received for 5 s".into() });
            se.bye("timeout");
            reason = "peer silent for 5 s".into();
            break;
        }
        if se.t0.elapsed() >= next_tick {
            secs += 1;
            next_tick += Duration::from_secs(1);
            se.tick(secs);
        }
    }
    // drain briefly so our BYE is delivered before the socket is dropped
    let _ = se.s.set_read_timeout(Some(Duration::from_millis(100)));
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        match se.s.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    if let Some(w) = &mut se.vfile {
        let _ = w.flush();
    }
    se.player = None;
    se.summary(&reason)
}

// ---------------------------------------------------------------------------
// Discovery responder / beacon (UDP 47801)
// ---------------------------------------------------------------------------

fn local_ip_towards(dst: SocketAddr) -> Option<IpAddr> {
    let u = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = u.set_broadcast(true);
    u.connect(dst).ok()?;
    u.local_addr().ok().map(|a| a.ip())
}

fn announce_json(caps: &ReceiverCaps, ip: IpAddr, port: u16, busy: bool) -> String {
    json::obj(vec![
        ("ver", json::ni(VERSION_MAJOR as i64)),
        ("name", json::s(&caps.name)),
        ("id", json::s(&caps.id)),
        ("ip", json::s(&ip.to_string())),
        ("port", json::ni(port as i64)),
        ("video", caps.video_json()),
        ("audio", Value::Arr(caps.audio.iter().map(|a| json::s(a)).collect())),
        ("busy", Value::Bool(busy)),
    ])
    .to_string()
}

fn discovery(bind_ip: IpAddr, tcp_port: u16, caps: ReceiverCaps, busy: Arc<AtomicBool>) {
    let sock = match UdpSocket::bind((bind_ip, DISCOVERY_PORT)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("discovery: cannot bind UDP {}:{}: {}", bind_ip, DISCOVERY_PORT, e);
            return;
        }
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
    let beacon = bind_ip.is_unspecified();
    println!("discovery: UDP {}:{} (query responder{})", bind_ip, DISCOVERY_PORT, if beacon { " + 2 s broadcast beacon" } else { "" });
    let bcast: SocketAddr = ([255, 255, 255, 255], DISCOVERY_PORT).into();
    let mut last_beacon = Instant::now() - Duration::from_secs(10);
    let mut buf = [0u8; 2048];
    while !STOP.load(SeqCst) {
        if beacon && last_beacon.elapsed() >= Duration::from_secs(2) {
            last_beacon = Instant::now();
            let ip = local_ip_towards(bcast).unwrap_or(bind_ip);
            let d = disc::encode(disc::ANNOUNCE, &announce_json(&caps, ip, tcp_port, busy.load(SeqCst)));
            let _ = sock.send_to(&d, bcast);
        }
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                if let Some((disc::QUERY, _)) = disc::decode(&buf[..n]) {
                    let ip = if bind_ip.is_unspecified() { local_ip_towards(src).unwrap_or(bind_ip) } else { bind_ip };
                    let d = disc::encode(disc::ANNOUNCE, &announce_json(&caps, ip, tcp_port, busy.load(SeqCst)));
                    let _ = sock.send_to(&d, src);
                    println!("discovery: answered query from {}", src);
                }
            }
            Err(_) => {} // timeouts and WSAECONNRESET noise
        }
    }
}
