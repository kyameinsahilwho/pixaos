# pixacast: native PixaCast v1 sender (Windows)

A Rust CLI that streams the laptop screen and system audio to a PixaCast receiver using the
v1 protocol in `../PROTOCOL.md`. It needs no ffmpeg: capture, scaling and encoding all run on
the Iris Xe GPU.

```
WGC (or DXGI Desktop Duplication fallback) BGRA 1920x1080
  -> ID3D11VideoProcessor: NV12 1280x720, BT.709 limited range, letterboxed   (GPU)
  -> Intel Quick Sync H.264 / H.265 Media Foundation MFT, async, D3D11 zero copy (GPU)
  -> SPS VUI colour fix-up -> PXC1 framing -> TCP :47800
WASAPI loopback (default render device) -> s16le 48 kHz stereo, 10 ms chunks, same QPC clock
```

## Build

The project uses the stable `x86_64-pc-windows-gnu` (MinGW) toolchain. Its dependencies are
`windows 0.61` (already in the local cargo cache) and the shared wire library `../refrecv`
(`pixacast_proto`, std only).

```
cd "pixacast/sender"
cargo test --release      # 4 unit tests: audio timeline (2), VUI rewrite, emulation-prevention round trip
cargo build --release     # target/release/pixacast.exe (about 1.5 MB, imports system DLLs only)
```

`objdump -p target/release/pixacast.exe | grep "DLL Name"` lists only system DLLs: kernel32,
ole32, oleaut32, d3d11, dxgi, mfplat, propsys, user32, ws2_32, userenv, bcryptprimitives,
ntdll and the api-ms-win-* set.

## Projector remote

During a cast, OK toggles play/pause, Left skips back 10 seconds and Right skips
forward 10 seconds. Hold either direction for about a second to jump two minutes
once. Release the button before making another jump.
Back on the projector remote ends the cast.

The sender controls the current Windows media session. Seeking requires the player
to expose a seekable timeline. For VLC 3, keep its window in the foreground and use
its default hotkeys and short- and medium-jump durations.

## Usage

```
pixacast --to <ip>[:port] [--fps 30|60] [--bitrate 8] [--hevc] [--window <title>] [--stats]
         [--peak 150] [--vbv-ms 1000] [--gop-s 4] [--rc pcvbr|vbr] [--quality 66]
         [--capture wgc|dda] [--no-cursor] [--no-audio] [--seconds S] [--dump FILE]
         [--debug-bitrate-step SEC:KBPS]
```

| Option | Default | Meaning |
|---|---|---|
| `--to` | (required) | Receiver address. Port 47800 is used when none is given |
| `--fps` | 30 | Output frame rate, 30 or 60. The output is CFR (see Pacing) |
| `--bitrate` | 8 | Mean video bitrate in Mbps. A receiver `REQ_BITRATE` caps it at runtime |
| `--peak` | 150 | Peak bitrate as a percentage of the mean (PeakConstrainedVBR) |
| `--vbv-ms` | 1000 | Encoder buffer, in ms of the mean bitrate |
| `--gop-s` | 4 | IDR interval in seconds. IDRs also happen at connect and on `REQ_IDR` |
| `--rc` | `pcvbr` | `pcvbr` = PeakConstrainedVBR; `vbr` = UnconstrainedVBR |
| `--quality` | 66 | `CODECAPI_AVEncCommonQualityVsSpeed` (0-100) |
| `--hevc` | off | HEVC Main through the Intel H.265 MFT |
| `--window` | off | Capture one window: exact title first, then a case-insensitive substring match |
| `--capture dda` | `wgc` | Force DXGI Desktop Duplication (normally only used as the fallback) |
| `--stats` | off | Print one status line per second (shown below) |
| `--seconds` | none | Stop after S seconds. Without it, the sender runs until Ctrl+C, the receiver's BYE, or a 5 s timeout |
| `--dump FILE` | off | Write the exact sent elementary stream, plus `FILE.pts.csv` (pts and KEY per AU, first audio pts) and `FILE.pcm` (sent audio) |
| `--debug-bitrate-step S:K` | off | Act as if `REQ_BITRATE K` arrived at second S (for testing) |

Status line (`--stats`):
```
WGC | v 30.9 fps 6.61 Mbps key 1 max 137.1 KB | new 389 rep 0 skip 88 drop 0/0/0 | enc 41.6 ms | age 48.9 ms | a 1006 | cpu 12.5% (0.78% of 16 threads) | rtt 0.2 ms | rx 7977 kbps vq 58 aq 153 late 0 drop 0 stall 0
```
- `new` / `rep` / `skip`: captured pictures, repeats inserted, and pictures superseded by the fps cap.
- `drop`: frames dropped before encode (backlog) / at the encoder queue / after encode.
- `enc`: encoder latency, from input to output.
- `age`: time from capture to send.
- `rx ...`: the receiver's STATS.

The exit code is 0 for a normal end (done, user, or receiver BYE) and 2 for an error.

The sender stores its persistent 128-bit id in `%APPDATA%\PixaCast\sender_id`, as PROTOCOL 6.1
requires. This is the only file it writes outside `--dump`.

## How each requirement is met

| Requirement | Implementation | Status |
|---|---|---|
| Per-monitor DPI awareness | `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` is the first call. WGC then sees the monitor at 1920x1080, not 1536x864 | verified |
| WGC capture of the primary monitor | `IGraphicsCaptureItemInterop::CreateForMonitor(MonitorFromPoint(0,0,PRIMARY))`, free-threaded frame pool (BGRA, 2 buffers) | verified |
| Cursor on | `SetIsCursorCaptureEnabled(true)`; the pointer is visible in decoded frames | verified |
| Border off | `GraphicsCaptureAccess::RequestAccessAsync(Borderless)` followed by `SetIsBorderRequired(false)` returns OK on this build (26300) | verified (API result) |
| Shared D3D11 device | One `ID3D11Device` (BGRA + VIDEO support, multithread protected), used by WGC, the VideoProcessor and the MFT through `IMFDXGIDeviceManager` | verified |
| DDA fallback | `IDXGIOutput1::DuplicateOutput` on the output that owns the monitor. It is used if WGC fails to start, if WGC reports an error, or if the capture item closes (monitor capture only). `--capture dda` forces it | verified (forced) |
| DDA `ACCESS_LOST` / `E_ACCESSDENIED` | The duplication is dropped and re-created every 500 ms; the last picture keeps repeating meanwhile | implemented, not triggered (it needs the lock screen or UAC) |
| GPU scale/convert to 1280x720 NV12, BT.709 limited | `ID3D11VideoProcessor`, `ColorSpace1` from `RGB_FULL_G22_NONE_P709` to `YCBCR_STUDIO_G22_LEFT_P709`, auto-processing off, aspect-preserving letterbox for windows, a ring of 10 NV12 textures | verified: ffprobe reports `tv` / `bt709`, and frames look correct |
| CFR pacing, repeat when WGC sends nothing | Frame-driven CFR slot grid (see Pacing) | verified |
| Intel QSV MF H.264 MFT, async, D3D manager | `MFTEnumEx(HARDWARE)`, prefers "Intel", `MF_TRANSFORM_ASYNC_UNLOCK`, `MFT_MESSAGE_SET_D3D_MANAGER`, `MFCreateDXGISurfaceBuffer` input (zero copy). An event thread blocks on `GetEvent` and forwards NeedInput/HaveOutput into the encoder thread's channel | verified |
| H.264 High, no B-frames | `MF_MT_MPEG2_PROFILE = High` and `AVEncMPVDefaultBPictureCount = 0`. The stream shows `profile_idc=100`, `max_num_reorder_frames=0`, `max_dec_frame_buffering=1` | verified |
| Rate control | `AVEncCommonRateControlMode = PeakConstrainedVBR` (or UnconstrainedVBR), MeanBitRate 8 Mbps, MaxBitRate 12 Mbps, BufferSize 1 s. All are accepted (`IsSupported` = true, `SetValue` = OK) | verified |
| GOP 4 s | `AVEncMPVGOPSize = fps*4`. IDRs land every 120 frames at 30 fps | verified |
| IDR on `REQ_IDR` | `AVEncVideoForceKeyFrame` on the next input. The KEY AU is sent 15-77 ms after the request (see table) | verified |
| Bitrate on `REQ_BITRATE` | `AVEncCommonMeanBitRate`, MaxBitRate and BufferSize are set at runtime, then a CONFIG with `seq+1` and the effective kbps is sent | verified mid-stream |
| Low-latency mode off | `AVLowLatencyMode = 0` and `MF_LOW_LATENCY = 0` | set |
| VUI colour BT.709 limited | The MFT rejects all colour properties, so `vui.rs` rewrites the SPS (details below) | verified |
| HEVC (`--hevc`) | "Intel Hardware H265 Encoder MFT", Main 4:2:0 8-bit, same pipeline. Output has VPS+SPS+PPS on every IDR, `sps_max_num_reorder_pics=0`, and low-delay "B" (GPB, forward-only) slices | verified |
| WASAPI loopback, same clock | Default render endpoint in `SHARED \| LOOPBACK \| AUTOCONVERTPCM`, read as s16 48 kHz stereo; f32 mix-format conversion is the fallback. pts come from `u64QPCPosition` | verified |
| Silence when nothing plays | Silence is synthesised from QPC; the timeline is sample-counted and re-anchors to packet QPC positions on drift over 5 ms | verified (refrecv: 100% audio coverage, 0 discontinuities) |
| Audio device change | `AUDCLNT_E_DEVICE_INVALIDATED` (any capture error) re-opens the new default device after 500 ms, sending silence meanwhile | implemented, not exercised |
| Protocol client | Preamble, HELLO (with `max`), HELLO_ACK check (accept, codec and size), CONFIG, VIDEO (KEY iff IDR, parameter sets in-band), AUDIO, PING/PONG each second, STATS parsing, REQ_IDR, REQ_BITRATE, BYE with half-close, 5 s dead-peer timeout, `SO_SNDBUF` 256 KB, `TCP_NODELAY` | verified with refrecv: PASS, 0 errors, 0 warnings |

### Encoder facts found while building this (Intel MFT, driver 32.0.101.7088)

- **`CODECAPI_AVEncCommonBufferSize` is in bytes.** A value of 8,000,000 produced an SPS HRD
  `cpb_size` of 64 Mbit. The sender now passes `kbps * vbv_ms / 8`.
- **The colour properties are not supported.** All eight
  `CODECAPI_AVEncVideo{Input,Output}Color{Primaries,TransferFunction,TransferMatrix,NominalRange}`
  properties return `IsSupported=false` and `E_INVALIDARG`.
  - The `MF_MT_VIDEO_PRIMARIES`, `MF_MT_TRANSFER_FUNCTION`, `MF_MT_YUV_MATRIX` and
    `MF_MT_VIDEO_NOMINAL_RANGE` media-type attributes are ignored as well.
  - Both MFTs write `video_full_range_flag=0` but `colour_description_present_flag=0`.
  - `vui.rs` therefore parses each SPS (H.264 and HEVC) up to the video-signal block, writes
    `colour_primaries`, `transfer_characteristics` and `matrix_coefficients` = 1 (BT.709)
    with limited range, and copies the rest of the RBSP bit for bit. A `trace_headers` diff
    of the original and rewritten H.264 SPS differs only in those four lines; timing, HRD
    and bitstream_restriction are untouched.
- **SPS/PPS on every IDR.** The MFT emits AUD + SPS + PPS (+ SEI) before every IDR,
  including forced ones. For HEVC it emits VPS + SPS + PPS. A cached copy is prepended if
  one is ever missing; this has not happened.
- **Output type renegotiation.** On the first output the MFT signals
  `MF_E_TRANSFORM_STREAM_CHANGE`, and the output type is renegotiated.
- **Encoder latency** (input to output) is about 42 ms at 30 fps and about 25 ms at 60 fps,
  roughly 1.3-1.5 frames.
- **What the MFT lacks compared with QSV in ffmpeg** (as the design review predicted):
  - no `adaptive_i` / `extbrc`, so a scene cut is coded as a large P-frame rather than an
    I-frame;
  - no QP caps were tried.

  The 1 s VBV still lets cut frames take about 60-140 KB.

## Pacing

A fixed 60 Hz tick racing a ~60 Hz compositor drops or doubles real frames several times a
second. The first version, which used a fixed tick, showed this. The sender now uses a
frame-driven CFR grid instead:

- A new picture is emitted as soon as its slot is open (up to 5 ms early), with
  pts = its capture time (WGC `SystemRelativeTime`, or DDA `LastPresentTime`).
- If a slot passes by half a period with no new picture, the last picture is re-converted
  and re-encoded (pts = now, a near-empty skip frame). The encoder therefore always sees
  `fps` frames per second, which keeps rate control (bits per frame) and the GOP
  (in frames) correct.
- Pictures arriving faster than `fps` replace the held one. This is the fps cap, counted
  as `skip`.

## Measured on this laptop (localhost against `../refrecv`, about 20 s runs)

Port 47800 was occupied by another session's receiver during testing, so the tests used
`refrecv --bind 127.0.0.1:47821` and `--to 127.0.0.1:47821`. Motion came from an
`ffplay testsrc2` / `life` window. The final run:

```
refrecv --bind 127.0.0.1:47821 --out final --once --request-idr-every 5
pixacast --to 127.0.0.1:47821 --seconds 20 --stats --dump final/sent.h264
```

| Run | Result |
|---|---|
| **Default: H.264 30 fps, 8 Mbps, WGC monitor, audio, REQ_IDR every 5 s** | refrecv **PASS**, 598 AUs, 8 IDR (3 forced and 5 at the GOP boundary), 0 errors and 0 warnings, late 0, stalls 0, audio 20.02 s with 0 discontinuities. `ffprobe`: h264 High, 1280x720, yuv420p, `color_range=tv`, `bt709` primaries/transfer/space, `has_b_frames=0`, 598 frames, a full decode with 0 errors. The receiver's `out.h264` is bit-identical to the sender's `--dump` |
| REQ_IDR to KEY sent | 30 fps H.264: 53-77 ms (refrecv measured 64 ms on average). 60 fps H.264: 31-48 ms. 60 fps HEVC: 15-31 ms. The ffmpeg-restart MVP takes 330-950 ms |
| REQ_BITRATE 4000 at start (8 Mbps configured) | The rate matches a native 4 Mbps run on the same content: 3.4-4.5 Mbps per second, against 6.7-8.6 Mbps uncapped |
| Bitrate step 8 to 3 Mbps at 6 s | Per-second Mbps: 9.6, 6.7, 6.9, 6.8, 8.9, 7.8, **4.0, 3.0, 2.9, 3.2, 2.8, 3.2, 2.9**. CONFIG `seq 2` was received with `kbps 3000` |
| H.264 60 fps (WGC), first fixed-tick build | PASS, 1194 AUs, pacing mean 16.67 ms, sd 1.67 ms. The tick grid hid the source cadence and dropped or doubled frames; see Pacing |
| HEVC 60 fps, 6 Mbps (window capture), fixed-tick build | PASS, 710 AUs, `hevc Main`, `tv` / `bt709`, full decode clean, pacing sd 0.61 ms |
| DDA forced, 60 fps, fixed-tick build | PASS, 718 AUs, 8.3 Mbps of continuous motion, IDR 46-47 ms after request |
| Final build, HEVC 60 fps (WGC monitor), REQ_IDR every 3 s | PASS, 536 AUs, IDR 34 ms after request, 0 drops, CPU 25% of one core |
| Final build, DDA forced, 30 fps | PASS, 269 AUs, IDR 63-75 ms after request, 0 drops. CPU is 32% of one core: the 1 ms `AcquireNextFrame(0)` poll costs more than WGC |
| Source A/V sync (flash+beep window, `--dump` analysis) | beep minus flash on the sender clock: **median +2.9 ms** (range -1.6 to +15.7 ms, which includes ffplay's own A/V error). The spec target is under 20 ms |
| Capture-to-send latency | 30 fps: about 45-56 ms (encoder about 42 ms); 60 fps: about 26 ms |
| **Sender CPU** | 30 fps default: **14.7% of one core** on average over the run (0.9% of the 16-thread i5-1240P). The per-second median is 15.5%, the maximum 23%. 60 fps: 12-27% of one core. HEVC 60: 27% |
| GPU (Windows GPU Engine counters for the sender pid, 30 fps) | 3D about 6%, VideoProcessing about 6.4%, "VideoDecode" (Intel VDBOX, which also runs the encoder) about 7.3% |
| Frame pacing, 30 fps run with a ~45 fps source | 0 pre-encode drops, 0 encoder-queue drops, 0 post-encode drops. Poll wake-ups were never more than a quarter period late (maximum 4.3 ms). pts intervals: p50 33.4 ms, p1 16.7 ms, p99 50 ms, because pts are true capture times of a ~45 fps source sampled at 30 fps |
| Frame pacing, 60 fps window capture | 0 pictures superseded (nothing dropped). The source delivered about 45 fps and repeats filled the slots, so the pts sd of 6.5 ms reflects the source cadence |

Loopback level: a tone generated at -30.5 dBFS was captured at about -48.7 dBFS peak. This
suggests the laptop's volume or mixer setting does attenuate loopback, which was an open
question in design section 4. Nothing was changed to confirm it.

## Not done or not verified

- **DDA `ACCESS_LOST`, the automatic WGC-to-DDA switch, audio device change and WGC window
  resize** (`Recreate`) are implemented but were not triggered. Triggering them would mean
  locking the screen, changing devices or moving the user's windows.
- **DDA does not draw the mouse pointer.** WGC does.
- **No scene-cut IDRs.** The MFT has no `adaptive_i`. Possible next steps: our own
  scene-change detector driving `ForceKeyFrame`, or the libvpl route.
- **ABR is minimal.** Encoding pauses (frames are dropped before encode) while capture-to-send
  age exceeds 400 ms, and resumes below 150 ms. Above 1.5 s, encoded frames are dropped until
  a forced IDR. `REQ_BITRATE` is honoured. The 250 ms ABR controller from design section 7
  is not implemented.
- **Discovery (UDP 47801), the tray UI and the config file** are not in this v1 CLI.
- **The NV12 ring of 10 textures** relies on the MFT holding no more than a few inputs.
  The encoder queue is capped at 2 pending frames, and no reuse corruption was seen in any
  decode.
- **Nothing was tested against the projector**, by design.

## Source map

| File | Contents |
|---|---|
| `src/main.rs` | CLI, Shared counters, capture and CFR pacing thread, encoder thread, network loop (handshake, control, backlog), stats and summary |
| `src/capture.rs` | WGC (`Wgc`), DDA (`Dda`) with access-lost retry, window lookup, primary monitor |
| `src/gpu.rs` | D3D11 device creation and `Converter` (VideoProcessor BGRA to NV12 BT.709 limited, letterbox) |
| `src/encoder.rs` | MF async MFT setup (D3D manager, media types, ICodecAPI), ProcessInput/ProcessOutput, event pump, `make_sample` |
| `src/vui.rs` | H.264 and HEVC SPS VUI colour rewrite (bit reader/writer, emulation prevention) |
| `src/audio.rs` | WASAPI loopback, f32/s16 conversion, sample-counted QPC timeline with silence fill |
| `src/clock.rs` | QPC microsecond clock shared by video and audio |
