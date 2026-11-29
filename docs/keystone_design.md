# PixaKeystone design

> Design notes and review written while building PixaOS (2026-11-29), kept for the reasoning and the measurements. The implementation changed in places; the component docs (rust/pixakeystone/README.md) describe what was actually built. Device-specific identifiers (IP addresses, network names, local paths) were replaced with placeholders such as `<projector-ip>` and `<scratch>`; files under `<scratch>` were working files and are not part of this repository.

# PixaKeystone design: auto keystone for the Zebronics PixaPlay 72 Plus (Hi3751, LIS2DOC accelerometer)

All local work for this design was read-only. I only pulled two libraries from `/vendor/lib`, read `init.bigfish.rc` and read props. The reference model and evidence files are under `<scratch>/keystone/design/`:
- `ksmodel.py`: the reference geometry, written to be ported 1:1 to Rust.
- `fitvendor.py`: fits the vendor's current quad.
- `examples.py`: test vectors and error sensitivities.
- `libs/libhi_msp.so`, `libs/libhi_common.so`: pulled from the device.
- `lis_init.txt`, `lis_syms.txt`: disassembly of the sensor library's init.

## 0. Root cause and strategy

**The vendor's math is not what is broken; its inputs are.** I fitted my pinhole model to the quad currently applied (`99,670|1229,692|105,59|1222,27`):
- It reproduces the shape almost exactly (squared error 2e-7) with pitch -2, yaw -8 (my sign convention), centred principal point and a diagonal FOV of 40°.
- It does not need the ini's 43°.
- The vendor shrinks the result to about 92.5% (linear) of the largest possible rectangle.

So the trapezoid on the wall right now is the manual 3D offset the user set by hand (`persist.newlink.autokeystone_yaw=8`, `_pitch=-2`), with auto keystone off (`aks.level=2`). On top of that:
- Yaw can never come from the sensor.
- The vendor ignores lens offset, which mainly distorts the **aspect ratio**: at 20° pitch, a centred model on a 100%-offset lens gives 1.65:1 instead of 1.78:1.
- The vendor's sensor zero point (pitch bias about -12°) is unverified.

**Quick interim fix (needs the user's OK, it is a write):** set manual yaw and pitch to 0, or use the vendor FourPoint reset. If the projector is square to the wall, that alone gives a rectangle.

**PixaKeystone strategy:**
- Our own exact projective model with measured optics (fx, fy, cx, cy).
- Our own accelerometer reads and calibration for pitch and roll. Roll is corrected too.
- Yaw comes from a remote-driven "square it" wizard and is stored.
- The result is the largest inscribed 16:9 rectangle (exact LP).
- Corners are written through the vendor's own atomic API, `CusEx.setNativeKeystone(int[8])`, so graphics, video and the middleware record stay consistent.
- The vendor's auto keystone is neutralised so the two never fight.

## 1. Architecture and file layout

```
rust/pixakeystone/
  Cargo.toml                 std only, no crates.io; release profile as in pixahello (opt z, lto, panic=abort, strip)
  .cargo/config.toml         copy of pixahello (armv7-unknown-linux-musleabihf, rust-lld, crt-static)
  src/main.rs                CLI dispatch
  src/hi_i2c.rs              /dev/hi_i2c ioctl (extern "C" ioctl from static musl; no libc crate)
  src/accel.rs               LIS2DW12-class (0x44) + LIS2DH/SC7A20-class (0x11/0x33) register maps, probe, read
  src/attitude.rs            sensor->projector frame, pitch/roll, window statistics
  src/geometry.rs            K, R, homography, inscribed-rect LP, validation, forward check
  src/vendor.rs              snapshot / neutralise / restore vendor keystone state (via bridge + setprop)
  src/apply.rs               backends: Bridge(setNativeKeystone) primary, APS per-corner fallback; convention detect
  src/bridge.rs              spawn app_process one-shot or a persistent "server" child (wizard mode)
  src/props.rs               getprop/setprop via /system/bin (spawned; rare)
  src/config.rs              key=value parse + atomic write (tmp, fsync, rename)
  src/daemon.rs              state machine, poll() loop, abstract unix socket "@pixaks", watchdog, evdev hotkey watch
  src/logx.rs                /data/local/pixaks/pixaks.log, 64 KiB x2 rotation, event-only (never per poll)
  tests/geometry.rs          vectors from section 2.6 + vendor-fit regression
  bridge/src/com/pixaos/ks/Bridge.java
  bridge/build_bridge.sh     javac --release 11 -cp android-35.jar:HitvShare.jar(pulled) -> d8 -> pixaks-bridge.dex
  tools/ksmodel.py           the reference model (copy from scratchpad design dir)
  install.sh                 adb push to /data/local/tmp, then root copy into /data/local/pixaks (run only when allowed)
```

Device layout under `/data/local/pixaks/` (root 0755; config files 0644):
- `pixaks`: the binary.
- `pixaks-bridge.dex`
- `pixaks.conf`: optics, calibration, policy.
- `state.conf`: last applied angles, corners, g vector and timestamp.
- `vendor_snapshot.conf`: taken once, before the first neutralise.
- `pixaks.log`, `pixaks.pid`
- `disabled`: kill switch; if this file exists, nothing runs at boot.

CLI (one binary):

| Command | What it does |
|---|---|
| `status [--json]` | Raw g, pitch/roll, config, applied corners, vendor state, daemon pid, last error |
| `probe` | Read-only: WHO_AM_I, address, CTRL1/CTRL2/CTRL6/STATUS, 50-sample noise and data freshness |
| `read [--hz 10 --n 100]` | Stream filtered pitch/roll and std |
| `bridge-check` | getNativeKeystone versus the positions prop, detects the native corner convention |
| `calibrate-level [--secs 3]` | Store g0 |
| `calibrate-axis` | Optional; nose raised 5–15°; stores z axis |
| `set-optics --distance-cm D --width-cm W --height-cm H --lens-cm h --bottom-cm yb --top-cm yt` | Or `set-optics --throw TR --offset-pct P`, or `set-optics --fov-diag deg` |
| `set-optics2 --d1 --w1 --d2 --w2` | Two-distance method, independent of pupil position |
| `compute [--pitch --roll --yaw]` | Dry run: prints GL corners plus a forward check (wall aspect, edge ratios) |
| `apply [--pitch --roll --yaw] [--dry-run]` | One-shot correction from the sensor or from overrides |
| `trim yaw\|pitch\|roll <±deg>` and `trim reset` | Adjust and re-apply (used by the wizard) |
| `fix-from-measure --top cm --bottom cm --left cm --right cm` | Newton solve of trims from tape measurements |
| `vendor-off` / `vendor-restore` | Neutralise the vendor keystone / restore it from the snapshot |
| `off` | Identity quad `0,720\|1280,720\|0,0\|1280,0`; `enabled=0` |
| `on` | Enable auto again |
| `revert` | Vendor snapshot quad plus vendor state |
| `daemon [--detach]` | Run the daemon |
| `ctl <line>` | Send one line to the running daemon over the socket |

## 2. Geometry

### 2.1 Frames
- **Panel:** image coordinates (u right, v down, origin top-left), W=1280, H=720. The `persist.display.720p=true` graphics space; confirm the native size matches (A8).
- **Projector:** x right, y down, z along the optical axis.
- **World/wall:** X right, Y down (gravity), Z along the wall normal. The wall is assumed vertical.

### 2.2 Model
- `K = [[fx,0,cx],[0,fy,cy],[0,0,1]]`
- `R = Ryaw(ψ)·Rpitch(θ)·Rroll(φ)`, where:
  - `Rpitch(θ) = [[1,0,0],[0,c,-s],[0,s,c]]` (+θ = nose up)
  - `Ryaw(ψ) = [[c,0,s],[0,1,0],[-s,0,c]]` (+ψ = nose right)
  - `Rroll(φ) = [[c,-s,0],[s,c,0],[0,0,1]]` (+φ = right side down)
- Panel to wall homography: `Hpw = R·K⁻¹`. A wall point is `(X,Y) = (h1·p / h3·p, h2·p / h3·p)` with `p = (u,v,1)`. Require `h3·p > 0` for all 4 corners; otherwise clamp the angles.
- `Q_i = Hpw(c_i)` for the panel corners (0,0),(W,0),(W,H),(0,H). This quad is convex.

### 2.3 Largest inscribed 16:9 rectangle (exact)
- Variables `(x0, y0, h)`, with `w = a·h` and `a = 16/9`. The rectangle is axis-aligned on the wall (gravity-aligned).
- For each quad edge (inward half-plane `n·p ≤ b`) and each rectangle corner `(sx, sy) ∈ {±1}²`:
  `nx·x0 + ny·y0 + (nx·sx·a/2 + ny·sy/2)·h ≤ b`
  That gives 16 linear constraints. Maximise h.
- Solve by vertex enumeration: C(16,3)=560 3×3 solves, about 10 µs.
- Tie-break: the centre closest to the quad centroid.
- Optional `scale` setting (default 1.0, e.g. 0.98 to leave a margin) shrinks about the rectangle centre.

### 2.4 Destination corners
- `d_i = Hpw⁻¹·(X_i, Y_i, 1)`, dehomogenised to `(u_i, v_i)`.
- GL output (y up, order TL,TR,BL,BR): `x = u`, `y = H − v`.
- Round to the nearest integer and clamp to [0,1280]×[0,720].
- Because a homography is fixed by 4 point pairs, content is mapped with no distortion (a pure scale plus translation), provided the compositor does a perspective-correct warp (A6).
- Forward check, run on every apply: re-project the rounded corners and require on-wall aspect = 1.7778 ±0.3% and opposite edges equal within ±0.3%. Otherwise refuse the apply.

### 2.5 Optics
**Primary: tape measurement.** The projector is level and square to the wall, correction is off (identity), and the projected image is H_img tall.
- `fx = 1280·D / W_img`
- `fy = 720·D / H_img` (also checks for square pixels)
- `cy = 720·(y_top − h_lens) / (y_top − y_bot)` (v measured down; `cy > 720` means more than 100% offset)
- `cx = 640` unless a lateral offset is measured the same way.

**Precise f (two distances):** move the projector back by a measured ΔD; then `fx = 1280·ΔD / (W2 − W1)`, independent of where the lens's projection centre sits.

**Defaults if nothing is measured:**
- Vendor-fit value: f = 2018 px (40° diagonal, throw ratio 1.58).
- Ini value: 43° diagonal gives f = 1864 px (throw ratio 1.456).
- `cy = 360`. Flag the result as unmeasured in `status`.

The FOV conversion is `f = hypot(W/2, H/2) / tan(FOVdiag/2)`, and from throw ratio `f = W·TR`.

### 2.6 Test vectors
All with f = 1863.7, cx = 640; output in GL, order TL|TR|BL|BR. The forward check gives 1.0000 for both edge ratios and 1.7778 aspect in every case.

| pitch | yaw | roll | cy | Corners |
|---|---|---|---|---|
| 10 | 0 | 0 | 720 | `40.2,720.0\|1239.8,720.0\|0.0,59.2\|1280.0,59.2` |
| 10 | 0 | 0 | 360 | `40.2,720.0\|1239.8,720.0\|0.0,35.1\|1280.0,35.1` |
| 15 | 0 | 2 | 720 | `36.1,679.4\|1199.7,720.0\|0.0,51.9\|1280.0,96.6` |
| −8 | 5 | 0 | 720 | `30.6,720.0\|1280.0,694.1\|62.0,0.0\|1248.8,14.1` |

Vendor regression: f = 2017.5, cy = 360, pitch −2, yaw −8 gives the vendor's quad shape ratios (0.919, 0.0194, −0.0288, 1.012).

### 2.7 Sensitivities (from `examples.py`)
- 1° pitch error: top/bottom width off by 0.68% (about 9 px).
- 1° yaw error: left/right height off by 1.2%.
- f 8% low: 0.6% width error at 10°, 1.2% at 20°.
- Ignoring a 100% lens offset: aspect 1.72 at 10°, 1.65 at 20°.

So in order of importance: calibration and trims, then f, then cy.

### 2.8 Yaw (not measurable on this hardware)
- `yaw_deg` is stored and comes only from the wizard (LEFT/RIGHT until the left and right edges are equal) or from `fix-from-measure`.
- It is combined exactly with the live pitch and roll in R.
- Policy `yaw_policy=keep` (default): keep it across moves. If a move larger than 5° is detected, the next wizard open shows a "re-square sideways?" hint. The alternative policy `reset_on_move` sets yaw to 0 after such a move.
- Trims: `pitch_trim_deg` and `roll_trim_deg` are added to the sensor angles. They absorb residual accelerometer zero error, a non-vertical screen, and a chassis that is not parallel to the optical axis.
- `fix-from-measure` uses 1-D Newton per axis on the forward model: it finds the Δpitch whose predicted top/bottom ratio matches the measured one, and the same for yaw (left/right) and roll (bottom-edge slope).

## 3. Sensor access, filtering and calibration

### 3.1 I2C access (derived from `HI_UNF_I2C_Read`/`HI_UNF_I2C_Write` in `libhi_msp.so`)
- `open("/dev/hi_i2c", O_RDWR)`
- `ioctl(fd, 0x40204001 /*READ*/ or 0x40204002 /*WRITE*/, &s)` with:
  ```
  #[repr(C)] struct HiI2c {
      bus: u32,            // 4
      dev_addr: u8,        // 8-bit form
      _p: [u8; 3],
      reg_addr: u32,
      reg_addr_count: u32, // 1
      data: u64,           // user pointer zero-extended
      len: u32,            // ≤ 1024
      _pad: u32,
  }                        // 32 bytes
  ```
- Bus number must be below 16.
- The vendor's `LIS2DOC_Is_Me` reads register 0x0F at addresses 0x31 and 0x33 and expects 0x44. That is the ST LIS2DW12 WHO_AM_I value, so "LIS2DOC" is a LIS2DW12-class part (the ini's SC7A20TR name is stale).
- Probe order: try 0x30, 0x32, 0x31, 0x33.

### 3.2 Registers (LIS2DW12 map)
- OUT_X_L..OUT_Z_H at 0x28–0x2D, read as a 6-byte burst (IF_ADD_INC defaults to on). Data is 14-bit left-justified; scale does not matter because the vector is normalised.
- STATUS 0x27 (DRDY bit 0), OUT_T 0x26 (temperature).
- CTRL1 0x20 and CTRL6 0x25 are read only. **Never write configuration while the vendor owns the chip** (A3).
- If WHO_AM_I is 0x11 or 0x33, use the LIS2DH/SC7A20 map instead (burst read address 0xA8).
- At probe time, confirm the burst read by comparing it with single-byte reads.

### 3.3 Attitude
- Calibration stores `g0` (unit vector, sensor frame, projector level) and optionally `z_axis`.
- Frame:
  - `y_p = g0`
  - `z_p = −normalize(g1 − (g1·y_p)·y_p)`, where g1 is taken with the nose raised. Without `calibrate-axis`, use the ini mapping (+X/+Y/−Z), with the sensor's forward axis made orthogonal to `y_p` (Gram-Schmidt).
  - `x_p = y_p × z_p`
- For each window: `g` = normalised mean of unit vectors, then `gp = (g·x_p, g·y_p, g·z_p)`.
- `θ = atan2(−gp_z, hypot(gp_x, gp_y)) + pitch_trim`; `φ = atan2(gp_x, gp_y) + roll_trim` (consistent with R above).
- Limits: |θ| ≤ 35°, |φ| ≤ 15°, |ψ| ≤ 30°. Clamp and log.

### 3.4 Filter, hysteresis and state machine (poll()-driven, single thread)
- **IDLE:** one burst read every `idle_poll_ms=1000`. Reject the sample if ||a| − 1g| > 0.08 g (shake). Keep an IIR (α = 0.3).
  - Move detected when the angle between the IIR vector and `g_applied` exceeds `move_threshold_deg=0.6`, **and** the change happened within the last 5 s (compare with the value 5 s ago).
  - Slow drift (temperature, up to about 0.35° over warm-up) therefore never re-warps.
- **MOVING:** 10 Hz reads, 1.5 s ring buffer.
  - Stable when std(θ) and std(φ) are both below 0.08° **and** the mean moved less than 0.15° versus the previous window.
  - If it never settles within 20 s (vibration): use the 3 s median if its spread is below 0.5°; otherwise go back to IDLE without changing anything.
- **APPLY:** only if |Δθ| or |Δφ| versus the applied value is above `apply_hysteresis_deg=0.25`. Then compute, validate, write, save `state.conf`, set `g_applied`, return to IDLE.
- **Video:** read `/proc/msp/vfmw_vpp`, mode 444, using the vendor's regex `receive\(try/OK\):\s*\d+/(\d+)`. If the counter is increasing, a video is playing; defer an apply unless the move is larger than 3° (`defer_during_video=1`).
- **I2C errors:** exponential back-off from 1 s to 30 s, quad untouched.

### 3.5 Calibration steps
- **`calibrate-level`:** the projector stands on a surface checked with a phone spirit level on its top (both axes ≤ 0.2°). Take 3 s of samples, require std < 0.05°, store g0 and OUT_T. Wizard trims are reset to 0.
- **`calibrate-axis` (optional):** put about 1 cm under the front feet (5–15°) and record g1. The step aborts if the tilt is under 4° or the roll component is above 30% of the tilt.
- Store `mounting_mode` (`persist.sys.mountingmode`) and `fac_flipmode` with the calibration. If either changes, auto mode refuses to run and `status` says to recalibrate (A14).

## 4. Turning off the vendor auto keystone

Run once by `vendor-off` and again by the daemon at boot if the state drifts.

1. **Snapshot** (first time only) into `vendor_snapshot.conf`:
   - `persist.sys.keystone.*`, `persist.hisi.keystone.*`, `persist.newlink.autokeystone_*`, `vendor.zy.power.aks.*`
   - `getNativeKeystone`, `getAutoKeystoneIntercepted`, `getAutoKeystone(float[3])`
2. `CusEx.interceptAutoKeystone(2)`: sensors are ignored at the level gate.
3. `CusEx.triggerSensorsMission(0)` (DefaultAwareness). Use `abortSensorsMission` (cmd 0xF140, present in the API) if (A13) shows events still flowing.
4. Zero the manual 3D values so the vendor cannot re-apply them at boot:
   - `AdvancedPictureSetting.setPitchKeystone/setYawKeystone/setRollKeystone(0)` (ids 0x32/0x33/0x31)
   - `setprop persist.newlink.autokeystone_pitch/yaw/roll 0`
   - `autokeystone_onoff 0`
   This causes one identity flash; our quad is written immediately after.
5. Do not touch `vendor.zy.power.aks.ver_en`, `hor_en` or `rot_en` (not needed).

`vendor-restore` reverses this from the snapshot.

## 5. Applying the corners

### 5.1 Why the vendor API
SurfaceFlinger writes `persist.sys.keystone.positions` itself (`saveKeystonePosition`) and redraws on the HIDL callback `IHwComposerExSfCallback.onUpdateKeystonePosition`. So a bare setprop most likely does **not** redraw. The primary path is therefore the vendor chain: `KeystoneHal::updateNative` → HWC `updateKeystonePosition` → SurfaceFlinger, plus `convertToVideoNative` for the video plane.

### 5.2 Bridge
`/system/lib/libhi_tv_jni.so` is on the system side, and HitvShare is a shared library, not on the boot classpath. Invocation:

```
CLASSPATH=/data/local/pixaks/pixaks-bridge.dex:/system/framework/HitvShare.jar:/system/framework/HitvManager.jar \
  /system/bin/app_process /system/bin com.pixaos.ks.Bridge <cmd> [args]
```

Core of the Java side:

```java
CusEx c = HitvManager.getInstance().getCusEx();
int[] p = new int[8];
// get-native:    c.getNativeKeystone(p)
// set-native ..: c.setNativeKeystone(p)
// vendor-off:    c.interceptAutoKeystone(2); c.triggerSensorsMission(0);
//                AdvancedPictureSetting setPitch/Yaw/RollKeystone(0)
// uncalib:       c.getAutoKeystoneUncalib(new float[6])
// server:        read stdin lines, reply "OK ..." / "ERR ..." (wizard mode, exits after 60 s idle)
```

Call `Looper.prepareMainLooper()` first if HitvManager needs one (A16). Each one-shot call costs about 1 s and about 25 MB briefly, which is fine because applies are rare. The wizard uses the persistent server child for fast trims.

### 5.3 Format and convention
- `setNativeKeystone(int[8])` takes `x1,y1..x4,y4` in native graphics pixels (1280×720), corner order ZY_KEYSTONE_POINT.
- `bridge-check` reads `getNativeKeystone` and matches it against `persist.sys.keystone.positions` (`x,y|x,y|x,y|x,y`, integers, TL|TR|BL|BR, y up, range 0..1280 / 0..720) under all 4 corner orders × y-flip. It stores `native_order` and `native_y_up` and refuses to apply if no unique match is found (A5).
- After every write, read the positions prop back. It must match within 1 px, and `persist.hisi.keystone.positions` (floats, 0.001) must also change; otherwise the apply fails and the old quad stays.
- Rate limit: at most one write per 2 s, 20 per minute (the wizard is exempt). Skip the write if the integers did not change.

### 5.4 Fallback backend
Per-corner `AdvancedPictureSetting` absolute positions: X1..Y4 = 0x20..0x27, offsets 0x28..0x2F; `getXnKeystonePosition` reads back. This is 8 calls and not atomic. The last resort is setprop of both positions props plus `persist.sys.keystone.update=true`; it is only acceptable if a test shows SurfaceFlinger redraws.

## 6. Safety
- **Never black-screen.** A quad is refused (the previous one stays) unless all of these hold:
  - no NaN
  - convex and not self-intersecting, with the right orientation (TL above BL, TL left of TR)
  - every corner inside the panel
  - area ≥ 40% of the panel
  - each edge ≥ 25% of the panel dimension
  - the forward check passes
- Angle clamps as in §3.3. On sensor failure (wrong WHO_AM_I, |g| outside 0.8–1.2 g, stuck data for more than 10 s) nothing is written.
- **Recovery paths:**
  - `pixaks off` (identity quad) and `pixaks revert` (vendor snapshot)
  - launcher tile → Keystone → "Reset (full screen)"
  - wizard key 0 = identity
  - the `disabled` file stops the daemon at boot
  - the vendor's FourPoint reset still works
- **Fight protection:** every 30 s the watchdog reads the positions prop (a spawned getprop, about 3 ms). If it changed and we did not cause it, re-apply once. More than 3 foreign changes in 10 minutes means stop auto, log "vendor conflict", and show it in `status`.
- **CPU:** one ioctl per second plus about 50 µs of maths, single thread blocked in `poll()` with a timeout. Effectively 0% when idle; about 350 KB static binary and about 1 MB RSS.

### Boot start (must escape init's process-group kill)
- The hook runs via init `exec` (vendor_shell domain, blocking). Android R+ init kills the exec'd process group and cgroup when the script exits.
- So `daemon --detach` must: fork, `setsid`, `mkdir /sys/fs/cgroup/uid_0/pid_<self>` and write its pid to `cgroup.procs`, do the same for the v1 memcg (`/dev/memcg/apps/uid_0/pid_<self>` if present), fork again, write the pid file and return immediately (A11).
- Line to add to `tuning/update_after_boot.sh`:
  ```
  [ -x /data/local/pixaks/pixaks ] && [ ! -e /data/local/pixaks/disabled ] && /data/local/pixaks/pixaks daemon --detach </dev/null >/dev/null 2>&1
  ```
- At boot the daemon waits 5 s, then does `vendor-off` only if the state drifted, then applies.

## 7. Glue (launcher, socket, hotkey)
- **Socket:** abstract unix socket `@pixaks`, line protocol, SO_PEERCRED check that the uid is 0, 1000, 2000 or the launcher uid (from `/data/system/packages.list`).
  - Commands: `status`, `auto`, `trim yaw +0.5`, `trim pitch -0.2`, `trim roll +0.2`, `trim reset`, `off`, `on`, `wizard begin|end`.
  - Reply: `OK θ φ ψ corners`.
- **Launcher** (`com.pixaos.launcher`): add a `KeystoneActivity` and a "Keystone" tile.
  - Full-screen Canvas test pattern drawn at 1280×720: white 2 px border, 16×9 grid, tick marks every 5%, centre cross, one large and four corner circles (they must look round), both diagonals.
  - Keys:
    - LEFT/RIGHT: yaw ±0.5°, or ±0.1° in fine mode (OK toggles fine mode)
    - UP/DOWN: pitch trim ±0.2°
    - CH+/CH− or MENU+LEFT/RIGHT: roll trim ±0.2°
    - long-OK: "auto now"
    - 0: full screen (off)
    - BACK: save and exit
  - On-screen help text: "make left and right edges equal height · top and bottom equal width · bottom edge level".
  - Tile long-press menu: Auto now / Square-it wizard / Off.
  - Uses `LocalSocket` in the ABSTRACT namespace; no root in the app.
- **Remote keystone key:** the daemon reads `/dev/input/event0` and `event3` read-only (never EVIOCGRAB). On the vendor keystone keycode (to be identified with `getevent -lt`, A7), it waits 1 s for the vendor handling to finish and then applies ours: this is our "auto now".

## 8. Log flood fix
- The likely source is sensor events: each one is fanned out to about 15 lines across HiMW_TVService, CallbackPostEvent ×5, tv_input_hw, hdmi_cec_hw and ZYSensorsManager, and speaker or fan vibration above 0.05 g keeps them coming during video.
- Fix: stop the source (vendor mission DefaultAwareness or `abortSensorsMission`; the vendor no longer needs the sensor because PixaKeystone reads it directly).
- Measure first:
  ```
  logcat -c; <play video 10 s>; logcat -d | awk '{print $6}' | sort | uniq -c | sort -rn | head
  ```
- If the source turns out to be HiLog/libkeystone instead: `setprop persist.log.tag.<TAG> S`. Liblog on Android 11+ filters native logs with `__android_log_is_loggable`; confirm with A15.
- PixaKeystone itself logs only events to its own file, never once per poll.

## 9. Calibration and test procedure
Every write step below needs the user's go-ahead and a free screen.

### 9.1 adb, read-only checks
1. `pixaks probe`: WHO_AM_I 0x44, the address, data fresh (STATUS.DRDY toggles, LSBs vary), noise std < 0.05°.
2. `pixaks read --n 100`: plausible pitch/roll while the user tilts the unit by hand.
3. `pixaks bridge-check`: corner convention matches the positions prop.

### 9.2 Setup with writes
1. `vendor-off`: snapshot, then neutralise.
2. `apply --pitch 0 --roll 0 --yaw 0` gives identity. Then `compute --pitch 10` followed by `apply --pitch 10` as a first live warp, and check with `screencap` (the investigation showed screenshots include the warp).
3. Reboot test: is the quad kept at boot, and does the vendor overwrite it?
4. Video test: play a video and check the video plane follows (`persist.hisi.keystone.positions` updated).

### 9.3 Calibration with the remote and a tape measure
1. Projector on a level surface, checked with a phone level, aimed roughly square at the wall: `pixaks calibrate-level`.
2. Optics with correction off:
   - measure D (from the lens), the image width and height, the lens height, and the image bottom and top heights from the floor
   - run `set-optics ...`
   - optionally move back by ΔD and run `set-optics2`.
3. Wizard: square the image with LEFT/RIGHT (yaw) and fine-tune UP/DOWN. If calibration and optics are right, the yaw ends near the real angle and the pitch trim stays within ±0.3°.
4. Optional `calibrate-axis` with a front shim.

### 9.4 Acceptance tests (tape plus the grid)
For each pose (nose +10° with a book under the front, −5° with a shim at the back, roll 3° with a shim on one side, yaw about 10° sideways), let the daemon settle for about 2 s, then check:
- top width vs bottom width within 0.5% (about 7 mm on a 1.5 m image)
- left height vs right height within 0.5% (yaw is the stored value)
- bottom corners at the same height from the floor within 3 mm
- the large circle's horizontal and vertical diameters within 1%
- grid lines and diagonals straight with no kink along the diagonal (A6)

Any residual goes into `fix-from-measure` once, then repeat the check.

### 9.5 How the orchestrator verifies
There is no camera, so verification has three layers:
- **Pipeline check:** `pixaks status --json` (forward-check aspect 1.7778 and edge ratios 1.000), `getprop persist.sys.keystone.positions` equal to the applied corners, and `screencap` of the test pattern (pull the PNG locally and detect the white-frame corners; they must equal the applied corners).
- **CPU check:** `top -n 1 | grep pixaks` shows 0%, and logcat line rate while idle and during video is normal.
- **Physical truth from the user:** the orchestrator shows the wizard grid and asks for four tape numbers (top, bottom, left, right) plus yes/no on "circles round, lines straight, bottom edge level". It feeds the numbers to `fix-from-measure` until all ratios are within 0.5%.

## 10. Assumptions to confirm on the device before or while implementing
1. **A1 (I2C struct):** the ioctl layout and number (from disassembly). Confirm by reading WHO_AM_I = 0x44 as root.
2. **A2 (address):** 8-bit 0x30 or 0x32 (the vendor passes 0x31/0x33). Confirm by probing.
3. **A3 (chip ownership):** the vendor keeps the chip in continuous ODR (init configures it, about 50 Hz) even with DefaultAwareness or abort, and concurrent reads are safe because the kernel serialises them. If the data goes stale after neutralising, switch to plan B: `setSensorsDevice(type,false)` so the vendor releases the chip, then PixaKeystone writes CTRL1 itself (ODR 12.5 Hz, low-noise).
4. **A4 (axes):** the sensor axis signs versus the ini's +X/+Y/−Z. Only matters for the default pitch axis; `calibrate-axis` removes it.
5. **A5 (setNativeKeystone):**
   - corner order and y direction (find out with `bridge-check`)
   - whether it updates both graphics and video
   - whether it persists in the /atv middleware database across reboot
   - whether `KeystoneHal` applies its 3D model on top (it shouldn't)
6. **A6 (warp is projective):** the SurfaceFlinger UI warp (MVP) and the libkeystone video warp must be perspective-correct, not affine per triangle. Check that grid diagonals have no kink.
7. **A7 (overwrites and the hotkey):** whether intercept level 2 stops all of: the vendor one-shot hotkey `com.zhiying.ONE_AUTO_CORRECTION_KEYSTONE`, the boot/shift triggers (0x12/0x13), NLProvision `reset3dAuto`/logo_keystone at the power key, and resume (0x11). Also find the keycode of the remote's keystone key.
8. **A8 (pixel space):** 1280×720 graphics maps 1:1 to the panel with square pixels. Check by measuring the image's aspect ratio.
9. **A9 (mechanics):** the optical axis is parallel to the chassis base and the wall/screen is vertical. Any error is absorbed by the trims.
10. **A10 (true FOV):** the ini says 43° diagonal; the vendor-quad fit says 40°. Measure it.
11. **A11 (boot survival):** the daemon must survive the end of init `exec` after the cgroup escape. Check `pidof pixaks` after boot.
12. **A12 (bridge from vendor_shell):** app_process as root in the vendor_shell domain must load libhi_tv_jni and reach hwtvmw (HIDL). Should work while SELinux is permissive; test from both the boot hook and adb.
13. **A13 (log flood source):** confirm the flood tags during video, and confirm that DefaultAwareness or abort stops it.
14. **A14 (mounting/flip):** how `mountingmode` and `flipmode` interact with the quad's coordinate space. Calibration is tied to the current mode.
15. **A15 (log tags):** `persist.log.tag.*` must silence HiLog lines; only needed if A13 points to non-sensor tags.
16. **A16 (HitvManager startup):** whether `HitvManager.getInstance()` needs a Looper or Context under bare app_process.
17. **A17 (temperature drift):** the accelerometer's zero drift over warm-up (compare OUT_T and g0 cold versus after 30 min). If it is above 0.3°, add linear temperature compensation from the two calibration temperatures.

## 11. Implementation order
1. `hi_i2c` + `accel` + `probe`/`read` (needs root): resolves A1–A3.
2. `geometry` + tests (offline; port `ksmodel.py`, check the vectors in §2.6).
3. Bridge dex + `bridge-check` + `compute`/`apply`: resolves A5, A6, A12, A16.
4. `vendor-off`/`vendor-restore` + snapshot + reboot test: resolves A7.
5. `daemon` (state machine, watchdog, socket, evdev key, cgroup escape): resolves A11.
6. Launcher `KeystoneActivity` + tile.
7. Calibration session with the user (§9.3–9.5), then the log-flood check during video (A13).

# Design review

I found 6 problems that would stop the design producing a straight rectangle, 4 safety problems, and several smaller ones. The parts that check out are listed at the end. I stayed read-only: getprop, `cat /proc/version` and `ls -l /dev/hi_i2c` on the device, plus local analysis of the dexdumps and libraries.

## Problems that break the result

**1. Accelerometer sign: roll comes out mirrored.**
- At rest an accelerometer reads +1 g pointing up. §3.3 sets `y_p = g0` and treats y as down.
- If `g0` is the raw reading, the frame turns 180° about x. I worked it through: pitch stays correct and roll comes out as −φ.
- Without `calibrate-axis`, the "+X/+Y/−Z" ini mapping flips one axis, so the forward axis depends on an unknown vendor convention and pitch can flip too.
- Fix:
  - Define `g = −a_raw` explicitly.
  - Make `calibrate-axis` mandatory.
  - Add a sign test: a shim under the front must give θ>0, and a shim under the right side must give φ>0. Refuse auto mode until both pass.

**2. `bridge-check` cannot show which way the panel maps onto the wall.**
- It only shows that the API and the prop agree with each other.
- The device has `persist.sys.fac_flipmode=3`, and `libhitvservice` contains `ZYKeystoneService::setScreenFlip` and `FLIP_SYNC_UI`. So the keystone coordinate space may follow the panel, not the upright UI.
- Your vendor fit also needed the opposite yaw sign (props say +8, the fit says −8). That is either a sign convention or a flip, and nothing has checked which.
- Fix (needs a write, so the user's OK): a one-time corner-identification test. Move only TL inward by about 40 px and have the user say which wall corner moved. Store a full 8-way mapping (corner order × x-flip × y-flip), not only "4 orders × y-flip". Repeat it whenever `mountingmode` or `flipmode` changes.

**3. The vendor redraws its own quad over yours.**
- `ZYKeystoneService` builds the output from several layers: Quadrilateral (3D), Point (4-point, `persist.sys.keystone.lt/rt/lb/rb`), Area (aspect/scale) and Side (zoom/shift).
- It recomputes on `updateCompositeLayer`, `resumeCompositeLayer` (standby/resume), `restoreCompositeLayer` and any settings page. A raw `setNativeKeystone` (cmd 0xF11F → `ZYKeystoneNative::setAllPoints`) is not stored in any of those layers, so the next recompute puts the vendor quad back. Your 30 s watchdog would show that as "foreign changes" and eventually stop.
- Fix: make the per-corner Point layer the **primary** backend (`setX1..Y4Keystone`), with the vendor's 3D values zeroed and Scale/Zoom/Shift at their defaults. Then every vendor recompute reproduces your quad.
  - To avoid intermediate concave quads, write corners in an order that only shrinks first and then grows.
  - Keep `setNativeKeystone` for the live preview in the wizard only.
- Whether `updateNative` also updates the video plane (`convertToVideoNative`) is not verified. Your hisi-positions readback is the right guard, but treat it as a hard requirement.

**4. The level calibration uses the wrong reference.**
- A spirit level on the top cover assumes the cover is flat and parallel to the optical axis, and that the wall is vertical. A 1° error is about 0.68% top/bottom mismatch. If the light path uses a fold mirror (flipmode 3 hints at one), the optical axis is unrelated to the chassis.
- The `cy` formula also assumes the optical axis is exactly level when you measure.
- Fix: calibrate the zero optically.
  - Project the identity quad and shim the projector until the top and bottom widths match within 2 mm and the left and right heights match. Then capture g0.
  - Measure `cy` and `f` in that same session.
  - Keep the spirit level only as a sanity check.

**5. Several stability thresholds are applied to single samples.**
- std(θ) < 0.08° for MOVING and < 0.05° for `calibrate-level` are per-sample. LIS2DW12 low-power mode 1 noise is about 4 mg rms, roughly 0.25° per sample. The vendor library has `*_lp1_to_mg` conversions, so it may well run that mode, which means MOVING would never settle.
- The shake gate (±0.08 g) and the 0.8–1.2 g sanity check need the absolute scale. That contradicts "scale does not matter because the vector is normalised".
- Fix:
  - Measure σ per axis in `probe`. Use `std < max(0.08°, 3σ)` and judge the window mean by its standard error, σ/√n.
  - Decode CTRL1 (mode) and CTRL6 (FS) to get mg per LSB.
  - Because temperature drift can reach about 0.35°, calibrate after a 20-minute warm-up.

**6. A move made while powered off is never corrected.**
- IDLE only reacts to a change "within the last 5 s". A move made while powered off is never caught. A slow screw-foot adjustment (under 0.6° per 5 s) is never caught either.
- Fix:
  - At startup, if `angle(g, g_applied)` > 0.5°, go straight to MOVING.
  - Add a second trigger: an absolute difference > 0.8° that stays stable for 60 s.

## Safety

**S1. The boot hook is not specified, and it is the riskiest part.**
- `/dev/hi_i2c` is `crw------- root`, so the daemon must run as root. Nothing in `/system/etc/init` or `/vendor/etc/init` starts it.
- Wi-Fi adb is the only link, so a bad `.rc` edit means a device you cannot reach.
- Fix:
  - Use a `service` entry that is `disabled`, `oneshot`, not `critical`, and started from `on property:sys.boot_completed=1`. Check the `disabled` kill switch first.
  - Never use `exec` in early init.
  - Start 30–60 s after boot completes, after the vendor's own boot keystone and NLProvision `reset3dAuto` (`persist.nl.first_3d_auto`) have run.
  - Install only with the user's OK, and keep a tested revert command ready.

**S2. Any app can drive the daemon.**
- The abstract socket `@pixaks` can be opened by any app; there are no permissions on the abstract namespace and SELinux is permissive.
- Fix: check `SO_PEERCRED` and allow only uid 0, 2000 and the launcher's uid. Alternatively use a filesystem socket with mode 0600.

**S3. The daemon would override the user.**
- Re-applying after a "foreign change" undoes deliberate changes made in the vendor FourPoint or Scale page, or with the hotkey (`ONE_AUTO_CORRECTION_KEYSTONE`).
- Fix: if a foreign change comes from the Point/Area layer props, or a `com.zhiying.settings` activity is in front, stop auto immediately and show "user override" in `status`. Do not re-apply.

**S4. Remove the I2C write path completely.**
- I confirmed the kernel is 32-bit (`arm-hi100-linux-gcc`, armv7l). The 32-byte struct with a 64-bit pointer is consistent with the size in the ioctl number, but it is only inferred from the disassembly. A wrong layout only gives EFAULT on reads, but on writes it could corrupt the chip.
- Fix:
  - Remove the 0x40204002 (write) code from the binary.
  - Allow reads only of registers 0x0F, 0x20–0x2D and 0x26.
  - Use exactly the vendor's addresses, 0x31 and 0x33, and do not probe 0x30 or 0x32.

**Also:**
- `vendor-off` must not call `abortSensorsMission`. Stopping the vendor mission may power the chip down (ODR off), and your "never write config" rule then leaves the daemon unable to work.
  - Keep the sensor mission running and only call `interceptAutoKeystone(2)`. I checked that `DefaultAwareness` is ordinal 0.
  - After `vendor-off`, confirm that the data still changes.
  - Also snapshot and turn off `setAutoKeystoneBoot` and `setAutoKeystoneShift` (`boot_trigger`, `shift_trigger`); §4 leaves them on.
- The daemon spawns `app_process` and needs the init environment (`BOOTCLASSPATH`, `ANDROID_ART_ROOT`, `ANDROID_I18N_ROOT`, `ANDROID_TZDATA_ROOT`, `ANDROID_DATA`, `ANDROID_ROOT`). Copy it from `/init.environ.rc`, or the bridge fails silently at boot.
- Reading evdev for the wizard cannot consume keys, so LEFT/RIGHT also move focus in whatever app is in front. The wizard needs a focused overlay or activity that consumes the keys.

## Geometry and model

1. **The tie-break is not implemented.** `ksmodel.solve` has `anchor=None`, so ties go to whichever vertex the loop finds first, and a 1:1 Rust port inherits that. I measured the spread of optimal centres: at roll 3° (cy=360) the centre can sit anywhere in x ±0.057·h (roughly ±35 px), so the picture can jump between applies.
   - Fix: add a second stage that fixes h to (1−1e-6)·h* and picks the optimal centre closest to the quad centroid, or the midpoint of the optimal segment. Use f64 throughout.
2. **The default f = 2018 is not a lens measurement.**
   - The vendor quad is computed purely from the vendor's props, so fitting it recovers the vendor's internal constant, not the physical lens.
   - The mismatch (40° fitted against `aks.fov=43`) shows that the vendor's overlay or FOV mapping differs from your model. The pure-pinhole claim ("vendor math is not broken") is therefore overstated.
   - When unmeasured, use the ini's 43° and flag it, or simply require measurement before auto runs.
3. **The forward check is circular.** It re-projects through the same model, so it only catches rounding and implementation bugs and proves nothing physical.
   - Keep it as a unit check.
   - Physical acceptance must come from `fix-from-measure` with tape, or a guided "measure the diagonals" step.
4. **The warp may not be projective.** `libkeystone.so` draws with `gl_Position = mvp * a_vetex_coord` and `vec2` texture coordinates. If the 4 corners are sent with w=1 as 2 triangles, the content is only affine per triangle: the outline is straight, but lines inside the picture bend along the diagonal.
   - Since screenshots capture the warp, test it offline: show a grid with diagonals, take a screencap, and look for a kink.
   - Store the result (A6) and accept quads only within a validated pitch/yaw range.
5. **Clamping the angles silently produces a non-rectangle.** Refuse and keep the previous quad, or apply it with `status` showing "out of range, not rectangular".
6. **The default scale should be 0.98, not 1.0.** The compositor blurs the image edges (`persist.*.keystone.alias.edge=235`, `alias.scale=2`), and corners exactly on the panel border will clip that blur. This is probably part of why the vendor shrinks to 92.5%.
7. **Trims are added to Euler angles.** A chassis-to-optics offset is a fixed body rotation: R = Ryaw·Rpitch·Rroll·R_trim. Adding it to Euler angles is wrong by about φ·δ when roll is non-zero. It is small, but `fix-from-measure` should solve the 3 trims jointly (3×3 Gauss-Newton), not 1-D per axis, because pitch, yaw and roll interact.
8. **ksmodel only has a single f.** It cannot represent fx ≠ fy, so the "square-pixel check" in §2.5 is never used, and the 16:9 rectangle assumes fx = fy. Add fy.
9. **Lens distortion cannot be corrected with four corners.** Cheap LCD optics are often barrel- or pincushion-shaped, so edges can bow 0.5–1% even with a perfect quad. Say so in `status` and in the docs.

## Process

- **Measure before building.** Tape the current image (all four edges and both diagonals). Also find out whether `persist.newlink.autokeystone_yaw=8` and `_pitch=-2` were set by the user or by an earlier agent experiment.
- **Do the interim fix through the vendor Settings UI or `setYaw/PitchKeystone(0)`, not `setprop`.** A bare `setprop` does not redraw.
- **Try the vendor's own knobs first.** Calibrate the vendor with `ZYKeystoneService::setAutoBias(fff)` (the bias is currently −11.96° pitch), `aks.fov`/`setFovKeystone` and `aks.ver_off`/`hor_off`. If that gives a rectangle, most of the daemon becomes unnecessary.
- **Zero the three 3D values in one go.** Three `setXxxKeystone` calls mean three recomputes and up to three flashes, not one. Zero them together and write your quad immediately after.

## Checked and correct

- The rotation matrices and +θ/+ψ/+φ conventions are consistent, and the pitch/roll formulas invert R exactly once g is the gravity direction.
- The homography Hpw = R·K⁻¹ intersected with the wall at Z = const is right, and so are the 16 LP constraints.
- A homography mapping a rectangle's corners to a rectangle's corners is a pure scale plus translation, as claimed.
- The order `TL|TR|BL|BR` with y up is confirmed by `lt=0,720`, `lb=0,0` and the current positions prop.
- `setNativeKeystone` sends 8 ints with cmd 0xF11F; `getNativeKeystone` uses 0xF120.
- A centred principal point really does fit the vendor quad best: e=2e-7, against about 4e-4 for a fit with cy=720 (100% lens offset).

My check scripts are in `<scratch>/keystone/review/`:
- `check1.py`: measures how far the optimal rectangle centre can move when there is a tie.
- `check2.py`: fits the vendor quad with different principal points.

# Investigation

```json
{
 "sensors": {
  "sensors": "This board has one physical keystone sensor: a 3-axis accelerometer (LIS2DOC) on HiSilicon I2C bus 4. It has no gyroscope, no ToF, no camera and no focus motor.\n\n1) Accelerometer (the only one present)\n- Identity, from live props: vendor.sensors.chip_name=LIS2DOC, vendor.sensors.chip_type=0x302, vendor.sensors.driver_status=ok, vendor.newlink.sensor.type=3dsensor.\n- Wiring, from /vendor/etc/ZYCustom.ini [Orientation]: HW_I2C_NUM=4, FW_NAME=SC7A20TR, FW_EXTRA_LIB=libnlsensor_multichip.so, FW_AXIS_MAPPING=+X/+Y/-Z, FW_ACCEL_BIAS=0,0,0. The ini names SC7A20TR, but the multichip library auto-probed the chip and found LIS2DOC.\n- What libnlsensor_multichip.so supports: accelerometer-only parts (KXTJ3, LIS2DOC, MMA7660, MSA321, SC7660, SC7A26, STK8xxx). Its LIS2DOC functions are get_accel_g, get_tilt_angle, get_inclination_angle and get_temp_degc, plus a Kalman filter.\n- Driver location: it is not a kernel driver. It is a userspace driver loaded by the root vendor.hisilicon.hardware.hwtvmw@1.0-service (pid 2019, libhitvservice.so), through ZYSensorsManager and HI_UNF_I2C on /dev/hi_i2c.\n- Software settings (ini): tilt threshold 2.0 deg, shake threshold 0.05/0.05/1.0, poll every 100 ms (max 150 ms), accel stable 1000 ms, orientation stable 750 ms.\n- Calibration (live props): vendor.keystone.calibration.bias=[0.572366,-11.9573,-0], read as roll/pitch/yaw bias in degrees. Also PROJ_SENSORS_IMU_ACCEL_BIAS=[0,0,0] and vendor.sensors.imu.accel_bias=[0,0,0].\n\n2) Gyroscope / 6-axis IMU: none on this unit\n- Libraries ship in /vendor/lib (icm42670p, lsm6dsd/lsm6dso, mpu6050, qmi8658c via libnlsensor_imu.so).\n- Not used here: the board reports a 3-axis part, sensor.type is 3dsensor, and the 6-axis calibration page (ProjectionCra6DSenActivity) does not apply.\n\n3) ToF distance / multizone ToF: none on this unit\n- Libraries ship: libnlsensor_tof.so loads libnltof_tmf882x.so (multizone), libnltof_stvl53l1.so, libnltof_nds03/nds01.so and libnltof_psh2301.so.\n- Not used here:\n  - ZYCustom.ini has no [Distance] section.\n  - All vendor.sensors.tof.* props are unset.\n  - libhitvservice.so supports a ToF-based orientation (getTofOrientation, \"Load => Tof Orientation Bias\"), but nothing is configured for it.\n\n4) Camera: none\n- dumpsys media.camera reports \"Number of camera devices: 0\" (provider legacy/0-0 has 0 devices).\n- There is no /dev/video* and /sys/class/video4linux is empty.\n- vendor.newlink.3d_auto.camera_exist is unset.\n- AutoFocusOCV bundles OpenCV plus V4L2/Camera2 code and tp.xmaihh serialport, but has no camera to use.\n\n5) Focus motor: absent at runtime\n- ZYCustom.ini [Motor] describes a 28BYJ48 stepper on GPIO4_3/GPIO7_0/GPIO4_5/GPIO4_6 with a 2400-step range, and FOCUS_CONTROLLER=Y.\n- Live props say there is no motor: zysys.projection.has.motor=false, zysys.projection.has.motor_focus=0.\n- There is no [AutoFocus] section, so ToF-driven autofocus is not configured. Focus is effectively manual.\n\n6) Other device nodes and buses (nothing sensor-related)\n- Input devices: only Hi keyboard, Hi mouse, qwerty (virtual touch, 1280x720 ABS) and Hi Keypad.\n- No /sys/bus/iio. No Linux I2C adapters (/sys/bus/i2c/devices is empty; only the \"dummy\" driver).\n- /sys/class/misc has no sensor nodes. No tof*/vl53*/gsensor*/mxc*/da* nodes in /dev.\n- Loaded kernel modules are only Wi-Fi/Bluetooth (aic8800, skw).\n- The Android sensor framework is empty: dumpsys sensorservice says \"No Sensors on the device\", devInitCheck -19.\n- /dev/ttyAMA1 is a world-writable UART (crw-rw-rw- system). It is the debug/autotest UART (115200), not a sensor link.",
  "yaw_measurable": false,
  "how_to_read": "Short version: a non-root shell cannot read the raw accelerometer. Only the static properties and the vendor tv-service API below are available.\n\n1) Raw I2C: blocked for shell\n- /dev/hi_i2c is crw------- root, and /proc/msp/i2c is root-only. The plain uid 2000 shell gets no access (SELinux is permissive, but the file permissions still block it).\n- With `adb root` (allowed on userdebug, but forbidden for this task) a root tool could use HI_UNF_I2C on bus 4.\n\n2) Static or last-computed values (getprop, works now)\n- vendor.sensors.chip_name / chip_type / driver_status\n- vendor.keystone.calibration.bias (roll,pitch,yaw degrees)\n- persist.newlink.autokeystone_pitch / roll / yaw: manual user offsets, see notes\n- persist.sys.keystone.positions and persist.hisi.keystone.positions: the warped quad currently applied\n\n3) Live orientation through the vendor API, as the vendor apps do it\n- Call chain: HitvManager.getInstance().getCusEx().getSensorsEvent(int type). This goes to native_invoke in libhi_tv_jni_wrapper, then HIDL vendor.hisilicon.hardware.hwtvmw@1.0::IHwtvmw (command id 0xF144).\n- The result is SensorsEvent{type, timestamp, float[] values}.\n- AutoFocusService calls getSensorsEvent(4) and logs the 3 floats as \"rpy\" (roll, pitch, yaw in degrees).\n- getSensorsInfo uses id 0xF143. Other calls: setSensorsDevice(int,bool), triggerSensorsMission(int) with missions 0 DefaultAwareness, 1 OrientationEstimation, 2 DistanceMeasurement, 3 MotionDetection. Event callbacks go to OnSensorsListener (CHANGE/REPORT/STABLE/TRIGGER).\n- A shell could in principle call this with `CLASSPATH=/system/framework/HitvShare.jar app_process` and a small dex. I did not try it, because running code on the device is outside the read-only rules.\n\n4) Logcat (passive)\n- While orientation estimation runs, the tv service (pid 2019) logs lines like \"[Change@N]Roll = x, Pitch = y, Yaw = z.\", \"[Stable@N]...\", \"Get => Orientation Uncalib: ...\", \"Get => Orientation Bias: ...\".\n- None appeared in a 6 s idle capture. The main ring buffer is only 64 KiB, so catch these with `logcat --pid=2019` during an auto-keystone trigger or while moving the unit.",
  "notes": "1) Yaw cannot be measured on this hardware.\n- The only sensor is a gravity-only 3-axis accelerometer. Gravity gives pitch and roll but no heading.\n- Nothing can see the wall angle: no ToF (single or multizone), no camera, no second distance sensor, no gyro. A gyro would only drift-integrate yaw anyway, not measure the angle to the wall.\n- The vendor config agrees. ZYCustom.ini [AutoKeystone] has FOV=43, VERTICAL_EN=Y, HORIZONTAL_EN=N, ROTARY_EN=N, BYPASS_SENSORS=N. So auto keystone corrects only vertical tilt; it does not correct horizontal or rotation.\n- The yaw bias in vendor.keystone.calibration.bias is -0.\n\n2) Likely cause of the trapezoid: a stored manual yaw.\n- persist.newlink.autokeystone_yaw=8 (and autokeystone_pitch=-2).\n- These props are written by com.zhiying.settings ProjectionManualActivity (android.settings.projection.manual). Its left/right buttons step mYawValue by 1 (clamped at -60 seemingly), store it in the prop and call CusEx.setAutoKeystone(roll, pitch, yaw) and AdvancedPictureSetting.setYawKeystone.\n- They are reset to 0 only by the 3D-sensor calibration page (ProjectionCra3DSenActivity: calibrateAutoKeystone) or the FourPoint reset.\n- The applied quad shows the matching horizontal trapezoid: persist.sys.keystone.positions=[99,670|1229,692|105,59|1222,27]. The left edge spans 611 px of height and the right edge 665 px. Top/bottom y values differ by 22 and 32 px.\n- In other words, auto keystone is adding an 8-degree yaw that the user set by hand.\n\n3) Units and orientation.\n- Orientation values are degrees (log format \"Roll = %.1f, Pitch = %.1f, Yaw = %.1f\").\n- Accel is in g (lis2doc_get_accel_g; mg conversion helpers for 2/4/8/16 g full scale).\n- Axis mapping is +X/+Y/-Z per ini. The factory pitch bias of about -12 deg reflects the lens's built-in upward throw or the mounting.\n- Noise: no live samples were obtainable without root or running code. The software rejects jitter below 2 deg tilt and 0.05 g shake.\n\n4) Sensor-related daemons.\n- vendor.screen_follow (/vendor/bin/screen_follow, root) starts on vendor.newlink.screen_follow=1 and links libhitvservice.\n- The ~500 lines/s logger during video is most likely the tv-service keystone/vfmw path. init.bigfish.rc makes /proc/msp/vfmw_vpp 444 to stop auto keystone after video.\n\n5) Artifacts saved under <scratch>/keystone/\n- ZYCustom.vendor.ini\n- bin/: libhitvservice.so, libnlsensor_*.so, libnltof_*.so, libkeystone.so, screen_follow\n- af_dexdump.txt (autofocus), st_dexdump.txt (settings), hitvshare_dexdump.txt\n- logcat_all.txt, logcat_6s.txt",
  "raw_samples": "getprop (live):\nvendor.sensors.chip_name=LIS2DOC; vendor.sensors.chip_type=0x302; vendor.sensors.driver_status=ok; vendor.newlink.sensor.type=3dsensor\nvendor.keystone.calibration.bias=[0.572366,-11.9573,-0]; PROJ_SENSORS_IMU_ACCEL_BIAS=[0,0,0]; vendor.sensors.imu.accel_bias=[0,0,0]\npersist.newlink.autokeystone_yaw=8; persist.newlink.autokeystone_pitch=-2; persist.newlink.autokeystone_roll=0; persist.newlink.autokeystone_onoff=0\npersist.sys.keystone.positions=[99,670|1229,692|105,59|1222,27]; persist.hisi.keystone.positions=[99.1,669.7|1228.9,691.4|105.3,59.1|1221.6,27.0]\nzysys.keystone.mode=4point,manual,auto; zysys.projection.has.motor=false; zysys.projection.has.motor_focus=0; vendor.sensors.tof.* unset\ndumpsys sensorservice: \"No Sensors on the device / devInitCheck : -19\"\ndumpsys media.camera: \"Number of camera devices: 0\"\n/dev/hi_i2c crw------- root root 218,46 (shell cannot open)"
 },
 "algo": {
  "input_sensors": "The only active input is the gravity sensor, a 3-axis accelerometer. There is no gyroscope, ToF or camera in use.\n- Sensor: getprop vendor.sensors.chip_name=LIS2DOC, vendor.sensors.chip_type=0x302, vendor.newlink.sensor.type=3dsensor. /vendor/etc/ZYCustom.ini [Orientation] says HW_I2C_NUM=4, FW_NAME=SC7A20TR, FW_AXIS_MAPPING=+X/+Y/-Z, FW_ACCEL_BIAS=0,0,0, FW_EXTRA_LIB=libnlsensor_multichip.so.\n- Access path: the sensor is read over /dev/hi_i2c by /vendor/lib/libnlsensor_*.so inside vendor.hisilicon.hardware.hwtvmw@1.0-service (pid 2019, /vendor/lib/libhitvservice.so, class ZYSensorsManager).\n- Euler angles come from gravity only, so yaw is always 0. Logcat shows \"ZYModuleOrientation: [Stable@10761610]Roll = -0.6, Pitch = -3.3, Yaw = 0.0\" and every Change line also has Yaw = 0.0.\n- ToF: the libraries exist (libnltof_tmf882x/stvl53l1/nds03/psh2301.so, libnlsensor_tof.so) but no vendor.sensors.tof.* props exist, so no ToF is loaded. /vendor/bin/screen_follow has the 2-ToF D1/D2 yaw logic, but it only starts on vendor.newlink.screen_follow=1 and is not running.\n- Camera: \"dumpsys media.camera\" shows 0 devices and there is no /dev/video*. So the camera/OpenCV keystone in com.zhiying.autofocus (libnative-lib.so: projector_yaw_bycamera*, getPerspectiveTransform, TransformCamera2LCD) is unused.\n- Yaw and roll are also switched off in config: ZYCustom.ini [AutoKeystone] has FOV=43, VERTICAL_EN=Y, HORIZONTAL_EN=N, ROTARY_EN=N, BYPASS_SENSORS=N.",
  "algorithm": "The algorithm is a pinhole 3-D model: angles become a rotated image plane, which is projected and fitted into a quad. There is no lookup table. Code is in libhitvservice.so, class ZYKeystoneService.\n\n1. **Reading the sensor** (Transform3D::translatePitch/Yaw/RollFromSensor(float)):\n   - Any angle with |angle| > 60 deg is set to 0. Roll between 60 and 120 deg is treated as a flip.\n   - A new value is stored only if it differs from the old one by more than 0.5 deg.\n   - Each axis is gated by a prop: vendor.zy.power.aks.ver_en, hor_en and rot_en. Their defaults come from the INI (Y/N/N).\n   - Values are stored only when the global level <= 1.\n\n2. **Building the projection** (Transform3D::translateDistanceToFrustum):\n   - FOV is taken from vendor.zy.power.aks.fov (now 43.0), falling back to the INI FOV.\n   - Focal distance = -hypot(W/2, H/2) / tan(FOV*pi/360). So FOV is treated as the diagonal full angle, and the principal point sits at the image centre.\n\n3. **Composing the warp** (Transform3D::updateDirectlyToFrustum):\n   - Reads roll, pitch and yaw, which can be overridden by vendor.zy.power.aks.roll/.pitch/.yaw.\n   - Converts degrees to radians, calls sincosf, builds three 3x3 rotations and multiplies them (internal FrustumImpl).\n   - Adds the lens-offset terms. translateYOffsetToFrustum = vendor.zy.power.aks.ver_off / 1000 * H. The default comes from the INI VERTICAL_OFFSET, which is absent, so it is 0. HORIZONTAL_OFFSET is the same.\n   - Quadrilateral::updatePerspectiveOverlay then fits the projected quad. I did not decompile this step, so whether it keeps the 16:9 aspect is unverified.\n\n4. **Writing the result** (KeystoneHal::update(array<array<float,4>,2>)):\n   - Adds W/2 and H/2 and rounds outward to whole pixels (floor/ceil per corner).\n   - Calls updateGraphicsNative (integer pixels) and convertToVideoNative (scaled floats rounded to 0.001).\n   - Sets persist.sys.keystone.update=true.\n   - Pixel space comes from KeystoneHal::initPhysicalSize: 1280x720 when persist.display.720p=true, otherwise 1920x1080.\n\n**When it runs**\n- Modes (vendor.zy.power.aks.mode): 3 = mix-auto (\"Autokeystone Enter Mix-Auto Mode!\").\n- Levels (vendor.zy.power.aks.level), set through CusEx.interceptAutoKeystone (cmd 0xf13c): 1 = sensors drive the warp; 2 = intercepted, sensor values ignored.\n- Settings toggle in ProjectionCra3DSenActivity.lambda$dropRight$0:\n  - ON: AdvancedPictureSetting.setAutoKeystone(3), interceptAutoKeystone(1), triggerSensorsMission(OrientationEstimation), CusEx.setAutoKeystone(0,0,0), persist.newlink.autokeystone_onoff=1.\n  - OFF: setAutoKeystone(3), interceptAutoKeystone(2), triggerSensorsMission(DefaultAwareness), autokeystone_onoff=0.\n- With level 1 it is event-driven on motion. The sensor is polled every 100 ms (SW_POLL_INTERVAL_MS). Tilt must change by 2 deg (SW_TILT_THRESHOLD=2.0) and then be stable for 750 ms (SW_ORIENT_STABLE_MS) before a new warp is computed. Shake threshold is 0.05 g.\n- Other triggers:\n  - one-shot: AdvancedPictureSetting.triggerAutoKeystoneOnce (id 0x17)\n  - hotkey: com.zhiying.ONE_AUTO_CORRECTION_KEYSTONE in NLHotkeyService\n  - boot/shift: setAutoKeystoneBoot id 0x12 (vendor.zy.power.aks.boot_trigger), setAutoKeystoneShift id 0x13\n  - power-on logo: NLProvision LogoKeystoneBroadcastReceiver runs /vendor/bin/logo_keystone /atv/bootvideo/logo.jpg /data/local/new_logo.jpg\n- During video it is suppressed: NLProvision CheckVideoPlayUtil.getReceiveOkValue reads /proc/msp/vfmw_vpp with the regex \"receive\\(try/OK\\):\\s*\\d+/(\\d+)\", together with vendor.newlink.autofocus_skip_video.",
  "warp_api": "The warp is applied by the GPU compositor; there is no VPSS or panel hardware keystone.\n\n1. **App API** (/system/framework/HitvShare.jar):\n   - com.hisilicon.android.tvapi.util.AdvancedPictureSetting calls CusEx.setAdvancedPictureSetting(id, val). That sends HitvManager.excuteCommandSet(0xf110, id, val); the getter is 0xf111.\n   - The request goes to hwtvmw@1.0-service, then libhitvservice.so ZYAdvancedPictureSetting, then ZYKeystoneService.\n   - IDs: reset=1, autoKeystone/mode=2, vertical=3, horizontal=4, autoKeystoneBoot=0x12, autoKeystoneShift=0x13, suspend=0x10, resume=0x11, triggerAutoKeystoneOnce=0x17, fov=0x30, roll=0x31, pitch=0x32, yaw=0x33, pitchOnAttitude=0x52, pitchOffAttitude=0x53.\n   - Corner IDs: X1..Y4 step = 0x20..0x27 (X1=0x20, Y1=0x21, X2=0x22 …). X1..Y4 offset/position = 0x28..0x2f.\n   - CusEx parcel commands (HitvManager.invoke):\n\n| Command | Meaning |\n|---|---|\n| 0xf11a | setAutoKeystone(III / IIIF) |\n| 0xf11b | getAutoKeystone(int[3]) |\n| 0xf11d | calibrateAutoKeystone(III) |\n| 0xf11e | getAutoKeystoneUncalib(int[6]) |\n| 0xf11f | setNativeKeystone(int[8]) |\n| 0xf120 | getNativeKeystone(int[8]) |\n| 0xf139 | calibrateSensorsDevice |\n| 0xf13a | setAutoKeystone(FFF / FFFF) |\n| 0xf13b | getAutoKeystone(float[3]) |\n| 0xf13c | interceptAutoKeystone / getAutoKeystoneIntercepted |\n| 0xf13d | calibrateAutoKeystone() / (FFF) |\n| 0xf13e | getAutoKeystoneUncalib(float[6]) |\n| 0xf13f | triggerSensorsMission |\n\n2. **Middleware output** (KeystoneHal in libhitvservice.so):\n   - Writes the props persist.sys.keystone.positions (graphics, ints) and persist.hisi.keystone.positions (video, floats).\n   - Gates: persist.sys.keystone.positions.enable, persist.hisi.keystone.positions.enable, persist.sys.keystone.enable.\n   - Trigger: persist.sys.keystone.update=true.\n   - Also present: crop/trim props persist.sys.keystone.{top,left,bottom}.crop and persist.sys.keystone.{lt,lb,rt,rb}.trim.\n\n3. **Compositor**:\n   - Graphics: the custom /system/bin/surfaceflinger reads persist.sys.keystone.positions, .lt/.rt/.lb/.rb and .enable, and warps the whole UI with an MVP homography. Strings: REThreaded::switchKeystoneMatrix, PhoenixImage::ImageKeystoneFilter::GetMvp, saveKeystonePosition, persist.sys.keystone.positions.updatetime, \"keystone's property is unexpected!!! number size: %u\".\n   - HIDL path: vendor.hisilicon.hardware.hwcomposerEx@1.0::IHwComposerEx.updateKeystonePosition(string) in hwcomposer.bigfish.so forwards to IHwComposerExSfCallback.onUpdateKeystonePosition(string) in SurfaceFlinger.\n   - Video overlay/sideband: /vendor/lib/libkeystone.so (hi_keystone_init/draw/update_buffer_list) does a GLES warp. Props: persist.hisi.keystone.alias.scale=2, alias.edge=235 (edge antialiasing), persist.hisi.keystone.debug, and persist.hisi.keystone.capture (dumps to /data/keystone-input/output-*.data). It is loaded by HWC and hipluginserver.\n\nNo Settings.Global/System/Secure keys are involved (settings list shows none).",
  "coordinate_format": "**persist.sys.keystone.positions** = \"x,y|x,y|x,y|x,y\"\n- Integers, corner order TL|TR|BL|BR.\n- Origin is bottom-left with y pointing up (OpenGL convention).\n- Range: x 0..1280, y 0..720 (1920x1080 if persist.display.720p != true).\n- Evidence for the convention: the legacy per-corner props are lt=\"0,720\", rt=\"1280,720\", lb=\"0,0\", rb=\"1280,0\" (NLSetting BaseActivity sets exactly these defaults). libkeystone logs \"dst top-left, top-right, bottom-left, bottom-right\".\n- Corners can only move inward; the image shrinks, it cannot extend past the panel.\n\n**persist.hisi.keystone.positions** = the same order as floats with 0.1 to 0.001 precision. This is the video copy, currently 99.1,669.7|1228.9,691.4|105.3,59.1|1221.6,27.0.\n\n**setNativeKeystone(int[8])** (cmd 0xf11f) = x1,y1,…,x4,y4 in native graphics pixels, in ZY_KEYSTONE_POINT order. It goes through ZYKeystoneNative::setAllPoints to KeystoneHal::updateNative(array<int,8>), which converts to centre-relative insets. getNativeKeystone (0xf120) reads the 8 ints back.\n\n**Manual 4-point UI** (com.zhiying.settings NewScale.FourPointActivity): calls AdvancedPictureSetting.setXnKeystoneOffset / setYnKeystoneOffset with ±5 px steps (ids 0x28..0x2f) and setXnKeystone (0x20..0x27). getXnKeystonePosition reads the absolute position. Points 1..4 = LT, RT, LB, RB.\n\n**Manual 3D values** are integer degrees: setPitch/Yaw/RollKeystone (ids 0x32/0x33/0x31), mirrored in persist.newlink.autokeystone_pitch/yaw/roll.\n\n**Ways to write corners directly** (none tested, per the read-only rule):\n- Preferred: CusEx.setNativeKeystone(int[8]) from a system-uid app linked to HitvShare.jar. This keeps the middleware record and the video copy consistent.\n- Alternative: setprop persist.sys.keystone.positions plus persist.hisi.keystone.positions, then setprop persist.sys.keystone.update true.\n- Alternative: IHwComposerEx.updateKeystonePosition(string).\n\n**Calibration storage**:\n- Runtime copy: vendor.keystone.calibration.bias = \"0.572366,-11.9573,-0\" (roll, pitch, yaw in degrees), written by ZYKeystoneService::updateAutoKeystoneCalibration / setAutoBias.\n- Persistent copy: the HiMW \"Auto Keystone Record\" (AutoKeystoneRecordImpl; keys MW_SENSORS_ORIENT_BIAS, PROJ_AUTO_KEYSTONE_CALIBRATION) in the /atv middleware DB, which the shell cannot read.\n- Accelerometer bias was never calibrated: vendor.sensors.imu.accel_bias=0,0,0, PROJ_SENSORS_IMU_ACCEL_BIAS=0,0,0, FW_ACCEL_BIAS=0,0,0.",
  "current_state": "- **Auto keystone is OFF / intercepted.** persist.newlink.autokeystone_onoff=0 and vendor.zy.power.aks.level=2, so translate*FromSensor ignores the sensor. vendor.zy.power.aks.mode=3, vendor.zy.power.aks.fov=43.0.\n- **The warp on screen is a manual 3D one:** persist.newlink.autokeystone_yaw=8, _pitch=-2, _roll=0.\n- **Applied quad:**\n  - persist.sys.keystone.positions = 99,670|1229,692|105,59|1222,27 (TL, TR, BL, BR, y up).\n  - Left edge is 611 px tall, right edge 665 px. The top edge rises 22 px to the right, the bottom edge drops 32 px.\n  - So this is mostly a horizontal (yaw) trapezoid plus a slight pitch. It is not a scaled rectangle.\n- **Other keystone props:**\n  - persist.sys.keystone.enable=true, .positions.enable=true, .update=true.\n  - lt=0,720, rt=1280,720, lb=0,0, rb=1280,0.\n  - persist.hisi.keystone.enable=true, .positions.enable=true, .limit_rate=0.\n- **Other config:** persist.sys.mountingmode=1, persist.sys.fac_flipmode=3, persist.display.720p=true.\n- **Not set:** vendor.zy.power.aks.ver_en, hor_en, rot_en, ver_off, pitch, yaw and roll, so the INI defaults apply (vertical only, offset 0).\n- **Calibration bias:** vendor.keystone.calibration.bias=0.572366,-11.9573,-0.\n- **Last sensor reading:** stable at Roll -0.6, Pitch -3.3, Yaw 0.0.\n- **Settings:** settings global/system/secure contain no keystone, point or gsensor keys.",
  "log_flood": "Not reproduced: no video was played, per the read-only rule. While idle, `logcat -t 4000` held only 2330 lines over about 12 minutes (top tags PhoneWindowManagerEx 373, WifiVendorHal 214).\n\nMost likely source: the keystone **sensor** path, not the warp. Each orientation or accelerometer event from ZYSensorsManager (\"PostMsg => #N change@0xa0004(Orientation)\") is broadcast by HiMW_TVService CbHwNotify to 7 clients, then logged by HiMW_android_hitv_manager CallbackPostEvent in 5 processes, plus HiMW_HiNotifyAdaptor, tv_input_hw and hdmi_cec_hw.\n\nMeasured: one tilt burst of 12 events produced 188 lines in about 1.2 s (HiMW_TVService 72, HiMW_android_hitv_manager 45, tv_input_hw 18, hdmi_cec_hw 18, ZYSensorsManager 12, HiMW_HiNotifyAdaptor 9, ZYModuleOrientation 8). That is about 15 lines per event.\n\nDuring video, fan and speaker vibration above SW_SHAKE_THRESHOLD=0.05 g with 100 ms polling would produce continuous Trigger/Change events, which at 15 lines each reaches hundreds of lines per second. The warp-side logs (libkeystone \"draw time use is %f ms\", SF updateKeystonePosition) only appear with persist.hisi.keystone.debug, which is not set.\n\nTo confirm during playback: `logcat | grep -cE 'ZYSensorsManager|HiMW_TVService|CallbackPostEvent'`.",
  "failure_diagnosis": "Ranked causes:\n\n1. **Only vertical (pitch) can be auto-corrected.**\n   - ZYCustom.ini sets HORIZONTAL_EN=N and ROTARY_EN=N. translateYawFromSensor and translateRollFromSensor are gated by vendor.zy.power.aks.hor_en / rot_en, which are unset.\n   - The sensor is accelerometer-only (LIS2DOC/SC7A20TR), so yaw is physically unmeasurable (logs always show Yaw = 0.0). No ToF or camera is present to supply it.\n   - Any side-angle to the wall leaves a left/right trapezoid, and any sideways tilt (roll) leaves a rotated image.\n\n2. **Lens offset is ignored.**\n   - VERTICAL_OFFSET and HORIZONTAL_OFFSET are missing from [AutoKeystone] and vendor.zy.power.aks.ver_off is unset, so translateYOffsetToFrustum returns 0.\n   - The model puts the optical axis at the image centre with a diagonal FOV of 43 deg. Projectors have a vertical throw offset, so for any non-zero pitch the computed pre-warp has the wrong top/bottom width ratio. The result is a residual trapezoid that grows with tilt.\n\n3. **Calibration zero point is suspect.**\n   - vendor.keystone.calibration.bias has pitch -11.96 deg and roll 0.57 deg, while accelerometer bias was never calibrated (0,0,0).\n   - If the factory jig was not square to the wall, or the board is mounted tilted, every auto result is off by a constant pitch, up to about 12 deg.\n   - The current stable reading is pitch -3.3, roll -0.6.\n   - Check: put the projector so the image is rectangular and compare that reading with the bias, using getAutoKeystoneUncalib (0xf13e, read-only).\n\n4. **Coarse steps and deadbands.**\n   - 2 deg re-trigger threshold (SW_TILT_THRESHOLD).\n   - 0.5 deg update deadband.\n   - Integer-degree UI values (autokeystone_pitch/yaw).\n   - Outward floor/ceil to whole pixels in a 1280x720 space.\n   - |angle| > 60 deg is reset to 0.\n\n5. **It often isn't running at all.** Auto is currently off (onoff=0, level=2). It is also suppressed during video by the vfmw_vpp check in NLProvision CheckVideoPlayUtil, and it only re-runs after motion stabilises. So after the projector is bumped, an old or manual warp stays. The trapezoid on screen right now comes from manual yaw=8 / pitch=-2, not from the sensor.\n\n6. **Two possible issues not verified:**\n   - FOV=43 deg is treated as the diagonal FOV (hypot(W/2,H/2)/tan(FOV/2)). If the lens's real throw ratio differs, the correction is too strong or too weak.\n   - Whether Quadrilateral::updatePerspectiveOverlay keeps 16:9 was not decompiled.\n\n**Practical fix:** skip the sensor model. Measure the four on-wall corners and write an exact inverse quad through CusEx.setNativeKeystone(int[8]) or the positions props, with auto set to level 2 so it is not overwritten.",
  "evidence": "Pulled files and dumps are under <scratch>/keystone/.\n- **Vendor libraries** (vendorlib/):\n  - libhitvservice.so, ZYKeystoneService symbols. Key addresses:\n    - Transform3D::translateDistanceToFrustum @0x2272c0: hypotf, tan, pi/360.\n    - translateYOffsetToFrustum @0x2276a8: vendor.zy.power.aks.ver_off / 1000.\n    - translatePitchFromSensor @0x2271a0: 60 deg limit, 0.5 deg deadband, aks.ver_en.\n    - translateYawFromSensor @0x227230: aks.hor_en.\n    - updateDirectlyToFrustum @0x2277e0: aks.roll/.pitch/.yaw overrides, then sincosf and matrix multiply.\n    - KeystoneHal::update @0x24a794: floorf/ceilf, then persist.sys.keystone.update.\n    - initPhysicalSize: 1280x720 when persist.display.720p.\n  - libkeystone.so, hwcomposer.bigfish.so, vendor.hisilicon.hardware.hwcomposerEx@1.0.so.\n  - surfaceflinger (strings switchKeystoneMatrix, persist.sys.keystone.positions).\n  - screen_follow.\n  - String list: vendorlib/hitv_strings.txt.\n- **Framework jar:** fw/HitvShare.jar. AdvancedPictureSetting id table; CusExImpl commands 0xf110/0xf111/0xf11a-0xf120/0xf139-0xf13f (fw/CusExImpl.txt).\n- **Config:** cfg/ZYCustom.ini, pulled from /vendor/etc/ZYCustom.ini: [AutoKeystone] FOV=43, VERTICAL_EN=Y, HORIZONTAL_EN=N, ROTARY_EN=N; [Orientation] SC7A20TR, +X/+Y/-Z, thresholds.\n- **App dumps:**\n  - com.zhiying.settings/dump.txt: ProjectionCra3DSenActivity ON/OFF sequence, FourPointActivity offset ±5, BaseActivity lt/rt/lb/rb defaults.\n  - com.newlink.nlprovision/dump.txt: TempService autoKeystone_3d_Runnable, CheckVideoPlayUtil vfmw_vpp regex.\n- **Disassembly output:** dis_transform.txt, frustum_core.txt.\n- **Logcat:** ks_logcat4000_mine.txt, with the sensor burst at 19:20:55. Another agent overwrote logcat_all.txt in the same folder, so use the _mine copy.\n- **Tools I wrote:** <scratch>/kstools/ (dis.py: capstone Thumb disassembler with PLT and string resolution; dis_range.py; dexstr.py).\n- **Device facts** (getprop): persist.sys.keystone.positions=99,670|1229,692|105,59|1222,27; persist.hisi.keystone.positions=99.1,669.7|1228.9,691.4|105.3,59.1|1221.6,27.0; vendor.keystone.calibration.bias=0.572366,-11.9573,-0; vendor.zy.power.aks.mode=3, level=2, fov=43.0; persist.newlink.autokeystone_onoff=0, yaw=8, pitch=-2; vendor.sensors.chip_name=LIS2DOC; dumpsys media.camera shows 0 cameras.\n- **Rules kept:** read-only throughout. No broadcasts, activities, setprop or key injection. pip installed capstone and pyelftools locally for disassembly."
 },
 "rust": {
  "works": true,
  "target": "armv7-unknown-linux-musleabihf (fully static, no NDK). Toolchain: rustup 1.29.3, rustc 1.100.0 stable-x86_64-pc-windows-gnu in ~/.cargo/bin. Before this task only x86_64-pc-windows-gnu was installed. I added both armv7-unknown-linux-musleabihf and armv7-linux-androideabi with 'rustup target add'. The androideabi target is installed but cannot link without the NDK (no bionic crt/libc stubs), so it is unused. zig and clang are not installed, and no NDK is present under Sdk/.",
  "linker": "rust-lld.exe, which ships with rustup (~/.rustup/toolchains/stable-x86_64-pc-windows-gnu/lib/rustlib/x86_64-pc-windows-gnu/bin/rust-lld.exe). It links against the self-contained musl CRT and libc.a that come with the target's rust-std. The flags are set in rust/pixahello/.cargo/config.toml (build.target = armv7-unknown-linux-musleabihf, linker = \"rust-lld\", rustflags = -C linker-flavor=ld.lld -C link-self-contained=yes -C target-feature=+crt-static -C relocation-model=static). build.sh passes the same flags through CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER/_RUSTFLAGS, so other crates without a config also work. Release profile: opt-level=z, lto=true, codegen-units=1, panic=abort, strip=true.",
  "build_script": "rust/build.sh (Git Bash). Usage: bash \"rust/build.sh\" [crate_dir default pixahello] [--push | --run args...]. It sets MSYS_NO_PATHCONV=1 and adds the target if it is missing. It runs 'cargo build --release --target armv7-unknown-linux-musleabihf' with the rust-lld flags, then strips the binary again with the sysroot's rust-objcopy --strip-all as a safety net and prints the size. With --push it runs 'adb -s <projector-ip>:5555 push <bin> /data/local/tmp/<name>' plus 'chmod 755' (it reconnects first if needed, and every adb call is wrapped in 'timeout 60'). With --run it also executes the binary once. You can override ADB, SERIAL, CARGO and RUSTUP with environment variables.\n\nProject: rust/pixahello (Cargo.toml, .cargo/config.toml, src/main.rs). It uses only std, with no crates.io dependencies. It reads /proc/uptime, lists /dev/input, opens each node with O_RDONLY and closes it again without reading or grabbing (so it takes no events away from other readers), and prints each node's name from /sys/class/input/<n>/device/name.\n\nCommands that were actually run:\n  ~/.cargo/bin/rustup target add armv7-unknown-linux-musleabihf armv7-linux-androideabi\n  cd \"rust/pixahello\" && ~/.cargo/bin/cargo build --release   (5 s)\n  adb -s <projector-ip>:5555 push \".../target/armv7-unknown-linux-musleabihf/release/pixahello\" /data/local/tmp/pixahello\n  adb -s <projector-ip>:5555 shell 'chmod 755 /data/local/tmp/pixahello && /data/local/tmp/pixahello'\n  bash \"rust/build.sh\" --run   (full end-to-end check, passed)\nNote: give adb push a Windows path (D:/...), not /d/...; with MSYS_NO_PATHCONV=1, adb cannot stat a /d/... path.",
  "binary_size_kb": 350,
  "run_output": "file: ELF 32-bit LSB executable, ARM, EABI5 version 1 (SYSV), statically linked, stripped (358864 bytes)\nRunning as uid=2000(shell), groups include 1004(input), context u:r:shell:s0\npixahello: hello from Rust (arm linux)\nuptime: 10774.67 s (raw: 10774.67 38466.85)\n/dev/input: 7 entries\n  /dev/input/event0      open OK    Hi keyboard\n  /dev/input/event1      open OK    Hi mouse\n  /dev/input/event2      open OK    qwerty\n  /dev/input/event3      open OK    Hi Keypad\n  /dev/input/mice        open OK\n  /dev/input/mouse0      open OK    Hi mouse\n  /dev/input/mouse1      open OK    qwerty\npixahello: done\nexit=0",
  "caveats": "1) Size: about 350 KiB. Most of that is the prebuilt std, which is compiled for size by default. To get under 100 KiB you would need nightly with -Zbuild-std=std,panic_abort plus build-std-features=panic_immediate_abort, or no_std with the libc crate. 2) The musl static binary runs fine on this bionic system (kernel 5.10.66) because it makes only raw syscalls and does not use the bionic loader. 3) DNS: musl reads /etc/resolv.conf, which Android does not have, so to_socket_addrs/getaddrinfo on host names will fail. Use IP literals, or put a resolver in the code that queries the netd DNS server (from getprop/dumpsys). 4) Time zone: there is no /etc/localtime or TZ, so local time is UTC. Read persist.sys.timezone and Android's tzdata yourself if you need local time. 5) There is no access to bionic-only APIs: __system_property_get (props), liblog/logcat, binder/AIDL services and Android's NDK APIs. Workarounds: spawn /system/bin/getprop, setprop or log, or write to /dev/kmsg. Reading /dev/__properties__ directly is possible but fiddly. If you need real binder or SurfaceFlinger access, you need the NDK (r27 through sdkmanager or the zip) and the armv7-linux-androideabi target, which is already installed. 6) The shell user is in the input group, so opening /dev/input/event* works from adb shell. A daemon started from init or an app context will need the input group, or root, or a matching SELinux domain (SELinux is permissive on this device today). 7) Opening evdev nodes is safe. Do not use EVIOCGRAB in a daemon unless you mean to steal keys from the Android InputReader. 8) /data/local/tmp/pixahello was left on the device. It is harmless and was run only from adb shell. Nothing on the device was started, changed or broadcast."
 }
}
```
