# PixaStream: Miracast at the projector's native 720p

The PixaPlay 72 Plus has a 1280x720 panel, but its Miracast sink (`com.hisilicon.miracast`, library
`/system/lib/libhiwfd.so`) tells the phone or laptop that its preferred mode is **1080p30**. The source then
encodes 1920x1080 at the same Miracast bitrate, and the projector scales it down to 720p. That spends bits
on pixels the panel cannot show, so every scene cut smears for longer.

PixaStream changes the sink's default `wfd_video_formats` capability string so it advertises **720p30**
instead. The source encodes 1280x720, the same bits go into 2.25x fewer pixels, and nothing is scaled on
the projector.

**This repository does not contain the vendor library.** You patch your own copy, pulled from your own
projector. The patcher refuses any file that is not the exact stock library.

## The patch

Two same-length ASCII edits inside the default string `wfd_video_formats: 38 00 02 02 00000080 ...`:

| Offset | Stock | Patched | Meaning |
|---|---|---|---|
| `0xac28` | `38` | `28` | Native resolution: CEA index 7 (1920x1080p30) to index 5 (1280x720p30) |
| `0xac34` | `00000080` | `00000020` | CEA support mask: bit 7 (1080p30) to bit 5 (720p30) |

| | md5 |
|---|---|
| Stock `/system/lib/libhiwfd.so` (100,828 bytes) | `b5757a8ad13a8fe71e74513791698884` |
| Patched result | `3efcb6d84c86de99159eee2c1d532f7a` |

Both patchers check the input md5, the bytes at each offset and the output md5, and write nothing if any
check fails.

```
adb pull /system/lib/libhiwfd.so
sh pixastream/patch_libhiwfd.sh libhiwfd.so libhiwfd_720p30.so      # POSIX sh + md5sum + dd
python pixastream/patch_libhiwfd.py libhiwfd.so libhiwfd_720p30.so  # same thing, any OS with Python 3
```

## Install (root, no system partition write)

The patched file lives in `/data/vendor/pixastream/` and is **bind-mounted** over `/system/lib/libhiwfd.so`
at boot by the PixaOS boot hook (`/data/local/nlsu/update_after_boot.sh`, which the vendor's
`init.bigfish.rc` runs as root after `sys.boot_completed=1`). The system partition is never modified; remove
the mount and the stock library is back.

Install the PixaOS boot hook first (see the top-level README, "Tuning"). Then, from Git Bash on the PC:

```
export SERIAL=<projector-ip>:5555
adb -s $SERIAL root
adb -s $SERIAL shell 'mkdir -p /data/vendor/pixastream && chown root:root /data/vendor/pixastream && chmod 755 /data/vendor/pixastream'
adb -s $SERIAL push libhiwfd_720p30.so /data/vendor/pixastream/libhiwfd.so
adb -s $SERIAL shell 'chown root:root /data/vendor/pixastream/libhiwfd.so && chmod 644 /data/vendor/pixastream/libhiwfd.so && md5sum /data/vendor/pixastream/libhiwfd.so'
```

Then add the block in [`hook_block.sh`](hook_block.sh) to the boot hook, before its final `exit 0`
(pull the hook, edit it, push it back, and check it with `/vendor/bin/sh -n`). The block only mounts when
the file is root-owned, is not a symlink, no kill switch exists and nothing is mounted there yet. Reboot,
then check:

```
adb -s $SERIAL shell 'grep libhiwfd /proc/self/mountinfo; md5sum /system/lib/libhiwfd.so'   # expect 3efcb6d8...
```

## Undo

- Kill switch, takes effect at the next boot: `touch /data/vendor/pixastream/disabled` (as root).
- Right now: `am force-stop com.hisilicon.miracast; umount /system/lib/libhiwfd.so` (as root), then
  `md5sum /system/lib/libhiwfd.so` shows the stock `b5757a8a...` again.
- Everything PixaOS changed: [`../ROLLBACK.sh`](../ROLLBACK.sh).

## Status

- Installed on one PixaPlay 72 Plus. The md5 values and offsets above are from that firmware only.
- Not verified: no RTSP capture was made to confirm which mode each source negotiates, and there are no
  on-device before/after numbers for Miracast picture quality. The laptop-side simulation in
  [`../docs/MEASUREMENTS.md`](../docs/MEASUREMENTS.md) shows why 720p helps a tight Miracast-style encoder.
- Phones and laptops may still pick another mode from their own preference list; the sink only offers 720p30.
