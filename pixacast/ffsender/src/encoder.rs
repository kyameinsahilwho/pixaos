//! Child ffmpeg running the reviewed Quick Sync pipeline (PROTOCOL.md section 11):
//! gfxcapture (WGC) or ddagrab (DDA) -> hwmap qsv -> vpp_qsv 1280x720 NV12 limited range
//! -> CFR -> h264_qsv / hevc_qsv (no B-frames, extbrc + adaptive_i, VBR, big VBV)
//! -> h264_metadata / hevc_metadata (AUD + BT.709 limited tags) -> raw Annex-B on stdout.
//! A reader thread splits stdout into access units on AUD NALs and stamps arrival time.

use crate::clock;
use crate::Event;
use pixacast_proto::annexb::AudSplitter;
use pixacast_proto::proto::Codec;

use std::io::{BufRead, BufReader, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Instant;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Wgc,
    Dda,
}

impl Capture {
    pub fn name(&self) -> &'static str {
        match self {
            Capture::Wgc => "wgc",
            Capture::Dda => "dda",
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
    pub monitor: u32,
    pub cursor: bool,
    pub preset: String,
    pub loglevel: String,
}

pub fn ffmpeg_args(o: &EncOpts, cap: Capture, kbps: u32) -> Vec<String> {
    let fps = o.fps.to_string();
    // maxrate / bufsize scale with a REQ_BITRATE cap
    let scale = kbps as f64 / o.kbps.max(1) as f64;
    let maxrate = ((o.maxrate as f64 * scale) as u32).max(kbps);
    let bufsize = ((o.bufsize as f64 * scale) as u32).max(kbps / 4);
    let gop = ((o.fps as f64 * o.gop_s).round() as u32).max(1).to_string();
    let mut a: Vec<String> = Vec::new();
    let mut p = |v: &[&str]| a.extend(v.iter().map(|s| s.to_string()));
    p(&["-hide_banner", "-nostats", "-nostdin", "-loglevel", &o.loglevel]);
    p(&["-init_hw_device", "d3d11va=d3d", "-init_hw_device", "qsv=qs@d3d", "-filter_hw_device", "d3d"]);
    let src = match cap {
        Capture::Wgc => format!(
            "gfxcapture=monitor_idx={}:max_framerate={}:capture_cursor={}",
            o.monitor, fps, o.cursor as u8
        ),
        Capture::Dda => format!("ddagrab=output_idx={}:framerate={}:draw_mouse={}", o.monitor, fps, o.cursor as u8),
    };
    p(&["-f", "lavfi", "-i", &src]);
    // vpp_qsv async_depth defaults to 4, which alone added ~110 ms (measured flip->AU
    // latency at 30 fps: ~215 ms -> ~100 ms with async_depth=1).
    p(&["-vf", "hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq:out_range=limited:async_depth=1"]);
    // gfxcapture is VFR: force CFR so QSV's per-frame bit budget and -g (frames) hold.
    p(&["-fps_mode", "cfr", "-r", &fps]);
    match o.codec {
        Codec::H264 => p(&["-c:v", "h264_qsv", "-profile:v", "high"]),
        Codec::Hevc => p(&["-c:v", "hevc_qsv", "-profile:v", "main"]),
    }
    p(&["-preset", &o.preset]);
    p(&[
        "-b:v",
        &format!("{}k", kbps),
        "-maxrate",
        &format!("{}k", maxrate),
        "-bufsize",
        &format!("{}k", bufsize),
    ]);
    // AUDs come from the bitstream filter below (aud=insert). Do NOT also pass the encoder's
    // `-aud 1`: with both, every AU gets two AUDs and an AUD splitter sees empty AUs (measured).
    p(&["-g", &gop, "-bf", "0", "-extbrc", "1", "-adaptive_i", "1", "-async_depth", "1"]);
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

/// Job object with KILL_ON_JOB_CLOSE: ffmpeg dies with us even if we are killed hard.
pub struct Job(HANDLE);
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new() -> Option<Job> {
        unsafe {
            let h = CreateJobObjectW(None, windows::core::PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .ok()?;
            Some(Job(h))
        }
    }
    fn assign(&self, child: &Child) {
        unsafe {
            let _ = AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle()));
        }
    }
}

pub struct Encoder {
    child: Child,
    pub gen: u32,
    pub cap: Capture,
    pub kbps: u32,
    pub started: Instant,
    pub aus: u64,
    pub got_key: bool,
}

impl Encoder {
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.kill();
    }
}

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub fn spawn(o: &EncOpts, cap: Capture, kbps: u32, gen: u32, tx: Sender<Event>, job: Option<&Job>, verbose: bool) -> Result<Encoder, String> {
    let args = ffmpeg_args(o, cap, kbps);
    if verbose {
        eprintln!("ffmpeg g{}: {} {}", gen, o.ffmpeg, args.join(" "));
    }
    let mut child = Command::new(&o.ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // own process group: Ctrl+C goes to us only; we stop ffmpeg ourselves
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|e| format!("cannot start '{}': {}", o.ffmpeg, e))?;
    if let Some(j) = job {
        j.assign(&child);
    }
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
    thread::Builder::new()
        .name(format!("ff-err-{}", gen))
        .spawn(move || {
            for line in BufReader::new(err).lines() {
                match line {
                    Ok(l) if !l.trim().is_empty() => eprintln!("[ffmpeg g{} {}] {}", gen, cap.name(), l),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Encoder { child, gen, cap, kbps, started: Instant::now(), aus: 0, got_key: false })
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
            monitor: 0,
            cursor: true,
            preset: "medium".into(),
            loglevel: "warning".into(),
        }
    }

    #[test]
    fn args_h264_wgc() {
        let a = ffmpeg_args(&opts(Codec::H264), Capture::Wgc, 8000).join(" ");
        assert!(a.contains("gfxcapture=monitor_idx=0:max_framerate=30"));
        assert!(a.contains("vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq:out_range=limited:async_depth=1"));
        assert!(a.contains("-fps_mode cfr -r 30"));
        assert!(a.contains("-c:v h264_qsv"));
        assert!(a.contains("-b:v 8000k -maxrate 14000k -bufsize 12000k"));
        assert!(a.contains("-g 120 -bf 0 -extbrc 1 -adaptive_i 1"));
        assert!(a.contains("h264_metadata=aud=insert:colour_primaries=1"));
        assert!(a.ends_with("-f h264 pipe:1"));
        assert!(!a.contains("look_ahead") && !a.contains("scenario") && !a.contains("-colorspace"));
    }

    #[test]
    fn args_hevc_dda_capped() {
        let mut o = opts(Codec::Hevc);
        o.fps = 60;
        let a = ffmpeg_args(&o, Capture::Dda, 4000).join(" ");
        assert!(a.contains("ddagrab=output_idx=0:framerate=60"));
        assert!(a.contains("-c:v hevc_qsv -profile:v main"));
        assert!(a.contains("-b:v 4000k -maxrate 7000k -bufsize 6000k"));
        assert!(a.contains("-g 240"));
        assert!(a.contains("hevc_metadata=aud=insert"));
        assert!(a.ends_with("-f hevc pipe:1"));
    }
}
