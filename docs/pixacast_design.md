# PixaCast design

> Design notes and review written while building PixaOS (2026-11-29), kept for the reasoning and the measurements. The implementation changed in places; the component docs (pixacast/PROTOCOL.md and pixacast/sender/README.md) describe what was actually built. Device-specific identifiers (IP addresses, network names, local paths) were replaced with placeholders such as `<projector-ip>` and `<scratch>`; files under `<scratch>` were working files and are not part of this repository.

# PixaCast design: low-artifact casting from the laptop to the projector at 720p

## 0. Summary

- **What fixes the problem.** Miracast smears after a cut because each cut gets too few bits under a tight, low-latency VBV. PixaCast fixes that in four ways:
  1. It encodes at the panel's native 1280x720, so no bits are spent on 1080p.
  2. It gives the encoder a large VBV, about 250 ms of peak rate, so a cut can be coded as one full-quality I-frame.
  3. It uses TCP, so Wi-Fi loss turns into delay instead of corruption.
  4. The receiver has a 150-300 ms jitter buffer that absorbs the I-frame bursts.
- **The cost.** Glass-to-glass latency is about 250-400 ms in the default mode. That is fine for films, YouTube in a browser, slides and documents. It is not suitable for games or fast mouse work.
- **Sender.** Intel Quick Sync H.264 High, 1280x720, no B-frames, GOP of 2-4 s with adaptive I-frames at scene cuts. HEVC is an opt-in after the HiSilicon HEVC decoder's latency has been measured.
- **Receiver.** A pure-Java APK built without Gradle, the same way as `launcher/build.sh`. It uses MediaCodec, which resolves to OMX.hisi.video.decoder.avc, renders to a SurfaceView on the overlay plane, and plays audio through an AudioTrack that acts as the master clock.
- **Hardware correction.** The build fingerprint shows the device is a **Hi3751V553**, not the V350 assumed earlier. The codec facts are unchanged.
- **Network.** Everything crosses the air twice: laptop to phone to projector, on the same 2.4 GHz channel 11, which is shared with 55 other networks and Bluetooth coexistence. Plan for **8 Mbps average and 12 Mbps peak** on 2.4 GHz. If the hotspot moves to 5 GHz, 16-25 Mbps is realistic. Moving to 5 GHz is the single biggest win available, and the change is made on the phone.

## 1. Network budget (the honest numbers)

| Hop | Link | Goodput if this hop had the air to itself |
|---|---|---|
| Laptop to phone | MT7921, 2x2 HT20 MCS15, 144 Mbps PHY | about 80 Mbps |
| Phone to projector | AIC8800, 1x1 HE20, Tx 103 / Rx 86 Mbps now (143 max) | about 55-65 Mbps |

- **Same channel, two hops.** Airtime is shared, so the ideal end-to-end rate is 1/(1/80 + 1/60), about 34 Mbps. A crowded channel 11, Bluetooth on the AIC8800 combo chip and the phone's own traffic bring that down to roughly 15-25 Mbps in practice.
- **adb pull** measured 10-15 Mbit/s. That is a pessimistic figure, but it is a floor.
- **Rule:** peak video rate should be at most 50% of the measured end-to-end goodput. The receiver APK includes a built-in link test (section 7) because there is no iperf on the device.

**Profiles:**

| Profile | Video avg | Video max | Audio | VBV | Receiver jitter buffer |
|---|---|---|---|---|---|
| 2.4 GHz (default) | 8 Mbps | 12 Mbps | 1.5 Mbps PCM, or 0.2 Mbps AAC later | 3 Mbit | 250 ms |
| 5 GHz | 16 Mbps | 25 Mbps | as above | 8 Mbit | 150-200 ms |

**Routing options, in order of preference (all are user actions; nothing has been changed):**
1. Phone hotspot on 5 GHz. Both radios support it.
2. Laptop hosts a 5 GHz Mobile Hotspot / Wi-Fi Direct group (P2P GO on 5 GHz is supported). Disconnect the laptop from the phone while casting. Otherwise multi-channel concurrency time-slices the radio, which costs as much as the second hop.
3. Stay on 2.4 GHz with the numbers above.

## 2. Transport and protocol

**Choice: one TCP connection.**
- The receiver listens and the sender connects. Outbound connections from the laptop need no Windows Firewall rule. That matters because the hotspot network may be in the Public profile.
- TCP_NODELAY on both ends.
- Sender SO_SNDBUF is small (128-256 KB) so that backlog builds up in the app's own queue, where it can be measured.
- Receiver SO_RCVBUF is 256 KB, which the kernel doubles to about 512 KB (rmem_max is 262144).

**Why not UDP/RTP+FEC or SRT:**
- With UDP, one lost packet smears every P-frame until the next IDR or intra-refresh cycle, which is the exact artifact we are removing.
- Intra refresh pushed QSV to QP 41-47 at 10 Mbps.
- SRT and RIST have no pure-Java receiver, and there is no NDK.
- With TCP, a Wi-Fi stall becomes a short freeze followed by catch-up, never a smear.
- UDP with NACK and intra refresh stays a v3 option, only if head-of-line stalls turn out to be a problem.

**Ports:**
- TCP 47800: PixaCast framed protocol.
- TCP 47799: raw Annex-B developer mode, for the MVP.
- UDP 47801: discovery.

**Framing (big-endian, so Java DataInputStream reads it natively): a 16-byte header followed by the payload.**

| Offset | Field |
|---|---|
| 0 | u8 type |
| 1 | u8 flags: bit0 KEY, bit1 CONFIG, bit2 DISCONT |
| 2 | u16 reserved |
| 4 | u32 payload_len (at most 4 MB) |
| 8 | i64 pts_us (sender clock) |

**Message types:**

| Code | Name | Direction / content |
|---|---|---|
| 0x01 | HELLO | Sender to receiver, JSON: `{ver, name, codec:"avc"\|"hevc", w, h, fps_max, audio:{fmt:"pcm_s16le"\|"aac", rate:48000, ch:2}, session}` |
| 0x02 | HELLO_ACK | Receiver to sender, JSON: `{ver, name, accept, decoders:["avc","hevc"], jitter_ms, max_kbps}` |
| 0x10 | VIDEO_CONFIG | SPS/PPS (plus VPS for HEVC), Annex-B |
| 0x11 | VIDEO_AU | One access unit, Annex-B; KEY flag on IDR |
| 0x20 | AUDIO_CONFIG | JSON, or AAC csd |
| 0x21 | AUDIO | 10 ms of s16le interleaved (1920 B), or one AAC frame |
| 0x30 / 0x31 | PING / PONG | RTT, every 500 ms; also the keepalive |
| 0x32 | STATS | Receiver to sender, every 500 ms: `vbuf_ms, abuf_ms, rx_kbps, decoded, rendered, late_skipped, stalls, dec_ms` |
| 0x33 | KEYFRAME_REQ | Receiver asks for an IDR |
| 0x34 | SET_PARAMS | Quality or jitter changed from the projector's remote |
| 0x3F | BYE | End of session |

## 3. Codec and encoder settings

**Codec:**
- **H.264 High** is the default. It is the most robust path on OMX.hisi, has no low_power quirks, and its decoder ran at 150-250 fps at 720p.
- **HEVC Main** (hevc_qsv, or the Intel H.265 MFT with a D3D manager) is the first experiment after the MVP. At the same quality it needs about 6 Mbps where H.264 needs 8-9, which is worth a lot on 2.4 GHz. Enable it only after measuring HEVC decode latency on the V553.
- No VP9 and no AV1. The laptop cannot encode AV1 and the projector cannot decode it.

**Resolution and frame rate:**
- 1280x720, scaled on the GPU (vpp_qsv scale_mode=hq now; ID3D11VideoProcessor in the native sender).
- Variable frame rate (VFR) passthrough from WGC, capped at 60. WGC delivers frames only when something changes:
  - a 24p film in a fullscreen window yields roughly 24 fps,
  - a static slide yields about 0 fps,
  - so content adaptation comes for free.
- The receiver schedules by pts, so VFR is fine.

**Rate control.** The core idea: VBV size equals peak rate times about 250 ms, and the receiver's jitter buffer must be at least bufsize/goodput + 50 ms. A scene cut can then be one large I-frame (up to about 2-3 Mbit) that arrives in time, and there is no refinement afterwards.

**Profiles** (all with bf=0, async_depth 1, look_ahead off, colour tags BT.709 limited range, and SPS/PPS in-band on every IDR):

- **Video / Presentation, the default:**
  - rate: VBR, b 8M, maxrate 12M, bufsize 3M (5 GHz: 16M / 25M / 8M)
  - GOP: g=240 at 60 fps (4 s) with adaptive_i=1, so cuts get an I-frame
  - preset medium (the GPU has headroom)
  - optional guardrails to try:
    - `-max_qp_i 32 -max_qp_p 34`, so no frame is ever smeary
    - `-min_qp_p 18`, so static desktops do not waste bits

    If QSV ignores these caps without extbrc/mbbrc, drop them.
  - `-scenario displayremoting` is worth an A/B test, but it is unverified.
- **Interactive** (about 120-200 ms best case):
  - rate: CBR 10M, bufsize 1M, low_delay_brc 1
  - GOP: g=60, preset veryfast
  - receiver jitter buffer: 80 ms
  - Picture quality on cuts gets worse, and this profile will look Miracast-like.
- **Lossy-UDP (v3 only):** int_ref_type 1, cycle 30, qp_delta -5, recovery_point_sei, g=600.

**IDR versus intra refresh:**
- IDR, with a long GOP plus on-demand IDRs.
- On demand means three cases:
  - a new connection,
  - a KEYFRAME_REQ from the receiver,
  - after the sender drops encoded frames.
- Intra refresh stays off by default, because over TCP it costs quality for nothing.

**Decoder release (VUI):** check that the SPS has no reorder delay:

```
ffmpeg -i dump.h264 -c copy -bsf:v trace_headers -f null -
```

Look for `bitstream_restriction_flag` and `max_num_reorder_frames=0`. If QSV or MF omit them, the native sender rewrites the SPS VUI in a small bit-writer module (about 150 lines). KEY_LOW_LATENCY on the receiver also covers this.

## 4. Audio and A/V sync

**Capture: WASAPI loopback (verified on the GNU build).**
- The format is 48 kHz, 2 channels, f32. Convert to s16 and send in 10 ms chunks.
- Use a 10 ms polling timer rather than event mode, which is the safe choice for loopback.
- **Known gotcha:** loopback delivers *no packets* while nothing is playing. The sender must synthesize silence from elapsed QPC time so the receiver's audio clock keeps running.
- Re-initialize on default-device change.
- Verify whether laptop mute or volume affects the loopback level.

**Codec:**
- v1 sends raw PCM: 1.536 Mbps, zero decode cost, straight into AudioTrack.
- v2 adds the MF AAC encoder MFT at 160-192 kbps, decoded by OMX.google.aac on the receiver. This saves about 1.3 Mbps on 2.4 GHz.
- Opus would need libopus compiled with cmake under mingw, so it is skipped.

**Clock:**
- Video pts comes from Direct3D11CaptureFrame.SystemRelativeTime. Audio pts comes from IAudioCaptureClient::GetBuffer's QPC position. Both are on the same QPC timebase, so sync is exact at the source.
- In the ffmpeg-based MVP, video pts is arrival-stamped. A configurable av_offset_ms (default +60 ms) is calibrated once with a clap/flash test clip.

**Receiver timing:**
- **Base offset.** `base = min(local_arrival_us - pts_us)` over a sliding 10 s window. Target playout time is `pts + base + J`, where J is the jitter target.
- **Audio is the master clock.**
  - Start the AudioTrack when the audio queue reaches J. Use PERFORMANCE_MODE_LOW_LATENCY with a small buffer.
  - Video output: map pts to nanoTime through AudioTrack.getTimestamp(), then call `releaseOutputBuffer(idx, renderNs)`.
  - With no audio stream, fall back to the base-offset clock.
- **Drift.** Laptop and projector crystals drift by less than 100 ppm, about 6 ms per minute. When audio queue depth leaves J ± 40 ms:
  - if it is too deep, drop 10 ms with a 2 ms crossfade;
  - if it is too shallow, repeat 10 ms.

  Expect a correction about once every few minutes, plus after stalls.
- **After a TCP stall** (burst arrival):
  - Late video frames are decoded but not rendered (`release(idx,false)`). Every P-frame must still be decoded.
  - Late audio is dropped.
  - Latency therefore never accumulates. This is the main difference from ijkplayer, whose latency grows to 1-5 s and stays there.

## 5. Discovery, pairing and UX

**Discovery:**
- The sender broadcasts `PIXACAST_DISCOVER` on UDP 255.255.255.255:47801. Receivers reply by unicast with JSON `{name, ip, port:47800, codecs, ver}`. The replies belong to an outbound flow, so no inbound firewall rule is needed on Windows.
- The receiver also registers NsdManager `_pixacast._tcp` and holds a MulticastLock while its screen is open.
- Manual IP entry remains the fallback. The last receiver is remembered, which matters because hotspot DHCP addresses can change; today the projector is <projector-ip>.

**Pairing (v1, lightweight):**
- On the first connection the projector shows "Allow LAPTOP-xxx? [OK]".
- Accepting stores the sender's random 128-bit id. Only one sender at a time.
- No encryption. It is LAN-only and the stream is not sensitive.

**Windows tray app (pixacast-send.exe):**
- Tray icon; the tooltip shows `8.1 Mbps | 60 fps | buf 210 ms | RTT 14 ms`.
- Menu:
  - Receivers: the discovered list, plus "Enter IP…"
  - Start / Stop, with hotkey Ctrl+Alt+P
  - Quality slider in a small popup, mapped to caps: Saver 4, Balanced 8, High 12, Max 20 (5 GHz only), and Auto, which uses the link test
  - Mode: Video / Presentation / Interactive
  - Codec: H.264 / HEVC
  - Audio on/off, Cursor on/off
  - Source: monitor or window
  - "Run link test"
  - "Save diagnostics": a CSV log plus an optional elementary-stream dump
- Config lives in `%APPDATA%\PixaCast\config.toml`.

**Projector app (PixaCast tile in the PixaOS launcher; package `com.pixaos.pixacast`):**
- The tile opens a fullscreen CastActivity with FLAG_KEEP_SCREEN_ON.
- Idle screen: "PixaCast – waiting for a laptop", with the device name, IP:port, and the Wi-Fi band and RSSI. A red "2.4 GHz: expect ≤10 Mbps" hint appears when on 2.4 GHz.
- When a stream arrives the screen goes black, then video plays.
- Remote:
  - INFO / OK toggles a HUD: bitrate, video and audio buffer, fps, skipped, stalls, decoder name and decode time.
  - Up/Down changes the jitter target through 80/150/250/400 ms.
  - BACK ends the session and returns to the idle screen.
- Ask for the 60 Hz display mode with `preferredDisplayModeId` from `Display.getSupportedModes()`. SurfaceFlinger idles at 15 Hz.
- The app does not run in the background. Memory is tight (about 185 MB available, swap already in use), so stop YouTube before casting.

## 6. MVP path: what can be tested tonight

### Step 0: laptop-only proof, no device contact (about 30 min)

This shows that the encode itself is clean at 8 Mbps and that a Miracast-like tight VBV is the cause of the refinement. Over TCP the projector decodes exactly the bitstream we produce, so measuring the bitstream on the laptop measures picture quality.

1. Take a clip with many hard cuts (`clip.mp4`, any trailer).
2. Encode it twice: once with the PixaCast profile and once as a "Miracast-like" control.

   ```
   ffmpeg -hide_banner -init_hw_device qsv=qs -i clip.mp4 -vf "scale=1280:720:flags=lanczos,format=nv12" -c:v h264_qsv -preset medium -profile:v high -b:v 8M -maxrate 12M -bufsize 3M -g 240 -bf 0 -adaptive_i 1 -async_depth 1 pixa.h264
   ffmpeg -hide_banner -init_hw_device qsv=qs -i clip.mp4 -vf "scale=1920:1080,format=nv12" -c:v h264_qsv -preset veryfast -b:v 8M -maxrate 8M -bufsize 270k -low_delay_brc 1 -g 600 -bf 0 miracastlike.h264
   ```

3. Compute per-frame SSIM against the source:

   ```
   ffmpeg -i pixa.h264 -i clip.mp4 -lavfi "[1:v]scale=1280:720[r];[0:v][r]ssim=stats_file=ssim_pixa.log" -f null -
   ```

   Do the same for the control, scaling the reference to 1080p. Find the cut frames with `select='gt(scene,0.4)',showinfo` on the reference.
4. **Refinement time** is the number of frames after each cut until SSIM is back within 0.01 of the pre-cut steady state. PixaCast should take 0-2 frames; the control should show the 1-3 s ramp.
5. Optional: copy `pixa.mp4` to a USB stick and play it in HiVideoPlayer. That checks the encode on the real decoder and panel without adb.

### Step 1: zero-code receiver, ijkplayer (optional, needs the user's permission)

Sender: ffmpeg serves live MPEG-TS over HTTP. Video only, 720p30, 6M, because ijk probably decodes in software.

```
ffmpeg -hide_banner -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=30 -vf "hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq" -c:v h264_qsv -preset medium -profile:v high -b:v 6M -maxrate 9M -bufsize 3M -g 60 -bf 0 -adaptive_i 1 -async_depth 1 -f mpegts -mpegts_flags resend_headers -muxdelay 0 -muxpreload 0 -listen 1 http://0.0.0.0:8080/live.ts
```

Receiver:

```
adb shell am start -a android.intent.action.VIEW -t video/mp2t -d http://<laptop-ip>:8080/live.ts -n com.newlink.isuperred.ijkplayerdemo/tv.danmaku.ijk.media.example.activities.VideoActivity
```

- Needs a Windows Firewall inbound allow for ffmpeg, which is a user decision.
- Expect 1-5 s of drifting latency.
- Use it only to judge whether cuts are clean. Do not build on it.

### Step 2: PixaCast receiver v0 (about 250 lines of Java, 1-2 h, needs adb install with the user's OK)

**Receiver:**
- `RawActivity` listens on TCP 47799, splits Annex-B into AUs on AUD NALs, and submits the first SPS+PPS as BUFFER_FLAG_CODEC_CONFIG.
- MediaCodec "video/avc" is configured as:
  - 1280x720
  - KEY_LOW_LATENCY=1, KEY_PRIORITY=0
  - KEY_MAX_WIDTH 1920 / KEY_MAX_HEIGHT 1080
  - output to a SurfaceView
- Rendering is live: `releaseOutputBuffer(idx,true)` on arrival. If more than 3 decoded frames are pending, older ones are released with false.
- Build it by copying `pixaos/launcher/build.sh` to `pixaos/pixacast-rx/build.sh` (same aapt2/javac/d8/apksigner chain, minSdk 31).

**Sender: pure ffmpeg, outbound connection, so no firewall rule is needed.**

```
ffmpeg -hide_banner -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=60 -vf "hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq" -c:v h264_qsv -preset medium -profile:v high -b:v 8M -maxrate 12M -bufsize 3M -g 120 -bf 0 -adaptive_i 1 -async_depth 1 -colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv -bsf:v h264_metadata=aud=insert -fps_mode passthrough -flush_packets 1 -f h264 "tcp://<projector-ip>:47799?tcp_nodelay=1"
```

- Start the receiver first. ffmpeg cannot be asked for an IDR on demand, so g=120 (2 s) bounds the time to join.
- This step is video only. It is the fastest real test of OMX.hisi latency and of cut quality over the actual double hop.

### Step 3: MVP v1 (2-4 days)

**Rust pixacast-send:**
- Spawns the same ffmpeg command but writes `-f h264 pipe:1`.
- Parses AUs on AUD and stamps pts from QPC on arrival, minus a calibrated pipeline delay.
- Captures audio with its own WASAPI-loopback thread.
- Speaks the framed protocol on 47800.
- Runs the backlog controller in its MVP form. ffmpeg cannot change bitrate or force an IDR, so on backlog above 400 ms it drops AUs until the next IDR.
- Has a CLI for profile, bitrate and receiver.

**Receiver v1:** framed protocol, audio clock, jitter buffer, HUD, discovery responder and stats back-channel.

## 7. Native Rust sender (weeks; GNU toolchain, no ffmpeg at runtime)

**Workspace layout:**

```
pixacast/
  crates/proto/            frame header, message types, JSON structs (serde), shared constants
  crates/send/src/
    main.rs                SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) first; single instance (named mutex); #![windows_subsystem="windows"]
    capture/wgc.rs         GraphicsCaptureItem from HMONITOR/HWND (IGraphicsCaptureItemInterop), Direct3D11CaptureFramePool::CreateFreeThreaded(BGRA, 2 buffers),
                           IsCursorCaptureEnabled, IsBorderRequired=false (24H2+), SystemRelativeTime -> pts
    capture/dda.rs         fallback: IDXGIOutput5::DuplicateOutput1; handle DXGI_ERROR_ACCESS_LOST/E_ACCESSDENIED (lock screen/UAC) with retry every 500 ms
    gpu/d3d.rs             D3D11CreateDevice(BGRA_SUPPORT|VIDEO_SUPPORT) on the Iris Xe adapter, multithread protected
    gpu/convert.rs         ID3D11VideoProcessor BGRA 1920x1080 -> NV12 1280x720; stream colour space RGB_FULL_G22_P709, output YCBCR_STUDIO_G22_LEFT_P709; small NV12 texture ring
    encode/mf.rs           MFStartup; MFTEnumEx(VIDEO_ENCODER, HARDWARE|SORTANDFILTER, out=H264/HEVC) -> Intel MFT; MF_TRANSFORM_ASYNC_UNLOCK;
                           MFT_MESSAGE_SET_D3D_MANAGER (IMFDXGIDeviceManager); output type first (H264 High, 1280x720, frame rate, bitrate, progressive), then NV12 input;
                           ICodecAPI: AVLowLatencyMode=1, AVEncCommonRateControlMode=PeakConstrainedVBR, MeanBitRate, MaxBitRate, BufferSize, AVEncMPVGOPSize,
                           AVEncMPVDefaultBPictureCount=0, AVEncVideoMaxQP/MinQP, AVEncVideoForceKeyFrame (IDR on demand), MeanBitRate changed live (ABR);
                           event loop on IMFMediaEventGenerator (METransformNeedInput / METransformHaveOutput); MFCreateDXGISurfaceBuffer for zero-copy input
    encode/ffmpeg.rs       fallback/reference backend: child ffmpeg (the MVP pipeline); also the quality reference for QSV-only knobs (adaptive_i, max_frame_size)
    encode/vui.rs          SPS parse/rewrite: bitstream_restriction, max_num_reorder_frames=0, BT.709 colour tags
    audio/loopback.rs      IMMDeviceEnumerator default render -> IAudioClient (SHARED|LOOPBACK) -> 10 ms poll; f32->s16; silence fill from QPC; device-change re-init
    net/discovery.rs       UDP broadcast DISCOVER + reply parse; manual IP; remember last
    net/session.rs         connect, HELLO, sender thread with bounded app queue (bytes + ms), PING/PONG, STATS rx, KEYFRAME_REQ
    rate.rs                ABR controller (below)
    ui/tray.rs             Shell_NotifyIconW + popup window (raw windows-rs, or the tray-icon crate); global hotkey RegisterHotKey
    config.rs, log.rs      TOML config; 1 Hz CSV metrics log; --dump-es writes the exact sent elementary stream
  tools/linktest           CLI version of the goodput test
```

**Cargo dependencies:**
- `windows = "0.61"` with the features already proven in the probe.
- serde, serde_json, toml, crossbeam-channel and log, plus optionally tray-icon.
- Plain threads, no tokio.

**Build:**
- `cargo build --release --target x86_64-pc-windows-gnu`. No C dependencies, so mingw is only the linker.
- Check DLL dependencies with `objdump -p target/.../pixacast-send.exe | grep "DLL Name"`. Only system DLLs are expected.
- An icon/manifest via the embed-resource crate is optional; it uses windres from Strawberry's mingw. DPI awareness is set in code, so no manifest is required.
- **Known risk:** the Intel MF encoder MFT exposes fewer knobs than QSV through ffmpeg: no adaptive_i, no max_frame_size, and BufferSize or dynamic bitrate may be unsupported. Probe each with `ICodecAPI::IsSupported`. Keep the ffmpeg backend selectable until MF matches it on the SSIM test. libvpl through FFI is the later route to full QSV control; it needs a mingw import library for the VPL dispatcher.

**ABR controller (every 250 ms):**
- `backlog_ms = queued_bytes*8 / send_rate`. Use the receiver-reported vbuf_ms as a second signal.
- If backlog > 150 ms or vbuf is falling below 0.5 J: rate ×0.8, with a floor of 3 Mbps.
- If backlog > 400 ms: drop frames **before** encode (no IDR needed) until backlog < 100 ms.
- If an already-encoded frame is ever dropped: force an IDR.
- After 10 s healthy: rate ×1.1, up to the slider cap.
- Auto mode sets the cap to 50% of the link-test goodput.

**Link test:**
- On request, the sender pushes filler frames (type 0x7F) as fast as TCP allows for 5 s.
- The receiver reports bytes/s and the RTT distribution.
- This replaces iperf, which the device does not have.

## 8. Receiver APK (Java, about 1000 lines for v1)

**Classes:**
- `CastActivity`: UI, SurfaceView, HUD and display mode.
- `Server`: ServerSocket on 47800 and 47799, single client, reader thread.
- `AnnexB`: AU splitter for raw mode.
- `VideoPipe`: async MediaCodec on a HandlerThread; input queue of (AU, pts); output scheduling as in section 4.
- `AudioPipe`: AudioTrack, clock mapping and drift correction.
- `JitterClock`: base-offset estimator.
- `Discovery`: UDP responder plus NsdManager.
- `Stats`: 500 ms STATS frames and the HUD.

**Manifest:**
- Permissions: INTERNET, ACCESS_WIFI_STATE, CHANGE_WIFI_MULTICAST_STATE.
- Leanback launcher category plus a banner.
- An explicit intent so the PixaOS launcher tile can start it.

**Codec configuration:**
- `createDecoderByType("video/avc"|"video/hevc")`, which resolves to OMX.hisi.
- Format: csd-0/csd-1 (Annex-B with start codes), KEY_LOW_LATENCY=1, KEY_PRIORITY=0, KEY_MAX_WIDTH/HEIGHT 1920/1080 for adaptive playback, and KEY_OPERATING_RATE high, so the decoder runs ahead and does not pace itself.

**Unverified on the hardware:**
- Whether the hisi overlay path (`media.mc.output=overlay`) honours `releaseOutputBuffer(idx, renderNs)`.
- **Fallback:** hold the output indices in Java and call `releaseOutputBuffer(idx,true)` at the scheduled time from a Choreographer callback.
- Whether the decoder holds frames despite KEY_LOW_LATENCY. Measure decode latency as queueInputBuffer to onOutputBufferAvailable.

## 9. Latency budget (default Video profile, 2.4 GHz)

| Stage | Time |
|---|---|
| Capture (WGC) | about 8-16 ms |
| Scale + encode (QSV, async 1) | about 8-16 ms |
| Air time | P-frame (about 17 KB) about 10 ms; I-frame after a cut (about 250 KB) about 100-150 ms |
| Jitter buffer | 250 ms (absorbs the I-frame burst) |
| Decode | about 5-35 ms (hisi, 1-2 frames) |
| Display | about 8-16 ms |

- **Video profile, 2.4 GHz:** about 300-400 ms total. Audio and video stay in sync, so for films and slides this is invisible.
- **5 GHz Video profile:** about 200-280 ms.
- **Interactive profile:** about 120-200 ms. Cuts get worse.
- Miracast is around 100-200 ms, and the picture quality it gives up for that is the reason this project exists.
- **Not for gaming.** Mouse-driven work will feel laggy in every profile except Interactive.

## 10. Measurement plan (proving it beats Miracast)

**Test material:**
1. A trailer with many hard cuts.
2. A synthetic clip:

   ```
   ffmpeg -f lavfi -i "mandelbrot=s=1280x720:r=60" -f lavfi -i "life=s=1280x720:r=60:mold=10" ...
   ```

   with hard cuts every 2 s via concat, and `drawtext` burning in the frame number plus a large `%{pts}` clock.
3. A slide deck (static text with page flips).
4. A browser scrolling text.

**Metrics and methods:**

1. **Scene-change refinement time (the primary metric).**
   - **Objective, PixaCast:** `--dump-es` writes the exact sent bitstream. TCP is lossless, so it is bit-identical to what the projector decodes. Compute per-frame SSIM against the source and count frames from a cut until SSIM is within 0.01 of steady state.
   - **Miracast** (with the user present; Miracast is not opened in this pass): its bitstream cannot be captured. Instead, film the projected image with the phone at 60 fps (240 fps slow-motion if available) and count frames per cut until the burned-in detail is sharp, using the visible frame counter. Do the same camera test for PixaCast so the comparison is like for like.
   - **Target:** at most 2 frames on 95% of cuts for PixaCast, against Miracast's 60-180 frames (1-3 s).
2. **Bitrate.**
   - The sender's 1 Hz CSV gives video and audio kbps, plus peak per 250 ms.
   - For Miracast, take Wi-Fi adapter byte deltas: `Get-NetAdapterStatistics` sampled each second, including the Wi-Fi Direct virtual adapter. This answers "same or fewer bits, cleaner picture".
3. **Frame drops and stalls.**
   - Sender: captured, encoded, dropped before encode, max backlog.
   - Receiver STATS: received, decoded, rendered, late_skipped, stalls (more than 100 ms without a new frame), and decode time p50/p95.
   - Read back with `adb logcat -s PixaCast` (read-only).
   - **Target:** fewer than 1 stall per 10 minutes on 2.4 GHz at 8 Mbps; zero smear events, which TCP rules out by construction.
4. **Glass-to-glass latency.** A millisecond clock fullscreen on the laptop; one phone photo with both the laptop screen and the projection in frame. Take 10 samples per profile and band.
5. **A/V sync.** A flash+beep clip filmed at 240 fps. **Target:** within ±40 ms.
6. **Network.** The link test (goodput, RTT p50/p95) on 2.4 GHz now, then after a 5 GHz hotspot switch. Each profile's peak should stay at or below 50% of goodput.

Report everything as one table per profile and band (2.4 or 5 GHz), PixaCast against Miracast.

## 11. Risks, ranked

1. **The 2.4 GHz double-hop airtime** (crowded channel 11, Bluetooth coexistence). This is the dominant cause of stalls. Mitigate with ABR plus the jitter buffer; fix it properly with 5 GHz.
2. **Hidden frame holding or render-timestamp handling** in the hisi OMX overlay path. Check with the v0 receiver.
3. **Missing MF encoder knobs** compared with QSV. The ffmpeg backend stays as the fallback.
4. **Receiver memory pressure.** Foreground only; no YouTube at the same time.
5. **DRM content.** Netflix and other protected browser video capture as black in WGC/DDA; Miracast with HDCP may show it. A known limitation.
6. **Admin and user steps:** installing the APK with adb, the firewall rule for the optional ijk test, and the hotspot band change.

Nothing was changed on the laptop or the device while designing this. The only access was reading `launcher/build.sh` to reuse its APK build chain.

# Review

**PixaCast design review: verdict, measured facts, corrections, order of work**

## Verdict
The core diagnosis holds up: cuts get too few bits under a tight VBV, so the fix is a large VBV, a jitter buffer and TCP. My local tests support it. Three things in the design are wrong or missing, though:

1. **Cut handling doesn't work as written.** On this laptop's QSV driver, `-adaptive_i 1` does nothing unless `-extbrc 1` is also set.
2. **Colour is wrong.** The pipeline produces full-range video and tags it incorrectly.
3. **Variable frame rate breaks rate control.** It also breaks raw Annex-B framing for the receiver.

There is also a bigger problem with the comparison. Miracast is a direct Wi-Fi P2P link, and on this projector it has run on 5 GHz. PixaCast over the hotspot is a 2.4 GHz double hop, so it starts with *less* bandwidth than Miracast had. Fix the network first.

## What I checked (read-only)
- **ffmpeg 8.1.1 (gyan) on the laptop.** `gfxcapture`, `vpp_qsv`, `h264_qsv`, `hevc_qsv`, `aac_mf` and `h264_mf` are all present. The GPU is Iris Xe, driver 32.0.101.7088.
- **The MVP capture command works.** I ran the step-2 command to a null output and it encoded correctly. `gfxcapture` delivers frames only when the screen changes: 65 frames in 2.9 s on a static desktop.
- **The SPS from QSV is already correct.** It has `bitstream_restriction_flag=1`, `max_num_reorder_frames=0` and `max_dec_frame_buffering=2` (two reference frames). `encode/vui.rs` is not needed for the QSV path.
- **`adaptive_i` needs `extbrc`.** I built a synthetic clip with cuts at frames 90, 180 and 270:

  | Settings | I-frames landed at | Size of the I-frame at the cut |
  |---|---|---|
  | `-adaptive_i 1`, as in the design (also with `low_power 0/1`) | 0 and 240 only (the GOP boundary) | no I-frame at any cut |
  | `-extbrc 1 -adaptive_i 1` | 0, 90, 180, 270 | 177-210 KB (1.4-1.7 Mbit), which fits a 3 Mbit VBV |

  - SSIM of the first frame after each cut: Miracast-like encode 0.17 / 0.18 / 0.11; design as written 0.33 / 0.04 / 0.55; with `extbrc` 0.79 / 0.96 / 0.84.
  - `extbrc` combined with `look_ahead_depth` fails ("Invalid data").
  - `-scenario displayremoting` gave byte-identical frame sizes, so it has no effect. Drop it.
  - **Risk:** after the large I-frame, the next roughly 10 frames dipped below steady state in one segment. That is the rate control starving P-frames to pay for the I-frame. Synthetic noise exaggerates it, but measure it on a real trailer.
- **Colour.** `vpp_qsv` converts BGRA to NV12 as BT.709 **full range** by default: pure red came out as Y54 U98 V255.
  - With `out_range=limited` it comes out correctly as limited range: red Y62/U102/V240, white 235, black 16.
  - The encoder ignores `-colorspace`, `-color_primaries` and `-color_trc`, because the frame's own properties win. It wrote `transfer=13` (sRGB) and `matrix=2` (unspecified).
  - The step-2 command as written (no `out_range`) produces full-range data with mismatched tags, so expect crushed blacks or a washed-out picture. Set the tags with the `h264_metadata` bitstream filter instead (below).
- **Projector decoder** (`/vendor/etc/media_codecs.xml`). `OMX.hisi.video.decoder.avc` and `.hevc` support up to 1920x1920, 1080p60 and 32 concurrent instances, with the `adaptive-playback` feature. There is **no `low-latency` feature**, so `KEY_LOW_LATENCY` will probably be ignored. The VUI reorder flag (above) is what actually matters; measure decode latency.
- **Projector Wi-Fi does 5 GHz.** The logs show P2P group-client sessions on 5805 MHz (channel 161) as well as 2462 MHz. That means some Miracast tests today ran over a direct 5 GHz link, so the claim "both radios support 5 GHz" is confirmed for the projector.
- **Installed receivers on the projector:**
  - `com.newlink.isuperred.ijkplayerdemo`: its VideoActivity accepts VIEW with http scheme and `video/*`, so the step-1 `am start` command is valid.
  - `com.newlink.cast` v9.6.1: a system-uid cast app with an embedded ijk VideoActivity and several MainCast*Activity variants.
  - `com.hisilicon.miracast`, `com.google.android.youtube.tv`, `com.netflix.mediaclient`.
  - HiVideoPlayer only accepts file and content schemes, not http.
  - No SSDP or DLNA listener is running now. The only listeners are TCP 80, 4321, 14035, 5555 and mDNS 5353. The cast app probably starts DLNA/AirPlay only while its activity is open; I did not verify that.
- **Disclosure:** while doing this I wrote and then deleted one temporary dumpsys text file at `/data/local/tmp/.x` on the device. Nothing else on the device or laptop was changed.

## Corrections
1. **Cuts:** add `-extbrc 1` everywhere `adaptive_i` is used, and never combine it with `look_ahead`. Remove `scenario`. The QP caps are unverified: with `extbrc` plus `-min_qp_p 18`, the status line still showed q=4-6 on a static desktop. Check the caps with `trace_headers` before relying on them. Caps and a VBV conflict, so the encoder will break one of them.
2. **Colour:** use `vpp_qsv=...:out_range=limited` and `-bsf:v "h264_metadata=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0"`. Remove the `-colorspace` group of flags.
3. **Use constant frame rate.** QSV rate control budgets bits per frame (bitrate ÷ declared fps) and ignores timestamps. So:
   - 24p content arriving at a declared 60 fps uses only about 40% of the target bitrate.
   - `-g` counts frames, not seconds.
   - With AUD splitting on the receiver, the last frame before a pause (a slide change, for example) is not decoded until the *next* frame arrives.

   `-fps_mode cfr -r 60` works with these hardware frames (tested: dup=135 in 3 s). The duplicated frames are near-empty skip frames. Use `-r 30` if you want to save bandwidth.
4. **Step-0 SSIM is wrong as written.** A raw `.h264` input gets guessed 25 fps timestamps, so `ssim` pairs the wrong frames. My first SSIM numbers were garbage for exactly this reason. Prefix both inputs with `setpts=N/FR/TB`, or encode to .mkv. The control encode also changes three things at once (1080p, VBV, preset). Add a 720p tight-VBV control so the cause can be attributed.
5. **Network budget breaks its own rule.** The measured floor is 10-15 Mbps and the rule is "peak ≤ 50% of goodput". That gives a 2.4 GHz default of about **5 Mbps average / 7.5 Mbps peak / 2.5 Mbit VBV**, not 8/12 with PCM on top. TCP ACKs also cross the air twice. Use AAC from v1 rather than v2: `aac_mf` exists, or use the MF AAC MFT in Rust. Raw PCM costs about 15% of the budget.
6. **Network: make the fix a precondition, not an option.** Use a 5 GHz hotspot, or have the laptop host a 5 GHz network. On 2.4 GHz double hop, PixaCast at 720p has roughly half Miracast's airtime.
7. **Native MF sender.** Setting `AVLowLatencyMode=1` on the Intel MFT will probably give you Miracast's low-delay rate control back, which is the problem you are trying to remove. The MFT also has no adaptive-I and no extbrc, so you would need your own scene-cut detection plus `ForceKeyFrame`.

   Recommendation: keep the ffmpeg child process as the *production* backend. For bitrate changes or forced IDRs, restart ffmpeg; a gap of about 0.5 s every few tens of seconds is acceptable. Only move to libvpl FFI if that turns out not to be enough.
8. **Discovery:** 255.255.255.255 leaves Windows through only one interface (Hyper-V or WSL vEthernet adapters can take it). Send to the subnet-directed broadcast address (192.168.137.255) on each interface. Replies are allowed by the "unicast response to broadcast" firewall setting, which is on by default.
9. **Receiver:**
   - Drop everything until the first IDR. `adaptive_i` produces non-IDR I-frames, so join only on IDR or a recovery point.
   - Read directly into codec input buffers and pool memory, to avoid garbage-collection churn on 32-bit.
   - Release the decoder in `onPause`.
   - Don't set `SO_RCVBUF`: setting it disables Linux autotuning.
   - `AudioTrack.getTimestamp` on a TV audio HAL often leaves out the DSP delay, so keep a manual A/V offset.

## Simpler options to try first (all user actions)
- **Films and local files:** don't encode the screen at all. Serve the file over HTTP and open it in the projector's ijkplayer or cast-app VideoActivity. Or open the `com.newlink.cast` app and try Windows "Cast to device" (DLNA). The original file is then decoded in hardware with zero re-encoding.
- **YouTube:** cast from laptop Chrome to the installed YouTube TV app (DIAL).
- **Screen mirroring baseline:** Sunshine (laptop, QSV) plus Moonlight (Play Store, armv7, hardware MediaCodec), at 720p60 with a user-set bitrate. It takes about an hour versus weeks of work. Its single-frame VBV may still smear after cuts, which is the comparison you want.
- **Miracast:** check whether Windows offers a "Change projection mode → Video" setting, and try lowering the laptop's display to 1280x720 before casting.

## Corrected step-2 sender (tested to a null output)
```
ffmpeg -hide_banner -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=60 -vf "hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:out_range=limited" -fps_mode cfr -r 60 -c:v h264_qsv -preset medium -profile:v high -b:v 5M -maxrate 7500k -bufsize 2500k -g 120 -bf 0 -extbrc 1 -adaptive_i 1 -async_depth 1 -bsf:v "h264_metadata=aud=insert:colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0" -flush_packets 1 -f h264 "tcp://<projector-ip>:47799?tcp_nodelay=1"
```
On 5 GHz, use `-b:v 12M -maxrate 18M -bufsize 5M`.

## Recommended order of work
1. **Step 0 on a real trailer, with the corrected SSIM timestamps.** Compare four encodes: Miracast-like 1080p, Miracast-like 720p, the design as written, and design plus `extbrc`. Watch for post-I-frame pumping. Play the resulting `pixa.mkv` from USB in HiVideoPlayer.
2. **Zero-code checks.** DLNA or ijk playback of local files, and YouTube via DIAL. This may solve the film use case on its own.
3. **Network.** Run a link test on 5 GHz versus 2.4 GHz; an HTTP file pull played in ijk is enough. Decide the band before tuning bitrate.
4. **Optional: Sunshine + Moonlight** as an off-the-shelf benchmark.
5. **Receiver v0.** Raw TCP with the corrected command above, using constant frame rate. Measure OMX.hisi latency, whether `renderNs` is honoured on the overlay, and colour.
6. **MVP v1.** Rust wrapper around ffmpeg, but read `-f nut pipe:1` instead of raw Annex-B: NUT carries explicit packet sizes and timestamps. Add WASAPI with AAC, the framed protocol, and rate control by restarting ffmpeg.
7. **HEVC A/B on the projector** (also needs `extbrc`). Prioritise this if you stay on 2.4 GHz.
8. **Native MF/libvpl sender**, only if the ffmpeg backend's restart-based control turns out not to be enough.

The test files are in `<scratch>\`: `pixa.h264`, `mira.h264`, `v1.h264` (the `extbrc` encode), the SSIM logs `s2_*.log` and the source clip `src.nut`.

# Findings

```json
{
 "sender": {
  "hardware": "Laptop: CPU 12th Gen Intel Core i5-1240P (Alder Lake-P, 12C/16T, 4P+8E), RAM 16 GB. GPU: Intel Iris Xe Graphics (Gen12 Xe-LP), 2 GB shared VRAM reported. It is the only real GPU: no NVIDIA and no AMD. The only other DXGI adapter is 'Microsoft Basic Render Driver'. Internal display is 1920x1080 at 59 Hz with 125% scaling; a process without DPI awareness sees the desktop as 1536x864, so the native sender must be per-monitor DPI aware. OS: Windows 11. Toolchain: rustc/cargo 1.100.0, stable-x86_64-pc-windows-gnu default, targets x86_64-pc-windows-gnu, armv7-unknown-linux-musleabihf and armv7-linux-androideabi. MinGW gcc 13.2.0 and dlltool from Strawberry Perl are on PATH. Before my compile probe the cargo registry src was empty (nothing cached). The probe downloaded windows 0.61.3 (+ windows-core 0.61.2 and related crates), so these are now cached in ~/.cargo/registry.",
  "encoders": "The hardware encoder family is Intel Quick Sync (oneVPL/MFX). There is no NVENC and no AMF: those ffmpeg encoders are listed only because the build includes them, and they cannot run here. Verified by real local test encodes to null or a scratch file; nothing was sent to the device.\n- h264_qsv: works. 720p60 from testsrc runs at 130-180 fps with a CPU upload, and the zero-copy screen path holds about 57-60 fps (capture-bound).\n- hevc_qsv: works (8-bit Main; Main10 is also possible on Gen12). Intra refresh (int_ref_type) fails unless low_power=1 (VDEnc). With low_power=1 it works.\n- vp9_qsv: works. VP9 is less useful as a target.\n- av1_qsv and av1_mf: FAIL (EINVAL). Gen12 Xe-LP has AV1 decode only. The 'Intel Hardware Accelerated AV1 Encoder MFT' is registered but unusable. The projector cannot decode AV1 anyway.\n- h264_mf -hw_encoding 1: works with system-memory NV12. hevc_mf fails with a generic MF error when fed system memory; it needs a D3D manager or hw frames.\n- h264_d3d12va and hevc_d3d12va: produced no packets, so they are not usable in this build/driver.\n- Media Foundation registry (HKLM\\SOFTWARE\\Classes\\MediaFoundation\\Transforms\\Categories\\{f79eac7d...} VideoEncoder) lists 'Intel Quick Sync Video H.264 Encoder MFT' {4be8d3c0-0515-4a37-ad55-e4bae19af471}, 'Intel Hardware H265 Encoder MFT' {bc10864d-2b34-408f-912a-102b1b867b6c}, 'Intel Hardware VP9 Encoder MFT' {d186a626-...} and 'Intel Hardware Accelerated AV1 Encoder MFT', plus the Microsoft software H264 Encoder MFT. A GNU-built Rust probe confirmed the same with MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE|SORTANDFILTER): it returns the Intel H.264, H.265, VP9 and AV1 hardware MFTs, each listed twice (once per adapter entry).\n- Audio encoders: aac_mf, plus ffmpeg's native aac, libopus and others.\n- QSV rate-control options available in this ffmpeg: CBR/VBR/QVBR (b:v + global_quality), ICQ (global_quality alone), low_delay_brc, look_ahead/look_ahead_depth, max_frame_size(_i/_p), min/max_qp_i/p, mbbrc, extbrc, adaptive_i/adaptive_b, int_ref_type/cycle_size/qp_delta/cycle_dist, recovery_point_sei, repeat_pps, async_depth, low_power, scenario, forced_idr. HEVC also has gpb and tile_cols/tile_rows.\n- Observation: h264_qsv with intra refresh (cycle 30) + low_delay_brc + bufsize 333k at 10 Mbps drove QP to 41-47 on busy content. Intra refresh and a tiny VBV are expensive, so neither should be the default for quality-first casting.",
  "capture": "All of the following was verified on this machine with the GNU toolchain.\n1) Windows.Graphics.Capture (WGC): GraphicsCaptureSession::IsSupported() = true, from a windows-rs 0.61 binary built and linked with x86_64-pc-windows-gnu. windows-rs works on the gnu target with no MSVC needed: it uses windows-link raw-dylib/import libs, and the build finished cleanly. ffmpeg's gfxcapture filter (WGC) captured the monitor at 60 fps and kept working while Desktop Duplication was denied (see 2). WGC is the recommended primary capture API. It delivers ID3D11Texture2D BGRA frames (only on change, so the stream is VFR), has a cursor on/off option, and can capture a single window. Since Win11 24H2 the yellow border can be disabled (IsBorderRequired).\n2) DXGI Desktop Duplication: IDXGIOutput1/5::DuplicateOutput is available, and ffmpeg ddagrab ran at ~55-60 fps 1080p in the first tests. Later in the session it returned 'Desktop duplication access denied' (E_ACCESSDENIED) while LockApp was active, i.e. the lock screen or secure desktop. A DDA sender must handle ACCESS_DENIED/ACCESS_LOST and retry. DDA is a good fallback and gives full-rate frames with dup_frames.\n3) GDI (gdigrab) is available but slow and CPU-bound. Not recommended.\n4) Audio: WASAPI loopback was verified. The default render endpoint mix format is 48000 Hz, 2 ch, 32-bit float (WAVE_FORMAT_EXTENSIBLE). IAudioClient::Initialize(SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK) returned Ok on the gnu build. ffmpeg has NO WASAPI loopback input on Windows, and dshow lists only 'Microphone Array (2- Realtek(R) Audio)' and a webcam (no Stereo Mix or virtual-audio-capturer). So the ffmpeg-only MVP cannot capture system audio by itself. Audio must come from a small Rust WASAPI-loopback piece.\nCrates and features needed: windows = \"0.61\" with features Graphics_Capture, Graphics_DirectX_Direct3D11, Foundation, Win32_Foundation, Win32_System_Com, Win32_System_Com_StructuredStorage, Win32_System_Variant (needed for IMMDevice::Activate), Win32_System_WinRT_Graphics_Capture, Win32_System_WinRT_Direct3D11, Win32_Graphics_Direct3D, Win32_Graphics_Direct3D11, Win32_Graphics_Dxgi, Win32_Graphics_Dxgi_Common, Win32_Graphics_Gdi (needed for IDXGIOutput::GetDesc), Win32_Media_MediaFoundation, Win32_Media_Audio, Win32_UI_HiDpi. Optional helpers: the windows-capture crate (a WGC wrapper on windows-rs), or wasapi/cpal for loopback. Plain windows-rs is enough and is proven to link.\nThe probe sources are at <scratch>\\probe\\src\\main.rs, and the built probe is at <scratch>\\probe\\target\\release\\probe.exe. Note on structs: some windows-rs structs are packed. WAVEFORMATEX needs ptr::read_unaligned, or rustc rejects the field references (E0793).",
  "ffmpeg": "Installed: Gyan.FFmpeg 8.1.1 full_build (static, gcc 15.2) from WinGet, on PATH. It is a static exe, so there are no import libs or DLLs for ffmpeg-next linking. It includes:\n- hardware encoders: qsv (libvpl), mf, nvenc, amf, d3d12va, vulkan, vaapi\n- capture: ddagrab (DDA) and gfxcapture (WGC, new in 8.x), gdigrab, dshow\n- GPU scaling: vpp_qsv (scale_mode=hq), scale_d3d11 (options are width/height/format, not w/h), hwmap\n- protocols: srt, rist, udp, tcp, rtp\n\nVerified zero-copy pipeline (WGC to QSV VPP to QSV encode, about 57-60 fps, GPU only):\nffmpeg -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=60 -vf \"hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq\" -c:v h264_qsv ...\nFor DDA, use -f lavfi -i ddagrab=output_idx=0:framerate=60 with the same -vf. The path scale_d3d11 -> hwmap qsv produced 0 frames, so use vpp_qsv for scaling.\n\nMVP command lines (not run against the device; RX_IP = projector):\n(A) Quality-first H.264 720p60, raw Annex-B over TCP (sender listens, receiver connects):\nffmpeg -hide_banner -init_hw_device d3d11va=d3d -init_hw_device qsv=qs@d3d -filter_hw_device d3d -f lavfi -i gfxcapture=monitor_idx=0:max_framerate=60 -vf \"hwmap=derive_device=qsv,format=qsv,vpp_qsv=w=1280:h=720:format=nv12:scale_mode=hq\" -c:v h264_qsv -preset medium -profile:v high -b:v 12M -maxrate 20M -bufsize 6M -g 120 -bf 0 -adaptive_i 1 -async_depth 1 -repeat_pps 1 -bsf:v dump_extra -fps_mode passthrough -flush_packets 1 -f h264 \"tcp://0.0.0.0:5000?listen=1&tcp_nodelay=1\"\n(B) Same settings but MPEG-TS, for a receiver that wants a container with timestamps:\n... -f mpegts -mpegts_flags resend_headers -muxdelay 0 -muxpreload 0 \"tcp://0.0.0.0:5000?listen=1&tcp_nodelay=1\"\n(C) HEVC variant: lower bitrate for the same quality, but it depends on the Hi3751 OMX HEVC decoder's latency:\n-c:v hevc_qsv -low_power 1 -b:v 8M -maxrate 14M -bufsize 4M -g 120 -bf 0 -async_depth 1\n(D) Interactive / low-latency profile: tight VBV costs quality on cuts.\n-c:v h264_qsv -preset veryfast -b:v 10M -maxrate 10M -bufsize 1M -low_delay_brc 1 -g 60 -bf 0 -async_depth 1\n(E) Lossy-UDP fallback with intra refresh (H.264 only; for HEVC add -low_power 1):\n-int_ref_type 1 -int_ref_cycle_size 30 -int_ref_qp_delta -5 -recovery_point_sei 1 -g 600\nSRT (srt://RX:port?mode=caller&latency=120000) is available on the sender, but the receiver is pure Java with no NDK, so SRT/RIST would need a Java implementation. TCP is the practical transport.\n\nAudio for the MVP: ffmpeg cannot capture system audio here. Use a tiny Rust WASAPI-loopback helper that writes s16le 48k stereo to its stdout, piped into ffmpeg as -f s16le -ar 48000 -ac 2 -i pipe:0 -c:a aac -b:a 160k (TS only). Better: the Rust sender sends PCM or Opus itself on its own framed stream and runs ffmpeg only for video.\n\nTrade-offs:\n- ffmpeg buffers little with async_depth 1, bf 0 and flush_packets. Expected glass-to-encoder latency is about 1-2 frames, and total latency is dominated by the VBV size and the receiver's jitter buffer.\n- QSV 'veryfast' vs 'medium' presets: at 720p60 the GPU has headroom for 'medium' (or slower).\n- B-frames are off: they add latency, and some HiSilicon low-latency paths dislike them.",
  "wifi": "Adapter: MediaTek Wi-Fi 6 MT7921. It supports 802.11a/b/g/n/ac/ax with 2 Tx and 2 Rx spatial streams.\nCurrent link: SSID '<hotspot-ssid>' (phone hotspot), 2.4 GHz channel 11, radio type 802.11n, WPA3-SAE, RSSI -48 dBm (88%), Tx/Rx 144.4 Mbps. That rate is 2x2 HT20 MCS15 with SGI, i.e. a 20 MHz channel only. Realistic UDP/TCP goodput is about 70-90 Mbps laptop-to-phone. The phone relays every frame to the projector on the same channel, so end-to-end goodput is roughly half, and lower still if the projector radio is 1x1 (72 Mbps PHY, about 25-35 Mbps goodput on that hop). The adapter's Preferred Band is already 'Prefer 5GHz', and 2.4/5 GHz channel width is Auto.\n\n5 GHz: the laptop is fully 5 GHz-capable (ac/ax). A 5 GHz phone hotspot is a phone-side setting and also needs the projector's Wi-Fi to support 5 GHz (to be checked by the device workflow).\n\nAlternative that avoids the double hop:\n- Legacy Hosted Network and Soft AP are 'Not supported', but Wi-Fi Direct GO is Supported, 'P2P GO on 5 GHz' is Supported, the Mobile AP allows up to 8 clients, and the adapter supports 2 concurrent channels. So Windows Mobile Hotspot (Wi-Fi Direct based) could put the projector one hop away on 5 GHz while the laptop stays on the phone's 2.4 GHz for internet. That runs multi-channel concurrency (time slicing), which costs some airtime. Better: put both on one band/channel, or drop the phone link while casting.\n- Wireless Display is supported (graphics + Wi-Fi driver), so a direct Wi-Fi Direct P2P link to the projector is also possible later.\n\nNothing was changed.",
  "recommendation": "FACTS SUMMARY: Intel i5-1240P with Iris Xe; Quick Sync is the only hardware encoder (H.264, HEVC 8/10-bit, VP9; no AV1 encode, no NVENC/AMF). WGC and DDA capture plus WASAPI loopback all work from Rust with the GNU toolchain via windows-rs 0.61 (verified by building and running a probe; no MSVC needed). ffmpeg 8.1.1 full has a working zero-copy gfxcapture/ddagrab -> vpp_qsv -> h264_qsv/hevc_qsv pipeline at 720p60.\n\nCODEC CHOICE: Start with H.264 High via QSV. It is the most robust on OMX.hisi, has the lowest decoder latency, and needs no low_power quirks. At 720p, H.264 at 10-14 Mbps is visually clean for video and desktop. Offer HEVC (hevc_qsv low_power=1) as an option once the receiver's HEVC latency has been measured: it gives about 30-40% savings, so 7-9 Mbps matches H.264 at 12. Avoid VP9 and AV1.\n\nRESOLUTION/FPS: 1280x720 (the panel's native size; the scale happens on the laptop GPU with vpp_qsv scale_mode=hq or an ID3D11VideoProcessor). Use 60 fps when the content is a desktop or 60 fps video. For 24/30 fps films, cap at 30 or pass through VFR, which halves the bits per second for the same per-frame quality.\n\nRATE CONTROL (the cure for the Miracast 'refines over 1-3 s after a cut' symptom: that comes from too few bits plus a tight CBR/VBV, so cuts are starved):\n- Default 'Cast/Video' profile: VBR (or QVBR with global_quality ~22) at target 12 Mbps, maxrate 20 Mbps, bufsize 6 Mbit (~300-500 ms). GOP 120 at 60 fps (2 s) with adaptive_i=1, so a scene cut gets a fresh I-frame. bf=0, look_ahead off, async_depth 1, repeat_pps/headers on every IDR. Optional guardrails: max_qp_p ~32 and max_qp_i ~30 to stop smeary frames; min_qp ~18 to avoid wasting bits on static desktops.\n- 'Interactive' profile: CBR 10 Mbps, bufsize ~1 Mbit (~100 ms), low_delay_brc=1, GOP 60.\n- Budget: the hotspot relay doubles airtime. On today's 2.4 GHz HT20 link (144 Mbps PHY, about 30-40 Mbps usable end-to-end, possibly less with a 1x1 projector), keep video at or below about 12-15 Mbps average and about 20 Mbps peak, plus about 0.2-1.5 Mbps audio. Peak bitrate should stay at or below about 50% of measured end-to-end goodput.\n- Sender-side adaptivity: measure TCP send-queue depth. If it backs up beyond about 150 ms, lower the bitrate (QSV supports dynamic bitrate reset; MF via ICodecAPI CODECAPI_AVEncCommonMeanBitRate) and, if still behind, drop frames before encode, not after. Force an IDR on receiver request or after a drop.\n\nTRANSPORT: TCP with TCP_NODELAY and a small SO_SNDBUF (~256 KB), using a custom framing: [type u8][pts_us u64][len u32][payload]. Payloads are video access units in Annex-B with SPS/PPS before every IDR, audio packets, and control messages (bitrate, keyframe request, ping/RTT). TCP suits the Java receiver (no NDK) feeding MediaCodec OMX.hisi.* directly, because Wi-Fi loss gets retransmitted at MAC/TCP level instead of turning into visible artifacts. UDP or SRT only as a later option: UDP would need FEC/intra refresh, and SRT has no pure-Java library.\n\nAUDIO: WASAPI loopback, 48 kHz stereo float converted to s16. Send raw PCM (1.5 Mbps, zero decode cost, AudioTrack on the receiver) or Opus at 128-160 kbps (Android 12 has a c2.android.opus decoder). A/V sync uses the shared pts clock (QueryPerformanceCounter) on the sender; the receiver slaves video to the audio clock with a 50-100 ms jitter buffer.\n\nMVP STACK (days): a small Rust 'pixacast-send' that (1) spawns the verified ffmpeg pipeline (gfxcapture -> vpp_qsv 1280x720 hq -> h264_qsv with the profile above), with ffmpeg writing raw Annex-B to stdout (-f h264 pipe:1) instead of its own TCP; (2) captures audio itself via windows-rs WASAPI loopback; (3) parses AUD/NAL boundaries from ffmpeg stdout and sends both streams over one TCP socket in the framing above; (4) exposes bitrate/profile via CLI. The ffmpeg-only fallback is the tcp://...?listen=1 command in the ffmpeg section, video only.\n\nNATIVE RUST STACK (weeks, no ffmpeg dependency, GNU toolchain OK):\n- Capture: WGC via windows-rs (Direct3D11CaptureFramePool::CreateFreeThreaded, BGRA). Request per-monitor-v2 DPI awareness. DDA fallback that handles ACCESS_LOST/ACCESS_DENIED (seen here on the lock screen).\n- Color conversion: ID3D11VideoProcessor converts BGRA 1920x1080 to NV12 1280x720 on the GPU (BT.709 limited range; set the VUI color info so the HiSilicon decoder does not shift colors).\n- Encode: Media Foundation async hardware MFT ('Intel Quick Sync Video H.264 Encoder MFT' found via MFTEnumEx HARDWARE), with IMFDXGIDeviceManager sharing the D3D11 device for zero-copy. Configure via ICodecAPI: CODECAPI_AVLowLatencyMode=TRUE, CODECAPI_AVEncCommonRateControlMode (CBR / PeakConstrainedVBR / Quality), CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncMPVDefaultBPictureCount=0, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoMaxQP/MinQP. Alternative: oneVPL via FFI, which needs the libvpl import lib for mingw and is more work.\n- Audio: WASAPI loopback (verified).\n- Net: std or tokio TCP with the same framing.\nEvery piece of this path was checked to compile and link (or run) on x86_64-pc-windows-gnu in the probe.\n\nWI-FI ADVICE (no changes made): the biggest quality win is moving the cast link off 2.4 GHz HT20 and off the double hop. Options: switch the phone hotspot to 5 GHz (if the projector supports 5 GHz), or let the laptop host a 5 GHz Windows Mobile Hotspot or Wi-Fi Direct group (P2P GO on 5 GHz is supported) so the projector is one hop away. Either could raise the usable rate to 60-150+ Mbps and permit 20-30 Mbps casts."
 },
 "receiver": {
  "decoders": "Sources: /vendor/etc/media_codecs.xml (the only codec XML; nothing in /system/etc or /odm), dumpsys media.player, getprop. Build fingerprint is HiDPT/Hi3751V553_32_DMO_2layer_1024M/Hi3751V553:12/SP1A.210812.016 userdebug. The SoC string says V553, not the V350 the task assumed. ABI is armeabi-v7a only.\n\nHARDWARE VIDEO DECODERS (OMX, rank 256, so createDecoderByType picks them over OMX.google.*):\n- OMX.hisi.video.decoder.avc: size 128x128 to 1920x1920, align 2x2, blocks/s 489600 (1080p60), bitrate up to 52428800 (50 Mbps), performance-point 1920x1080@60. Profiles: Baseline/ConstrainedBaseline, Main, High and ConstrainedHigh, all up to level 5.1. Measured frame rate at 1280x720 is 150-250 fps, so 720p60 has about 3x headroom. Colour formats: YUV420Flexible and 0x2f (vendor format).\n- OMX.hisi.video.decoder.hevc: same size, rate and bitrate limits. Main and Main10 up to level 5.1 (High tier listed for Main), plus Main10HDR10. Measured 720p rate is 130-300 fps; 3840x2160 is listed at 30-70 fps even though the size limit is 1920.\n- vp9 (31.4 Mbps, 1080p60), vp8, mpeg2, mpeg4, vc1 and avs are also present. There is no AV1 decoder.\n- Features on every hisi video decoder: adaptive-playback and low-latency. Both show in the details as feature-...=0, which means supported but not required, so FEATURE_LowLatency / KEY_LOW_LATENCY (API 30+) is available.\n- Quirks: requires-allocate-on-input-ports and requires-allocate-on-output-ports. These are handled inside the framework and do not affect app code.\n- Settings: max-video-encoder-input-buffers=1, supports-multiple-secure-codecs=true.\n- Secure variants (.avc.secure, .hevc.secure, .vp9.secure and others) exist with secure-playback required. They are not useful here.\n- Tunneled playback is not declared on any codec. The vendor tunnel path (hiavplayer service, vendor.hardware.hwnxmediaplayerhal@1.1, libnx_player, libhiavplayer) sits behind android.media.MediaPlayer, not MediaCodec. persist.sys.media.np.ff.nxplayer=true means MediaPlayer is backed by the vendor FFmpeg-based \"nx\" player, so its buffering is not controllable.\n- media.mc.output=overlay: MediaCodec output to a Surface goes to the hardware video plane. YouTube TV was playing smoothly while SurfaceFlinger was in its 15 Hz mode, so the video plane appears independent of the SurfaceFlinger refresh rate.\n- persist.media.swcodec-disable=true. The Google software video decoders (h264, hevc, vp8, vp9) are still listed and the hisi ones outrank them anyway.\n\nENCODERS: only OMX.google.* software encoders. The projector has no hardware encoder (not needed).\n\nAUDIO DECODERS: OMX.google aac, opus, vorbis, mp3, flac, raw and g711. OMX.hisi ac3/eac3 are declared, but the framework warns they \"do not support any media types\". Feature android.hardware.audio.low_latency is present.\n\nDISPLAY: 1280x720 panel with modes at 60, 10, 15, 20, 30 and 120 Hz. SurfaceFlinger's current mode was 15 fps (idle heuristic; default mode is 60 Hz). A receiver should ask for 60 Hz, either with WindowManager.LayoutParams.preferredDisplayModeId (the 60 Hz mode id) or Surface.setFrameRate(fps, FIXED_SOURCE).\n\nCPU and memory: 4x Cortex-A53 (part 0xd03) at 800/1000 MHz, governor currently at 1 GHz. MemTotal 995900 kB, MemAvailable about 185 MB, and about 223 MB of the 494 MB zram swap already used.\n- A top snapshot was taken while YouTube TV was playing: about 210% of 400% idle. hipluginserver (RT) used 51%, the YouTube process 39%, the audio HAL 24%, audioserver 15%, media.codec 5% and surfaceflinger 5%.\n- Hardware decode costs about 5% CPU, so a receiver that only moves bytes from a socket into MediaCodec fits easily.",
  "existing_receivers": "Installed players and cast apps (checked with pm list and dumpsys package):\n\n1. com.hisilicon.android.videoplayer (HiVideoPlayer, priv-app): its VIEW filter only accepts file:// and content:// with video/*. There is no http, rtsp or udp, so it cannot be a network receiver.\n\n2. com.newlink.isuperred.ijkplayerdemo (IjkPlayer 1.3, targetSdk 28):\n- tv.danmaku.ijk.media.example.activities.VideoActivity takes VIEW with scheme http or file and type video/* or audio/*, plus SEND video/*.\n- com.newlink.isuperred.ijkplayer.activity.VideoActivity takes action com.newlink.ijkplayer / VIEW / MAIN with no data (probably URL extras).\n- It bundles its own libijkffmpeg (8 MB).\n- The intent filter means it could be launched with `am start -a android.intent.action.VIEW -t video/mp2t -d http://<laptop>:<port>/live.ts -n com.newlink.isuperred.ijkplayerdemo/tv.danmaku.ijk.media.example.activities.VideoActivity`. This was not run (read-only).\n\n3. com.newlink.cast (HBCastNew 9.6.1, targetSdk 26, a 57 MB APK, internally \"ZYCast\"):\n- Libraries: libplatinum-jni.so (Platinum UPnP MediaRenderer: SSDP on 239.255.255.250:1900, AVTransport SetAVTransportURI, ConnectionManager GetProtocolInfo, X_MS_MediaReceiverRegistrar), libNewCast.so plus libmediaserver.so (a proprietary stack with AirPlay including \"VideoMirroringOpen\", a Miracast handler, Android/iOS \"CableCast\" and a private \"MCast\" protocol with MCast_PushPayloadV/A), and its own ijkplayer.\n- Its ijk VideoActivity accepts VIEW with http/file and video/*.\n- The package is currently stopped=true, so nothing listens. The DLNA renderer only runs once someone opens the app with the remote; it has no boot service, only a GlobalBroadcastReceiver and an ApkDownloadService.\n\nThe ijkplayer in the cast app was checked by pulling the library and running strings on the laptop:\n- Version \"ff3.4--ijk0.8.7--20180103--001\", built from ijkplayer-k0.8.8 with the default module config: --enable-network, --enable-small, --disable-encoders/muxers, OpenSSL.\n- Names present: http, https, tcp, udp, rtp, rtsp, sdp, hls, rtmp, mpegts, mpegtsraw, flv, h264, hevc, async, cache, ijkio. Live MPEG-TS over HTTP is supported and RTSP/RTP/UDP probably are.\n- libijkplayer exposes the options infbuf, packet-buffering, framedrop, max-buffer-size, min-frames, first-high-water-mark-ms, start-on-prepared, sync-av-start, mediacodec, mediacodec-hevc, mediacodec-all-videos and opensles.\n- ijk defaults are packet-buffering=1, high-water marks 100 ms to 1 s to 5 s, a 15 MB max buffer and infbuf=0, which typically gives about 1-5 s of latency that grows after Wi-Fi stalls and never catches up unless framedrop/infbuf is set. These options cannot be set from DLNA.\n- The ijk example app defaults to software decoding (MediaCodec off unless enabled in its settings). Whether the cast app or IjkPlayer demo turns mediacodec on is unverified: their prefs live in /data, and the shell is uid 2000 (no root).\n- Software H.264 at 720p30 on 4x A53 at 1 GHz is borderline; 720p60 will not work.\n\n4. com.hisilicon.miracast (V5, libsink_jni, libsinkplayer, libhiwfd, libwfds): the current Miracast sink. Not opened, as instructed.\n\n5. Not installed: VLC, Kodi or any general network player apart from the two ijk copies, and no browser was found in the package grep. Netflix and YouTube TV are installed.\n\nMVP verdict:\n- Zero new code on the projector is possible but weak. The laptop would serve a live, unbounded MPEG-TS (H.264 plus AAC) over HTTP chunked transfer. It would then either act as a UPnP control point (SSDP M-SEARCH, then SetAVTransportURI and Play) against com.newlink.cast after the user opens the app, or start the ijk VideoActivity with `adb am start`.\n- This is good enough to A/B-test picture quality, i.e. whether a clean 720p encode removes the 1-3 s \"refinement\" after cuts. It is not a good final receiver.\n- DLNA renderers often expect finite Content-Length/duration and a matching DLNA.ORG_PN. The cast app's SinkProtocolInfo is set from Java and was not visible (only MPEG4_P2_SP_AAC and MPEG_PS_PAL strings were found), so a live TS may be rejected or treated as a file.\n- Other drawbacks: latency of several seconds that drifts, software decoding unless mediacodec is enabled, no control over buffering, and an app that must be opened by hand.\n- The AirPlay mirroring receiver in libNewCast is another zero-code path, but it needs a third-party Windows AirPlay sender and offers no rate control. Not recommended.",
  "custom_receiver": "Recommended: a pure-Java APK built without Gradle, like the existing launcher build.sh, using android-35 android.jar with minSdk 31 (the device is API 31). The Java SDK covers everything needed: MediaCodec, SurfaceView, Socket/DatagramSocket, AudioTrack, NsdManager. A Rust-only receiver is not practical:\n- The armv7-musl target cannot link libmediandk.so (AMediaCodec), which needs bionic.\n- A Rust JNI library would need the armv7-linux-androideabi target, which needs the NDK linker (not installed).\n- Keep Rust on the laptop and Java on the device.\n\nDesign:\n- Activity: fullscreen, FLAG_KEEP_SCREEN_ON, a single SurfaceView. Ask for the 60 Hz mode (preferredDisplayModeId set to the 60 Hz mode from Display.getSupportedModes(); SF currently idles at 15 Hz), or call Surface.setFrameRate(srcFps, FRAME_RATE_COMPATIBILITY_FIXED_SOURCE). Use a leanback launcher entry, or start it from the existing pixaos launcher.\n- Transport: one TCP connection that the receiver listens on, advertised with NsdManager (_pixacast._tcp) or a UDP broadcast beacon.\n  - Framing: [u32 len][u8 type: cfg/video/audio/ctrl][u8 flags: key][i64 pts_us][payload]. Set TCP_NODELAY on the sender.\n  - Set SO_RCVBUF to the maximum: rmem_max is 262144, and the kernel doubles it to about 512 KB, roughly 400 ms at 10 Mbps.\n  - Why TCP and not UDP: on a 2-hop 2.4 GHz phone hotspot, a lost UDP packet corrupts every P-frame until the next IDR, which is the same smearing artifact we are trying to remove. With TCP, loss becomes delay, and the sender sees the delay as send backlog.\n  - Upgrade path: UDP/RTP with NACK and periodic intra refresh, only if TCP head-of-line stalls turn out to be a problem.\n- Video decode: MediaCodec.createDecoderByType(\"video/avc\") (or \"video/hevc\"), which resolves to OMX.hisi. Configure 1280x720 with KEY_LOW_LATENCY=1, KEY_PRIORITY=0, adaptive playback (KEY_MAX_WIDTH/HEIGHT 1920x1080 so resolution can change without reconfiguring), and SPS/PPS(/VPS) as csd or BUFFER_FLAG_CODEC_CONFIG. Use the async callback mode.\n  - The encoder side must send no B-frames and should put VUI bitstream_restriction (max_num_reorder_frames=0, small max_dec_frame_buffering) in the SPS, so the hisi decoder releases each frame as soon as it is decoded.\n  - Latency target: about 1-2 frames of decode plus a 50-150 ms jitter buffer.\n- Rendering: releaseOutputBuffer(idx, renderTimeNs), scheduled against the audio clock (AudioTrack.getTimestamp), or immediately in \"live\" mode.\n  - Latency control on the receiver: if the queued frames exceed a target (for example 200 ms), render the backlog immediately or skip rendering until caught up.\n  - The sender adapts bitrate from TCP backlog plus ctrl messages the receiver sends back (queue depth, decode time, dropped count).\n- Audio: two options.\n  - Opus 48k stereo at 128-160 kbps, or AAC-LC, through MediaCodec (OMX.google.opus/aac).\n  - Raw PCM s16 48k stereo (1.536 Mbps) straight into AudioTrack: no decode, simplest.\n  - Either way, use AudioTrack PERFORMANCE_MODE_LOW_LATENCY with a jitter buffer of about 60-120 ms. Audio is the master clock.\n  - Note the audio HAL plus audioserver already use about 40% of one core while YouTube plays.\n- CPU budget: the Java path is socket read, copy into the codec input buffer, and queue. At 10 Mbps that is under 5% of one A53. Avoid per-pixel work, GL shaders and Java-side scaling. Video goes to the overlay plane, so no Mali-450 composition is involved.\n- Memory: decoder buffers are vendor-allocated (allocate quirk), the app heap stays under 30-50 MB, and the APK is tiny. With MemAvailable at about 185 MB and swap already in use, keep the app in the foreground to avoid the low-memory killer, and do not run YouTube at the same time.\n\nRisks:\n- The hisi OMX decoder may hold frames despite low-latency. Measure glass-to-glass latency and check that the reorder-free VUI helps.\n- The quirks and vendor colour format 0x2f only matter if we ever read output buffers; Surface output avoids this.\n- SurfaceFlinger idle refresh at 15 Hz. Likely irrelevant for the overlay plane, but request 60 Hz anyway.\n- adb install of the APK is needed later. That is a device change, not allowed in this read-only pass.\n- The 2.4 GHz hotspot (see network) is the dominant risk to smoothness. The decoder and CPU are not the bottleneck.",
  "network": "Current link (from cmd wifi status, bounded): connected to the phone hotspot \"<hotspot-ssid>\", BSSID <bssid>, at 2462 MHz (2.4 GHz channel 11).\n- Wi-Fi standard 6 (802.11ax), security type 4.\n- RSSI -44 to -46 dBm; /proc/net/wireless link quality 64.\n- Link speed 103-129 Mbps (Tx 103, Rx 86), with the maximum supported Tx/Rx 143 Mbps, i.e. 1x1 HE20 MCS11 on 2.4 GHz.\n- IP <projector-ip>/24. The metered hint is true.\n\nInterference and load:\n- The scan saw 55 11ax networks.\n- Bluetooth is active (com.android.bluetooth about 10% CPU), and the AIC8800 is a combo chip (aic_btusb), so BT/Wi-Fi coexistence on 2.4 GHz cuts airtime.\n- Laptop-to-projector traffic goes through the phone AP: two transmissions on the same channel, so roughly half the airtime.\n- adb pull speed over this link was 1.2-1.9 MB/s (about 10-15 Mbit/s). adb is a pessimistic measure, but it suggests keeping video at about 4-10 Mbps.\n\nChip: aic8800_fdrv plus aic_load_fw plus aic_btusb kernel modules; wlan0 is on the USB bus. 5 GHz is supported: dumpsys wifi logs list 5 GHz BSSIDs seen in scans and filtered only for low RSSI (-78 to -83). Switching the hotspot to 5 GHz (a user action on the phone) would give much more airtime and less interference.\n\nSocket limits (/proc/sys/net):\n- core: rmem_max 262144, rmem_default 212992, wmem_max 262144, wmem_default 212992, netdev_max_backlog 1000.\n- ipv4: udp_mem 12039 16053 24078 pages, udp_rmem_min 4096, tcp_rmem 4096 / 1048576 (1 MB) / 2097152 (2 MB).\n- An app can set SO_RCVBUF up to 256 KB (effective about 512 KB). TCP autotuning goes up to 2 MB.",
  "recommendation": "Step 0, quality A/B test with no new projector code (optional, later and with permission):\n- On the laptop, serve a 720p H.264 High stream with no B-frames as live MPEG-TS over HTTP. Encode it with a generous VBV, for example 6-8 Mbps average with a 1 s buffer, so scene cuts get enough bits.\n- Play it with the existing ijkplayer. Either `am start` the IjkPlayer demo or cast-app VideoActivity (VIEW, http, video/*), or act as a UPnP control point against com.newlink.cast after the user opens it (SetAVTransportURI plus Play).\n- This only shows whether a clean 720p encode removes the post-cut refinement. Expect 1-5 s of drifting latency, possibly software decoding, and the DLNA renderer may reject an unbounded stream. Do not build on it.\n\nMain path, the PixaCast receiver: a pure-Java APK of a few hundred lines.\n- One TCP stream with a custom framing.\n- MediaCodec using OMX.hisi.video.decoder.avc (or hevc) with KEY_LOW_LATENCY, rendering to a SurfaceView, which lands on the overlay video plane.\n- Audio as Opus/AAC through MediaCodec, or raw PCM, into a low-latency AudioTrack used as the master clock.\n- A small jitter buffer (50-150 ms video, 60-120 ms audio) with catch-up by skipping renders.\n- A control back-channel reporting queue depth and drops, which drives the sender's tunable rate control.\n- Request 60 Hz on the window.\n\nSender constraints the receiver imposes:\n- 1280x720 native, since the panel is 1280x720 and this avoids scaling.\n- 30 or 60 fps.\n- H.264 High/Main or HEVC Main, no B-frames, and SPS VUI with max_num_reorder_frames=0.\n- IDR only on demand or with long GOPs, plus repeat SPS/PPS. Intra-refresh is optional.\n- 4-10 Mbps on the current 2.4 GHz hotspot; up to 20-40 Mbps if the hotspot moves to 5 GHz.\n- The decoders allow up to 50 Mbps and 1080p60, so the decoder is never the limit; Wi-Fi airtime is.\n\nRisks, ranked:\n1. The 2.4 GHz two-hop hotspot on a crowded channel 11 with BT coexistence. This is the main source of stalls. Fix it by moving the hotspot to 5 GHz (the AIC8800 supports it) and by adapting the sender bitrate.\n2. Hidden frame holding inside the hisi OMX decoder. Measure it; mitigate with reorder-free VUI and KEY_LOW_LATENCY.\n3. Memory pressure (about 185 MB available, swap in use). Keep the receiver in the foreground and do not run it alongside YouTube.\n4. Installing the APK needs adb install. That is outside this read-only pass.\n5. The device is actually Hi3751V553, per the build fingerprint, not V350. This does not change the codec facts above.\n\nLocal copies of the analysed data are in <scratch>: mediaplayer.txt, the pkg_*.txt files, and libs/ (the pulled cast-app .so files)."
 }
}
```
