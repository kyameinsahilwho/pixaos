//! macOS audio capture -> continuous 10 ms s16le 48 kHz stereo PCM chunks on the session clock
//! (PROTOCOL.md section 7.2).
//!
//! - When an AVFoundation loopback audio device (e.g. BlackHole 2ch) or `--audio-device N` is
//!   available, captures PCM directly from `ffmpeg -f avfoundation -i :<idx>`.
//! - When no loopback device is installed, emits continuous digital silence so the receiver's
//!   master audio clock stays locked (and prints a one-line tip about BlackHole).
//! - In `--source testsrc` mode, generates a quiet 440 Hz stereo sine tone for end-to-end testing.

use crate::av::{AudioTimeline, CH, CHUNK_FRAMES, RATE};
use crate::clock;
use crate::Event;

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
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
    /// Capture from AVFoundation audio device index via ffmpeg.
    AvFoundation { ffmpeg: String, device_index: u32 },
    /// Synthetic 440 Hz quiet sine wave (for `--source testsrc` CI verification).
    TestTone,
    /// Digital silence (when no macOS virtual loopback audio driver like BlackHole is installed).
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
            AudioSource::AvFoundation { ffmpeg, device_index } => {
                run_avfoundation(&ffmpeg, device_index, &tx, &stop, &stats);
            }
            AudioSource::TestTone => {
                run_synth(true, &tx, &stop, &stats);
            }
            AudioSource::Silence => {
                run_synth(false, &tx, &stop, &stats);
            }
        })
        .expect("spawn audio thread")
}

fn run_avfoundation(
    ffmpeg: &str,
    device_index: u32,
    tx: &Sender<Event>,
    stop: &Arc<AtomicBool>,
    stats: &Arc<AudioStats>,
) {
    let mut tl = AudioTimeline::new(20_000);
    let mut child = match Command::new(ffmpeg)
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
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("audio capture failed ({}); falling back to digital silence", e);
            run_synth(false, tx, stop, stats);
            return;
        }
    };

    let mut out = child.stdout.take().unwrap();
    let chunk_bytes = CHUNK_FRAMES * CH * 2; // 1920 bytes = 10 ms
    let mut buf = vec![0u8; chunk_bytes];
    let mut samples = vec![0i16; CHUNK_FRAMES * CH];

    while !stop.load(Ordering::SeqCst) {
        if out.read_exact(&mut buf).is_err() {
            break;
        }
        let now = clock::now_us();
        for (i, pair) in buf.chunks_exact(2).enumerate() {
            samples[i] = i16::from_le_bytes([pair[0], pair[1]]);
        }
        stats.update_peak(&samples);
        // Capture time of the first sample in this 10 ms chunk.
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
                    // Quiet -26 dBFS 440 Hz sine wave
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
