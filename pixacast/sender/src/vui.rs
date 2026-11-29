//! SPS VUI colour rewrite (H.264 and HEVC).
//!
//! The Intel MF MFTs write `video_signal_type_present_flag=1, video_full_range_flag=0` but no
//! `colour_description` (primaries/transfer/matrix = unspecified) and reject every
//! CODECAPI_AVEncVideo{Input,Output}Color* property. This module parses the SPS up to the VUI
//! video-signal block, writes BT.709 colour description + limited range, and copies the rest of
//! the RBSP bit-exactly. Everything after the colour block (timing, HRD, bitstream_restriction
//! with max_num_reorder_frames=0) is preserved untouched.

use pixacast_proto::annexb;
use pixacast_proto::proto::Codec;

const PRIMARIES: u32 = 1; // BT.709
const TRANSFER: u32 = 1; // BT.709
const MATRIX: u32 = 1; // BT.709

struct Br<'a> {
    d: &'a [u8],
    pos: usize, // bit position
}

impl<'a> Br<'a> {
    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.d.get(self.pos / 8)?;
            let bit = (byte >> (7 - (self.pos % 8))) & 1;
            v = (v << 1) | bit as u32;
            self.pos += 1;
        }
        Some(v)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        if self.pos + n > self.d.len() * 8 {
            return None;
        }
        self.pos += n;
        Some(())
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + self.u(zeros)? as u64) as u32)
    }
    fn se(&mut self) -> Option<i32> {
        let k = self.ue()? as i64;
        Some(if k & 1 == 1 { ((k + 1) / 2) as i32 } else { -(k / 2) as i32 })
    }
}

struct Bw {
    d: Vec<u8>,
    bits: usize,
}

impl Bw {
    fn new() -> Self {
        Bw { d: Vec::new(), bits: 0 }
    }
    fn put(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            if self.bits % 8 == 0 {
                self.d.push(0);
            }
            if (v >> i) & 1 == 1 {
                let last = self.d.len() - 1;
                self.d[last] |= 1 << (7 - (self.bits % 8));
            }
            self.bits += 1;
        }
    }
    fn copy(&mut self, r: &Br, from: usize, to: usize) {
        for p in from..to {
            let bit = (r.d[p / 8] >> (7 - (p % 8))) & 1;
            self.put(bit as u32, 1);
        }
    }
}

fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 8);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Bit position of the rbsp_stop_one_bit (last 1 bit).
fn stop_bit(d: &[u8]) -> Option<usize> {
    for i in (0..d.len()).rev() {
        if d[i] != 0 {
            let tz = d[i].trailing_zeros() as usize;
            return Some(i * 8 + 7 - tz);
        }
    }
    None
}

/// Write the video-signal block with our colour description, having consumed the original one
/// (if present) from `r`. `h264_vf` is the original video_format (or 5 = unspecified).
fn write_signal(w: &mut Bw, video_format: u32) {
    w.put(1, 1); // video_signal_type_present_flag
    w.put(video_format, 3);
    w.put(0, 1); // video_full_range_flag = 0 (limited)
    w.put(1, 1); // colour_description_present_flag
    w.put(PRIMARIES, 8);
    w.put(TRANSFER, 8);
    w.put(MATRIX, 8);
}

/// Consume aspect + overscan + video-signal from the reader (copying aspect/overscan to `w`).
/// Returns false if parsing failed.
fn rewrite_vui_head(r: &mut Br, w: &mut Bw) -> Option<()> {
    let s = r.pos;
    if r.u(1)? == 1 {
        // aspect_ratio_info_present_flag
        if r.u(8)? == 255 {
            r.skip(32)?;
        }
    }
    if r.u(1)? == 1 {
        r.skip(1)?; // overscan_appropriate_flag
    }
    w.copy(r, s, r.pos);
    let mut vf = 5;
    if r.u(1)? == 1 {
        vf = r.u(3)?;
        r.skip(1)?; // full range
        if r.u(1)? == 1 {
            r.skip(24)?;
        }
    }
    write_signal(w, vf);
    Some(())
}

/// Copy the remaining RBSP bits up to the stop bit, then write a fresh stop bit + alignment.
fn finish(r: &Br, mut w: Bw) -> Option<Vec<u8>> {
    let stop = stop_bit(r.d)?;
    if r.pos > stop {
        return None;
    }
    w.copy(r, r.pos, stop);
    w.put(1, 1);
    while w.bits % 8 != 0 {
        w.put(0, 1);
    }
    Some(w.d)
}

/// H.264 SPS (NAL incl. 1-byte header, escaped) -> SPS with BT.709 colour description.
pub fn h264_sps(nal: &[u8]) -> Option<Vec<u8>> {
    let rbsp = unescape(nal);
    let body = &rbsp[1..];
    let mut r = Br { d: body, pos: 0 };
    let profile = r.u(8)?;
    r.skip(16)?; // constraints + level
    r.ue()?; // sps id
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let cf = r.ue()?;
        if cf == 3 {
            r.skip(1)?;
        }
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
        if r.u(1)? == 1 {
            let n = if cf != 3 { 8 } else { 12 };
            for i in 0..n {
                if r.u(1)? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            let d = r.se()?;
                            next = (last + d + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    let poc = r.ue()?;
    if poc == 0 {
        r.ue()?;
    } else if poc == 1 {
        r.skip(1)?;
        r.se()?;
        r.se()?;
        let n = r.ue()?;
        for _ in 0..n {
            r.se()?;
        }
    }
    r.ue()?; // max_num_ref_frames
    r.skip(1)?;
    r.ue()?;
    r.ue()?;
    if r.u(1)? == 0 {
        r.skip(1)?; // mb_adaptive_frame_field
    }
    r.skip(1)?; // direct_8x8
    if r.u(1)? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let mut w = Bw::new();
    w.copy(&r, 0, r.pos);
    if r.u(1)? == 1 {
        w.put(1, 1);
        rewrite_vui_head(&mut r, &mut w)?;
    } else {
        // no VUI at all: insert a minimal one
        w.put(1, 1);
        w.put(0, 1); // aspect
        w.put(0, 1); // overscan
        write_signal(&mut w, 5);
        w.put(0, 1); // chroma_loc
        w.put(0, 1); // timing
        w.put(0, 1); // nal hrd
        w.put(0, 1); // vcl hrd
        w.put(0, 1); // pic_struct
        w.put(0, 1); // bitstream_restriction
    }
    let b = finish(&r, w)?;
    let mut v = vec![rbsp[0]];
    v.extend_from_slice(&b);
    Some(escape(&v))
}

fn hevc_ptl(r: &mut Br, max_sub: u32) -> Option<()> {
    r.skip(88)?;
    r.skip(8)?;
    let mut pp = [false; 8];
    let mut lp = [false; 8];
    for i in 0..max_sub as usize {
        pp[i] = r.u(1)? == 1;
        lp[i] = r.u(1)? == 1;
    }
    if max_sub > 0 {
        for _ in max_sub..8 {
            r.skip(2)?;
        }
    }
    for i in 0..max_sub as usize {
        if pp[i] {
            r.skip(88)?;
        }
        if lp[i] {
            r.skip(8)?;
        }
    }
    Some(())
}

/// HEVC SPS (NAL incl. 2-byte header, escaped) -> SPS with BT.709 colour description.
pub fn hevc_sps(nal: &[u8]) -> Option<Vec<u8>> {
    let rbsp = unescape(nal);
    let body = &rbsp[2..];
    let mut r = Br { d: body, pos: 0 };
    r.skip(4)?;
    let max_sub = r.u(3)?;
    r.skip(1)?;
    hevc_ptl(&mut r, max_sub)?;
    r.ue()?;
    let cf = r.ue()?;
    if cf == 3 {
        r.skip(1)?;
    }
    r.ue()?;
    r.ue()?;
    if r.u(1)? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    r.ue()?;
    r.ue()?;
    let log2_poc = r.ue()? + 4;
    let ordering = r.u(1)?;
    let start = if ordering == 1 { 0 } else { max_sub };
    for _ in start..=max_sub {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    for _ in 0..6 {
        r.ue()?;
    }
    if r.u(1)? == 1 && r.u(1)? == 1 {
        for size in 0..4 {
            let mut m = 0;
            while m < 6 {
                if r.u(1)? == 0 {
                    r.ue()?;
                } else {
                    let coef = 64.min(1 << (4 + (size << 1)));
                    if size > 1 {
                        r.se()?;
                    }
                    for _ in 0..coef {
                        r.se()?;
                    }
                }
                m += if size == 3 { 3 } else { 1 };
            }
        }
    }
    r.skip(2)?; // amp, sao
    if r.u(1)? == 1 {
        r.skip(8)?;
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let nsets = r.ue()? as usize;
    let mut num_delta: Vec<u32> = Vec::with_capacity(nsets);
    for idx in 0..nsets {
        let inter = if idx != 0 { r.u(1)? == 1 } else { false };
        if inter {
            r.skip(1)?;
            r.ue()?;
            let ref_n = *num_delta.get(idx - 1)?;
            let mut n = 0;
            for _ in 0..=ref_n {
                let used = r.u(1)? == 1;
                let use_delta = if !used { r.u(1)? == 1 } else { true };
                if used || use_delta {
                    n += 1;
                }
            }
            num_delta.push(n);
        } else {
            let neg = r.ue()?;
            let pos = r.ue()?;
            for _ in 0..neg + pos {
                r.ue()?;
                r.skip(1)?;
            }
            num_delta.push(neg + pos);
        }
    }
    if r.u(1)? == 1 {
        let n = r.ue()?;
        for _ in 0..n {
            r.skip(log2_poc as usize + 1)?;
        }
    }
    r.skip(2)?; // temporal mvp, strong intra smoothing
    let mut w = Bw::new();
    w.copy(&r, 0, r.pos);
    if r.u(1)? == 1 {
        w.put(1, 1);
        rewrite_vui_head(&mut r, &mut w)?;
    } else {
        w.put(1, 1);
        w.put(0, 1);
        w.put(0, 1);
        write_signal(&mut w, 5);
        for _ in 0..7 {
            w.put(0, 1); // chroma_loc, neutral_chroma, field_seq, frame_field_info, default_display_window, timing, bitstream_restriction
        }
    }
    let b = finish(&r, w)?;
    let mut v = rbsp[..2].to_vec();
    v.extend_from_slice(&b);
    Some(escape(&v))
}

/// Rewrite every SPS inside an Annex-B access unit. Returns None if the AU has no SPS or the
/// SPS already carries the wanted colour description / could not be parsed.
pub struct VuiFixer {
    codec: Codec,
    last_in: Vec<u8>,
    last_out: Option<Vec<u8>>,
    pub failed: bool,
}

impl VuiFixer {
    pub fn new(codec: Codec) -> Self {
        VuiFixer { codec, last_in: vec![], last_out: None, failed: false }
    }

    pub fn fix_au(&mut self, au: &[u8]) -> Option<Vec<u8>> {
        let nals = annexb::nal_units(au);
        let sps_t = if self.codec == Codec::H264 { 7 } else { 33 };
        if !nals.iter().any(|n| !n.is_empty() && annexb::nal_type(self.codec, n) == sps_t) {
            return None;
        }
        let mut out = Vec::with_capacity(au.len() + 8);
        for n in nals {
            out.extend_from_slice(&[0, 0, 0, 1]);
            if !n.is_empty() && annexb::nal_type(self.codec, n) == sps_t {
                if n != &self.last_in[..] {
                    self.last_in = n.to_vec();
                    self.last_out = if self.codec == Codec::H264 { h264_sps(n) } else { hevc_sps(n) };
                    self.failed = self.last_out.is_none();
                }
                match &self.last_out {
                    Some(s) => out.extend_from_slice(s),
                    None => out.extend_from_slice(n),
                }
            } else {
                out.extend_from_slice(n);
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_roundtrip() {
        let raw = vec![0x67, 0, 0, 1, 0, 0, 0, 0, 0, 3, 5];
        assert_eq!(unescape(&escape(&raw)), raw);
    }

    #[test]
    fn h264_minimal_sps_gets_colour() {
        // Baseline SPS without VUI: profile 66, level 31, sps_id 0, log2_max_frame_num-4 = 0,
        // poc type 2, 1 ref, 80x45 MBs, frame_mbs_only, direct8x8, no crop, no VUI.
        let mut w = Bw::new();
        w.put(66, 8);
        w.put(0, 8);
        w.put(31, 8);
        let ue = |w: &mut Bw, v: u32| {
            let x = v + 1;
            let n = 32 - x.leading_zeros();
            w.put(0, n - 1);
            w.put(x, n);
        };
        ue(&mut w, 0);
        ue(&mut w, 0);
        ue(&mut w, 2);
        ue(&mut w, 1);
        w.put(0, 1);
        ue(&mut w, 79);
        ue(&mut w, 44);
        w.put(1, 1);
        w.put(1, 1);
        w.put(0, 1);
        w.put(0, 1); // no vui
        w.put(1, 1);
        while w.bits % 8 != 0 {
            w.put(0, 1);
        }
        let mut nal = vec![0x67];
        nal.extend_from_slice(&w.d);
        let out = h264_sps(&escape(&nal)).expect("rewrite");
        let rb = unescape(&out);
        // re-parse: find VUI flag set and colour bits
        let mut r = Br { d: &rb[1..], pos: 0 };
        r.skip(24).unwrap();
        for _ in 0..4 {
            r.ue().unwrap();
        }
        r.skip(1).unwrap();
        r.ue().unwrap();
        r.ue().unwrap();
        r.skip(3).unwrap();
        assert_eq!(r.u(1), Some(1)); // vui
        assert_eq!(r.u(2), Some(0)); // aspect, overscan
        assert_eq!(r.u(1), Some(1)); // video signal
        assert_eq!(r.u(3), Some(5));
        assert_eq!(r.u(1), Some(0));
        assert_eq!(r.u(1), Some(1));
        assert_eq!(r.u(24), Some(0x010101));
    }
}
