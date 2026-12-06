# PixaOS

PixaOS makes a cheap 720p Android projector feel faster and cast cleaner, without flashing firmware. It is
a set of small, separately removable pieces for the **Zebronics PixaPlay 72 Plus** (Newlink LT6XX board,
HiSilicon Hi3751, 1 GB RAM, Mali-450 GPU, Android 12 `userdebug`):

| Piece | What it does | Where |
|---|---|---|
| **Tuning** | Retunes the vendor RAM manager, disables unused background apps and adds a small root boot hook (swappiness, cache pressure, background CPU set). Frees about 37 MB of RAM and stops the Google Play services kill/restart loop. | [`tuning/`](tuning/), [`ROLLBACK.sh`](ROLLBACK.sh) |
| **PixaOS launcher** | An 80 KB pure-Java home screen built for D-pad use on a weak GPU: app rows, quick settings (Wi-Fi, Bluetooth, Keystone), and the PixaCast receiver. | [`launcher/`](launcher/) |
| **PixaKeystone** | An exact auto-keystone daemon in Rust (static armv7 binary, no NDK). It reads the accelerometer, models the lens, and writes the largest 16:9 rectangle through the vendor's own keystone service. | [`rust/pixakeystone/`](rust/pixakeystone/) |
| **PixaStream** | Makes the built-in Miracast sink ask for 720p30 (the panel's native size) instead of 1080p30. Ships as a patcher for your own copy of the library, bind-mounted at boot; the system partition is never written. | [`pixastream/`](pixastream/) |
| **PixaCast** | Cast a Windows PC or Mac to the projector at 720p over your local network. The Windows sender uses Quick Sync and the macOS sender uses VideoToolbox. | [Windows](pixacast/app/), [macOS](pixacast/macos/) |

**Why.** Out of the box the projector has about 150 MB of free RAM, Google Play services is killed and
restarted over and over, the stock launcher drops frames, the auto keystone leaves a trapezoid, and
Miracast smears for a second or more after every scene cut. Each piece above targets one of those.

## Device compatibility

Only tested on **one** Zebronics PixaPlay 72 Plus (Newlink `LT6XX`, `Hi3751V553`, Android 12, security patch
2021-10-05, **`userdebug` firmware with `adb root`**). Other Newlink/HiSilicon projectors may be similar, but:

- the tuning, PixaStream and PixaKeystone need `adb root`, which only `userdebug`/`eng` firmware allows;
- PixaStream's patch only fits the exact stock library (the patcher checks its md5 and refuses anything else);
- PixaKeystone talks to the vendor keystone service and a specific accelerometer; run its `probe` first.

The PixaCast **Windows sender** needs Windows 10/11 with an Intel GPU (Quick Sync); it was tested on
Windows 11 with Iris Xe. The **receiver** is part of the PixaOS launcher (any Android 12 device could run it,
but only this projector was tested).

The [**macOS sender**](pixacast/macos/) runs on Apple Silicon with macOS 13 or later. The disk image includes
FFmpeg and captures system audio through ScreenCaptureKit.

## Safety and rollback

- Nothing is flashed and no system partition is written. Every change is a setting, a disabled package, an
  app, or a file under `/data`.
- Each piece has its own off switch: PixaKeystone `touch /data/vendor/pixaks/disabled`, PixaStream
  `touch /data/vendor/pixastream/disabled`, the boot hook is one file you can delete.
- **Full rollback:** [`ROLLBACK.sh`](ROLLBACK.sh) restores every changed setting to the stock value read from
  the projector before any change, re-enables the disabled apps, deletes the boot hook, unmounts
  PixaStream, makes the stock launcher the home screen again and uninstalls the PixaOS launcher. If
  PixaKeystone is installed, run its uninstaller first (it restores the saved keystone values):

  ```
  export SERIAL=<projector-ip>:5555
  bash rust/pixakeystone/install/uninstall.sh --purge
  bash ROLLBACK.sh
  ```
  Then reboot the projector.
- Use at your own risk. A `userdebug` build with root lets you break things this project never touches;
  keep the stock launcher enabled until you trust PixaOS.

## Install

You need Git Bash on Windows (or any POSIX shell), Android platform-tools (`adb`), and the projector on the
same network with network debugging on. All scripts take the projector address from `SERIAL`:

```
adb connect <projector-ip>:5555
export SERIAL=<projector-ip>:5555
```

Prebuilt files are on the [v1.0.0 release](https://github.com/kyameinsahilwho/pixaos/releases/tag/v1.0.0);
build steps are below each piece.

### 1. Tuning and the boot hook (root)

The vendor's `init.bigfish.rc` runs `/data/local/nlsu/update_after_boot.sh` as root once the system has
booted, if it exists. PixaOS uses that file as its only boot hook:

```
adb -s $SERIAL root
adb -s $SERIAL shell mkdir -p /data/local/nlsu
adb -s $SERIAL push tuning/update_after_boot.sh /data/local/nlsu/update_after_boot.sh
adb -s $SERIAL shell 'chmod 0755 /data/local/nlsu/update_after_boot.sh; /vendor/bin/sh -n /data/local/nlsu/update_after_boot.sh && echo ok'
adb -s $SERIAL unroot
```

The other tuning changes are plain settings. These are the ones PixaOS makes; `ROLLBACK.sh` lists the
stock value of every one of them:

```
adb -s $SERIAL shell 'for p in com.android.cellbroadcastreceiver com.android.dynsystem com.android.printspooler com.android.statementservice com.android.storagemanager com.mobisystems.editor.office_registered com.newlink.service2; do pm disable-user --user 0 $p; done'
adb -s $SERIAL shell 'cmd appops set com.zhiying.appstore RUN_ANY_IN_BACKGROUND ignore'
adb -s $SERIAL shell 'setprop persist.sys.lr.dropcache_enable false; setprop persist.sys.lr.kill_launcher_enable false'
adb -s $SERIAL shell 'cmd location set-location-enabled false'
```

The vendor RAM-manager thresholds (`persist.sys.lr.freeram_*`, `persist.sys.lr.efk_launcher_*`), the
animation scales, `netstats_poll_interval` and the cached-app freezer debounce were tuned by hand on the
device; v1.0.0 has no script that applies those exact values (see "Not tested / not done").

### 2. PixaOS launcher

```
adb -s $SERIAL install -r --no-incremental pixaos-launcher-v1.0.0.apk
adb -s $SERIAL shell pm grant com.pixaos.launcher android.permission.BLUETOOTH_CONNECT
adb -s $SERIAL shell appops set com.pixaos.launcher SYSTEM_ALERT_WINDOW allow   # lets a cast open over other apps
```

Make it the home screen. The vendor's provisioning app decides which launcher HOME opens and remembers it
in one file (root):

```
adb -s $SERIAL root
adb -s $SERIAL shell 'f=/data/data/com.newlink.nlprovision/wtp.memory.home; echo "com.pixaos.launcher;com.pixaos.launcher.HomeActivity" > $f; chown system:system $f; chmod 0644 $f; restorecon $f'
adb -s $SERIAL unroot
```

Build it yourself (Android SDK build-tools 36 and platform 35, a JDK 11+, Python 3; no Gradle):

```
bash launcher/build.sh                     # -> launcher/out/pixaos-launcher.apk
```

`build.sh` never stores a password. It signs with `PIXAOS_KS` / `PIXAOS_KS_PASS` if you set them; otherwise
it creates `launcher/keystore/pixaos-debug.jks` with a random password saved next to it as `.pass` (both
gitignored). An APK signed with a different key cannot update an installed one: uninstall first (with the
stock launcher enabled) when you switch between the release APK and your own build.

### 3. PixaKeystone

```
bash rust/build.sh pixakeystone                 # static armv7 binary (rustup target armv7-unknown-linux-musleabihf)
bash rust/pixakeystone/bridge/build.sh          # ksbridge.dex, the bridge to the vendor keystone service
bash rust/pixakeystone/install/install.sh       # needs the boot hook from step 1
```

The installer only copies files and adds a guarded block to the boot hook; it changes no keystone value
and starts nothing. Calibration (level, lens, yaw) is a guided sequence with the remote and a tape
measure: follow [`rust/pixakeystone/README.md`](rust/pixakeystone/README.md) "Bring-up" in order.

### 4. PixaStream (Miracast 720p30)

```
adb -s $SERIAL pull /system/lib/libhiwfd.so
sh pixastream/patch_libhiwfd.sh libhiwfd.so libhiwfd_720p30.so      # or: python pixastream/patch_libhiwfd.py ...
```

Then follow [`pixastream/README.md`](pixastream/README.md) to place it under `/data/vendor/pixastream` and add
the bind-mount block to the boot hook.

### 5. PixaCast (computer to projector)

1. Install the PixaOS launcher (step 2); it contains the receiver. No root needed.
2. On Windows, run the [**PixaCast offline setup EXE**](https://github.com/kyameinsahilwho/pixaos/releases/download/v1.0.1-windows-x64/PixaCast_1.0.1_x64-setup.exe).
   It includes the casting engine and WebView2 setup. PixaCast shows and switches the laptop's Mobile Hotspot,
   finds the projector and casts with live stats. Connect the projector to the laptop hotspot once.
3. Or use the CLI: `pixacast --to <projector-ip> --stats` ([`pixacast/sender/README.md`](pixacast/sender/README.md)),
   or the one-click script [`pixacast/PixaCast.cmd`](pixacast/PixaCast.cmd).

On macOS, see the [Apple Silicon release](https://github.com/kyameinsahilwho/pixaos/releases/tag/v1.0.1-macos-arm64)
and the [macOS setup instructions](pixacast/macos/README.md). Put the Mac and the projector on the same
network and grant PixaCast permission to record the screen.

Build: [`pixacast/app/README.md`](pixacast/app/README.md) (Tauri v2, GNU toolchain) and
[`pixacast/sender/README.md`](pixacast/sender/README.md). The wire protocol is
[`pixacast/PROTOCOL.md`](pixacast/PROTOCOL.md); [`pixacast/refrecv`](pixacast/refrecv) is a reference
receiver and validator for testing senders on one PC.

## Measured results

Full tables, method and caveats: [`docs/MEASUREMENTS.md`](docs/MEASUREMENTS.md).

| | Before | After |
|---|---|---|
| Available RAM (`MemAvailable`) | 195 MB | **232 MB** (+19%) |
| Google Play services kills (last 4000 events) | 156 | **4** |
| CPU pressure, PSI `some` avg60 | 9.10 | **3.35** (not equal uptimes; see the caveats) |
| Stock launcher frame time p50 / p99 | 14 / 19 ms | 14 / 20 ms (unchanged: GPU-bound, hence the new launcher) |
| Worst first frame after a scene cut, SSIM (Miracast-like encode vs PixaCast, about 6 Mbps) | 0.019 | **0.974** |
| PixaCast live on the projector | | 29-31 fps, 183-226 ms buffer, RTT 2-9 ms |
| PixaCast sender CPU (i5-1240P) | | 9.7% of one core |
| PixaKeystone | trapezoid from a stale manual offset | exact model, 59 host tests, 574 KiB static binary |

## Not tested / not done

- Only one projector, one firmware and one laptop. Nothing was tested on other Zebronics or Newlink models.
- No apply script for the hand-tuned RAM-manager thresholds, animation scales, netstats poll interval and
  freezer debounce; their stock values are in `ROLLBACK.sh`.
- PixaOS launcher frame times were not benchmarked the same way as the stock launcher.
- PixaKeystone: the host maths is covered by 59 tests and the vendor bridge was verified on the device,
  but the open on-device checks are listed in its README ("Verify on the device first"). Lens distortion
  (barrel/pincushion) cannot be corrected with four corners.
- PixaStream: no RTSP capture of the negotiated mode and no on-device picture-quality numbers.
- PixaCast: tested over the laptop's Mobile Hotspot only; not through a router, not with other Intel GPUs
  or with AMD/NVIDIA encoders. Protected (DRM) video captures as black. HEVC and 60 fps were verified
  against the reference receiver, not on the projector. Switching the hotspot from the app, the global
  shortcut and "Cast a window" were not tested (see the app README).
- `ROLLBACK.sh` was written alongside each change; a full install-then-rollback cycle has not been run end
  to end as part of this release.

## Future

- **PixaCast "Projector only" mode**: cast while the laptop's own screen goes dark, like Windows' "Second
  screen only".
- **PixaCast "Extend" mode**: a virtual second monitor on the projector instead of a mirror.
- **True Wi-Fi Direct** for PixaCast: a direct link between laptop and projector with no hotspot, so the
  laptop keeps its normal Wi-Fi.
- A scripted, reversible tuning apply with the exact values; scene-cut keyframes in the native sender.

## Repository layout

```
ROLLBACK.sh            undo everything (see Safety)
tuning/                the root boot hook
launcher/              PixaOS launcher + PixaCast receiver (Java, Gradle-free build.sh)
rust/build.sh          static armv7 musl build helper (no NDK)
rust/pixakeystone/     PixaKeystone daemon, vendor bridge, installer
rust/pixahello/        toolchain smoke test
pixastream/            libhiwfd patcher + boot-hook block
pixacast/              PROTOCOL.md, app/ (Windows app), sender/ (CLI), ffsender/ (ffmpeg prototype), refrecv/
docs/                  design notes, reviews, MEASUREMENTS.md
tools/                 bench.sh and focus.sh (on-device measurement helpers)
```

## License

MIT, see [`LICENSE`](LICENSE). The release binaries include open-source Rust crates and musl libc; their
licenses are listed in [`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt). Zebronics, Newlink, HiSilicon and other names belong to their owners; this
project is not affiliated with them and contains none of their files.
