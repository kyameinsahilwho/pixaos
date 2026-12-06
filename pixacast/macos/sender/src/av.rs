//! Pure timing / bitstream logic (no OS calls, unit-tested):
//! - `AudioTimeline`: turns WASAPI loopback packets (with QPC capture times) into a
//!   *continuous* 10 ms PCM chunk stream (PROTOCOL.md 7.2): gaps are filled with digital
//!   silence (loopback delivers nothing while idle), overlaps are trimmed.
//! - `VideoStamper`: CFR slot timestamps for AUs coming out of ffmpeg in bursts
//!   (PROTOCOL.md 9), clamped to never be later than pipe arrival.
//! - `ParamCache`: guarantees that every KEY AU carries SPS/PPS (+VPS) in-band.

use pixacast_proto::annexb::{self, h264, hevc};
use pixacast_proto::proto::Codec;

pub const RATE: i64 = 48_000;
pub const CH: usize = 2;
/// 10 ms of 48 kHz audio.
pub const CHUNK_FRAMES: usize = 480;
pub const CHUNK_US: i64 = 10_000;

fn frames_to_us(f: i64) -> i64 {
    f * 1_000_000 / RATE
}
fn us_to_frames(us: i64) -> i64 {
    us * RATE / 1_000_000
}

pub struct AudioTimeline {
    started: bool,
    base_us: i64,
    /// Frames appended so far (including the pending partial chunk).
    frames: i64,
    chunks: i64,
    pending: Vec<i16>,
    tol_us: i64,
    pub silence_frames: i64,
    pub trimmed_frames: i64,
    pub captured_frames: i64,
}

impl AudioTimeline {
    pub fn new(tol_us: i64) -> Self {
        AudioTimeline {
            started: false,
            base_us: 0,
            frames: 0,
            chunks: 0,
            pending: Vec::with_capacity(CHUNK_FRAMES * CH * 4),
            tol_us,
            silence_frames: 0,
            trimmed_frames: 0,
            captured_frames: 0,
        }
    }

    /// Session time at which the next appended sample will play.
    pub fn end_us(&self) -> i64 {
        self.base_us + frames_to_us(self.frames)
    }

    fn start(&mut self, t_us: i64) {
        self.started = true;
        self.base_us = t_us;
    }

    fn append_silence(&mut self, n: i64) {
        if n <= 0 {
            return;
        }
        self.pending.resize(self.pending.len() + n as usize * CH, 0);
        self.frames += n;
        self.silence_frames += n;
    }

    fn drain(&mut self, out: &mut Vec<(i64, Vec<u8>)>) {
        let per = CHUNK_FRAMES * CH;
        let mut off = 0;
        while self.pending.len() - off >= per {
            let mut b = Vec::with_capacity(per * 2);
            for s in &self.pending[off..off + per] {
                b.extend_from_slice(&s.to_le_bytes());
            }
            out.push((self.base_us + self.chunks * CHUNK_US, b));
            self.chunks += 1;
            off += per;
        }
        self.pending.drain(..off);
    }

    /// One captured packet: interleaved stereo s16, first sample captured at `t_us`.
    pub fn push(&mut self, t_us: i64, samples: &[i16]) -> Vec<(i64, Vec<u8>)> {
        let mut out = Vec::new();
        if !self.started {
            self.start(t_us);
        }
        let diff = t_us - self.end_us();
        let mut s = samples;
        if diff > self.tol_us {
            self.append_silence(us_to_frames(diff));
        } else if diff < -self.tol_us {
            let skip = (us_to_frames(-diff) as usize * CH).min(s.len());
            self.trimmed_frames += (skip / CH) as i64;
            s = &s[skip..];
        }
        let n = s.len() / CH;
        self.pending.extend_from_slice(&s[..n * CH]);
        self.frames += n as i64;
        self.captured_frames += n as i64;
        self.drain(&mut out);
        out
    }

    /// Nothing captured: extend the timeline with silence up to `t_us`.
    pub fn fill_silence_to(&mut self, t_us: i64) -> Vec<(i64, Vec<u8>)> {
        let mut out = Vec::new();
        if !self.started {
            self.start(t_us);
            return out;
        }
        let gap = t_us - self.end_us();
        if gap > 0 {
            self.append_silence(us_to_frames(gap));
        }
        self.drain(&mut out);
        out
    }
}

/// f32 [-1, 1] to s16 with clamping and rounding.
#[allow(dead_code)]
pub fn f32_to_s16(x: f32) -> i16 {
    let v = (x.clamp(-1.0, 1.0) * 32767.0).round();
    v as i16
}

/// CFR slot time stamper (see module doc).
pub struct VideoStamper {
    fdur: i64,
    anchor: i64,
    idx: i64,
    last_raw: i64,
    anchored: bool,
    /// Constant pipeline delay (capture -> pipe arrival) subtracted from every stamp.
    pub delay_us: i64,
    /// If slots fall further than this behind arrival (encoder dropping frames), pull up.
    pub max_lag_us: i64,
}

impl VideoStamper {
    pub fn new(fps: u32, delay_us: i64) -> Self {
        VideoStamper {
            fdur: 1_000_000 / fps.max(1) as i64,
            anchor: 0,
            idx: 0,
            last_raw: i64::MIN / 2,
            anchored: false,
            delay_us,
            max_lag_us: 1_000_000,
        }
    }
    #[cfg(test)]
    pub fn frame_us(&self) -> i64 {
        self.fdur
    }
    /// Start a new CFR timeline (new ffmpeg instance). pts stay monotonic across it.
    pub fn reanchor(&mut self) {
        self.anchored = false;
    }
    pub fn stamp(&mut self, arrival: i64) -> i64 {
        if !self.anchored {
            self.anchored = true;
            self.anchor = arrival.max(self.last_raw + self.fdur);
            self.idx = 0;
        }
        let mut p = self.anchor + self.idx * self.fdur;
        if p > arrival {
            // a frame cannot have been captured after it arrived
            self.anchor -= p - arrival;
            p = arrival;
        } else if arrival - p > self.max_lag_us {
            let up = arrival - self.max_lag_us - p;
            self.anchor += up;
            p += up;
        }
        self.idx += 1;
        p = p.max(self.last_raw + 1);
        self.last_raw = p;
        p - self.delay_us
    }
}

/// Caches parameter sets and re-inserts them into KEY AUs that lack them.
pub struct ParamCache {
    codec: Codec,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    pub inserted: u64,
}

impl ParamCache {
    pub fn new(codec: Codec) -> Self {
        ParamCache { codec, vps: None, sps: None, pps: None, inserted: 0 }
    }

    fn kind(&self, t: u8) -> u8 {
        // 1 = VPS, 2 = SPS, 3 = PPS, 0 = other
        match self.codec {
            Codec::H264 => match t {
                h264::SPS => 2,
                h264::PPS => 3,
                _ => 0,
            },
            Codec::Hevc => match t {
                hevc::VPS => 1,
                hevc::SPS => 2,
                hevc::PPS => 3,
                _ => 0,
            },
        }
    }

    /// Returns the (possibly rebuilt) AU and whether it is an IDR (KEY).
    pub fn process(&mut self, au: Vec<u8>) -> (Vec<u8>, bool) {
        let info = annexb::analyze(self.codec, &au);
        let nals = annexb::nal_units(&au);
        for n in &nals {
            if n.is_empty() {
                continue;
            }
            match self.kind(annexb::nal_type(self.codec, n)) {
                1 => self.vps = Some(n.to_vec()),
                2 => self.sps = Some(n.to_vec()),
                3 => self.pps = Some(n.to_vec()),
                _ => {}
            }
        }
        if !info.has_idr {
            return (au, false);
        }
        let need_vps = self.codec == Codec::Hevc;
        let complete = info.has_sps && info.has_pps && (!need_vps || info.has_vps) && info.params_before_vcl;
        if complete {
            return (au, true);
        }
        let have_cache = self.sps.is_some() && self.pps.is_some() && (!need_vps || self.vps.is_some());
        if !have_cache {
            return (au, true); // nothing to insert; the receiver will reject it and ask for IDR
        }
        // Rebuild: drop any in-AU parameter sets, put the cached ones before the first VCL NAL.
        let mut v = Vec::with_capacity(au.len() + 256);
        let mut done = false;
        for n in &nals {
            if n.is_empty() {
                continue;
            }
            let t = annexb::nal_type(self.codec, n);
            if self.kind(t) != 0 {
                continue;
            }
            if !done && annexb::is_vcl(self.codec, t) {
                for ps in [&self.vps, &self.sps, &self.pps].into_iter().flatten() {
                    v.extend_from_slice(&[0, 0, 0, 1]);
                    v.extend_from_slice(ps);
                }
                done = true;
            }
            v.extend_from_slice(&[0, 0, 0, 1]);
            v.extend_from_slice(n);
        }
        self.inserted += 1;
        (v, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize) -> Vec<i16> {
        (0..n * CH).map(|i| (i % 100) as i16 + 1).collect()
    }

    #[test]
    fn audio_contiguous_chunks() {
        let mut tl = AudioTimeline::new(20_000);
        let mut out = vec![];
        let mut t = 1_000_000;
        for _ in 0..10 {
            out.extend(tl.push(t, &tone(441))); // odd packet sizes
            t += frames_to_us(441);
        }
        assert_eq!(out.len(), 441 * 10 / 480);
        for (i, (pts, b)) in out.iter().enumerate() {
            assert_eq!(*pts, 1_000_000 + i as i64 * 10_000);
            assert_eq!(b.len(), 1920);
        }
        assert_eq!(tl.silence_frames, 0);
        assert_eq!(tl.trimmed_frames, 0);
    }

    #[test]
    fn audio_gap_filled_and_overlap_trimmed() {
        let mut tl = AudioTimeline::new(20_000);
        let mut out = tl.push(0, &tone(480));
        // 100 ms gap
        out.extend(tl.push(110_000, &tone(480)));
        assert_eq!(tl.silence_frames, 4800);
        // overlap: claims to start 50 ms in the past
        let end = tl.end_us();
        out.extend(tl.push(end - 50_000, &tone(4800)));
        assert_eq!(tl.trimmed_frames, 2400);
        for (i, (pts, _)) in out.iter().enumerate() {
            assert_eq!(*pts, i as i64 * 10_000, "chunks stay continuous");
        }
        // small jitter is absorbed without edits
        let end = tl.end_us();
        let s0 = tl.silence_frames;
        tl.push(end + 5_000, &tone(480));
        assert_eq!(tl.silence_frames, s0);
    }

    #[test]
    fn audio_idle_silence() {
        let mut tl = AudioTimeline::new(20_000);
        assert!(tl.fill_silence_to(500_000).is_empty());
        let out = tl.fill_silence_to(530_000);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].0, 500_000);
        assert!(out.iter().all(|(_, b)| b.iter().all(|&x| x == 0)));
    }

    #[test]
    fn f32_conversion() {
        assert_eq!(f32_to_s16(0.0), 0);
        assert_eq!(f32_to_s16(1.0), 32767);
        assert_eq!(f32_to_s16(-1.0), -32767);
        assert_eq!(f32_to_s16(2.0), 32767);
        assert_eq!(f32_to_s16(-3.0), -32767);
        assert_eq!(f32_to_s16(0.5), 16384);
    }

    #[test]
    fn stamper_cfr_bursts() {
        let mut s = VideoStamper::new(30, 0);
        let fd = s.frame_us();
        // steady arrivals
        let p0 = s.stamp(1_000_000);
        let p1 = s.stamp(1_000_000 + fd + 3000);
        assert_eq!(p0, 1_000_000);
        assert_eq!(p1, 1_000_000 + fd);
        // burst after a 200 ms gap: several frames 4 ms apart get evenly spaced slots
        let base = 1_000_000 + fd;
        let mut last = p1;
        for k in 0..6 {
            let p = s.stamp(base + 200_000 + k * 4000);
            assert_eq!(p - last, fd);
            last = p;
        }
        // early arrival pulls the anchor back: never later than arrival
        let t = last + 1000;
        assert_eq!(s.stamp(t), t);
    }

    #[test]
    fn stamper_reanchor_monotonic_and_delay() {
        let mut s = VideoStamper::new(60, 40_000);
        let a = s.stamp(5_000_000);
        assert_eq!(a, 5_000_000 - 40_000);
        s.reanchor();
        let b = s.stamp(4_000_000); // new encoder, arrival earlier than last slot (cannot happen in practice)
        assert!(b > a);
        // lagging encoder gets pulled up to max_lag
        let mut s = VideoStamper::new(60, 0);
        s.stamp(0);
        let p = s.stamp(5_000_000);
        assert_eq!(p, 5_000_000 - s.max_lag_us);
    }

    #[test]
    fn param_sets_inserted_into_bare_idr() {
        let mut pc = ParamCache::new(Codec::H264);
        let mut key = vec![0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80];
        key.extend([0, 0, 0, 1, 0x65, 0x88, 0x84]);
        let (k, is_key) = pc.process(key.clone());
        assert!(is_key);
        assert_eq!(k, key);
        let (_, is_key) = pc.process(vec![0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x9a]);
        assert!(!is_key);
        let bare = vec![0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x06, 0x05, 0, 0, 0, 1, 0x65, 0x88, 0x84];
        let (fixed, is_key) = pc.process(bare);
        assert!(is_key);
        let info = annexb::analyze(Codec::H264, &fixed);
        assert!(info.has_sps && info.has_pps && info.params_before_vcl && info.aud_first);
        assert_eq!(pc.inserted, 1);
    }
}
