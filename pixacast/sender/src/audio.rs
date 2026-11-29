//! WASAPI loopback of the default render device -> PROTOCOL.md 7.2 audio:
//! continuous 10 ms chunks of s16le 48 kHz stereo, pts = QPC capture time of the first sample.
//!
//! - Loopback delivers no packets while nothing plays: digital silence is synthesised from
//!   the QPC clock so the receiver's master clock keeps running.
//! - The chunk timeline is sample-counted (continuous by construction); packet QPC positions
//!   re-anchor it when they drift more than 5 ms away (silence inserted or samples dropped).
//! - Device loss (default device change, unplug) re-opens the new default device.

use crate::clock::{hns_to_us, now_us};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

pub const RATE: i64 = 48_000;
pub const CHUNK_FRAMES: usize = 480; // 10 ms
const RESYNC_US: i64 = 5_000;

#[derive(Clone, Copy, Debug)]
enum Fmt {
    S16 { ch: usize },
    F32 { ch: usize },
}

struct Loopback {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    fmt: Fmt,
    desc: String,
}

impl Loopback {
    fn open() -> Result<Loopback> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK;
            // 1) ask WASAPI to convert to exactly what the protocol wants
            let want = WAVEFORMATEX { wFormatTag: WAVE_FORMAT_PCM as u16, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 192000, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let r = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                2_000_000,
                0,
                &want,
                None,
            );
            let (client, fmt, desc) = if r.is_ok() {
                (client, Fmt::S16 { ch: 2 }, "s16 48000 Hz 2 ch (WASAPI autoconvert)".to_string())
            } else {
                // 2) mix format (normally f32 48 kHz) and convert ourselves
                let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                let wf = client.GetMixFormat()?;
                let w = std::ptr::read_unaligned(wf);
                let (rate, ch, bits, tag) = (w.nSamplesPerSec, w.nChannels as usize, w.wBitsPerSample, w.wFormatTag);
                let is_float = tag == 3 || (tag == 0xFFFE && bits == 32 && {
                    let ext = std::ptr::read_unaligned(wf as *const WAVEFORMATEXTENSIBLE);
                    let sf = ext.SubFormat;
                    sf.data1 == 3
                });
                if rate != 48000 || !(is_float || bits == 16) {
                    CoTaskMemFree(Some(wf as _));
                    return Err(Error::new(windows::Win32::Foundation::E_FAIL, format!("unsupported mix format {} Hz {} bit tag {:#x}", rate, bits, tag)));
                }
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, wf, None)?;
                CoTaskMemFree(Some(wf as _));
                let f = if is_float { Fmt::F32 { ch } } else { Fmt::S16 { ch } };
                (client, f, format!("mix format {} Hz {} ch {} bit{} (own conversion)", rate, ch, bits, if is_float { " float" } else { "" }))
            };
            let cap: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Loopback { client, cap, fmt, desc })
        }
    }

    /// Read every available packet: (qpc_us of first frame, interleaved stereo s16).
    fn read(&mut self, out: &mut Vec<(i64, Vec<i16>)>) -> Result<()> {
        unsafe {
            loop {
                let n = self.cap.GetNextPacketSize()?;
                if n == 0 {
                    return Ok(());
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                self.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let fr = frames as usize;
                let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                let mut pcm = vec![0i16; fr * 2];
                if !silent && !data.is_null() {
                    match self.fmt {
                        Fmt::S16 { ch } => {
                            let s = std::slice::from_raw_parts(data as *const i16, fr * ch);
                            for i in 0..fr {
                                pcm[2 * i] = s[i * ch];
                                pcm[2 * i + 1] = s[i * ch + if ch > 1 { 1 } else { 0 }];
                            }
                        }
                        Fmt::F32 { ch } => {
                            let s = std::slice::from_raw_parts(data as *const f32, fr * ch);
                            let cv = |x: f32| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                            for i in 0..fr {
                                pcm[2 * i] = cv(s[i * ch]);
                                pcm[2 * i + 1] = cv(s[i * ch + if ch > 1 { 1 } else { 0 }]);
                            }
                        }
                    }
                }
                self.cap.ReleaseBuffer(frames)?;
                out.push((hns_to_us(qpc as i64), pcm));
            }
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Sample-counted chunk timeline on the QPC clock.
pub struct Timeline {
    start_us: i64,
    emitted: u64,
    pending: Vec<i16>,
    pub inserted_ms: f64,
    pub dropped_ms: f64,
    pub resyncs: u32,
}

impl Timeline {
    pub fn new(start_us: i64) -> Self {
        Timeline { start_us, emitted: 0, pending: Vec::with_capacity(48000), inserted_ms: 0.0, dropped_ms: 0.0, resyncs: 0 }
    }
    fn end_frames(&self) -> u64 {
        self.emitted + (self.pending.len() / 2) as u64
    }
    pub fn end_us(&self) -> i64 {
        self.start_us + (self.end_frames() as i64 * 1_000_000 / RATE)
    }
    fn push_silence(&mut self, frames: usize) {
        self.pending.resize(self.pending.len() + frames * 2, 0);
    }
    pub fn push(&mut self, pos_us: i64, data: &[i16]) {
        let diff = pos_us - self.end_us();
        let mut d = data;
        if diff > RESYNC_US {
            let f = (diff * RATE / 1_000_000) as usize;
            self.push_silence(f);
            self.inserted_ms += diff as f64 / 1000.0;
            self.resyncs += 1;
        } else if diff < -RESYNC_US {
            let f = (((-diff) * RATE / 1_000_000) as usize).min(d.len() / 2);
            d = &d[f * 2..];
            self.dropped_ms += f as f64 * 1000.0 / RATE as f64;
            self.resyncs += 1;
        }
        self.pending.extend_from_slice(d);
    }
    /// No packets for a while (nothing playing): synthesise silence up to `now - 30 ms`.
    pub fn fill_silence(&mut self, now: i64) {
        if now - self.end_us() > 60_000 {
            let target = now - 30_000;
            let f = ((target - self.end_us()) * RATE / 1_000_000).max(0) as usize;
            self.push_silence(f);
        }
    }
    pub fn pop_chunk(&mut self) -> Option<(i64, Vec<u8>)> {
        if self.pending.len() < CHUNK_FRAMES * 2 {
            return None;
        }
        let pts = self.start_us + (self.emitted as i64 * 1_000_000 / RATE);
        let mut out = Vec::with_capacity(CHUNK_FRAMES * 4);
        for s in self.pending.drain(..CHUNK_FRAMES * 2) {
            out.extend_from_slice(&s.to_le_bytes());
        }
        self.emitted += CHUNK_FRAMES as u64;
        Some((pts, out))
    }
}

/// Audio thread body. `sink` returns false when the session is over.
pub fn run(shared: Arc<crate::Shared>, mut sink: impl FnMut(i64, Vec<u8>) -> bool) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut tl = Timeline::new(now_us());
    let mut lb: Option<Loopback> = None;
    let mut retry_at = Instant::now();
    let mut pkts = Vec::new();
    while !shared.stop.load(Ordering::Relaxed) {
        if lb.is_none() && Instant::now() >= retry_at {
            match Loopback::open() {
                Ok(l) => {
                    shared.log(format!("audio: WASAPI loopback on default render device, {}", l.desc));
                    lb = Some(l);
                }
                Err(e) => {
                    shared.log(format!("audio: loopback open failed ({}); sending silence, retry in 1 s", e));
                    retry_at = Instant::now() + Duration::from_secs(1);
                }
            }
        }
        if let Some(l) = lb.as_mut() {
            pkts.clear();
            if let Err(e) = l.read(&mut pkts) {
                shared.log(format!("audio: capture error {} (device changed?) -> reopening", e));
                lb = None;
                retry_at = Instant::now() + Duration::from_millis(500);
                shared.audio_reopen.fetch_add(1, Ordering::Relaxed);
            }
            for (pos, pcm) in pkts.drain(..) {
                tl.push(pos, &pcm);
            }
        }
        tl.fill_silence(now_us());
        while let Some((pts, data)) = tl.pop_chunk() {
            shared.audio_chunks.fetch_add(1, Ordering::Relaxed);
            if !sink(pts, data) {
                return;
            }
        }
        shared.audio_resyncs.store(tl.resyncs, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_and_resync() {
        let mut t = Timeline::new(1_000_000);
        // 15 ms of data exactly on time
        t.push(1_000_000, &vec![1i16; 720 * 2]);
        let (p, c) = t.pop_chunk().unwrap();
        assert_eq!(p, 1_000_000);
        assert_eq!(c.len(), 1920);
        assert!(t.pop_chunk().is_none());
        // next packet 20 ms late -> silence inserted, timeline stays continuous
        t.push(1_035_000, &vec![1i16; 480 * 2]);
        let (p2, _) = t.pop_chunk().unwrap();
        assert_eq!(p2, 1_010_000);
        // packet that overlaps by 10 ms -> trimmed
        let before = t.end_us();
        t.push(before - 10_000, &vec![1i16; 960 * 2]);
        assert_eq!(t.end_us(), before + 10_000);
        assert!(t.resyncs == 2);
    }

    #[test]
    fn silence_fill() {
        let mut t = Timeline::new(0);
        t.fill_silence(100_000);
        assert_eq!(t.end_us(), 70_000);
        let mut n = 0;
        while t.pop_chunk().is_some() {
            n += 1;
        }
        assert_eq!(n, 7);
    }
}
