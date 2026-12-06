//! Annex-B helpers: NAL splitting, access-unit inspection, AU splitter for byte streams.

use crate::proto::Codec;

/// True if `b` begins with a 3- or 4-byte start code.
pub fn starts_with_start_code(b: &[u8]) -> bool {
    b.starts_with(&[0, 0, 1]) || b.starts_with(&[0, 0, 0, 1])
}

/// Split an Annex-B buffer into NAL units (start codes and trailing zero bytes removed).
/// Bytes before the first start code are ignored.
pub fn nal_units(b: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new(); // (start-code pos, nal start)
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &(_, s)) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1].0 } else { b.len() };
        while e > s && b[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&b[s..e]);
        }
    }
    out
}

pub fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match codec {
        Codec::H264 => nal[0] & 0x1f,
        Codec::Hevc => (nal[0] >> 1) & 0x3f,
    }
}

pub mod h264 {
    pub const SLICE: u8 = 1;
    pub const IDR: u8 = 5;
    pub const SEI: u8 = 6;
    pub const SPS: u8 = 7;
    pub const PPS: u8 = 8;
    pub const AUD: u8 = 9;
}
pub mod hevc {
    pub const IDR_W_RADL: u8 = 19;
    pub const IDR_N_LP: u8 = 20;
    pub const CRA: u8 = 21;
    pub const VPS: u8 = 32;
    pub const SPS: u8 = 33;
    pub const PPS: u8 = 34;
    pub const AUD: u8 = 35;
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AuInfo {
    pub nal_count: usize,
    pub vcl_count: usize,
    pub has_aud: bool,
    pub aud_first: bool,
    pub has_idr: bool,
    /// HEVC CRA, or H.264 non-IDR slice with slice_type I (e.g. QSV adaptive_i scene cut).
    pub non_idr_intra: bool,
    pub has_vps: bool,
    pub has_sps: bool,
    pub has_pps: bool,
    /// All parameter sets present in this AU appear before the first VCL NAL.
    pub params_before_vcl: bool,
}

pub fn is_vcl(codec: Codec, t: u8) -> bool {
    match codec {
        Codec::H264 => (1..=5).contains(&t),
        Codec::Hevc => t <= 31,
    }
}

/// Inspect one access unit.
pub fn analyze(codec: Codec, au: &[u8]) -> AuInfo {
    let mut info = AuInfo { params_before_vcl: true, ..Default::default() };
    let nals = nal_units(au);
    info.nal_count = nals.len();
    for (idx, nal) in nals.iter().enumerate() {
        if nal.is_empty() || (codec == Codec::Hevc && nal.len() < 2) {
            continue;
        }
        let t = nal_type(codec, nal);
        let is_param;
        match codec {
            Codec::H264 => {
                is_param = t == h264::SPS || t == h264::PPS;
                match t {
                    h264::IDR => info.has_idr = true,
                    h264::SLICE => {
                        if h264_slice_is_intra(nal) {
                            info.non_idr_intra = true;
                        }
                    }
                    h264::SPS => info.has_sps = true,
                    h264::PPS => info.has_pps = true,
                    h264::AUD => {
                        info.has_aud = true;
                        if idx == 0 {
                            info.aud_first = true;
                        }
                    }
                    _ => {}
                }
            }
            Codec::Hevc => {
                is_param = (hevc::VPS..=hevc::PPS).contains(&t);
                match t {
                    hevc::IDR_W_RADL | hevc::IDR_N_LP => info.has_idr = true,
                    hevc::CRA => info.non_idr_intra = true,
                    hevc::VPS => info.has_vps = true,
                    hevc::SPS => info.has_sps = true,
                    hevc::PPS => info.has_pps = true,
                    hevc::AUD => {
                        info.has_aud = true;
                        if idx == 0 {
                            info.aud_first = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if is_vcl(codec, t) {
            info.vcl_count += 1;
        } else if is_param && info.vcl_count > 0 {
            info.params_before_vcl = false;
        }
    }
    if info.has_idr {
        info.non_idr_intra = false;
    }
    info
}

/// Exp-Golomb reader over RBSP (emulation prevention bytes removed on the fly).
struct BitReader<'a> {
    b: &'a [u8],
    byte: usize,
    bit: u8,
    zeros: u8,
}

impl<'a> BitReader<'a> {
    fn new(b: &'a [u8]) -> Self {
        BitReader { b, byte: 0, bit: 0, zeros: 0 }
    }
    fn read_bit(&mut self) -> Option<u32> {
        if self.bit == 0 {
            // entering a new byte: skip emulation-prevention 0x03 after 00 00
            if self.byte >= self.b.len() {
                return None;
            }
            if self.zeros >= 2 && self.b[self.byte] == 3 {
                self.byte += 1;
                self.zeros = 0;
                if self.byte >= self.b.len() {
                    return None;
                }
            }
            if self.b[self.byte] == 0 {
                self.zeros += 1;
            } else {
                self.zeros = 0;
            }
        }
        let v = (self.b[self.byte] >> (7 - self.bit)) & 1;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.byte += 1;
        }
        Some(v as u32)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut lz = 0;
        while self.read_bit()? == 0 {
            lz += 1;
            if lz > 31 {
                return None;
            }
        }
        let mut v: u32 = 0;
        for _ in 0..lz {
            v = (v << 1) | self.read_bit()?;
        }
        Some((1u32 << lz) - 1 + v)
    }
}

/// H.264 slice NAL (with 1-byte header): is slice_type I or SI?
pub fn h264_slice_is_intra(nal: &[u8]) -> bool {
    let mut r = BitReader::new(&nal[1..]);
    let _first_mb = r.ue();
    match r.ue() {
        Some(st) => st % 5 == 2 || st % 5 == 4,
        None => false,
    }
}

/// Splits a continuous Annex-B byte stream (e.g. ffmpeg `-f h264 pipe:1` with
/// `h264_metadata=aud=insert`) into access units at AUD NAL units.
pub struct AudSplitter {
    codec: Codec,
    buf: Vec<u8>,
    scan: usize,
    au_start: Option<usize>,
}

impl AudSplitter {
    pub fn new(codec: Codec) -> Self {
        AudSplitter { codec, buf: Vec::new(), scan: 0, au_start: None }
    }

    /// Feed bytes; returns completed access units (each begins with its AUD start code).
    pub fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        // need start code (3) + NAL header (2 for hevc)
        while self.scan + 5 <= self.buf.len() {
            let i = self.scan;
            if self.buf[i] == 0 && self.buf[i + 1] == 0 && self.buf[i + 2] == 1 {
                let t = nal_type(self.codec, &self.buf[i + 3..]);
                let is_aud = match self.codec {
                    Codec::H264 => t == h264::AUD,
                    Codec::Hevc => t == hevc::AUD,
                };
                if is_aud {
                    // include a preceding zero byte (4-byte start code)
                    let sc = if i > 0 && self.buf[i - 1] == 0 { i - 1 } else { i };
                    if let Some(s) = self.au_start {
                        if sc > s {
                            out.push(self.buf[s..sc].to_vec());
                        }
                    }
                    self.au_start = Some(sc);
                }
                self.scan += 3;
            } else {
                self.scan += 1;
            }
        }
        // compact
        if let Some(s) = self.au_start {
            if s > 0 {
                self.buf.drain(..s);
                self.scan -= s;
                self.au_start = Some(0);
            }
        } else if self.scan > 4 {
            let d = self.scan - 4;
            self.buf.drain(..d);
            self.scan -= d;
        }
        out
    }

    /// Remaining (last, possibly complete) AU at end of stream.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        let s = self.au_start.take()?;
        let v = self.buf[s..].to_vec();
        self.buf.clear();
        self.scan = 0;
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // H.264 NAL headers: SPS 0x67, PPS 0x68, IDR 0x65, non-IDR 0x41, AUD 0x09, SEI 0x06
    pub fn h264_key() -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1, 0x09, 0xf0];
        v.extend([0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac]);
        v.extend([0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80]);
        v.extend([0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33]);
        v
    }

    #[test]
    fn split_nals_3_and_4_byte() {
        let au = h264_key();
        let n = nal_units(&au);
        assert_eq!(n.len(), 4);
        assert_eq!(n[0], &[0x09, 0xf0]);
        assert_eq!(n[1][0], 0x67);
        assert_eq!(n[3], &[0x65, 0x88, 0x84, 0x00, 0x33]);
        assert!(starts_with_start_code(&au));
        assert!(!starts_with_start_code(&[0, 1, 0x65]));
    }

    #[test]
    fn analyze_h264_key_and_missing_pps() {
        let i = analyze(Codec::H264, &h264_key());
        assert!(i.has_idr && i.has_sps && i.has_pps && i.aud_first && i.params_before_vcl);
        let mut bad = vec![0, 0, 0, 1, 0x67, 0x64];
        bad.extend([0, 0, 0, 1, 0x65, 0x88]);
        let i = analyze(Codec::H264, &bad);
        assert!(i.has_idr && i.has_sps && !i.has_pps);
        // SPS after the slice
        let mut late = vec![0, 0, 0, 1, 0x65, 0x88];
        late.extend([0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee]);
        assert!(!analyze(Codec::H264, &late).params_before_vcl);
    }

    #[test]
    fn h264_non_idr_intra_detected() {
        // non-IDR slice: first_mb=0 -> '1', slice_type=7 (I) -> ue(7)='0001000' => bits 1 0001000 -> 0x88
        let au = [0, 0, 0, 1, 0x41, 0x88, 0x10];
        assert!(analyze(Codec::H264, &au).non_idr_intra);
        // slice_type=5 (P): ue(5)='00110' => bits 1 00110 xx -> 0x98
        let au = [0, 0, 0, 1, 0x41, 0x98, 0x10];
        assert!(!analyze(Codec::H264, &au).non_idr_intra);
    }

    #[test]
    fn analyze_hevc_key() {
        // HEVC NAL header = (type<<1), layer/tid byte 0x01
        let mut au = vec![0, 0, 0, 1, 35 << 1, 1, 0x50];
        for t in [32u8, 33, 34] {
            au.extend([0, 0, 0, 1, t << 1, 1, 0xaa]);
        }
        au.extend([0, 0, 0, 1, 19 << 1, 1, 0xaf]);
        let i = analyze(Codec::Hevc, &au);
        assert!(i.has_idr && i.has_vps && i.has_sps && i.has_pps && i.aud_first && i.params_before_vcl);
        let p = [0, 0, 0, 1, 1 << 1, 1, 0xd0];
        let i = analyze(Codec::Hevc, &p);
        assert!(!i.has_idr && i.vcl_count == 1);
    }

    #[test]
    fn aud_splitter() {
        let p = vec![0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x9a, 0x01];
        let mut stream = h264_key();
        stream.extend(&p);
        stream.extend(&p);
        let mut s = AudSplitter::new(Codec::H264);
        let mut aus = vec![];
        for c in stream.chunks(3) {
            aus.extend(s.push(c));
        }
        aus.extend(s.flush());
        assert_eq!(aus.len(), 3);
        assert_eq!(aus[0], h264_key());
        assert_eq!(aus[1], p);
        assert_eq!(aus[2], p);
    }
}
