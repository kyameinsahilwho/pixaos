//! macOS audio capture -> continuous 10 ms s16le 48 kHz stereo PCM chunks on the session clock
//! (PROTOCOL.md section 7.2).
//!
//! Priority on macOS:
//! 1. Bundled `pixacast-audio` (native macOS 13+ ScreenCaptureKit system audio — zero BlackHole!).
//! 2. Explicit `--audio-device N` or auto-detected AVFoundation loopback device via ffmpeg.
//! 3. Continuous digital silence fallback so the receiver's master audio clock stays locked.
//! 4. In `--source testsrc` mode, a quiet 440 Hz stereo sine tone for automated E2E testing.

use crate::av::{AudioTimeline, CH, CHUNK_FRAMES, RATE};
use crate::clock;
use crate::Event;

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Default)]
pub struct AudioStats {
    pub chunks: AtomicU64,
    pub peak_bits: AtomicU32,
}

impl AudioStats {
    fn update_peak(&self, samples: &[i16]) {
        let mut max_abs = 0i32;
        for &s in samples {
            let v = (s as i32).abs();
            if v > max_abs {
                max_abs = v;
            }
        }
        let peak = max_abs as f32 / 32768.0;
        let cur = f32::from_bits(self.peak_bits.load(Ordering::Relaxed));
        if peak > cur {
            self.peak_bits.store(peak.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn take_peak_dbfs(&self) -> f32 {
        let p = f32::from_bits(self.peak_bits.swap(0.0f32.to_bits(), Ordering::Relaxed));
        if p <= 1e-6 {
            f32::NEG_INFINITY
        } else {
            20.0 * p.log10()
        }
    }
}

#[derive(Clone, Debug)]
pub enum AudioSource {
    /// Bundled native ScreenCaptureKit system-audio helper (`pixacast-audio`), emitting 48 kHz stereo s16le.
    NativeHelper { path: String },
    /// Capture from AVFoundation audio device index via ffmpeg.
    AvFoundation { ffmpeg: String, device_index: u32 },
    /// Synthetic 440 Hz quiet sine wave (for `--source testsrc` CI verification).
    TestTone,
    /// Digital silence fallback.
    Silence,
}

pub fn spawn(
    src: AudioSource,
    tx: Sender<Event>,
    stop: Arc<AtomicBool>,
    stats: Arc<AudioStats>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("audio".into())
        .spawn(move || match src {
            AudioSource::NativeHelper { path } => {
                let child = Command::new(&path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .process_group(0)
                    .spawn();
                match child {
                    Ok(c) => pump_pcm_child(c, &tx, &stop, &stats, true),
                    Err(e) => {
                        eprintln!("audio capture: could not start the bundled helper: {e}");
                        let _ = tx.send(Event::AudioCaptureFailed);
                    }
                }
            }
            AudioSource::AvFoundation { ffmpeg, device_index } => {
                let child = Command::new(&ffmpeg)
                    .args([
                        "-hide_banner",
                        "-nostats",
                        "-nostdin",
                        "-loglevel",
                        "error",
                        "-f",
                        "avfoundation",
                        "-i",
                        &format!(":{}", device_index),
                        "-f",
                        "s16le",
                        "-acodec",
                        "pcm_s16le",
                        "-ar",
                        "48000",
                        "-ac",
                        "2",
                        "pipe:1",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn();
                match child {
                    Ok(c) => pump_pcm_child(c, &tx, &stop, &stats, false),
                    Err(e) => {
                        eprintln!("audio capture failed ({}); falling back to digital silence", e);
                        run_synth(false, &tx, &stop, &stats);
                    }
                }
            }
            AudioSource::TestTone => run_synth(true, &tx, &stop, &stats),
            AudioSource::Silence => run_synth(false, &tx, &stop, &stats),
        })
        .expect("spawn audio thread")
}

/// Read raw 48 kHz 2-ch s16le PCM from a child process stdout and emit continuous 10 ms chunks.
fn pump_pcm_child(mut child: Child, tx: &Sender<Event>, stop: &AtomicBool, stats: &AudioStats, native: bool) {
    let mut tl = AudioTimeline::new(20_000);
    let mut out = child.stdout.take().unwrap();
    let chunk_bytes = CHUNK_FRAMES * CH * 2; // 1920 bytes = 10 ms
    let mut buf = vec![0u8; chunk_bytes];
    let mut samples = vec![0i16; CHUNK_FRAMES * CH];
    let mut filled = 0;
    let mut fd = libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let _ = tl.fill_silence_to(clock::now_us());

    'capture: while !stop.load(Ordering::SeqCst) {
        // macOS can stop delivering packets while the system is silent.
        let ready = unsafe { libc::poll(&mut fd, 1, 20) };
        if ready == 0 {
            for (pts, pcm) in tl.fill_silence_to(clock::now_us().saturating_sub(40_000)) {
                stats.chunks.fetch_add(1, Ordering::Relaxed);
                if tx.send(Event::Audio(pts, pcm)).is_err() { break 'capture; }
            }
            continue;
        }
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue; }
            break;
        }
        match out.read(&mut buf[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
        if filled < chunk_bytes { continue; }
        filled = 0;
        let now = clock::now_us();
        for (i, pair) in buf.chunks_exact(2).enumerate() {
            samples[i] = i16::from_le_bytes([pair[0], pair[1]]);
        }
        stats.update_peak(&samples);
        let t_us = now - 10_000;
        for (pts, pcm) in tl.push(t_us, &samples) {
            stats.chunks.fetch_add(1, Ordering::Relaxed);
            if tx.send(Event::Audio(pts, pcm)).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    if !stop.load(Ordering::SeqCst) {
        if native {
            let _ = tx.send(Event::AudioCaptureFailed);
        } else {
            run_synth(false, tx, stop, stats);
        }
    }
}

fn run_synth(tone: bool, tx: &Sender<Event>, stop: &Arc<AtomicBool>, stats: &Arc<AudioStats>) {
    let mut tl = AudioTimeline::new(20_000);
    let mut phase = 0u64;
    let start_us = clock::now_us();
    let _ = tl.fill_silence_to(start_us);

    while !stop.load(Ordering::SeqCst) {
        let now = clock::now_us();
        if tone {
            while tl.end_us() + 10_000 <= now {
                let mut samples = Vec::with_capacity(CHUNK_FRAMES * CH);
                for _ in 0..CHUNK_FRAMES {
                    let t = phase as f64 / RATE as f64;
                    let v = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 1600.0) as i16;
                    samples.push(v);
                    samples.push(v);
                    phase += 1;
                }
                stats.update_peak(&samples);
                let chunk_t = tl.end_us();
                for (pts, pcm) in tl.push(chunk_t, &samples) {
                    stats.chunks.fetch_add(1, Ordering::Relaxed);
                    if tx.send(Event::Audio(pts, pcm)).is_err() {
                        return;
                    }
                }
            }
        } else {
            for (pts, pcm) in tl.fill_silence_to(now) {
                stats.chunks.fetch_add(1, Ordering::Relaxed);
                if tx.send(Event::Audio(pts, pcm)).is_err() {
                    return;
                }
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}
