# pixacast-ff: the quick PixaCast sender

`pixacast-ff` casts the laptop screen and system audio to a PixaCast v1 receiver. Any receiver that speaks [`../PROTOCOL.md`](../PROTOCOL.md) works: today that is the reference receiver `../refrecv`, and later the PixaOS tile on the projector.

- **Video.** A child `ffmpeg` runs the reviewed Quick Sync pipeline. `pixacast-ff` splits its raw Annex-B output into access units at the AUD NALs and stamps each one on a single QPC session clock.
- **Audio.** The sender captures system audio itself with WASAPI loopback, converts it to s16le 48 kHz stereo, cuts it into 10 ms chunks and stamps them on the same clock.

It is a std-only Rust binary plus `windows` 0.61, built with the stable `x86_64-pc-windows-gnu` (MinGW) toolchain. It reuses the protocol crate from `../refrecv` (`pixacast_proto`) through a path dependency.

## Build

```
cd "pixacast/ffsender"
cargo test --release      # 9 unit tests: audio timeline, CFR stamper, param-set repair, ffmpeg args
cargo build --release     # target/release/pixacast-ff.exe (1.2 MB, system DLLs only)
```

Requirements:
- `ffmpeg` 8.x with `gfxcapture`, `ddagrab`, `vpp_qsv`, `h264_qsv` and `hevc_qsv` on PATH. The Gyan 8.1.1 full build is already installed. `--ffmpeg PATH` overrides it.
- Intel Quick Sync.

## Usage

```
pixacast-ff --to IP[:PORT] [options]          (port defaults to 47800)

  --fps N              30 (default) or 60, constant frame rate
  --hevc               HEVC Main (hevc_qsv) instead of H.264 High (h264_qsv)
  --bitrate K          video average kbps (default 8000)
  --maxrate K          VBR peak kbps (default 1.75 x bitrate = 14000)
  --bufsize K          VBV size in kbit (default 1.5 x bitrate = 12000, about 1.5 s)
  --gop S              IDR interval in seconds (default 4; -g = fps x S)
  --preset P           QSV preset (default medium)
  --capture C          auto (default: WGC, falls back to DDA) | wgc | dda
  --monitor N          monitor / output index (default 0)
  --no-cursor          do not draw the mouse pointer
  --no-keepalive       do not run the invisible WGC repaint pixel (see "Static screens")
  --no-audio           video only (CONFIG.audio = null)
  --video-delay-ms D   capture-to-pipe delay subtracted from video pts
                       (default 2 frames + 10 ms = 76.7 ms at 30 fps, 43.3 ms at 60)
  --max-backlog-ms M   send-queue age that starts drop-until-IDR (default 500)
  --no-abr             on backlog, only drop until IDR; keep the bitrate
  --idr MODE           switch (default) | ignore   (how REQ_IDR is honoured)
  --duration S         stop after S seconds (default: run until Ctrl+C)
  --dump FILE          also write the exact sent video elementary stream
  --name NAME          name shown on the projector (default %COMPUTERNAME%)
  --ffmpeg PATH        ffmpeg executable
  -v                   verbose: ffmpeg command lines, coalesced requests
```

Examples:

```
# localhost test against the reference receiver
refrecv/target/release/pixacast-refrecv.exe --out OUT --once
ffsender/target/release/pixacast-ff.exe --to 127.0.0.1 --duration 20

# projector, 2.4 GHz budget from PROTOCOL.md section 11
pixacast-ff --to <projector-ip> --bitrate 5000 --maxrate 7500 --bufsize 5000
# projector on 5 GHz, 60 fps
pixacast-ff --to <projector-ip> --fps 60 --bitrate 12000 --maxrate 18000 --bufsize 12000
# HEVC, about 30 % fewer bits
pixacast-ff --to <projector-ip> --hevc --bitrate 3500 --maxrate 5500 --bufsize 3500
```

**Stopping.** Ctrl+C (or Ctrl+Break) stops cleanly. The sender kills ffmpeg, sends `BYE {"reason":"user"}`, half-closes the socket and waits up to 1 s for the receiver to close.

**ffmpeg cleanup.** ffmpeg runs in its own process group, so Ctrl+C reaches only `pixacast-ff`. It also runs inside a Job Object with KILL_ON_JOB_CLOSE, so it dies even if `pixacast-ff` is killed hard (tested).

**Exit codes.** 0 for a normal end, `--duration`, Ctrl+C or a receiver BYE. 1 for an error: cannot connect, refused, timeout, or the encoder keeps failing.

**Status line.** One line per second:

```
[  10s] wgc g1 | v 28.9 fps  4.78 Mbps key 0 I 0 max  31.1 KB | a 1010 ms peak  -41 dBFS | txq   0 ms    1 KB | rx  6323 kbps vq  +31 aq +144 late 0 stall 0 drop 0 rtt 0.2 ms
```

The fields are:
- capture source and encoder generation
- sent video fps and Mbps, IDRs and non-IDR I-frames (`adaptive_i` cuts), largest AU
- audio ms sent and loopback peak level (`-inf` means only silence is playing)
- send-queue age and size
- the receiver's last STATS: rx kbps, video and audio queue depth against J, cumulative late frames, stalls and drops, and RTT

## What it runs

Default command (H.264, 30 fps). `-v` prints the exact command.

```
ffmpeg -hide_banner -nostats -nostdin -loglevel warning
  -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d
  -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=30:capture_cursor=1
  -vf hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq:out_range=limited:async_depth=1
  -fps_mode cfr -r 30
  -c:v h264_qsv -profile:v high -preset medium -b:v 8000k -maxrate 14000k -bufsize 12000k
  -g 120 -bf 0 -extbrc 1 -adaptive_i 1 -async_depth 1
  -bsf:v h264_metadata=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0
  -flush_packets 1 -f h264 pipe:1
```

- **DDA.** Replaces the input with `ddagrab=output_idx=N:framerate=FPS:draw_mouse=1`.
- **HEVC.** Uses `hevc_qsv -profile:v main` and `hevc_metadata=...`, with `-f hevc`.
- **Not used, following the review:** `look_ahead*` (fails with extbrc), `-scenario`, `-colorspace`/`-color_*` (QSV ignores them; the BSF sets the tags), `low_delay_brc` and intra refresh.
- **`-aud 1` is deliberately not passed.** Together with `aud=insert`, every AU got two AUDs, and the AUD splitter produced an empty, slice-less "AU" for every frame. This was measured: 554 such AUs in 20 s, rejected by refrecv as `no_slice`. AUDs therefore come only from the bitstream filter. As a guard, any slice-less AU is merged into the next AU and never sent.
- **Parameter sets.** QSV puts SPS/PPS (plus VPS for HEVC) in front of every IDR. `ParamCache` caches the latest sets and re-inserts them into any IDR that lacks them, as a safety net. In every test it had nothing to do.
- **`vpp_qsv async_depth=1` is essential.** The filter's default `async_depth=4` alone added about 110 ms of latency (see the measurements below).

## Timestamps and A/V sync

**Clock.** The session clock is QPC in microseconds (`clock.rs`).

**Audio pts** is the WASAPI `pu64QPCPosition` of the first sample, mapped onto that clock, so it is exact.
- `AudioTimeline` turns the loopback packets into a continuous 10 ms stream:
  - A gap of more than 20 ms becomes digital silence. Loopback sends nothing while no sound is playing.
  - An overlap of more than 20 ms is trimmed.
  - The chunk pts is `start + n x 10 ms`, so PROTOCOL.md 7.2 continuity holds by construction.
- The engine is opened in shared mode with `AUTOCONVERTPCM`, so it always delivers 48 kHz, 2 ch, f32 whatever the mix format is. Floats are clamped and rounded to s16.
- Polling runs every 5 ms. The default render device is checked every second and the stream is re-opened when it changes or is invalidated.

**Video pts** follows PROTOCOL.md 9. Pipe-arrival time is not a valid pts, because ffmpeg delivers in bursts. `VideoStamper` therefore uses the CFR slot time `anchor + n/fps` with these rules:
- The slot is clamped to be no later than the AU's arrival. This pulls the anchor back.
- It is pulled forward if it falls more than 1 s behind, which happens when the encoder drops frames.
- The pts is strictly increasing, and stays so across encoder switches.
- A constant `--video-delay-ms` is subtracted for the capture-to-pipe delay. The default is 2 frames + 10 ms.

**Calibration (measured).** Over 12 flips, the first frame that shows a black/white window flip carries a pts **-11 to +20 ms** from the flip's own QPC timestamp (`tools/`, below). That is within the spec's 20 ms source-skew budget, and DWM adds 0-16 ms of composition on top.

**What the receiver sees.** The flip reaches the pipe about 80-128 ms after it happens, so video spends roughly 100 ms longer in the pipeline than audio. refrecv shows this as `avdrift` of about +60 ms and `vq` of +30 to +100 ms, against `aq` of about +150 ms at J=150. Expect `late` to rise on a real Wi-Fi link at J=150. In that case use J=200, which PROTOCOL.md allows.

## Static screens (the WGC keep-alive pixel)

**The problem.** WGC (`gfxcapture`) hands over a frame only when the desktop changes. ffmpeg's CFR stage, and the AUD splitter, can release a frame only once the *next* one arrives. Measured: on a static screen a window flip reached the pipe after **2.6 s**, because it was held until the next screen change. For slides that is broken.

**The fix.** `keepalive.rs` owns a 2x2 px window in the primary monitor's top-left corner. It is layered, click-through, no-activate, topmost and kept off the taskbar. Its alpha toggles between 1/255 and 2/255 every 15 ms.
- That keeps DWM composing, so WGC delivers frames at `max_framerate`.
- Nobody can see the change.
- `--no-keepalive` turns it off. It is never started with `--capture dda`.
- Limitation: it sits on the primary monitor only, which matters only if `--monitor` points at a secondary one.

## REQ_IDR, REQ_BITRATE, backlog and ABR

**REQ_IDR.** ffmpeg cannot force an IDR at run time. Restarting it would cost a 0.4-0.9 s freeze, and ignoring the request leaves a decoder error unrepaired for up to 4 s. `pixacast-ff` instead does a **make-before-break encoder switch**:
1. It starts a second ffmpeg with the same settings while the first one keeps streaming.
2. At the new encoder's first IDR it switches over, kills the old one and re-anchors the CFR timeline. pts stay monotonic.
3. There is no gap in the stream. The GPU runs two encodes for about 0.5-0.8 s.

**REQ_IDR results.**
- Measured request-to-KEY at the receiver: **645-652 ms for H.264** and **765-792 ms for HEVC**. Both are inside the spec's "SHOULD within 1 s".
- Requests are coalesced while a switch is in flight, or when an IDR went out less than 300 ms earlier.
- `--idr ignore` instead relies on the periodic IDR every `--gop` seconds.

**REQ_BITRATE.** The effective rate is `min(cap, --bitrate)`; a cap of 0 removes it. The sender does the same encoder switch at the new rate, with maxrate and bufsize scaled in proportion. On the switch it sends `CONFIG` with `seq+1` and the effective `kbps`. Verified: a cap of 4000 gave `CONFIG seq 2 kbps 4000`.

**Backlog.** Socket settings are TCP_NODELAY and SO_SNDBUF 256 KB, so backlog builds in the sender's own FIFO, where it can be measured. If the oldest queued frame is older than `--max-backlog-ms` (500), video is dropped until the next IDR, and an encoder switch is started to get one quickly. Audio is never dropped.

**ABR**, on by default:
- Each backlog event restarts the encoder at 70 % of the current rate, at most once every 4 s, with a floor of 1500 kbps.
- After 20 s without backlog it steps up by 25 %, to at most the target.
- Test on a 5 Mbit/s emulated link (`PXC_TEST_LINK_KBPS=5000`, test only): 8000 → 5600 → 3919 → 2743 kbps in about 12 s. After that the queue stayed at 20-30 ms.
- This is a minimal controller. Tuning it on the real Wi-Fi link is still open.

## Test results (localhost, refrecv, about 20 s each)

**Conditions.** A 960x540 `testsrc2` window was playing a quiet 440 Hz beep (ffplay) for motion and loopback audio. The tests used a non-default port. ffmpeg and ffplay were always cleaned up afterwards.

| Run | Result |
|---|---|
| H.264 720p30, WGC (default) | **PASS.** 589 AUs, 29.4 fps, 5.5 Mbps, 5 IDR, late 0, stalls 0, 0 validation errors. Audio 20.0 s, all captured (peak -41 dBFS), 0 discontinuities. |
| ffprobe on refrecv `out.h264` | h264 **High**, **1280x720**, yuv420p, **color_range tv**, bt709 primaries/transfer/matrix, **5 I + 584 P, no B**, `has_b_frames=0`, VUI `max_num_reorder_frames=0`, `video_full_range_flag=0`. Decodes with 0 errors. Byte-identical to `--dump`. `out.wav`: pcm_s16le 48000 Hz 2 ch, 19.99 s. |
| H.264 720p60 | **PASS.** 58.7 fps, 7.6 Mbps, late 0, stalls 0 |
| H.264 + `--request-idr-every 5` | **PASS.** KEY 645-652 ms after each REQ_IDR; no stalls |
| HEVC 30 + `--request-bitrate 4000` + REQ_IDR every 7 s | **PASS.** Switched to 4000 kbps with CONFIG seq 2; KEY 765-792 ms after REQ_IDR. hevc **Main** 1280x720, tv/bt709, `sps_max_num_reorder_pics=0`. |
| `--capture dda` | **PASS.** 29.5 fps, late 0, stalls 0 |
| 5 Mbit/s emulated link | **PASS.** Drop-until-IDR plus ABR converged (see above) |
| Ctrl+Break | BYE `user`, exit 0 within 0.09 s, ffmpeg gone |
| Hard kill of pixacast-ff | ffmpeg killed by the job object |
| Receiver ends the session | exit 0, ffmpeg gone |
| `--monitor 7` (invalid) | WGC failed, fell back to DDA, which also failed, so exit 1 after 4 tries (no busy loop beyond that) |

**Raw-stream caveat.** `ffprobe` reports `r_frame_rate=60/1` for the raw 30 fps `.h264`. That is the tick rate. The SPS carries `time_scale 60`, `num_units_in_tick 1` and `fixed_frame_rate_flag 1`, which is 30 fps. 589 frames in 20 s confirms it.

**HEVC slice types.** On this driver, `hevc_qsv` codes P pictures as low-delay B (GPB) slices, so ffprobe prints `pict_type=B` / `has_b_frames=1`. POC is strictly increasing in decode order and `sps_max_num_reorder_pics=0`, so there is no reordering. `-gpb 0` has no effect here. Check this on the HiSilicon decoder before making HEVC the default.

### Capture latency (window flip to complete AU in the pipe, 30 fps, ms)

| Pipeline | ms |
|---|---|
| gfxcapture + vpp_qsv (default `async_depth=4`), screen kept repainting | 180-240 |
| **gfxcapture + vpp_qsv `async_depth=1` + keep-alive (this sender)** | **82-120** |
| gfxcapture, static screen, no keep-alive | up to 2600 (held until the next screen change) |
| ddagrab + vpp_qsv `async_depth=1` | 98-245; bursty, with gaps up to 243 ms |
| ddagrab + vpp_qsv default | 200-400 |
| gdigrab + software scale + h264_qsv (reference only) | 50-82 |

All figures include one frame (33 ms) of AUD-split hold-back, because an AU is complete only when the next AUD arrives. DDA stays the fallback because its delivery is bursty, even with software encoding.

## Measurement tools (`tools/`)

- `flash.ps1 -Out FILE [-N 6]`: shows a 900x650 window that flips black/white N times and logs the QPC timestamp of each flip. **It flashes the screen.**
- `lat.py OUTDIR <ffmpeg input/filter/encoder args>`: runs flash.ps1 together with an ffmpeg pipeline writing AUD-delimited H.264 to a pipe. It prints flip-to-AU latency and inter-AU gap statistics.
- `avcal.py DIR`: A/V calibration of `pixacast-ff` itself. Run the sender with `PXC_TRACE=DIR/trace.txt --dump DIR/sent.es` while `flash.ps1 -Out DIR/flash.txt` runs. It prints pts minus flip for each flip.

## Files

| File | Contents |
|---|---|
| `src/main.rs` | CLI, handshake, main loop (video/audio/control), encoder switching, backlog/ABR, stats, shutdown |
| `src/encoder.rs` | ffmpeg arguments, spawn (job object, own process group), stdout AU splitter thread, stderr forwarding |
| `src/audio.rs` | WASAPI loopback thread (format, polling, silence, device-change re-open) |
| `src/av.rs` | pure logic with unit tests: `AudioTimeline`, `VideoStamper`, `ParamCache`, `f32_to_s16` |
| `src/net.rs` | SO_SNDBUF, single-writer send queue with backlog age, reader thread |
| `src/keepalive.rs` | WGC keep-alive pixel window |
| `src/clock.rs` | QPC session clock and WASAPI QPC conversion |

## Known limitations and open items

- **Latency.** About 100 ms from capture to wire at 30 fps, plus J on the receiver. At 60 fps it is lower: refrecv `vq` was +88 to +104 ms, against +31 to +63 ms at 30 fps. Flip latency at 60 fps with `async_depth=1` was not measured. AUD splitting costs one frame; NUT output would remove that, at the cost of a container parser.
- **HEVC.** How cuts behave with `extbrc` is not yet measured, and the GPB slices need checking on the projector (see above).
- **Audio.** Loopback follows the default render device. Whether laptop mute or volume changes the captured level is not verified. DRM video, such as Netflix in a browser, captures as black (WGC and DDA).
- **Sender id.** The id in HELLO is persisted in `pixacast-ff.id` next to the exe.
- **Not covered:** discovery (QUERY/ANNOUNCE; use `--to`), automatic reconnect, and the tray UI.
- **Projector not tested.** Nothing here was run against the projector; all tests were on localhost.
