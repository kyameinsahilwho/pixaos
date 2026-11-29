# PixaKeystone (`pixaks`)

Exact keystone correction for the Zebronics/Newlink PixaPlay (HiSilicon Hi3751, Android 12, 1280x720).
The binary is a single static armv7 musl file (std only, about 570 KiB) that does four things:

- Reads the LIS2DOC (LIS2DW12-class) accelerometer **read-only** through `/dev/hi_i2c`. It reads only bus 4, only the vendor addresses 0x31/0x33, and only registers 0x0F and 0x20..0x2D (0x26 only once the chip is known to be a LIS2DW12; on LIS2DH/SC7A20 it is REFERENCE). The binary contains no write ioctl. It can also use the vendor's `ZYModuleOrientation` output instead.
- Computes a pinhole model (fx, fy, cx, cy, roll/pitch/yaw, body trims) and the **largest inscribed 16:9 rectangle** on the wall. The centre is the feasible point closest to the quad centroid with 0.1% height slack, so noise-sized pose changes cannot make the picture jump sideways. Whole-pixel corners are the floor/ceil choice whose wall image is closest to a rectangle, and that same integer quad goes to graphics and video.
- Writes `persist.sys.keystone.positions`, the `hisi` video copy and the `update` trigger in one step, zeroes the vendor 3D layer in the same transaction, waits for the props to settle and verifies them within 1 px (the vendor HAL re-rounds outward). Any failure rolls every touched key back. The vendor Point layer (`lt/rt/lb/rb`) is written only with `point_layer=1` (see A5).
- Runs a daemon that polls at 0.2 Hz while idle and 5 Hz while moving. It is blocked in `poll()` the rest of the time and uses a 0600 unix socket (peer uid 0/2000 only) for control.

Everything lives in `/data/vendor/pixaks` (root 0755; `/data/vendor` and `/data` are not world-writable, unlike `/data/local`). As root, `pixaks` refuses to use `pixaks.conf` or `original.props` unless they and the directory are root-owned, not symlinks and not group/world-writable, and restore only ever writes keystone keys.

Design and review: [`docs/keystone_design.md`](../../docs/keystone_design.md).

## Build / test (PC)
```
bash rust/build.sh pixakeystone        # from the repo root
bash rust/pixakeystone/bridge/build.sh  # vendor bridge -> bridge/out/ksbridge.dex
cd rust/pixakeystone && cargo test --lib --target x86_64-pc-windows-gnu
```
The host tests include an independent physical simulator (`src/testsupport.rs`: Rodrigues body rotations, ray/plane intersection) that checks the wall image is a gravity-aligned 16:9 rectangle, that the content warp is a pure scale (sx = sy), and the whole chain sensor mount -> Frame -> pipeline -> flipped mapping -> true pose with trims.

## Install (writes to the device: only with the owner's OK)
Run `SERIAL=<projector-ip>:5555 bash install/install.sh`. It uses `adb root`, stops a running daemon, pushes the binary to `/data/vendor/pixaks/pixaks.new` and renames it into place, and installs `bridge/out/ksbridge.dex` as `/data/vendor/pixaks/ksbridge.dex` (the bridge `apply` uses to call the vendor keystone service). It then rewrites the existing root hook `/data/local/nlsu/update_after_boot.sh` with `install/hook_edit.awk`: the `install/boot_snippet.sh` block goes before the final `exit 0`, the new file is syntax-checked with `/vendor/bin/sh -n`, gets the old file's owner, mode and SELinux label, and replaces it by rename. A copy of the original hook is kept as `/data/vendor/pixaks/update_after_boot.sh.orig`. No `.rc` file is edited, no keystone prop is changed and nothing is started.

The hook block starts `pixaks daemon --detach --delay 45` only if the directory and the binary are root-owned, not symlinks and not group/world-writable. `--detach` forks twice; the grandchild moves into its own cgroups and writes the pid file, and only then signals the waiting parent through a pipe, so the hook (an init `exec`) returns after the daemon has left its cgroups.

Run every command below as root, for example `adb root; adb shell /data/vendor/pixaks/pixaks <cmd>`.

## Bring-up (in this order)
0. `pixaks probe`. Check that WHO_AM_I is 0x44, the ODR is non-zero, the data changes and the burst read matches the single-byte reads. This command saves `sigma_deg`.
   `pixaks snapshot` saves every original keystone prop to `original.props`; any first write would also do this automatically (always before anything is zeroed).
   `pixaks vendor-off` sets aks level 2, onoff 0 and the boot/shift triggers to 0. It does not stop the sensor mission, and it checks that the sensor is still live afterwards.
1. **Identify corners.** Run `pixaks apply --identity` (exact full panel, vendor 3D zeroed). Then:
   - `pixaks identify-corner TL 40`: note which wall corner moved.
   - `pixaks identify-corner TR 40`: note which wall corner moved.
   - `pixaks identify-corner reset`
   - `pixaks set-mapping TL=<wall corner> TR=<wall corner>`. All 8 mappings are possible (x-flip, y-flip, row/column order), because `fac_flipmode=3`. Repeat this step if the mounting or flip mode changes.
2. **Optical level calibration.** Let the projector warm up for about 20 minutes. With the identity quad on the wall, shim the projector until the top and bottom widths match within 2 mm and the left and right heights match (this also makes yaw 0). Measure the heights of the two bottom corners above the floor and the bottom width, as you face the image, then run
   `pixaks calibrate-level --bl <h> --br <h> --width <w>` (same unit).
   This stores g0 (with g = −a; standard error below 0.02°), resets `trim_pitch` and `yaw_user` to 0, and stores the residual roll from the bottom corners (within ±1°) as `trim_roll`. A squared identity image of a rolled projector is still a rectangle, so without the corner heights roll would not be pinned. If the level moved more than 0.1° against an earlier calibration, the forward axis and both sign tests are cleared.
   Next, raise the nose **8–25°** with a shim under **both** front feet and run `pixaks calibrate-axis`. This step is mandatory.
   Then run the two sign tests (cross-axis must stay below 5% of the main axis, about 3° of axis error):
   - `pixaks sign-test pitch`: shim under both FRONT feet, which must read +.
   - `pixaks sign-test roll`: shim under both LEFT feet, so the right side is lower, which must read +. If it reads −, the raw sensor axes are left-handed and `roll_sign=-1` is stored; repeat the test if the shim was not on the left.

   The convention is +roll = right side down. The review's line "a shim under the right side must give φ>0" contradicts that convention, so the test checks the physical meaning instead.
3. **FOV / cy.** Still level and square with the identity quad (both commands check the identity quad and |pitch| < 0.3°; `--force` skips the checks):
   - `pixaks set-fov measure2 <d1> <w1> <d2> <w2>` (two distances, independent of where the projection centre sits) or `pixaks set-fov measure <D> <W_img> [<H_img>]` (D from the lens front; with H_img it also stores `fy_ratio`). Alternatives: `set-fov <deg> diag|horiz` or `set-fov throw <ratio>`.
   - `pixaks set-cy measure <lens_h> <bottom_h> <top_h>`, with heights measured from the floor.
   Auto mode stays blocked until both FOV and cy are measured.
4. **Yaw squaring.** Run `pixaks apply`, show the launcher's Keystone grid, then use `pixaks nudge-yaw +0.5` / `-0.1` until the left and right edges are equal. You can also tape the four edges (and optionally the bottom corner heights) and run `pixaks fix-from-measure top bottom left right [bl_h br_h]`. This solves trim_pitch, yaw and trim_roll jointly by Gauss-Newton.
5. **Enable the daemon.** Run `pixaks enable`, then `pixaks daemon --detach` (later boots start it from the hook). `pixaks status` should report auto mode as `ready`.

The daemon has these safety behaviours:
- At start it first checks for a saved user override, for the vendor auto keystone switched on in Settings (`autokeystone_onoff=1`) and for a Point layer that changed while it was down; any of these means user override and `vendor-off` is not run. If only `positions` changed (vendor recompute), it re-applies.
- After a power-off move: a startup difference of more than 0.5° goes straight to MOVING. Slow drift: more than 0.8° held for 60 s triggers a re-apply.
- Stability is judged against the measured sigma (std < max(0.08°, 3σ)), and window means are compared by standard error.
- Applies are deferred while video plays (unless the move is larger than 3°) and while a non-keystone page of `com.zhiying.settings` (Wi-Fi, Bluetooth, ...) is in front.
- Writes are limited to 1 per 2 s and 20 per minute, counting failed attempts; 3 consecutive failed writes block auto mode until `pixaks ctl resume` or `pixaks apply`.
- Out-of-range angles are refused, never clamped.
- **User override**: a change of any keystone prop beyond 1 px, or a keystone/picture page (`.NewScale.`, `.projection.`, `.dlpsetting.`, `.pictureSetting.`) in front, stops auto mode; nothing is re-applied until `pixaks apply` or `pixaks ctl resume`. The override survives a reboot.

## Revert
- Instant stop: `touch /data/vendor/pixaks/disabled`. This is the kill switch: no writes, the daemon exits within 30 s and does not start at boot.
- `pixaks off` stops the daemon, writes `original.props` back exactly (positions, hisi, Point layer, vendor 3D and aks props), resets the vendor-off keys that did not exist before (boot/shift triggers) and sets `enabled=0`.
- `pixaks vendor-on` re-enables only the vendor auto keystone state. `pixaks restore` writes the full snapshot back.
- Full removal: `SERIAL=<projector-ip>:5555 bash install/uninstall.sh [--purge]`. It runs `off`, sets the kill switch, removes the hook block the same atomic way and, with `--purge`, deletes `/data/vendor/pixaks`.
- The vendor's own FourPoint reset in Settings keeps working, and the daemon treats it as a user override.

## Verify on the device first (assumptions)
- **A1 (ioctl layout).** `probe` reads WHO_AM_I. A wrong layout only gives EFAULT on reads.
- **A5 (props path redraws, Point layer).** Check that writing `positions` + `update` redraws both graphics and video (`apply --identity`, then a warp, `screencap`). The vendor keeps `lt/rt/lb/rb` at identity while `positions` carries the warp; if SurfaceFlinger combines both, writing the quad into both would warp twice. Only after a screencap with a non-identity Point layer shows a single warp, set `pixaks set point_layer 1` so vendor recomputes reproduce our quad (review #3). With `point_layer=0` a vendor recompute shows up as an override and stops auto mode (safe).
- **vendor-off via props.** The vendor may cache the level internally. If it still re-applies, the CusEx `interceptAutoKeystone(2)` path is needed.
- **Projective warp (A6).** Check that the grid diagonals have no kink.
- **Boot survival (A11).** After a reboot, `pidof pixaks` and `pixaks.log` ("detached; cgroups: ...").
- **Lens distortion.** Four corners cannot correct barrel or pincushion distortion, so edges may bow by 0.5–1%.
