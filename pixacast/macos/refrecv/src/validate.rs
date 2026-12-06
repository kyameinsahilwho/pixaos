//! Stream-level validation of PixaCast media frames (PROTOCOL.md section 6).

use crate::annexb::{self, AuInfo};
use crate::proto::{flags, AudioConfig, Codec, StreamConfig, MAX_AUDIO_PAYLOAD, MAX_PAYLOAD};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sev {
    Error,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub sev: Sev,
    /// Stable short identifier (for counting).
    pub kind: &'static str,
    pub detail: String,
}

fn err(kind: &'static str, detail: String) -> Issue {
    Issue { sev: Sev::Error, kind, detail }
}
fn warn(kind: &'static str, detail: String) -> Issue {
    Issue { sev: Sev::Warn, kind, detail }
}

#[derive(Debug, Default)]
pub struct VideoVerdict {
    pub info: AuInfo,
    pub issues: Vec<Issue>,
    /// Frame should be fed to a decoder (false before the first KEY / after a codec change).
    pub feed: bool,
}

#[derive(Debug, Default)]
pub struct AudioVerdict {
    pub issues: Vec<Issue>,
    /// pts - expected pts (us) relative to the previous chunk end; 0 for the first chunk.
    pub gap_us: i64,
    pub dur_us: i64,
}

#[derive(Default)]
pub struct Validator {
    pub cfg: Option<StreamConfig>,
    last_vpts: Option<i64>,
    last_apts: Option<i64>,
    a_expected: Option<i64>,
    /// Waiting for a KEY before frames may be fed to the decoder.
    need_key: bool,
}

/// Tolerance for audio continuity (|gap| larger than this is reported).
pub const AUDIO_GAP_TOL_US: i64 = 2_000;

impl Validator {
    pub fn new() -> Self {
        Validator { need_key: true, ..Default::default() }
    }

    /// Apply a CONFIG. Returns issues; a video codec/size change re-arms the KEY requirement.
    pub fn on_config(&mut self, c: StreamConfig) -> Vec<Issue> {
        let mut v = vec![];
        if let Some(prev) = &self.cfg {
            if c.seq <= prev.seq {
                v.push(warn("config_seq", format!("CONFIG seq {} not > previous {}", c.seq, prev.seq)));
            }
            let changed = match (&prev.video, &c.video) {
                (Some(a), Some(b)) => a.codec != b.codec || a.w != b.w || a.h != b.h,
                (None, Some(_)) => true,
                _ => false,
            };
            if changed {
                self.need_key = true;
            }
        }
        self.cfg = Some(c);
        v
    }

    pub fn reset_key_wait(&mut self) {
        self.need_key = true;
    }

    pub fn on_video(&mut self, fl: u8, pts: i64, payload: &[u8]) -> VideoVerdict {
        let mut out = VideoVerdict::default();
        let codec: Codec = match self.cfg.as_ref().and_then(|c| c.video.as_ref()) {
            Some(v) => v.codec,
            None => {
                out.issues.push(err("video_without_config", "VIDEO before a CONFIG with video".into()));
                return out;
            }
        };
        if payload.is_empty() || payload.len() > MAX_PAYLOAD as usize {
            out.issues.push(err("video_size", format!("bad AU size {}", payload.len())));
            return out;
        }
        if !annexb::starts_with_start_code(payload) {
            out.issues.push(err("no_start_code", "AU does not begin with an Annex-B start code".into()));
        }
        if fl & !(flags::KEY | flags::DISCONT) != 0 {
            out.issues.push(warn("unknown_flags", format!("unknown flag bits 0x{:02x}", fl)));
        }
        if fl & flags::DISCONT != 0 {
            self.last_vpts = None;
        }
        if let Some(last) = self.last_vpts {
            if pts <= last {
                out.issues.push(err("video_pts_order", format!("video pts {} not > previous {} (d={} us)", pts, last, pts - last)));
            } else if pts - last > 2_000_000 {
                out.issues.push(warn("video_pts_jump", format!("video pts jumped {} ms without DISCONT", (pts - last) / 1000)));
            }
        }
        self.last_vpts = Some(pts);

        let info = annexb::analyze(codec, payload);
        let key = fl & flags::KEY != 0;
        if info.vcl_count == 0 {
            out.issues.push(err("no_slice", "AU contains no VCL (slice) NAL unit".into()));
        }
        if key {
            if !info.has_idr {
                out.issues.push(err("key_not_idr", "KEY flag set but AU has no IDR slice".into()));
            }
            let missing_ps = match codec {
                Codec::H264 => !(info.has_sps && info.has_pps),
                Codec::Hevc => !(info.has_vps && info.has_sps && info.has_pps),
            };
            if missing_ps {
                out.issues.push(err(
                    "key_missing_ps",
                    format!("KEY AU lacks parameter sets (vps={} sps={} pps={})", info.has_vps, info.has_sps, info.has_pps),
                ));
            }
            if !info.params_before_vcl {
                out.issues.push(err("ps_after_slice", "parameter sets must precede the first slice".into()));
            }
            // only a complete random-access point (IDR + in-band parameter sets) opens the decoder
            if info.has_idr && !missing_ps && info.params_before_vcl {
                self.need_key = false;
            }
        } else if info.has_idr {
            out.issues.push(err("idr_not_flagged", "IDR slice present but KEY flag not set".into()));
        }
        out.feed = !self.need_key;
        out.info = info;
        out
    }

    pub fn on_audio(&mut self, fl: u8, pts: i64, payload: &[u8]) -> AudioVerdict {
        let mut out = AudioVerdict::default();
        let a: AudioConfig = match self.cfg.as_ref().and_then(|c| c.audio.clone()) {
            Some(a) => a,
            None => {
                out.issues.push(err("audio_without_config", "AUDIO before a CONFIG with audio".into()));
                return out;
            }
        };
        let bpf = a.bytes_per_frame() as usize;
        if payload.is_empty() || payload.len() % bpf != 0 || payload.len() > MAX_AUDIO_PAYLOAD as usize {
            out.issues.push(err("audio_size", format!("bad PCM chunk size {} (multiple of {} and <= {})", payload.len(), bpf, MAX_AUDIO_PAYLOAD)));
            return out;
        }
        out.dur_us = a.dur_us(payload.len());
        if fl & flags::DISCONT != 0 {
            self.last_apts = None;
            self.a_expected = None;
        }
        if let Some(last) = self.last_apts {
            if pts <= last {
                out.issues.push(err("audio_pts_order", format!("audio pts {} not > previous {}", pts, last)));
            }
        }
        if let Some(exp) = self.a_expected {
            out.gap_us = pts - exp;
            if out.gap_us.abs() > AUDIO_GAP_TOL_US {
                let what = if out.gap_us > 0 { "gap" } else { "overlap" };
                out.issues.push(warn("audio_discontinuity", format!("audio {} of {:.1} ms", what, out.gap_us.abs() as f64 / 1000.0)));
            }
        }
        self.last_apts = Some(pts);
        self.a_expected = Some(pts + out.dur_us);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::VideoConfig;

    fn cfg(seq: u32, codec: Codec) -> StreamConfig {
        StreamConfig {
            seq,
            video: Some(VideoConfig { codec, w: 1280, h: 720, fps: 30, kbps: 5000 }),
            audio: Some(AudioConfig::pcm_default()),
        }
    }
    fn key() -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee];
        v.extend([0, 0, 0, 1, 0x65, 0x88, 0x84]);
        v
    }
    fn p() -> Vec<u8> {
        vec![0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x9a, 0x02]
    }
    fn kinds(v: &[Issue]) -> Vec<&'static str> {
        v.iter().map(|i| i.kind).collect()
    }

    #[test]
    fn good_stream() {
        let mut v = Validator::new();
        assert!(v.on_config(cfg(1, Codec::H264)).is_empty());
        let r = v.on_video(flags::KEY, 1000, &key());
        assert!(r.issues.is_empty(), "{:?}", r.issues);
        assert!(r.feed);
        let r = v.on_video(0, 34333, &p());
        assert!(r.issues.is_empty() && r.feed);
        let a = v.on_audio(0, 1000, &[0u8; 1920]);
        assert!(a.issues.is_empty());
        assert_eq!(a.dur_us, 10_000);
        let a = v.on_audio(0, 11000, &[0u8; 1920]);
        assert!(a.issues.is_empty());
        assert_eq!(a.gap_us, 0);
    }

    #[test]
    fn no_feed_before_key() {
        let mut v = Validator::new();
        v.on_config(cfg(1, Codec::H264));
        let r = v.on_video(0, 1, &p());
        assert!(!r.feed);
        let r = v.on_video(flags::KEY, 2, &key());
        assert!(r.feed);
    }

    #[test]
    fn errors_detected() {
        let mut v = Validator::new();
        assert_eq!(kinds(&v.on_video(0, 1, &p()).issues), vec!["video_without_config"]);
        v.on_config(cfg(1, Codec::H264));
        // KEY on a P frame
        let r = v.on_video(flags::KEY, 10, &p());
        assert!(!r.feed, "invalid KEY must not open the decoder");
        let k = kinds(&r.issues);
        assert!(k.contains(&"key_not_idr") && k.contains(&"key_missing_ps"), "{:?}", k);
        // non-monotonic pts
        assert!(kinds(&v.on_video(flags::KEY, 10, &key()).issues).contains(&"video_pts_order"));
        // unflagged IDR
        assert!(kinds(&v.on_video(0, 20, &key()).issues).contains(&"idr_not_flagged"));
        // no start code
        assert!(kinds(&v.on_video(0, 30, &[0x41, 0x9a]).issues).contains(&"no_start_code"));
        // DISCONT allows pts to go back
        assert!(v.on_video(flags::KEY | flags::DISCONT, 5, &key()).issues.is_empty());
        // audio size and continuity
        assert!(kinds(&v.on_audio(0, 0, &[0u8; 1922]).issues).contains(&"audio_size"));
        assert!(kinds(&v.on_audio(0, 0, &[0u8; 7684]).issues).contains(&"audio_size"));
        v.on_audio(0, 100_000, &[0u8; 1920]);
        let a = v.on_audio(0, 130_000, &[0u8; 1920]);
        assert_eq!(a.gap_us, 20_000);
        assert!(kinds(&a.issues).contains(&"audio_discontinuity"));
        assert!(kinds(&v.on_audio(0, 120_000, &[0u8; 1920]).issues).contains(&"audio_pts_order"));
    }

    #[test]
    fn codec_change_requires_key() {
        let mut v = Validator::new();
        v.on_config(cfg(1, Codec::H264));
        assert!(v.on_video(flags::KEY, 1, &key()).feed);
        v.on_config(cfg(2, Codec::H264)); // same geometry: no re-arm
        assert!(v.on_video(0, 2, &p()).feed);
        let mut c = cfg(3, Codec::H264);
        c.video.as_mut().unwrap().w = 1920;
        v.on_config(c);
        assert!(!v.on_video(0, 3, &p()).feed);
        assert!(kinds(&v.on_config(cfg(3, Codec::H264))).contains(&"config_seq"));
    }
}
