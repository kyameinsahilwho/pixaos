#!/usr/bin/env python3
"""PixaStream: patch YOUR OWN copy of the projector's Miracast sink library so it advertises
720p30 instead of 1080p30.

Usage:  python patch_libhiwfd.py libhiwfd.so [libhiwfd_720p30.so]

The input must be the stock /system/lib/libhiwfd.so from a Zebronics PixaPlay 72 Plus
(Newlink LT6XX, Hi3751, Android 12 userdebug), pulled with `adb pull /system/lib/libhiwfd.so`.
Its md5 is checked first; any other file is refused, because the offsets are only valid there.

What changes (2 ASCII edits inside the default `wfd_video_formats:` string, same file length):
  0xac28  "38"       -> "28"        native resolution: CEA index 7 (1080p30) -> index 5 (720p30)
  0xac34  "00000080" -> "00000020"  CEA support mask:  bit 7 (1080p30)     -> bit 5 (720p30)
The source then encodes at the projector's native 1280x720 instead of 1920x1080 scaled down.
"""
import hashlib
import sys

ORIG_MD5 = "b5757a8ad13a8fe71e74513791698884"
PATCHED_MD5 = "3efcb6d84c86de99159eee2c1d532f7a"
EDITS = [  # (offset, original bytes, patched bytes)
    (0xAC28, b"38", b"28"),
    (0xAC34, b"00000080", b"00000020"),
]
CONTEXT = (0xAC15, b"wfd_video_formats: ")


def md5(data: bytes) -> str:
    return hashlib.md5(data).hexdigest()


def fail(msg: str) -> "None":
    print(msg, file=sys.stderr)
    sys.exit(1)


def main() -> None:
    if len(sys.argv) not in (2, 3):
        fail("Usage: python patch_libhiwfd.py <stock libhiwfd.so> [output .so]")
    src = sys.argv[1]
    dst = sys.argv[2] if len(sys.argv) == 3 else "libhiwfd_720p30.so"
    try:
        with open(src, "rb") as f:
            data = bytearray(f.read())
    except OSError as e:
        fail(f"Could not read {src}: {e.strerror}. Pull it first with: adb pull /system/lib/libhiwfd.so")

    got = md5(data)
    if got == PATCHED_MD5:
        fail(f"{src} is already the 720p30 build (md5 {got}). Use the stock library as input.")
    if got != ORIG_MD5:
        fail(f"{src} has md5 {got}, not the stock {ORIG_MD5}. This patch only fits that exact "
             "library from the PixaPlay 72 Plus firmware, so nothing was written.")

    off, ctx = CONTEXT
    if bytes(data[off:off + len(ctx)]) != ctx:
        fail("The wfd_video_formats string is not where expected, so nothing was written.")
    for off, old, new in EDITS:
        if bytes(data[off:off + len(old)]) != old:
            fail(f"Unexpected bytes at 0x{off:x}, so nothing was written.")
        data[off:off + len(new)] = new

    out = md5(data)
    if out != PATCHED_MD5:
        fail(f"The patched result has md5 {out}, expected {PATCHED_MD5}, so nothing was written.")
    with open(dst, "wb") as f:
        f.write(data)
    print(f"ok: wrote {dst} ({len(data)} bytes, md5 {out})")
    print("    wfd_video_formats now starts: " + data[0xAC15:0xAC3C].decode("ascii"))


if __name__ == "__main__":
    main()
