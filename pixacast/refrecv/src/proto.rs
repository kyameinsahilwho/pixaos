//! PixaCast v1 wire format (see ../PROTOCOL.md). Big-endian everywhere.
//!
//! Connection = 8-byte preamble each way, then frames:
//!   [u8 type][u8 flags][u16 reserved=0][u32 payload_len][i64 pts_us][payload]

use crate::json::{self, Value};

pub const MAGIC: [u8; 4] = *b"PXC1";
pub const VERSION_MAJOR: u16 = 1;
pub const VERSION_MINOR: u16 = 0;
pub const PREAMBLE_LEN: usize = 8;
pub const HEADER_LEN: usize = 16;
pub const TCP_PORT: u16 = 47800;
pub const DISCOVERY_PORT: u16 = 47801;

/// Hard cap for any payload (VIDEO / PAD).
pub const MAX_PAYLOAD: u32 = 4 * 1024 * 1024;
/// Cap for JSON / control payloads.
pub const MAX_CONTROL_PAYLOAD: u32 = 64 * 1024;
/// Cap for one AUDIO payload: 40 ms of s16le 48 kHz stereo.
pub const MAX_AUDIO_PAYLOAD: u32 = 7680;

pub const KEEPALIVE_INTERVAL_MS: u64 = 1000;
pub const DEAD_PEER_MS: u64 = 5000;
pub const HANDSHAKE_TIMEOUT_MS: u64 = 5000;

pub mod msg {
    pub const HELLO: u8 = 0x01;
    pub const HELLO_ACK: u8 = 0x02;
    pub const CONFIG: u8 = 0x03;
    pub const VIDEO: u8 = 0x10;
    pub const AUDIO: u8 = 0x20;
    pub const PING: u8 = 0x30;
    pub const PONG: u8 = 0x31;
    pub const STATS: u8 = 0x32;
    pub const REQ_IDR: u8 = 0x33;
    pub const REQ_BITRATE: u8 = 0x34;
    pub const MEDIA_CONTROL: u8 = 0x35;
    pub const BYE: u8 = 0x3F;
    pub const PAD: u8 = 0x7F;
}

pub mod flags {
    /// VIDEO: access unit is an IDR with in-band parameter sets.
    pub const KEY: u8 = 0x01;
    /// VIDEO/AUDIO: PTS timeline jumped; receiver flushes this stream and re-bases.
    pub const DISCONT: u8 = 0x02;
}

pub fn type_name(t: u8) -> &'static str {
    match t {
        msg::HELLO => "HELLO",
        msg::HELLO_ACK => "HELLO_ACK",
        msg::CONFIG => "CONFIG",
        msg::VIDEO => "VIDEO",
        msg::AUDIO => "AUDIO",
        msg::PING => "PING",
        msg::PONG => "PONG",
        msg::STATS => "STATS",
        msg::REQ_IDR => "REQ_IDR",
        msg::REQ_BITRATE => "REQ_BITRATE",
        msg::MEDIA_CONTROL => "MEDIA_CONTROL",
        msg::BYE => "BYE",
        msg::PAD => "PAD",
        _ => "UNKNOWN",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaControl {
    Toggle,
    Back,
    Forward,
    BackLong,
    ForwardLong,
}

impl MediaControl {
    pub fn decode(payload: &[u8]) -> Option<Self> {
        match payload {
            [1] => Some(Self::Toggle),
            [2] => Some(Self::Back),
            [3] => Some(Self::Forward),
            [4] => Some(Self::BackLong),
            [5] => Some(Self::ForwardLong),
            _ => None,
        }
    }
}

/// Largest payload a receiver accepts for a message type (unknown types: control cap).
pub fn max_payload_for(t: u8) -> u32 {
    match t {
        msg::VIDEO | msg::PAD => MAX_PAYLOAD,
        msg::AUDIO => MAX_AUDIO_PAYLOAD,
        _ => MAX_CONTROL_PAYLOAD,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub typ: u8,
    pub flags: u8,
    pub reserved: u16,
    pub len: u32,
    pub pts: i64,
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[0] = self.typ;
        b[1] = self.flags;
        b[2..4].copy_from_slice(&self.reserved.to_be_bytes());
        b[4..8].copy_from_slice(&self.len.to_be_bytes());
        b[8..16].copy_from_slice(&self.pts.to_be_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Header {
        Header {
            typ: b[0],
            flags: b[1],
            reserved: u16::from_be_bytes([b[2], b[3]]),
            len: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            pts: i64::from_be_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub typ: u8,
    pub flags: u8,
    pub pts: i64,
    pub payload: Vec<u8>,
}

pub fn encode_preamble() -> [u8; PREAMBLE_LEN] {
    let mut b = [0u8; PREAMBLE_LEN];
    b[0..4].copy_from_slice(&MAGIC);
    b[4..6].copy_from_slice(&VERSION_MAJOR.to_be_bytes());
    b[6..8].copy_from_slice(&VERSION_MINOR.to_be_bytes());
    b
}

pub fn encode_frame(typ: u8, flags: u8, pts: i64, payload: &[u8]) -> Vec<u8> {
    let h = Header { typ, flags, reserved: 0, len: payload.len() as u32, pts };
    let mut v = Vec::with_capacity(HEADER_LEN + payload.len());
    v.extend_from_slice(&h.encode());
    v.extend_from_slice(payload);
    v
}

pub fn encode_json(typ: u8, pts: i64, v: &Value) -> Vec<u8> {
    encode_frame(typ, 0, pts, v.to_string().as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    BadMagic([u8; 4]),
    TooLarge { typ: u8, len: u32, max: u32 },
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::BadMagic(m) => write!(f, "bad preamble magic {:02x?}", m),
            ProtoError::TooLarge { typ, len, max } => {
                write!(f, "{} payload {} B exceeds cap {} B", type_name(*typ), len, max)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Preamble { major: u16, minor: u16 },
    Frame(Frame),
}

/// Incremental (push) parser: feed whatever bytes the socket returned, pull events.
/// Errors are fatal for the connection.
pub struct FrameParser {
    buf: Vec<u8>,
    start: usize,
    expect_preamble: bool,
}

impl FrameParser {
    pub fn new(expect_preamble: bool) -> Self {
        FrameParser { buf: Vec::with_capacity(256 * 1024), start: 0, expect_preamble }
    }

    pub fn push(&mut self, data: &[u8]) {
        if self.start > 0 && (self.start == self.buf.len() || self.start > 1 << 20) {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// Bytes buffered but not yet returned as events.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start
    }

    pub fn next(&mut self) -> Result<Option<Event>, ProtoError> {
        let avail = &self.buf[self.start..];
        if self.expect_preamble {
            if avail.len() < PREAMBLE_LEN {
                return Ok(None);
            }
            let m = [avail[0], avail[1], avail[2], avail[3]];
            if m != MAGIC {
                return Err(ProtoError::BadMagic(m));
            }
            let major = u16::from_be_bytes([avail[4], avail[5]]);
            let minor = u16::from_be_bytes([avail[6], avail[7]]);
            self.start += PREAMBLE_LEN;
            self.expect_preamble = false;
            return Ok(Some(Event::Preamble { major, minor }));
        }
        if avail.len() < HEADER_LEN {
            return Ok(None);
        }
        let h = Header::decode(&avail[..HEADER_LEN]);
        let max = max_payload_for(h.typ);
        if h.len > max {
            return Err(ProtoError::TooLarge { typ: h.typ, len: h.len, max });
        }
        let total = HEADER_LEN + h.len as usize;
        if avail.len() < total {
            return Ok(None);
        }
        let payload = avail[HEADER_LEN..total].to_vec();
        self.start += total;
        Ok(Some(Event::Frame(Frame { typ: h.typ, flags: h.flags, pts: h.pts, payload })))
    }
}

// ---------------------------------------------------------------------------
// Typed control messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    pub fn parse(s: &str) -> Option<Codec> {
        match s {
            "h264" => Some(Codec::H264),
            "hevc" => Some(Codec::Hevc),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        }
    }
    /// Android MediaCodec MIME type.
    pub fn mime(&self) -> &'static str {
        match self {
            Codec::H264 => "video/avc",
            Codec::Hevc => "video/hevc",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoConfig {
    pub codec: Codec,
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub kbps: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioConfig {
    pub fmt: String,
    pub rate: u32,
    pub ch: u32,
}

impl AudioConfig {
    pub fn pcm_default() -> Self {
        AudioConfig { fmt: "pcm_s16le".into(), rate: 48000, ch: 2 }
    }
    pub fn bytes_per_frame(&self) -> u32 {
        2 * self.ch
    }
    /// Duration in microseconds of `bytes` of PCM.
    pub fn dur_us(&self, bytes: usize) -> i64 {
        let frames = bytes as i64 / self.bytes_per_frame().max(1) as i64;
        frames * 1_000_000 / self.rate.max(1) as i64
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamConfig {
    pub seq: u32,
    pub video: Option<VideoConfig>,
    pub audio: Option<AudioConfig>,
}

impl StreamConfig {
    pub fn to_json(&self) -> Value {
        let video = match &self.video {
            None => Value::Null,
            Some(v) => json::obj(vec![
                ("codec", json::s(v.codec.name())),
                ("w", json::ni(v.w as i64)),
                ("h", json::ni(v.h as i64)),
                ("fps", json::ni(v.fps as i64)),
                ("kbps", json::ni(v.kbps as i64)),
            ]),
        };
        let audio = match &self.audio {
            None => Value::Null,
            Some(a) => json::obj(vec![
                ("fmt", json::s(&a.fmt)),
                ("rate", json::ni(a.rate as i64)),
                ("ch", json::ni(a.ch as i64)),
            ]),
        };
        json::obj(vec![("seq", json::ni(self.seq as i64)), ("video", video), ("audio", audio)])
    }

    pub fn from_json(v: &Value) -> Result<StreamConfig, String> {
        let seq = v.i64_or("seq", 0) as u32;
        let video = match v.get("video") {
            None | Some(Value::Null) => None,
            Some(vv) => {
                let cs = vv.str_or("codec", "");
                let codec = Codec::parse(cs).ok_or_else(|| format!("unknown video codec '{}'", cs))?;
                let w = vv.i64_or("w", 0);
                let h = vv.i64_or("h", 0);
                let fps = vv.i64_or("fps", 0);
                if !(16..=8192).contains(&w) || !(16..=8192).contains(&h) || !(1..=240).contains(&fps) {
                    return Err(format!("bad video geometry {}x{}@{}", w, h, fps));
                }
                Some(VideoConfig { codec, w: w as u32, h: h as u32, fps: fps as u32, kbps: vv.i64_or("kbps", 0).max(0) as u32 })
            }
        };
        let audio = match v.get("audio") {
            None | Some(Value::Null) => None,
            Some(av) => {
                let fmt = av.str_or("fmt", "").to_string();
                let rate = av.i64_or("rate", 0);
                let ch = av.i64_or("ch", 0);
                if fmt != "pcm_s16le" || rate != 48000 || ch != 2 {
                    return Err(format!("unsupported audio {} {} Hz {} ch (v1: pcm_s16le 48000 2)", fmt, rate, ch));
                }
                Some(AudioConfig { fmt, rate: rate as u32, ch: ch as u32 })
            }
        };
        Ok(StreamConfig { seq, video, audio })
    }
}

/// Receiver capabilities advertised in HELLO_ACK and the discovery beacon.
#[derive(Debug, Clone)]
pub struct ReceiverCaps {
    pub name: String,
    pub id: String,
    pub codecs: Vec<Codec>,
    pub max_w: u32,
    pub max_h: u32,
    pub max_fps: u32,
    pub audio: Vec<String>,
    pub jitter_ms: u32,
    pub max_kbps: u32,
    pub stats_ms: u32,
}

impl ReceiverCaps {
    pub fn video_json(&self) -> Value {
        Value::Arr(
            self.codecs
                .iter()
                .map(|c| {
                    json::obj(vec![
                        ("codec", json::s(c.name())),
                        ("max_w", json::ni(self.max_w as i64)),
                        ("max_h", json::ni(self.max_h as i64)),
                        ("max_fps", json::ni(self.max_fps as i64)),
                    ])
                })
                .collect(),
        )
    }
    pub fn hello_ack(&self, accept: bool, reason: &str) -> Value {
        json::obj(vec![
            ("accept", Value::Bool(accept)),
            ("reason", json::s(reason)),
            ("name", json::s(&self.name)),
            ("id", json::s(&self.id)),
            ("video", self.video_json()),
            ("audio", Value::Arr(self.audio.iter().map(|a| json::s(a)).collect())),
            ("jitter_ms", json::ni(self.jitter_ms as i64)),
            ("max_kbps", json::ni(self.max_kbps as i64)),
            ("stats_ms", json::ni(self.stats_ms as i64)),
        ])
    }
    pub fn supports(&self, v: &VideoConfig) -> bool {
        self.codecs.contains(&v.codec) && v.w <= self.max_w && v.h <= self.max_h && v.fps <= self.max_fps
    }
}

/// Discovery datagram: "PXC1" + kind + JSON.
pub mod disc {
    pub const QUERY: u8 = 0x01;
    pub const ANNOUNCE: u8 = 0x02;
    pub fn encode(kind: u8, json: &str) -> Vec<u8> {
        let mut v = Vec::with_capacity(5 + json.len());
        v.extend_from_slice(&super::MAGIC);
        v.push(kind);
        v.extend_from_slice(json.as_bytes());
        v
    }
    pub fn decode(d: &[u8]) -> Option<(u8, &[u8])> {
        if d.len() >= 5 && d[0..4] == super::MAGIC {
            Some((d[4], &d[5..]))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_bytes() -> Vec<u8> {
        let mut v = encode_preamble().to_vec();
        v.extend(encode_json(msg::HELLO, 0, &json::obj(vec![("name", json::s("t"))])));
        v.extend(encode_frame(msg::VIDEO, flags::KEY, 1_000_000, &[0, 0, 0, 1, 0x65, 0x88]));
        v.extend(encode_frame(msg::AUDIO, 0, 1_000_500, &[0u8; 1920]));
        v.extend(encode_frame(msg::REQ_IDR, 0, -5, &[]));
        v
    }

    fn collect(p: &mut FrameParser) -> Vec<Event> {
        let mut out = vec![];
        while let Some(e) = p.next().unwrap() {
            out.push(e);
        }
        out
    }

    #[test]
    fn header_roundtrip() {
        let h = Header { typ: 0x10, flags: 3, reserved: 0, len: 0x01020304, pts: -9070605040302 };
        let b = h.encode();
        assert_eq!(b[0], 0x10);
        assert_eq!(&b[4..8], &[1, 2, 3, 4]);
        assert_eq!(Header::decode(&b), h);
    }

    #[test]
    fn parse_whole_stream() {
        let mut p = FrameParser::new(true);
        p.push(&stream_bytes());
        let ev = collect(&mut p);
        assert_eq!(ev.len(), 5);
        assert_eq!(ev[0], Event::Preamble { major: 1, minor: 0 });
        match &ev[2] {
            Event::Frame(f) => {
                assert_eq!(f.typ, msg::VIDEO);
                assert_eq!(f.flags, flags::KEY);
                assert_eq!(f.pts, 1_000_000);
                assert_eq!(f.payload, vec![0, 0, 0, 1, 0x65, 0x88]);
            }
            _ => panic!(),
        }
        match &ev[4] {
            Event::Frame(f) => {
                assert_eq!(f.typ, msg::REQ_IDR);
                assert_eq!(f.pts, -5);
                assert!(f.payload.is_empty());
            }
            _ => panic!(),
        }
        assert_eq!(p.buffered(), 0);
    }

    #[test]
    fn parse_byte_by_byte_and_random_chunks() {
        let bytes = stream_bytes();
        let mut want = FrameParser::new(true);
        want.push(&bytes);
        let want = collect(&mut want);
        // one byte at a time
        let mut p = FrameParser::new(true);
        let mut got = vec![];
        for b in &bytes {
            p.push(std::slice::from_ref(b));
            got.extend(collect(&mut p));
        }
        assert_eq!(got, want);
        // deterministic pseudo-random chunking
        let mut seed = 12345u32;
        let mut p = FrameParser::new(true);
        let mut got = vec![];
        let mut i = 0;
        while i < bytes.len() {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let n = 1 + (seed >> 16) as usize % 700;
            let e = (i + n).min(bytes.len());
            p.push(&bytes[i..e]);
            got.extend(collect(&mut p));
            i = e;
        }
        assert_eq!(got, want);
    }

    #[test]
    fn bad_magic_rejected() {
        let mut p = FrameParser::new(true);
        p.push(b"GET / HTTP/1.1\r\n");
        assert!(matches!(p.next(), Err(ProtoError::BadMagic(_))));
    }

    #[test]
    fn oversize_rejected_before_payload_arrives() {
        let mut p = FrameParser::new(false);
        let h = Header { typ: msg::VIDEO, flags: 0, reserved: 0, len: MAX_PAYLOAD + 1, pts: 0 };
        p.push(&h.encode());
        assert!(matches!(p.next(), Err(ProtoError::TooLarge { .. })));
        let mut p = FrameParser::new(false);
        let h = Header { typ: msg::STATS, flags: 0, reserved: 0, len: MAX_CONTROL_PAYLOAD + 1, pts: 0 };
        p.push(&h.encode());
        assert!(p.next().is_err());
        let mut p = FrameParser::new(false);
        let h = Header { typ: msg::AUDIO, flags: 0, reserved: 0, len: MAX_AUDIO_PAYLOAD + 4, pts: 0 };
        p.push(&h.encode());
        assert!(p.next().is_err());
    }

    #[test]
    fn partial_header_waits() {
        let mut p = FrameParser::new(false);
        let f = encode_frame(msg::PING, 0, 7, &7u64.to_be_bytes());
        p.push(&f[..15]);
        assert_eq!(p.next().unwrap(), None);
        p.push(&f[15..20]);
        assert_eq!(p.next().unwrap(), None);
        p.push(&f[20..]);
        assert!(matches!(p.next().unwrap(), Some(Event::Frame(_))));
    }

    #[test]
    fn config_json_roundtrip_and_validation() {
        let c = StreamConfig {
            seq: 3,
            video: Some(VideoConfig { codec: Codec::Hevc, w: 1280, h: 720, fps: 60, kbps: 5000 }),
            audio: Some(AudioConfig::pcm_default()),
        };
        let j = c.to_json().to_string();
        let back = StreamConfig::from_json(&json::parse(&j).unwrap()).unwrap();
        assert_eq!(back, c);
        let novid = StreamConfig::from_json(&json::parse(r#"{"seq":1,"video":null,"audio":null}"#).unwrap()).unwrap();
        assert!(novid.video.is_none() && novid.audio.is_none());
        assert!(StreamConfig::from_json(&json::parse(r#"{"video":{"codec":"vp9","w":1280,"h":720,"fps":30}}"#).unwrap()).is_err());
        assert!(StreamConfig::from_json(&json::parse(r#"{"audio":{"fmt":"aac","rate":48000,"ch":2}}"#).unwrap()).is_err());
    }

    #[test]
    fn audio_duration() {
        let a = AudioConfig::pcm_default();
        assert_eq!(a.dur_us(1920), 10_000);
        assert_eq!(a.dur_us(3840), 20_000);
    }
}
