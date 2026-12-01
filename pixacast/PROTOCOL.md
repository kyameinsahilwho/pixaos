# PixaCast wire protocol, v1.0 ("PXC1")

Status: **v1.0, frozen for the MVP.** This file is normative for every PixaCast sender (Rust ffmpeg-wrapper MVP, later native MF/libvpl sender) and every receiver (PixaOS Java tile, PC reference receiver `refrecv/`). It supersedes the framing table in `pixaos/pixacast_design.md` section 2 (type codes changed, preamble added).

The key words MUST, SHOULD and MAY are used as in RFC 2119. All integers are **big-endian** (Java `DataInputStream` reads them natively). All times are **microseconds** (`_us`) unless a field name says `_ms`. JSON is UTF-8, has no BOM, and is parsed with `org.json` on Android. Receivers MUST ignore unknown JSON keys.

Reference implementation: `refrecv/src/proto.rs` (framing), `refrecv/src/validate.rs` (the rules in section 7), `refrecv/src/main.rs` (receiver) and `refrecv/src/bin/testsend.rs` (test sender).

---

## 1. Transport and ports

| Port | Proto | Who listens | Purpose |
|---|---|---|---|
| **47800** | TCP | **receiver (projector)** | PixaCast session (this document) |
| 47801 | UDP | receiver | discovery: query responder + optional beacon (section 10) |
| 47799 | TCP | receiver | *not part of v1*: raw Annex-B developer mode (receiver v0) |

- The **receiver listens and the sender connects**. Outbound connections from the laptop need no Windows Firewall rule.
- One TCP connection carries everything: media from sender to receiver, and control from receiver to sender.
- Both ends MUST set `TCP_NODELAY`.
- The sender SHOULD keep `SO_SNDBUF` small (128-256 KB) so that backlog builds up in its own queue, where it can be measured. The receiver SHOULD NOT set `SO_RCVBUF`, because on Linux that disables autotuning.
- **One session at a time.** While busy, a receiver answers a second connection with its preamble, `HELLO_ACK {"accept":false,"reason":"busy"}` and `BYE`, then closes it.

## 2. Session lifecycle

```
sender                                   receiver (listening on :47800)
  | -- TCP connect ----------------------> |
  | -- PREAMBLE "PXC1" 1.0 --------------> |   each side sends its preamble first and
  | <------------- PREAMBLE "PXC1" 1.0 --- |   does not wait for the peer's
  | -- HELLO {sender caps} --------------> |
  | <-------- HELLO_ACK {receiver caps} -- |   accept=false -> BYE + close
  | -- CONFIG {video, audio} ------------> |   picked from the intersection of caps
  | -- VIDEO (KEY) / AUDIO / ... --------> |   first VIDEO MUST be KEY
  | -- PING (1/s) -----------------------> | <- keepalive + RTT
  | <-------------------------- PONG ----- |
  | <----------------- STATS (1/s) ------- |   receiver keepalive
  | <---------------- PING (1/s) --------- |
  | <------- REQ_IDR / REQ_BITRATE ------- |   any time
  | -- CONFIG (seq+1) -------------------> |   on any change
  | -- BYE {"reason"} + FIN -------------> |   either side may end the session
```

- **Handshake timeout.** The receiver closes the connection if no valid HELLO arrives within 5 s. The sender gives up if no HELLO_ACK arrives within 5 s.
- **Ordering.** CONFIG MUST follow HELLO_ACK(accept=true) and MUST precede the first VIDEO or AUDIO.

## 3. Preamble (8 bytes, each direction, once)

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `'P' 'X' 'C' '1'` (0x50 0x58 0x43 0x31) |
| 4 | 2 | u16 version_major = **1** |
| 6 | 2 | u16 version_minor = **0** |

- **Wrong magic:** close silently. This rejects port scanners and stray HTTP.
- **Different major version:** send `BYE {"reason":"version"}` and close.
- **Minor version:** informational. Newer minors only add optional JSON keys, optional message types or optional flags (section 13).

## 4. Frame header (16 bytes) + payload

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | u8 `type` (section 5) |
| 1 | 1 | u8 `flags`: bit0 **KEY**, bit1 **DISCONT**, bits 2-7 MUST be 0 when sent and ignored when received |
| 2 | 2 | u16 reserved, MUST be 0 when sent, ignored when received |
| 4 | 4 | u32 `payload_len` (bytes after the header) |
| 8 | 8 | i64 `pts_us`. Media: presentation time on the **sender clock** (section 9). Control: the sending side's own monotonic clock (informational) |

**Payload limits.** A larger `payload_len` is a fatal framing error. The receiver checks it as soon as the header is read, before it allocates anything.

| Type | Max payload |
|---|---|
| VIDEO, PAD | 4 MiB (4 194 304) |
| AUDIO | 7 680 B (40 ms of PCM) |
| everything else (JSON/control) | 64 KiB |

**Flags:**
- **KEY** applies to VIDEO only. The AU is an IDR with in-band parameter sets (section 7.1).
- **DISCONT** applies to VIDEO and AUDIO. The pts timeline of *this stream* jumped, for example because the sender restarted its clock. The receiver flushes that stream's queue and re-estimates `base` (section 9). Normal operation, including ffmpeg restarts, MUST NOT need it, because pts lives on one session-long sender clock.

## 5. Message types

| Code | Name | Dir | Payload |
|---|---|---|---|
| 0x01 | HELLO | S to R | JSON, section 6.1 |
| 0x02 | HELLO_ACK | R to S | JSON, section 6.2 |
| 0x03 | CONFIG | S to R | JSON, section 6.3 |
| 0x10 | VIDEO | S to R | one Annex-B access unit, section 7.1 |
| 0x20 | AUDIO | S to R | PCM s16le 48 kHz stereo, section 7.2 |
| 0x30 | PING | both | 8 bytes, opaque (normally the sender's own mono `us`) |
| 0x31 | PONG | both | the PING payload echoed unchanged |
| 0x32 | STATS | R to S | JSON, section 8.2 |
| 0x33 | REQ_IDR | R to S | empty |
| 0x34 | REQ_BITRATE | R to S | u32 kbps (0 = remove the cap) |
| 0x35 | MEDIA_CONTROL | R to S | one byte: 1 = play/pause, 2 = back 10 s, 3 = forward 10 s, 4 = back 120 s, 5 = forward 120 s |
| 0x3F | BYE | both | JSON `{"reason":"..."}` |
| 0x7F | PAD | S to R | filler for the link test; content ignored, bytes counted |

A receiver MUST skip (read and discard) any message type it does not know. A message that arrives in the wrong direction is ignored.

## 6. Handshake messages

### 6.1 HELLO (sender capabilities)

```json
{"name":"MY-LAPTOP","id":"0f1e2d3c4b5a69788796a5b4c3d2e1f0",
 "video":["h264","hevc"],"audio":["pcm_s16le"],
 "max":{"w":1280,"h":720,"fps":60}}
```

| Key | Type | Meaning |
|---|---|---|
| `name` | string | Shown in "Allow LAPTOP-xxx?" |
| `id` | string | Random 128-bit hex sender id, persisted by the sender. The receiver uses it for pairing |
| `video` | string[] | Codecs the sender can encode: `"h264"`, `"hevc"` |
| `audio` | string[] | Audio formats the sender can produce; v1 has only `"pcm_s16le"` |
| `max` | object | Optional. The largest `w`/`h`/`fps` the sender can produce |
| `media_control` | boolean | Optional. Only send MEDIA_CONTROL after CONFIG if the sender advertises `true`. Use zero flags. Ignore malformed or unsupported commands. |
| `media_control_long_seek` | boolean | Optional. Only send MEDIA_CONTROL codes 4 and 5 if the sender advertises `true`. |

### 6.2 HELLO_ACK (receiver capabilities and verdict)

```json
{"accept":true,"reason":"","name":"PixaPlay","id":"1edb...b793",
 "video":[{"codec":"h264","max_w":1920,"max_h":1080,"max_fps":60},
          {"codec":"hevc","max_w":1920,"max_h":1080,"max_fps":60}],
 "audio":["pcm_s16le"],"jitter_ms":150,"max_kbps":0,"stats_ms":1000}
```

| Key | Meaning |
|---|---|
| `accept` / `reason` | `false` together with `"busy"`, `"denied"` (the user refused pairing) or `"no common video codec"` is followed by BYE and close |
| `video` | Decoders with their limits. HiSilicon: avc and hevc, up to 1920x1080@60 |
| `audio` | Accepted audio formats |
| `jitter_ms` | The receiver's current jitter target J (section 9). The sender uses it for ABR decisions |
| `max_kbps` | Total video cap the receiver wants (0 = no opinion). Equivalent to an initial REQ_BITRATE |
| `stats_ms` | STATS period (at most 1000) |

### 6.3 CONFIG (what the sender will send)

```json
{"seq":1,
 "video":{"codec":"h264","w":1280,"h":720,"fps":30,"kbps":5000},
 "audio":{"fmt":"pcm_s16le","rate":48000,"ch":2}}
```

- `video` or `audio` MAY be `null`, meaning that stream is absent. With no audio, the receiver uses the video clock (section 9).
- `seq` MUST increase with every CONFIG.
- A CONFIG MUST be sent before the first media frame and again whenever any value changes (codec, size, fps, kbps, audio on/off).
- **Video codec, `w` or `h` changes:** the next VIDEO MUST be KEY. The receiver drops non-KEY video until then and re-creates or re-configures its decoder. `KEY_MAX_WIDTH`/`HEIGHT` adaptive playback allows size changes without re-creating it.
- **`fps` or `kbps` changes:** informational only, no KEY needed.
- If the receiver cannot honour a CONFIG (codec not offered, size or fps above `max_*`, or an audio format it does not support), it sends `BYE {"reason":"unsupported config: ..."}` and closes.
- **Audio, v1:** `fmt` MUST be `"pcm_s16le"`, `rate` 48000 and `ch` 2.

## 7. Media messages

### 7.1 VIDEO (0x10)

- **One message is exactly one access unit** (one coded picture) in **Annex-B** byte-stream format. It begins with a start code (`00 00 00 01` recommended; `00 00 01` allowed).
- An AUD NAL at the start is allowed (recommended for ffmpeg-based senders). SEI is allowed.
- **No B-frames.** Decode order equals presentation order, so `pts` serves as both pts and dts. The SPS SHOULD signal `max_num_reorder_frames=0` (H.264 VUI bitstream_restriction) or `sps_max_num_reorder_pics=0` (HEVC). QSV does both; verified.
- **KEY flag** MUST be set **if and only if** the AU contains an IDR picture:
  - H.264: NAL type 5.
  - HEVC: NAL type 19 (IDR_W_RADL) or 20 (IDR_N_LP).
  - Non-IDR I pictures (QSV `adaptive_i` scene cuts) and HEVC CRA (21) are **not** KEY.
- **A KEY AU MUST carry its parameter sets in-band, before the first slice:**
  - H.264: SPS + PPS.
  - HEVC: VPS + SPS + PPS.
  - The receiver passes the parameter sets to MediaCodec either inside the AU or split out as `BUFFER_FLAG_CODEC_CONFIG`/csd-0 (H.264: csd-0=SPS, csd-1=PPS; HEVC: csd-0=VPS+SPS+PPS).
- **The first VIDEO of a session MUST be KEY.** The receiver drops all video until the first *valid* KEY (IDR plus parameter sets), and does the same after a decoder error. In the error case it also sends REQ_IDR.
- `pts_us` MUST be strictly increasing (unless DISCONT is set) and MUST be the **capture time** of the picture on the sender clock (section 9).
- Size: 1 B to 4 MiB.

### 7.2 AUDIO (0x20): raw PCM

- Interleaved signed 16-bit little-endian, 48 000 Hz, 2 channels (L,R), 4 bytes per sample frame.
- Chunk size: **10 ms (480 frames = 1920 B) recommended**. Any multiple of 4 bytes up to 7680 B (40 ms) is legal.
- `pts_us` is the capture time of the chunk's **first** sample.
- Audio MUST be **continuous**: the next chunk's pts is the previous pts plus the previous chunk's duration. A receiver tolerance of ±2 ms is allowed for rounding.
- When nothing is playing, the sender MUST send **digital silence** (WASAPI loopback delivers no packets then), so that the receiver's master clock keeps running.
- Gap handling at the receiver: a gap above 2 ms is filled with silence; an overlap is trimmed.

**Why PCM, not AAC-ADTS, for v1** (rationale for the single v1 choice):
1. **The audio clock is the master clock** (section 9). PCM gives a sample-exact clock: frames written equals media time. AAC adds the decoder's priming delay (2048 samples, about 43 ms) and MediaCodec output jitter between pts and the clock.
2. **No encoder on the sender.** ffmpeg has no WASAPI loopback input here, so the Rust sender captures audio itself. AAC would need an MF AAC MFT in Rust, or a second ffmpeg fed through a pipe. Both are extra moving parts for the MVP.
3. **Simpler receiver.** The receiver needs no second MediaCodec (OMX.google.aac is software on 4x A53 that are already loaded by the audio HAL) and is about 60 lines of Java shorter.
4. **Cost.** 1.536 Mbps. That is significant on the 2.4 GHz double hop (about 20% of a 7.5 Mbps peak budget) and small on 5 GHz, which the design review makes a precondition anyway.

Format id `"aac_adts"` is **reserved** for v1.1. A sender MUST NOT use it unless the receiver lists it in `HELLO_ACK.audio`, so v1.0 receivers never see it.

## 8. Control back-channel

### 8.1 PING / PONG, keepalive and RTT
- The sender sends PING every 1 s. The receiver also sends PING every 1 s, together with STATS. The peer answers with PONG immediately, echoing the payload. RTT = now minus the echoed value.
- **Keepalive.** Each side MUST send at least one message per second: media and PING count for the sender, STATS and PING for the receiver.
- **Dead peer.** If nothing has been received for **5 s**, send `BYE {"reason":"timeout"}` and close.

### 8.2 STATS (receiver to sender, every `stats_ms`)

```json
{"t":6001,"rx_kbps":5443,"vrx":185,"dec":185,"ren":185,"drop":0,"late":0,"stalls":0,
 "vq_ms":134,"aq_ms":150,"rtt_ms":5.7,"av_ms":-10.2,"dec_ms":9}
```

| Key | Meaning |
|---|---|
| `t` | ms since the session started (receiver clock) |
| `rx_kbps` | media payload kbps received in the last period |
| `vrx` / `dec` / `ren` | Cumulative counts of video AUs received, decoded (fed to the decoder) and rendered |
| `drop` | Cumulative AUs not shown: dropped before KEY, plus late |
| `late` | Cumulative AUs whose render time had already passed on arrival (decoded, not rendered) |
| `stalls` | Cumulative gaps of more than max(100 ms, 3 frame intervals) between video arrivals |
| `vq_ms` / `aq_ms` | Buffered media ahead of the playout point: last pts received minus the current playout pts. **The sender's main ABR signal:** a value falling towards 0 means the link is not keeping up |
| `rtt_ms` | Last PING RTT |
| `av_ms` | Minimum (arrival - pts) of video minus that of audio over the last period. 0 means the sender's A/V stamps are consistent with arrival. A PCM sender shows about -chunk duration (-10 ms), because a chunk is sent after it is captured |
| `dec_ms` | Average time from queueInputBuffer to output (Android receiver) |
| `pad_kbps` | PAD bytes per second during a link test |

All keys are optional. Senders MUST tolerate missing keys.

### 8.3 REQ_IDR (0x33)
- The receiver sends it after a decoder error, when it has received no valid KEY 1 s after CONFIG, or when the user asks (the HUD).
- The receiver MUST NOT send it more than once per second.
- The sender SHOULD deliver a KEY within 1 s and MAY coalesce requests.
- In the ffmpeg-restart MVP backend, `refrecv` measured 0.33-0.38 s from request to KEY with a test source, and 0.82-0.95 s with `ddagrab` screen capture, which re-initialises DDA on restart.

### 8.4 REQ_BITRATE (0x34)
- The payload is a u32 **video kbps cap**; 0 removes it.
- The sender applies `min(cap, its own configured/ABR rate)` and confirms by sending a new CONFIG (`seq+1`) with the effective `kbps`.
- In the ffmpeg MVP this restarts the encoder, which also yields an IDR.

### 8.5 BYE and clean shutdown
- The side that ends the session sends `BYE {"reason":R}`, then half-closes (`shutdownOutput`, TCP FIN), reads and discards until EOF or for at most 1 s, then closes.
- On receiving BYE: stop sending, close.
- An EOF without BYE is an abnormal end; the receiver returns to idle.
- `R` values: `"user"`, `"done"`, `"busy"`, `"version"`, `"timeout"`, `"handshake timeout"`, `"duration"`, `"no common video codec"`, `"unsupported config: ..."`, `"error: ..."`.

### 8.6 Errors

| Error | Action |
|---|---|
| Bad magic, payload over its cap | Fatal. `BYE "error: ..."` (if the preamble was valid), then close |
| Bad JSON in HELLO or CONFIG | Fatal. BYE, then close |
| Invalid media (rules in section 7) | Not fatal. The receiver drops the AU or chunk, counts it and, for video, waits for the next KEY and sends REQ_IDR |

## 9. Clock and A/V sync rule (receiver, normative)

**Sender clock.** One monotonic clock per session (QPC on Windows), in us, with an arbitrary epoch. Video and audio pts MUST both be **capture instants on this clock**:
- Audio: the QPC position of the first sample (IAudioCaptureClient).
- Video: WGC `SystemRelativeTime` (native sender). For the ffmpeg MVP, see below.
- The sender MUST compensate known pipeline delays itself, so that A/V skew at the source is under 20 ms.

**Measured in this repository:** ffmpeg 8.1.1 `gfxcapture` and `ddagrab` with QSV deliver encoded AUs to the pipe in **bursts**: 60-250 ms gaps followed by AUs about 4 ms apart, even with `-fps_mode cfr`. CFR duplicates are emitted only when the next real frame arrives.
- Pipe-arrival time is therefore **not** a valid pts.
- Use the CFR slot time `anchor + n * (1/fps)`, clamped to be no later than arrival (as `testsend --pts index` does), or real capture timestamps (NUT output, or WGC in the native sender).

**Receiver timing (J = jitter target, default 150 ms, allowed 120-200 ms; the HUD may step it).**
1. **Base offset.** `base = min(arrival_local_us - pts_us)` over a sliding 10 s window, using AUDIO packets, or VIDEO when there is no audio. This absorbs the clock offset and the best-case transit. Reset it on DISCONT.
2. **Playout point.** `P(now) = now_local_us - base - J`. Media with pts T is due at local time `T + base + J`.
3. **Audio is the master clock.**
   - Start the AudioTrack (PERFORMANCE_MODE_LOW_LATENCY, small buffer) when the first chunk is due.
   - From then on, write chunks back to back.
   - The audio clock is `A = pts_of_first_written_sample + framesPresented * 1e6 / 48000`, taken from `AudioTrack.getTimestamp()` (framePosition, nanoTime).
   - Add a manual `av_offset_ms` setting (default 0), because TV audio HALs often leave the DSP delay out of `getTimestamp`.
4. **Video is scheduled against A.** For a decoded frame with pts V:
   - render with `releaseOutputBuffer(idx, nanoTime + (V - A_now) * 1000)`;
   - if `V < A_now - frame_period`, the frame is late: `releaseOutputBuffer(idx, false)`. It is still decoded and simply not shown, because every P-frame must be decoded.
   - Fallback if the hisi overlay ignores renderNs: hold the indices and release from a Choreographer callback at the due time.
5. **Queue and drift control.** `aq = last_audio_end_pts - A_now`.
   - If `aq > J + 40 ms`, drop 10 ms of audio, with a 2 ms crossfade if possible.
   - If `aq < J - 40 ms`, repeat or insert 10 ms.
   - At most one correction per 500 ms. Crystal drift (under 100 ppm, about 6 ms/min) plus stalls cause about one correction every few minutes.
6. **After a TCP stall** (burst arrival): drop audio whose pts is below `A_now`, and decode-but-don't-render late video. **Latency never accumulates.**
7. **No audio** (`CONFIG.audio = null`): the clock is `P(now)` from step 2.

## 10. Discovery (optional; manual IP entry is always possible)

**UDP 47801 datagram:** `"PXC1"` (4 B) + u8 kind + UTF-8 JSON.

| Kind | Name | Sent by | JSON |
|---|---|---|---|
| 0x01 | QUERY | sender, to the subnet-directed broadcast on **each** interface (for example 192.168.137.255:47801), or unicast to a remembered IP | `{"name":"MY-LAPTOP"}` (may be `{}`) |
| 0x02 | ANNOUNCE | receiver: unicast reply to the QUERY's source address and port; and, while idle and listening, a **beacon** to 255.255.255.255:47801 every 2 s | see below |

```json
{"ver":1,"name":"PixaPlay","id":"a1b2...c3d4","ip":"192.168.137.50","port":47800,
 "video":[{"codec":"h264","max_w":1920,"max_h":1080,"max_fps":60},{"codec":"hevc","max_w":1920,"max_h":1080,"max_fps":60}],
 "audio":["pcm_s16le"],"busy":false}
```

- **Windows senders SHOULD rely on QUERY/ANNOUNCE.** The reply belongs to the sender's outbound UDP flow, which Windows Firewall allows by default ("unicast response to broadcast"). Listening for beacons needs an inbound rule, so beacons are mainly for other receivers and tools.
- Sending to 255.255.255.255 leaves Windows through only one interface; Hyper-V or WSL vEthernet adapters may take it. Hence the subnet-directed broadcast per interface.
- The sender SHOULD prefer the datagram's source address over `ip`.
- **mDNS (optional):** Android `NsdManager` service type `_pixacast._tcp`, port 47800, TXT `ver=1`, `codecs=h264,hevc`, `max=1920x1080@60`, `audio=pcm_s16le`. Hold a MulticastLock while the cast screen is open.

## 11. Recommended encoder profile (v1)

| | Default ("Cast") | 60 fps option | HEVC option |
|---|---|---|---|
| Size | 1280x720 (panel native), scaled on the GPU | same | same |
| Codec | H.264 High, `-bf 0` | same | HEVC Main (`hevc_qsv -profile:v main`), `-bf 0` |
| Frame rate | **CFR 30** (`-fps_mode cfr -r 30`) | CFR 60 | 30 or 60 |
| Rate control | VBR, **large VBV of about 1 s** (1-2 s allowed): 2.4 GHz `-b:v 5M -maxrate 7500k -bufsize 5M`; 5 GHz `-b:v 12M -maxrate 18M -bufsize 12M` | same budget (bits per frame halve) | about 30% less: 2.4 GHz `3500k / 5500k / 3500k` |
| Cuts | `-extbrc 1 -adaptive_i 1`. **Never** with `look_ahead`/`look_ahead_depth` ("Invalid data") | same | same flags (accepted; cut behaviour not yet measured) |
| GOP | IDR every **4-8 s** (`-g` = fps x 5; `-g` counts frames) plus an IDR on request (REQ_IDR) and at connect | `-g 300` | same |
| Latency knobs | `-async_depth 1`, look-ahead off, `-flush_packets 1` | | |
| Colour | Screen: `vpp_qsv=...:out_range=limited`. Tags via bitstream filter: `h264_metadata=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0`. Do **not** use `-colorspace`/`-color_*` (QSV ignores them). Result: BT.709, limited (tv) range | | `hevc_metadata=` with the same options |
| Don't | `-scenario displayremoting` (no effect), intra refresh (costs QP 41-47), `low_delay_brc` (brings back Miracast's starved cuts) | | |

**Jitter rule.** J must cover the largest I-frame burst: `J >= max_I_frame_bits / goodput + 50 ms`.
- Measured I-frame sizes at 720p: 0.5-1.7 Mbit. At 15 Mbps goodput that is at most about 115 ms, so J = 150 ms works.
- If STATS show `late` rising after cuts, raise J (up to 200 ms) or lower bufsize.
- `-max_frame_size_i` is an untested option to cap bursts.

**Verified commands** (local QSV, Iris Xe, ffmpeg 8.1.1; outputs decode cleanly and report High/Main, tv range, bt709, reorder 0):

```
# screen (WGC) -> 720p30 H.264, 2.4 GHz budget, Annex-B on stdout for the Rust wrapper
ffmpeg -hide_banner -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d ^
  -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=30 ^
  -vf "hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:out_range=limited" ^
  -fps_mode cfr -r 30 -c:v h264_qsv -preset medium -profile:v high ^
  -b:v 5M -maxrate 7500k -bufsize 5M -g 150 -bf 0 -extbrc 1 -adaptive_i 1 -async_depth 1 ^
  -bsf:v "h264_metadata=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0" ^
  -flush_packets 1 -f h264 pipe:1

# 60 fps option: max_framerate=60, -r 60, -g 300 (same bitrates)
# HEVC option:   -c:v hevc_qsv -profile:v main -b:v 3500k -maxrate 5500k -bufsize 3500k
#                -bsf:v "hevc_metadata=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0" -f hevc
# DDA instead of WGC: -f lavfi -i ddagrab=output_idx=0:framerate=30 (same -vf)
```

**Splitting AUs.** The wrapper splits ffmpeg's Annex-B output on AUD NAL units (`annexb::AudSplitter`); KEY means the AU contains an IDR slice. Splitting on AUD holds the last AU back until the next AUD arrives, which costs one frame at CFR.

## 12. Receiver implementation sketch (Java, about 300 lines in total)

```java
DataInputStream in = new DataInputStream(new BufferedInputStream(sock.getInputStream(), 65536));
DataOutputStream out = new DataOutputStream(new BufferedOutputStream(sock.getOutputStream()));
out.write(new byte[]{'P','X','C','1',0,1,0,0}); out.flush();          // preamble
byte[] m = new byte[8]; in.readFully(m);                              // peer preamble
if (m[0]!='P'||m[1]!='X'||m[2]!='C'||m[3]!='1') { sock.close(); return; }
if (((m[4]&0xff)<<8 | (m[5]&0xff)) != 1) { sendBye(out,"version"); sock.close(); return; }
while (running) {
  int type = in.readUnsignedByte(), flags = in.readUnsignedByte();
  in.readUnsignedShort();                                             // reserved
  int len = in.readInt(); long pts = in.readLong();
  if (len < 0 || len > maxFor(type)) { sendBye(out,"error: size"); break; }
  switch (type) {
    case 0x10: { if (!haveKey && (flags & 1) == 0) { skipFully(in, len); break; } // wait for first KEY
                 haveKey = true;
                 int idx = waitInputBuffer();                         // read straight into the codec buffer
                 ByteBuffer b = codec.getInputBuffer(idx); readInto(in, b, len);
                 codec.queueInputBuffer(idx, 0, len, pts, 0); break; }
    case 0x20: audio.enqueue(pts, readPooled(in, len)); break;        // AudioPipe: J-buffer + master clock
    case 0x01: { JSONObject h = new JSONObject(readUtf8(in, len)); sendJson(out, 0x02, helloAck(h)); break; }
    case 0x03: applyConfig(new JSONObject(readUtf8(in, len))); break;
    case 0x30: { byte[] p = new byte[len]; in.readFully(p); send(out, 0x31, 0, p); break; }
    case 0x3F: running = false; break;
    default:   skipFully(in, len);                                    // forward compatible (loop: skipBytes may skip less)
  }
}
```

**Practical notes:**
- One reader thread. Writes (STATS, PING, PONG, REQ_*) go through one synchronized `send()`.
- Pool the audio buffers; there are no per-frame allocations on the 32-bit heap.
- Release the decoder in `onPause`.

## 13. Versioning and extensibility
- **Major** (preamble) changes only for incompatible framing.
- **Minor** releases may add JSON keys, message types (receivers skip unknown types), flag bits (ignored when unknown) and capability strings (such as `"aac_adts"`). These are used only when the peer advertised them.
- Type codes 0x40-0x6F are reserved for future control messages; 0x70-0x7E for diagnostics.

## 14. Reference receiver and test sender (`refrecv/`)

Build (stable `x86_64-pc-windows-gnu`, std only, no crates.io access needed):

```
cd "pixacast/refrecv"
cargo test --release        # 21 unit tests: framing parser, Annex-B, validator, JSON, WAV, timing
cargo build --release       # target/release/pixacast-refrecv.exe, pixacast-testsend.exe
```

Run (localhost):

```
target/release/pixacast-refrecv.exe --out OUTDIR [--play] [--request-idr-every 5] [--request-bitrate 4000] [--once] [--duration 30] [--discovery]
target/release/pixacast-testsend.exe [--codec h264|hevc] [--fps 30|60] [--kbps 5000] [--seconds 20] [--source testsrc|screen|dda] [--encoder qsv|sw] [--fault nops|ptsback|noflag|audiogap]
target/release/pixacast-testsend.exe --discover 127.0.0.1:47801
```

- `refrecv` binds **127.0.0.1:47800** by default. Use `--bind 0.0.0.0:47800` for a LAN test; Windows Firewall will then ask once.
- It writes `out.h264` or `out.hevc` and `out.wav` and prints one line per second, for example:

  `[  5s] v  30fps   3.93Mbps key 1 I 0 max 38.6KB | a 1000ms 1536kbps | vq +137ms aq +148ms late 0 stall 0 | avdrift -10.4ms | rtt 5.9ms | err 0 warn 0`

  The fields are: fps, video Mbps, IDRs and non-IDR I-frames in that second, largest AU, audio ms and kbps received, queue depth against J, cumulative late frames and stalls, A/V transit drift, RTT, and validation errors and warnings.
- With `--once` the exit code is 0 for PASS and 2 when any rule in section 7 was violated.
