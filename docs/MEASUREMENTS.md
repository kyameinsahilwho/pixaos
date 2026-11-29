# Measurements

Everything here was measured on one Zebronics PixaPlay 72 Plus (Newlink LT6XX board, HiSilicon Hi3751V553,
4x Cortex-A53 in 32-bit mode, Mali-450 GPU, 1 GB RAM, 1280x720 panel, Android 12 `userdebug`) and one
Windows 11 laptop (Intel i5-1240P, Iris Xe, Intel Quick Sync), on 2026-11-29/30. The raw device dumps are
not published; the numbers below are copied from them. Each section says what was *not* controlled.

## 1. System tuning (RAM manager, background apps, boot tweaks)

Collected with [`tools/bench.sh`](../tools/bench.sh): the **stock** Newlink launcher is driven with a fixed
D-pad sweep (12 right, 12 left, down, 6 right, up), then `dumpsys gfxinfo`, `/proc/meminfo`, PSI and the
event log are read.

| Metric | Before (stock) | After (PixaOS tuning) | Change |
|---|---|---|---|
| `MemAvailable` | 194,996 kB | 231,880 kB | **+36.9 MB (+19%)** |
| `MemFree` | 277,288 kB | 169,792 kB | lower: the vendor's periodic `drop_caches` is off, so page cache is kept |
| `SwapFree` (zram) | 335,944 kB | 387,912 kB | +51 MB |
| PSI cpu `some` avg10 / avg60 / avg300 | 8.41 / 9.10 / 16.20 | 4.94 / 3.35 / 5.17 | **about 2-3x less CPU stall** |
| PSI memory `some` avg10 / avg60 / avg300 | 1.66 / 1.48 / 1.73 | 1.67 / 2.12 / 2.29 | no improvement (slightly higher) |
| Google Play services kills (`am_kill` ... `gms`, last 4000 events) | 156 | **4** | the kill/restart loop almost stopped |
| `drop_caches` lines in the kernel log | 12 | 1 | |
| Launcher janky frames | 17 of 589 (2.89%) | 7 of 258 (2.71%) | about the same |
| Launcher frame time p50 / p90 / p95 / p99 | 14 / 14 / 16 / 19 ms | 14 / 15 / 16 / 20 ms | **no change** |
| "Slow issue draw commands" | 16 | 5 | |

What this shows: the tuning frees RAM and almost stops the Google Play services kill/restart loop (at idle on the
stock setup, `com.google.android.gms.persistent` alone used about 55% of one core). It does **not** make the stock launcher's frames faster: its frame times are
bound by the Mali-450, which is why PixaOS ships its own launcher instead of tuning the stock one further.

Not controlled (my own measurement mistakes, named): "before" was taken 39 minutes after boot and "after"
6 minutes after a fresh boot, so the PSI averages are not from equal conditions; the two runs rendered a
different number of frames (589 vs 258); each was run once. Treat the CPU numbers as a direction, not a
precise ratio. The memory and kill-count numbers are large enough not to depend on this.

## 2. PixaOS launcher

- Pure-Java APK, no Gradle, no libraries: **80 KB** (`pixaos-launcher-v1.0.0.apk`).
- Frame times of the PixaOS launcher were not captured with the same benchmark, so there is no
  before/after table for it. That is on the not-tested list in the README.

## 3. PixaKeystone: what was wrong with the vendor keystone

Found by fitting a pinhole model to the quad the vendor had applied, reading the vendor config and
disassembling the sensor library (details in [`keystone_design.md`](keystone_design.md)):

- **The vendor's maths was not the bug; its inputs were.** The trapezoid on the wall was a manual 3D offset
  (`persist.newlink.autokeystone_yaw=8`, `_pitch=-2`) left in place with auto keystone switched off
  (`vendor.zy.power.aks.level=2`). The fitted model reproduces the applied quad with a squared error of
  2e-7, at a diagonal FOV of 40 degrees (the vendor ini says 43).
- **Yaw cannot be measured on this hardware.** The only sensor is a gravity-only 3-axis accelerometer
  (LIS2DOC); there is no gyro, ToF or camera. The vendor config also disables horizontal and rotary
  correction (`HORIZONTAL_EN=N`, `ROTARY_EN=N`). PixaKeystone measures pitch and roll and gets yaw from a
  one-time "square it" step with the remote.
- **The vendor ignores lens offset**, which mainly distorts the aspect ratio: at 20 degrees of pitch a
  centred model on a 100%-offset lens gives 1.65:1 instead of 1.78:1. It also shrinks the result to about
  92.5% (linear) of the largest rectangle that fits.
- **Writing the keystone props does not move the picture.** Verified on the device: writing
  `persist.sys.keystone.positions` alone leaves the warp unchanged (the props are only the service's
  record). The vendor call `CusEx.setNativeKeystone(int[8])` moves it, which is why PixaKeystone ships a
  small Java bridge (`ksbridge.dex`).
- Build and tests: static armv7 musl binary, **574 KiB**, no NDK; **59 host tests pass**, including an
  independent physical simulator that checks the wall image is a gravity-aligned 16:9 rectangle.

## 4. PixaCast (laptop to projector, 720p H.264 over TCP)

### On the projector (2026-11-30, laptop Mobile Hotspot, PixaCast Windows app + PixaOS receiver)

| Check | Result |
|---|---|
| Live cast, 15 s | 29-31 fps rendered, projector jitter buffer 183-226 ms, RTT 2-9 ms, 2 late frames |
| Stop from the laptop | sender sends BYE and exits **110 ms** later; projector returns to the PixaOS home screen |
| Discovery | the projector's ANNOUNCE arrives in 164-187 ms per UDP round |

### Sender, measured on the laptop against the reference receiver (`refrecv`, localhost)

| Check | Result |
|---|---|
| Native sender, default (H.264 720p30, 8 Mbps target, 27 s) | refrecv **PASS**: 808 access units, 7 IDR, 5.72 Mbps average, 0 late, 0 stalls, audio 100% of wall time with 0 discontinuities |
| Sender CPU | 9.7% of one core on average (0.6% of the 16-thread i5-1240P); capture, scaling and encoding run on the GPU |
| Encoder latency (input to output) | about 42 ms at 30 fps, about 25 ms at 60 fps |
| Capture to send | max 76.9 ms in the default run |
| Keyframe on request (`REQ_IDR` to KEY sent) | 53-77 ms at 30 fps, 31-48 ms at 60 fps (the ffmpeg-restart prototype took 330-950 ms) |
| A/V alignment at the source | median +2.9 ms (flash + beep test) |
| Output | H.264 High, 1280x720, no B-frames, BT.709 limited range; the receiver's stream is bit-identical to what was sent |

### Why it looks cleaner than Miracast after a scene cut (laptop-side simulation)

The real Miracast bitstream cannot be captured, so a **Miracast-like control** was encoded with the same
encoder and a tight low-delay VBV, at about the same bitrate (6 Mbps), from a 900-frame test clip with 14
hard cuts (fractals, cellular automata, noise, slides with small text). SSIM is against the source.

| Encode | Mean bitrate | Median SSIM (all frames) | First frame after a cut: lowest SSIM | Cuts whose first frame is below SSIM 0.9 |
|---|---|---|---|---|
| Miracast-like, 1080p (what the stock sink asks for) | 5.97 Mbps | 0.9945 | 0.019 | 7 of 14 |
| Miracast-like, 720p (what PixaStream asks for) | 5.98 Mbps | 0.9946 | 0.006 | 5 of 14 |
| **PixaCast profile, 720p** (Quick Sync through ffmpeg, scene-cut IDR, generous VBV) | 5.86 Mbps | **0.9964** | **0.974** | **0 of 14** |
| PixaCast native sender, live screen capture of the same clip, received by `refrecv` (13 cuts) | 5.75 Mbps | 0.994 | 0.851 | 1 of 13 |
| PixaCast ffmpeg sender (`ffsender`), same live test (13 cuts) | 6.31 Mbps | 0.9933 | 0.920 | 0 of 13 |

At the same average bitrate, a Miracast-style encoder starves the first frames after each cut (the
"refines over 1-3 seconds" smear); asking for 720p helps text-heavy cuts (small-text slide: 0.306 at 1080p,
0.984 at 720p) but not busy content. PixaCast gives each cut enough bits: the ffmpeg path puts an I-frame on
every cut, and the native sender (the Intel Media Foundation encoder has no scene-cut I-frames) relies on a
1 s VBV, which is why its worst cut is lower. The live rows include real screen capture and pacing, so
they are not frame-exact equivalents of the file encodes.

## 5. PixaStream (Miracast sink advertises 720p30)

No on-device numbers. The patch and its checks are described in
[`../pixastream/README.md`](../pixastream/README.md); the simulation above is the only quality evidence.
