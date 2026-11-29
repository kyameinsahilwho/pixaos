//! WASAPI loopback capture of the default render device (shared mode, 48 kHz stereo f32
//! via AUTOCONVERTPCM), converted to s16le and cut into continuous 10 ms chunks stamped
//! with the QPC capture time on the session clock. Polls every 5 ms (safer than event
//! mode for loopback), synthesises digital silence while nothing plays, and re-opens the
//! endpoint when the default device changes or is invalidated.

use crate::av::{f32_to_s16, AudioTimeline, CH};
use crate::clock;
use crate::Event;

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{GUID, PWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

/// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// Start synthesising silence when the timeline is this far behind "now" ...
const IDLE_US: i64 = 40_000;
/// ... and fill it up to now minus this margin (room for late real packets).
const IDLE_MARGIN_US: i64 = 20_000;

#[derive(Default)]
pub struct AudioStats {
    pub captured_frames: AtomicI64,
    pub silence_frames: AtomicI64,
    pub trimmed_frames: AtomicI64,
    /// Peak |sample| since last read (s16 scale).
    pub peak: AtomicU32,
    pub reopen_count: AtomicU32,
    pub active: AtomicBool,
}

struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: usize,
    device_id: String,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

unsafe fn pwstr_to_string(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

unsafe fn default_device_id(en: &IMMDeviceEnumerator) -> Option<String> {
    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
    dev.GetId().ok().map(|p| pwstr_to_string(p))
}

unsafe fn open(en: &IMMDeviceEnumerator) -> windows::core::Result<(Loopback, String)> {
    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let device_id = pwstr_to_string(dev.GetId()?);
    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;

    let mix = client.GetMixFormat()?;
    let m = std::ptr::read_unaligned(mix);
    let (mix_rate, mix_ch, mix_bits, mix_tag) = (m.nSamplesPerSec, m.nChannels, m.wBitsPerSample, m.wFormatTag);
    CoTaskMemFree(Some(mix as *const _));

    // Ask the engine for exactly 48 kHz / 2 ch / f32; AUTOCONVERTPCM resamples/remixes if
    // the mix format differs.
    let mut want = WAVEFORMATEXTENSIBLE::default();
    want.Format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_EXTENSIBLE,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 22,
    };
    want.Samples = WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 };
    want.dwChannelMask = 0x3; // FL | FR
    want.SubFormat = SUBTYPE_FLOAT;

    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let buf_hns = 2_000_000i64; // 200 ms engine buffer
    let (client, channels) = match client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buf_hns, 0, &want.Format, None) {
        Ok(()) => (client, 2usize),
        Err(e) => {
            // Fallback: the native mix format, if it is 48 kHz float.
            let is_float = mix_bits == 32 && (mix_tag == WAVE_FORMAT_EXTENSIBLE || mix_tag == WAVE_FORMAT_IEEE_FLOAT);
            if mix_rate != 48_000 || !is_float {
                return Err(e);
            }
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, buf_hns, 0, mix, None);
            CoTaskMemFree(Some(mix as *const _));
            r?;
            (client, mix_ch as usize)
        }
    };
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    let desc = format!(
        "WASAPI loopback on default render device (mix {} Hz {} ch {}-bit) -> 48000 Hz s16 stereo",
        mix_rate, mix_ch, mix_bits
    );
    Ok((Loopback { client, capture, channels: channels.max(1), device_id }, desc))
}

pub fn spawn(tx: Sender<Event>, stop: Arc<AtomicBool>, stats: Arc<AudioStats>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("audio".into())
        .spawn(move || unsafe { run(tx, stop, stats) })
        .expect("spawn audio thread")
}

fn send_chunks(tx: &Sender<Event>, chunks: Vec<(i64, Vec<u8>)>) -> bool {
    for (pts, b) in chunks {
        if tx.send(Event::Audio(pts, b)).is_err() {
            return false;
        }
    }
    true
}

unsafe fn run(tx: Sender<Event>, stop: Arc<AtomicBool>, stats: Arc<AudioStats>) {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let mut task_idx = 0u32;
    let _mmcss = windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW(windows::core::w!("Audio"), &mut task_idx);

    let mut tl = AudioTimeline::new(20_000);
    // Start the timeline now: silence flows even if loopback cannot be opened.
    tl.fill_silence_to(clock::now_us());
    let en: Option<IMMDeviceEnumerator> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
    let mut lb: Option<Loopback> = None;
    let mut next_open = Instant::now();
    let mut last_dev_check = Instant::now();
    let mut warned = false;
    let mut s16: Vec<i16> = Vec::with_capacity(48_000);

    while !stop.load(Ordering::Relaxed) {
        if lb.is_none() && Instant::now() >= next_open {
            if let Some(en) = &en {
                match open(en) {
                    Ok((l, desc)) => {
                        eprintln!("audio: {}", desc);
                        lb = Some(l);
                        stats.active.store(true, Ordering::Relaxed);
                        warned = false;
                    }
                    Err(e) => {
                        if !warned {
                            eprintln!("audio: cannot open loopback ({}); sending silence, retrying every 2 s", e);
                            warned = true;
                        }
                        stats.active.store(false, Ordering::Relaxed);
                        next_open = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
        }

        let mut failed = false;
        if let Some(l) = &lb {
            loop {
                let n = match l.capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => {
                        failed = true;
                        break;
                    }
                };
                if n == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                if l.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)).is_err() {
                    failed = true;
                    break;
                }
                let nf = frames as usize;
                s16.clear();
                let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null();
                if silent {
                    s16.resize(nf * CH, 0);
                } else {
                    let src = std::slice::from_raw_parts(data as *const f32, nf * l.channels);
                    let mut peak = 0u32;
                    for f in 0..nf {
                        let fr = &src[f * l.channels..(f + 1) * l.channels];
                        let (a, b) = if l.channels >= 2 { (fr[0], fr[1]) } else { (fr[0], fr[0]) };
                        let (a, b) = (f32_to_s16(a), f32_to_s16(b));
                        peak = peak.max(a.unsigned_abs() as u32).max(b.unsigned_abs() as u32);
                        s16.push(a);
                        s16.push(b);
                    }
                    stats.peak.fetch_max(peak, Ordering::Relaxed);
                }
                let _ = l.capture.ReleaseBuffer(frames);
                let now = clock::now_us();
                let mut t = if qpc != 0 { clock::from_qpc_100ns(qpc) } else { now };
                // Guard against a bogus timestamp: must be in the recent past.
                let dur = nf as i64 * 1_000_000 / 48_000;
                if t > now || now - t > 1_000_000 {
                    t = now - dur;
                }
                if !send_chunks(&tx, tl.push(t, &s16)) {
                    return;
                }
            }
        }
        if failed {
            eprintln!("audio: loopback stream lost (device change?); re-opening");
            lb = None;
            stats.active.store(false, Ordering::Relaxed);
            stats.reopen_count.fetch_add(1, Ordering::Relaxed);
            next_open = Instant::now() + Duration::from_millis(300);
        }
        // Default device switched (e.g. headphones plugged in)?
        if last_dev_check.elapsed() >= Duration::from_secs(1) {
            last_dev_check = Instant::now();
            if let (Some(en), Some(l)) = (&en, &lb) {
                if let Some(id) = default_device_id(en) {
                    if id != l.device_id {
                        eprintln!("audio: default render device changed; re-opening");
                        lb = None;
                        stats.reopen_count.fetch_add(1, Ordering::Relaxed);
                        next_open = Instant::now();
                    }
                }
            }
        }
        // Silence while idle (loopback delivers no packets when nothing plays).
        let now = clock::now_us();
        if now - tl.end_us() > IDLE_US {
            if !send_chunks(&tx, tl.fill_silence_to(now - IDLE_MARGIN_US)) {
                return;
            }
        }
        stats.captured_frames.store(tl.captured_frames, Ordering::Relaxed);
        stats.silence_frames.store(tl.silence_frames, Ordering::Relaxed);
        stats.trimmed_frames.store(tl.trimmed_frames, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(5));
    }
    drop(lb);
}
