//! Child ffmpeg running the macOS VideoToolbox pipeline (PROTOCOL.md section 11):
//! AVFoundation screen capture -> optional window crop -> scale/pad 1280x720 NV12
//! -> CFR -> h264_videotoolbox / hevc_videotoolbox (no B-frames, realtime, VBR)
//! -> h264_metadata / hevc_metadata (AUD + BT.709 limited tags) -> raw Annex-B on stdout.
//!
//! Also supports `--source testsrc` (lavfi testsrc2 + libx264/libx265) for automated
//! headless protocol testing on macOS CI and Linux.

use crate::clock;
use crate::macos::CropRect;
use crate::Event;
use pixacast_proto::annexb::AudSplitter;
use pixacast_proto::proto::Codec;

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// macOS AVFoundation screen capture + VideoToolbox hardware encode.
    AvFoundation,
    /// Synthetic lavfi testsrc2 + software encode (for headless CI / protocol verification).
    TestSrc,
}

impl Capture {
    pub fn name(&self) -> &'static str {
        match self {
            Capture::AvFoundation => "AVF",
            Capture::TestSrc => "TEST",
        }
    }
}

#[derive(Clone, Debug)]
pub struct EncOpts {
    pub ffmpeg: String,
    pub codec: Codec,
    pub fps: u32,
    pub kbps: u32,
    pub maxrate: u32,
    pub bufsize: u32,
    pub gop_s: f64,
    pub screen_index: u32,
    pub cursor: bool,
    pub crop: Option<CropRect>,
    pub loglevel: String,
}

pub fn ffmpeg_args(o: &EncOpts, cap: Capture, kbps: u32) -> Vec<String> {
    let fps = o.fps.to_string();
    let scale = kbps as f64 / o.kbps.max(1) as f64;
    let maxrate = ((o.maxrate as f64 * scale) as u32).max(kbps);
    let bufsize = ((o.bufsize as f64 * scale) as u32).max(kbps / 4);
    let gop = ((o.fps as f64 * o.gop_s).round() as u32).max(1).to_string();

    let mut a: Vec<String> = Vec::new();
    let mut p = |v: &[&str]| a.extend(v.iter().map(|s| s.to_string()));

    p(&["-hide_banner", "-nostats", "-nostdin", "-loglevel", &o.loglevel]);

    match cap {
        Capture::AvFoundation => {
            p(&[
                "-f",
                "avfoundation",
                "-capture_cursor",
                if o.cursor { "1" } else { "0" },
                "-framerate",
                &fps,
                "-i",
                &format!("{}:none", o.screen_index),
            ]);
            let mut vf = String::new();
            if let Some(c) = o.crop {
                vf.push_str(&format!("crop={}:{}:{}:{},", c.w, c.h, c.x, c.y));
            }
            vf.push_str(
                "scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2,format=nv12,setsar=1",
            );
            p(&["-vf", &vf]);
            p(&["-fps_mode", "cfr", "-r", &fps]);
            match o.codec {
                Codec::H264 => p(&["-c:v", "h264_videotoolbox", "-profile:v", "high", "-realtime", "1", "-allow_sw", "1"]),
                Codec::Hevc => p(&["-c:v", "hevc_videotoolbox", "-profile:v", "main", "-realtime", "1", "-allow_sw", "1"]),
            }
            p(&[
                "-b:v",
                &format!("{}k", kbps),
                "-maxrate",
                &format!("{}k", maxrate),
                "-bufsize",
                &format!("{}k", bufsize),
                "-g",
                &gop,
                "-bf",
                "0",
            ]);
        }
        Capture::TestSrc => {
            p(&["-re", "-f", "lavfi", "-i", &format!("testsrc2=size=1280x720:rate={}", fps)]);
            p(&["-vf", "format=yuv420p"]);
            match o.codec {
                Codec::H264 => p(&[
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-profile:v",
                    "high",
                    "-x264-params",
                    "bframes=0:repeat-headers=1",
                ]),
                Codec::Hevc => p(&[
                    "-c:v",
                    "libx265",
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-profile:v",
                    "main",
                    "-x265-params",
                    "bframes=0:repeat-headers=1:log-level=error",
                ]),
            }
            p(&[
                "-b:v",
                &format!("{}k", kbps),
                "-maxrate",
                &format!("{}k", maxrate),
                "-bufsize",
                &format!("{}k", bufsize),
                "-g",
                &gop,
                "-bf",
                "0",
            ]);
        }
    }

    let md = match o.codec {
        Codec::H264 => "h264_metadata",
        Codec::Hevc => "hevc_metadata",
    };
    p(&[
        "-bsf:v",
        &format!(
            "{}=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0",
            md
        ),
    ]);
    p(&["-flush_packets", "1", "-f", o.codec.name(), "pipe:1"]);
    a
}

pub struct Encoder {
    child: Child,
    pub gen: u32,
    pub cap: Capture,
    pub kbps: u32,
    pub started: Instant,
    pub aus: u64,
    pub got_key: bool,
    pub last_stderr: Arc<Mutex<Vec<String>>>,
}

impl Encoder {
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    #[allow(dead_code)]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn stderr_summary(&self) -> String {
        self.last_stderr
            .lock()
            .map(|v| v.join(" | "))
            .unwrap_or_default()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.kill();
    }
}

pub fn spawn(o: &EncOpts, cap: Capture, kbps: u32, gen: u32, tx: Sender<Event>, verbose: bool) -> Result<Encoder, String> {
    let args = ffmpeg_args(o, cap, kbps);
    if verbose {
        eprintln!("ffmpeg g{}: {} {}", gen, o.ffmpeg, args.join(" "));
    }
    let mut child = Command::new(&o.ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Own process group so SIGINT hits pixacast first and we shut down cleanly with BYE.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("encoder: cannot start '{}' (install with `brew install ffmpeg`): {}", o.ffmpeg, e))?;

    let mut out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let codec = o.codec;
    let txo = tx.clone();
    thread::Builder::new()
        .name(format!("ff-out-{}", gen))
        .spawn(move || {
            let mut sp = AudSplitter::new(codec);
            let mut buf = vec![0u8; 512 * 1024];
            loop {
                match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let arrival = clock::now_us();
                        for au in sp.push(&buf[..n]) {
                            if txo.send(Event::Au { gen, au, arrival }).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            if let Some(au) = sp.flush() {
                let _ = txo.send(Event::Au { gen, au, arrival: clock::now_us() });
            }
            let _ = txo.send(Event::EncExit { gen });
        })
        .map_err(|e| e.to_string())?;

    let last_stderr = Arc::new(Mutex::new(Vec::<String>::new()));
    let stderr_buf = last_stderr.clone();
    thread::Builder::new()
        .name(format!("ff-err-{}", gen))
        .spawn(move || {
            for line in BufReader::new(err).lines() {
                match line {
                    Ok(l) if !l.trim().is_empty() => {
                        if let Ok(mut v) = stderr_buf.lock() {
                            if v.len() < 8 {
                                v.push(l.trim().to_string());
                            }
                        }
                        eprintln!("[ffmpeg g{} {}] {}", gen, cap.name(), l);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| e.to_string())?;

    Ok(Encoder { child, gen, cap, kbps, started: Instant::now(), aus: 0, got_key: false, last_stderr })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(codec: Codec) -> EncOpts {
        EncOpts {
            ffmpeg: "ffmpeg".into(),
            codec,
            fps: 30,
            kbps: 8000,
            maxrate: 14000,
            bufsize: 12000,
            gop_s: 4.0,
            screen_index: 1,
            cursor: true,
            crop: None,
            loglevel: "warning".into(),
        }
    }

    #[test]
    fn args_h264_avfoundation() {
        let a = ffmpeg_args(&opts(Codec::H264), Capture::AvFoundation, 8000).join(" ");
        assert!(a.contains("-f avfoundation -capture_cursor 1 -framerate 30 -i 1:none"));
        assert!(a.contains("scale=1280:720"));
        assert!(a.contains("-fps_mode cfr -r 30"));
        assert!(a.contains("-c:v h264_videotoolbox -profile:v high -realtime 1 -allow_sw 1"));
        assert!(a.contains("-b:v 8000k -maxrate 14000k -bufsize 12000k -g 120 -bf 0"));
        assert!(a.contains("h264_metadata=aud=insert:colour_primaries=1"));
        assert!(a.ends_with("-f h264 pipe:1"));
    }

    #[test]
    fn args_hevc_avfoundation_with_window_crop() {
        let mut o = opts(Codec::Hevc);
        o.fps = 60;
        o.crop = Some(CropRect { x: 100, y: 80, w: 1280, h: 720 });
        let a = ffmpeg_args(&o, Capture::AvFoundation, 4000).join(" ");
        assert!(a.contains("crop=1280:720:100:80,scale=1280:720"));
        assert!(a.contains("-c:v hevc_videotoolbox -profile:v main"));
        assert!(a.contains("-b:v 4000k -maxrate 7000k -bufsize 6000k -g 240 -bf 0"));
        assert!(a.contains("hevc_metadata=aud=insert"));
        assert!(a.ends_with("-f hevc pipe:1"));
    }

    #[test]
    fn args_testsrc_h264() {
        let a = ffmpeg_args(&opts(Codec::H264), Capture::TestSrc, 4000).join(" ");
        assert!(a.contains("testsrc2=size=1280x720:rate=30"));
        assert!(a.contains("-c:v libx264"));
        assert!(a.contains("-bf 0"));
        assert!(a.ends_with("-f h264 pipe:1"));
    }
}
