//! pixacast-testsend: minimal PixaCast v1 *test* sender for exercising pixacast-refrecv
//! (and later the Android receiver). Video comes from a child ffmpeg (testsrc2 or the
//! screen via gfxcapture) encoded with the recommended QSV profile and split on AUDs;
//! audio is a synthetic 48 kHz stereo tone (440 Hz + 1 kHz beep each second) as s16le.
//! REQ_IDR / REQ_BITRATE are honoured by restarting ffmpeg (the MVP strategy).

use pixacast_proto::annexb::{self, AudSplitter};
use pixacast_proto::json::{self, Value};
use pixacast_proto::proto::*;
use pixacast_proto::{mono_us, random_id};

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

const USAGE: &str = "pixacast-testsend - PixaCast v1 test sender

USAGE: pixacast-testsend [options]
  --to ADDR          receiver (default 127.0.0.1:47800)
  --codec C          h264 | hevc (default h264)
  --fps N            30 (default) or 60
  --kbps K           video average kbps (default 5000); maxrate 1.5x, VBV 1 s
  --gop-s S          IDR interval in seconds (default 5)
  --seconds S        stream duration (default 20)
  --source SRC       testsrc (default) | screen (WGC gfxcapture, monitor 0) | dda (ddagrab,
                     real-time CFR); screen/dda need --encoder qsv
  --encoder E        qsv (default) | sw (libx264/libx265)
  --no-audio         video only
  --ignore-idr       do not honour REQ_IDR
  --pts MODE         index (default): pts = anchor + n/fps clamped to <= arrival time (CFR slot
                     time; robust to the bursty delivery of ffmpeg screen capture);
                     arrival: stamp on pipe arrival
  --fault F          inject a fault: nops | ptsback | noflag | audiogap
  --discover ADDR    only send a discovery QUERY to ADDR (e.g. 127.0.0.1:47801) and print replies
";

#[derive(Clone)]
struct Opts {
    to: String,
    codec: Codec,
    fps: u32,
    kbps: u32,
    gop_s: u32,
    seconds: u64,
    screen: bool,
    dda: bool,
    sw: bool,
    audio: bool,
    ignore_idr: bool,
    fault: Option<String>,
    pts_arrival: bool,
    discover: Option<String>,
}

fn parse_opts() -> Result<Opts, String> {
    let mut o = Opts {
        to: format!("127.0.0.1:{}", TCP_PORT),
        codec: Codec::H264,
        fps: 30,
        kbps: 5000,
        gop_s: 5,
        seconds: 20,
        screen: false,
        dda: false,
        sw: false,
        audio: true,
        ignore_idr: false,
        fault: None,
        pts_arrival: false,
        discover: None,
    };
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut val = || a.next().ok_or_else(|| format!("{} needs a value", k));
        match k.as_str() {
            "--to" => o.to = val()?,
            "--codec" => o.codec = Codec::parse(&val()?).ok_or("codec must be h264 or hevc")?,
            "--fps" => o.fps = val()?.parse().map_err(|_| "bad --fps")?,
            "--kbps" => o.kbps = val()?.parse().map_err(|_| "bad --kbps")?,
            "--gop-s" => o.gop_s = val()?.parse().map_err(|_| "bad --gop-s")?,
            "--seconds" => o.seconds = val()?.parse().map_err(|_| "bad --seconds")?,
            "--source" => {
                let v = val()?;
                o.screen = v == "screen" || v == "dda";
                o.dda = v == "dda";
                if !o.screen && v != "testsrc" {
                    return Err("--source testsrc|screen|dda".into());
                }
            }
            "--encoder" => {
                o.sw = match val()?.as_str() {
                    "qsv" => false,
                    "sw" => true,
                    _ => return Err("--encoder qsv|sw".into()),
                }
            }
            "--no-audio" => o.audio = false,
            "--ignore-idr" => o.ignore_idr = true,
            "--fault" => o.fault = Some(val()?),
            "--pts" => {
                o.pts_arrival = match val()?.as_str() {
                    "index" => false,
                    "arrival" => true,
                    _ => return Err("--pts index|arrival".into()),
                }
            }
            "--discover" => o.discover = Some(val()?),
            "-h" | "--help" => {
                print!("{}", USAGE);
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {}", k)),
        }
    }
    if o.screen && o.sw {
        return Err("--source screen|dda needs --encoder qsv".into());
    }
    Ok(o)
}

fn ffmpeg_args(o: &Opts, kbps: u32) -> Vec<String> {
    let fps = o.fps.to_string();
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin"].iter().map(|s| s.to_string()).collect();
    let mut push = |v: &[&str]| a.extend(v.iter().map(|s| s.to_string()));
    if o.screen {
        push(&["-init_hw_device", "d3d11va=d3d", "-init_hw_device", "qsv=qs@d3d", "-filter_hw_device", "d3d"]);
        if o.dda {
            // Desktop Duplication: dup_frames=1 (default) repeats the last frame -> real-time CFR
            push(&["-f", "lavfi", "-i", &format!("ddagrab=output_idx=0:framerate={}", fps)]);
        } else {
            // WGC: frames only on change; -fps_mode cfr fills gaps only when the next frame arrives
            push(&["-f", "lavfi", "-i", &format!("gfxcapture=monitor_idx=0:max_framerate={}", fps)]);
        }
        push(&["-vf", "hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:out_range=limited"]);
    } else {
        if !o.sw {
            push(&["-init_hw_device", "qsv=qs"]);
        }
        push(&["-re", "-f", "lavfi", "-i", &format!("testsrc2=s=1280x720:r={}", fps)]);
        push(&["-vf", "scale=out_color_matrix=bt709:out_range=tv,format=nv12"]);
    }
    let gop = (o.fps * o.gop_s).max(1).to_string();
    let (b, max, buf) = (format!("{}k", kbps), format!("{}k", kbps * 3 / 2), format!("{}k", kbps));
    push(&["-fps_mode", "cfr", "-r", &fps, "-t", &(o.seconds + 5).to_string()]);
    match (o.sw, o.codec) {
        (false, c) => {
            let (enc, prof) = if c == Codec::H264 { ("h264_qsv", "high") } else { ("hevc_qsv", "main") };
            push(&["-c:v", enc, "-preset", "medium", "-profile:v", prof]);
            push(&["-b:v", &b, "-maxrate", &max, "-bufsize", &buf, "-g", &gop, "-bf", "0"]);
            push(&["-extbrc", "1", "-adaptive_i", "1", "-async_depth", "1"]);
        }
        (true, Codec::H264) => {
            push(&["-c:v", "libx264", "-preset", "veryfast", "-tune", "zerolatency", "-profile:v", "high"]);
            push(&["-b:v", &b, "-maxrate", &max, "-bufsize", &buf, "-g", &gop, "-bf", "0"]);
        }
        (true, Codec::Hevc) => {
            push(&["-c:v", "libx265", "-preset", "ultrafast", "-tune", "zerolatency", "-x265-params", "log-level=error"]);
            push(&["-b:v", &b, "-maxrate", &max, "-bufsize", &buf, "-g", &gop, "-bf", "0"]);
        }
    }
    let md = if o.codec == Codec::H264 { "h264_metadata" } else { "hevc_metadata" };
    push(&["-bsf:v", &format!("{}=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0", md)]);
    push(&["-flush_packets", "1", "-f", o.codec.name(), "pipe:1"]);
    a
}

struct Encoder {
    child: Child,
    gen: u32,
}

impl Encoder {
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.kill();
    }
}

fn start_encoder(o: &Opts, kbps: u32, gen: u32, tx: Sender<(u32, Vec<u8>)>) -> Result<Encoder, String> {
    let args = ffmpeg_args(o, kbps);
    let mut child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg: {}", e))?;
    let mut out = child.stdout.take().unwrap();
    let codec = o.codec;
    thread::spawn(move || {
        let mut sp = AudSplitter::new(codec);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for au in sp.push(&buf[..n]) {
                        if tx.send((gen, au)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        if let Some(au) = sp.flush() {
            let _ = tx.send((gen, au));
        }
    });
    Ok(Encoder { child, gen })
}

fn strip_param_sets(codec: Codec, au: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(au.len());
    for nal in annexb::nal_units(au) {
        let t = annexb::nal_type(codec, nal);
        let ps = match codec {
            Codec::H264 => t == 7 || t == 8,
            Codec::Hevc => (32..=34).contains(&t),
        };
        if !ps {
            v.extend_from_slice(&[0, 0, 0, 1]);
            v.extend_from_slice(nal);
        }
    }
    v
}

/// 10 ms of s16le stereo at 48 kHz starting at absolute sample `s0`.
fn tone_chunk(s0: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(1920);
    for i in 0..480u64 {
        let n = s0 + i;
        let t = n as f64 / 48000.0;
        let in_beep = n % 48000 < 2400; // 50 ms beep at the start of every second
        let x = if in_beep { (t * 1000.0 * std::f64::consts::TAU).sin() * 0.5 } else { (t * 440.0 * std::f64::consts::TAU).sin() * 0.25 };
        let s = (x * 32767.0) as i16;
        v.extend_from_slice(&s.to_le_bytes());
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

fn discover(addr: &str) {
    let dst: SocketAddr = match addr.parse() {
        Ok(a) => a,
        Err(_) => {
            eprintln!("bad --discover address");
            std::process::exit(1);
        }
    };
    let u = UdpSocket::bind("0.0.0.0:0").expect("udp bind");
    let _ = u.set_broadcast(true);
    let _ = u.set_read_timeout(Some(Duration::from_millis(200)));
    let q = disc::encode(disc::QUERY, &json::obj(vec![("name", json::s("pixacast-testsend"))]).to_string());
    let _ = u.send_to(&q, dst);
    println!("sent QUERY to {}", dst);
    let until = Instant::now() + Duration::from_millis(1500);
    let mut buf = [0u8; 2048];
    let mut n_found = 0;
    while Instant::now() < until {
        if let Ok((n, src)) = u.recv_from(&mut buf) {
            if let Some((disc::ANNOUNCE, j)) = disc::decode(&buf[..n]) {
                n_found += 1;
                println!("ANNOUNCE from {}: {}", src, String::from_utf8_lossy(j));
            }
        }
    }
    println!("{} receiver(s) found", n_found);
    std::process::exit(if n_found > 0 { 0 } else { 3 });
}

enum Ctl {
    Frame(Frame),
    Closed(String),
}

fn reader(mut s: TcpStream, tx: Sender<Ctl>) {
    let mut p = FrameParser::new(true);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) => {
                let _ = tx.send(Ctl::Closed("EOF".into()));
                return;
            }
            Ok(n) => {
                p.push(&buf[..n]);
                loop {
                    match p.next() {
                        Ok(Some(Event::Frame(f))) => {
                            if tx.send(Ctl::Frame(f)).is_err() {
                                return;
                            }
                        }
                        Ok(Some(Event::Preamble { major, minor })) => println!("receiver preamble PXC1 v{}.{}", major, minor),
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(Ctl::Closed(format!("framing error: {}", e)));
                            return;
                        }
                    }
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => {
                let _ = tx.send(Ctl::Closed(format!("read error: {}", e)));
                return;
            }
        }
    }
}

fn main() {
    let o = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, USAGE);
            std::process::exit(1);
        }
    };
    if let Some(d) = &o.discover {
        discover(d);
    }
    let _ = mono_us();
    let mut s = match TcpStream::connect(&o.to) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot connect to {}: {}", o.to, e);
            std::process::exit(1);
        }
    };
    s.set_nodelay(true).ok();
    s.set_write_timeout(Some(Duration::from_secs(3))).ok();
    println!("connected to {}", o.to);

    // --- handshake
    let hello = json::obj(vec![
        ("name", json::s("pixacast-testsend")),
        ("id", json::s(&random_id())),
        ("video", json::strs(&["h264", "hevc"])),
        ("audio", json::strs(&["pcm_s16le"])),
        ("max", json::obj(vec![("w", json::ni(1280)), ("h", json::ni(720)), ("fps", json::ni(60))])),
    ]);
    let mut hs = encode_preamble().to_vec();
    hs.extend(encode_json(msg::HELLO, mono_us(), &hello));
    s.write_all(&hs).expect("send HELLO");

    let (ctl_tx, ctl_rx) = channel::<Ctl>();
    let rs = s.try_clone().expect("clone");
    thread::spawn(move || reader(rs, ctl_tx));
    let ack = loop {
        match ctl_rx.recv_timeout(Duration::from_millis(HANDSHAKE_TIMEOUT_MS)) {
            Ok(Ctl::Frame(f)) if f.typ == msg::HELLO_ACK => break json::parse_bytes(&f.payload).unwrap_or(Value::Null),
            Ok(Ctl::Frame(f)) if f.typ == msg::BYE => {
                eprintln!("receiver BYE: {}", String::from_utf8_lossy(&f.payload));
                std::process::exit(1);
            }
            Ok(Ctl::Frame(_)) => continue,
            Ok(Ctl::Closed(r)) => {
                eprintln!("connection closed during handshake: {}", r);
                std::process::exit(1);
            }
            Err(_) => {
                eprintln!("no HELLO_ACK within 5 s");
                std::process::exit(1);
            }
        }
    };
    println!("HELLO_ACK {}", ack);
    if ack.get("accept").and_then(|v| v.as_bool()) != Some(true) {
        eprintln!("receiver refused: {}", ack.str_or("reason", "?"));
        std::process::exit(1);
    }
    let rx_codecs: Vec<String> = ack
        .get("video")
        .and_then(|v| v.as_arr())
        .map(|a| a.iter().map(|c| c.str_or("codec", "").to_string()).collect())
        .unwrap_or_default();
    if !rx_codecs.iter().any(|c| c == o.codec.name()) {
        eprintln!("receiver cannot decode {} (has {:?})", o.codec.name(), rx_codecs);
        let _ = s.write_all(&encode_json(msg::BYE, mono_us(), &json::obj(vec![("reason", json::s("no common codec"))])));
        std::process::exit(1);
    }
    let audio_ok = o.audio && ack.str_list("audio").iter().any(|a| a == "pcm_s16le");

    let mut kbps = o.kbps;
    let mut seq = 1u32;
    let mk_cfg = |seq: u32, kbps: u32| StreamConfig {
        seq,
        video: Some(VideoConfig { codec: o.codec, w: 1280, h: 720, fps: o.fps, kbps }),
        audio: if audio_ok { Some(AudioConfig::pcm_default()) } else { None },
    };
    s.write_all(&encode_json(msg::CONFIG, mono_us(), &mk_cfg(seq, kbps).to_json())).expect("send CONFIG");
    println!("CONFIG {}", mk_cfg(seq, kbps).to_json());

    // --- streaming
    let (au_tx, au_rx): (Sender<(u32, Vec<u8>)>, Receiver<(u32, Vec<u8>)>) = channel();
    let mut gen = 1u32;
    let mut enc = match start_encoder(&o, kbps, gen, au_tx.clone()) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };
    let t_start = Instant::now();
    let a_start = mono_us();
    let mut a_samples: u64 = 0; // samples sent
    let mut last_vpts = i64::MIN;
    let mut vframes = 0u64;
    let mut keys = 0u64;
    let mut vbytes = 0u64;
    let mut last_ping = Instant::now();
    let mut last_restart = Instant::now() - Duration::from_secs(10);
    let mut last_report = Instant::now();
    let mut restarts = 0u32;
    let mut end_reason = "done".to_string();
    let fault = o.fault.clone().unwrap_or_default();
    let trace = std::env::var_os("PXC_TRACE").is_some();
    let mut last_arrival = mono_us();
    let (mut anchor_gen, mut anchor, mut idx) = (0u32, 0i64, 0i64);

    'main: while t_start.elapsed() < Duration::from_secs(o.seconds) {
        // video
        match au_rx.recv_timeout(Duration::from_millis(4)) {
            Ok((g, mut au)) => {
                if g == enc.gen {
                    let now = mono_us();
                    if trace {
                        println!("AU +{:.1} ms {} B", (now - last_arrival) as f64 / 1000.0, au.len());
                    }
                    last_arrival = now;
                    let fdur = 1_000_000 / o.fps.max(1) as i64;
                    if anchor_gen != g {
                        // (re)anchor the CFR timeline at the first AU of this encoder run
                        anchor_gen = g;
                        anchor = now.max(last_vpts + fdur);
                        idx = 0;
                    }
                    let mut pts = if o.pts_arrival {
                        now
                    } else {
                        // CFR slot time, but never in the future: a frame cannot have been
                        // captured after it arrived (handles ffmpeg's start-up bursts)
                        let mut p = anchor + idx * fdur;
                        if p > now {
                            anchor -= p - now;
                            p = now;
                        }
                        p
                    }
                    .max(last_vpts + 1);
                    idx += 1;
                    let info = annexb::analyze(o.codec, &au);
                    let mut fl = if info.has_idr { flags::KEY } else { 0 };
                    vframes += 1;
                    if fault == "nops" && info.has_idr {
                        au = strip_param_sets(o.codec, &au);
                    }
                    if fault == "noflag" {
                        fl = 0;
                    }
                    if fault == "ptsback" && vframes % 50 == 0 && last_vpts > 0 {
                        pts = last_vpts - 1000;
                    } else {
                        last_vpts = pts;
                    }
                    if info.has_idr {
                        keys += 1;
                    }
                    vbytes += au.len() as u64;
                    if s.write_all(&encode_frame(msg::VIDEO, fl, pts, &au)).is_err() {
                        end_reason = "send failed".into();
                        break 'main;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {}
        }
        // audio: emit every fully elapsed 10 ms chunk
        if audio_ok {
            loop {
                let chunk_pts = a_start + (a_samples as i64 * 1_000_000 / 48000);
                if mono_us() < chunk_pts + 10_000 {
                    break;
                }
                let pcm = tone_chunk(a_samples);
                a_samples += 480;
                if fault == "audiogap" && (a_samples / 480) % 200 == 0 {
                    continue; // drop one 10 ms chunk every 2 s
                }
                if s.write_all(&encode_frame(msg::AUDIO, 0, chunk_pts, &pcm)).is_err() {
                    end_reason = "send failed".into();
                    break 'main;
                }
            }
        }
        // keepalive
        if last_ping.elapsed() >= Duration::from_millis(KEEPALIVE_INTERVAL_MS) {
            last_ping = Instant::now();
            let now = mono_us();
            let _ = s.write_all(&encode_frame(msg::PING, 0, now, &(now as u64).to_be_bytes()));
        }
        // control from receiver
        while let Ok(c) = ctl_rx.try_recv() {
            match c {
                Ctl::Closed(r) => {
                    end_reason = format!("receiver closed: {}", r);
                    break 'main;
                }
                Ctl::Frame(f) => match f.typ {
                    msg::PING => {
                        let _ = s.write_all(&encode_frame(msg::PONG, 0, mono_us(), &f.payload));
                    }
                    msg::PONG => {
                        if f.payload.len() >= 8 {
                            let t = i64::from_be_bytes(f.payload[..8].try_into().unwrap());
                            let rtt = (mono_us() - t) as f64 / 1000.0;
                            if last_report.elapsed() >= Duration::from_secs(5) {
                                println!("rtt {:.2} ms", rtt);
                            }
                        }
                    }
                    msg::STATS => {
                        if last_report.elapsed() >= Duration::from_secs(5) {
                            last_report = Instant::now();
                            println!(
                                "[{:3}s] sent v={} key={} {:.2} Mbps avg, a={} ms | rx STATS {}",
                                t_start.elapsed().as_secs(),
                                vframes,
                                keys,
                                vbytes as f64 * 8.0 / 1e6 / t_start.elapsed().as_secs_f64(),
                                a_samples / 48,
                                String::from_utf8_lossy(&f.payload)
                            );
                        }
                    }
                    msg::REQ_IDR | msg::REQ_BITRATE => {
                        let is_br = f.typ == msg::REQ_BITRATE;
                        if is_br && f.payload.len() >= 4 {
                            let k = u32::from_be_bytes(f.payload[..4].try_into().unwrap());
                            let k = if k == 0 { o.kbps } else { k.min(o.kbps) };
                            println!("REQ_BITRATE {} kbps -> restarting encoder", k);
                            kbps = k;
                            seq += 1;
                            let _ = s.write_all(&encode_json(msg::CONFIG, mono_us(), &mk_cfg(seq, kbps).to_json()));
                        } else if o.ignore_idr {
                            println!("REQ_IDR ignored (--ignore-idr)");
                            continue;
                        } else if last_restart.elapsed() < Duration::from_secs(1) {
                            println!("REQ_IDR coalesced (restart < 1 s ago)");
                            continue;
                        } else {
                            println!("REQ_IDR -> restarting encoder");
                        }
                        last_restart = Instant::now();
                        restarts += 1;
                        gen += 1;
                        enc.kill();
                        enc = match start_encoder(&o, kbps, gen, au_tx.clone()) {
                            Ok(e) => e,
                            Err(e) => {
                                end_reason = e;
                                break 'main;
                            }
                        };
                    }
                    msg::BYE => {
                        end_reason = format!("receiver BYE {}", String::from_utf8_lossy(&f.payload));
                        break 'main;
                    }
                    _ => {}
                },
            }
        }
    }
    drop(enc);
    println!(
        "end ({}): sent {} video AUs ({} IDR), {:.2} Mbps avg, {:.2} s audio, {} encoder restarts",
        end_reason,
        vframes,
        keys,
        vbytes as f64 * 8.0 / 1e6 / t_start.elapsed().as_secs_f64().max(0.001),
        a_samples as f64 / 48000.0,
        restarts
    );
    let _ = s.write_all(&encode_json(msg::BYE, mono_us(), &json::obj(vec![("reason", json::s(&end_reason))])));
    let _ = s.shutdown(Shutdown::Write);
    // wait (bounded) for the receiver to close
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        match ctl_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ctl::Closed(_)) | Err(RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
}
