#!/bin/sh
# PixaStream: patch YOUR OWN copy of the projector's Miracast sink library (libhiwfd.so) so it
# advertises 720p30 instead of 1080p30. POSIX sh + md5sum + dd only, so it runs in Git Bash,
# Linux, macOS (with md5sum from coreutils) or on the projector itself.
#
#   adb pull /system/lib/libhiwfd.so
#   sh patch_libhiwfd.sh libhiwfd.so libhiwfd_720p30.so
#
# The input must be the stock library (md5 b5757a8ad13a8fe71e74513791698884); anything else is
# refused. Two same-length ASCII edits in the default "wfd_video_formats:" string:
#   0xac28 "38"       -> "28"        native mode CEA index 7 (1080p30) -> 5 (720p30)
#   0xac34 "00000080" -> "00000020"  CEA mask bit 7 (1080p30) -> bit 5 (720p30)
# See README.md for the bind-mount install through the boot hook and how to undo it.
set -eu

ORIG_MD5=b5757a8ad13a8fe71e74513791698884
PATCHED_MD5=3efcb6d84c86de99159eee2c1d532f7a

[ $# -ge 1 ] && [ $# -le 2 ] || { echo "Usage: sh patch_libhiwfd.sh <stock libhiwfd.so> [output .so]" >&2; exit 2; }
SRC=$1
DST=${2:-libhiwfd_720p30.so}

[ -f "$SRC" ] || { echo "$SRC not found. Pull it first with: adb pull /system/lib/libhiwfd.so" >&2; exit 1; }
md5() { md5sum "$1" | cut -c1-32; }
at() { dd if="$1" bs=1 skip="$2" count="$3" 2>/dev/null; }   # read $3 bytes at offset $2

GOT=$(md5 "$SRC")
if [ "$GOT" = "$PATCHED_MD5" ]; then
  echo "$SRC is already the 720p30 build (md5 $GOT). Use the stock library as input." >&2; exit 1
fi
if [ "$GOT" != "$ORIG_MD5" ]; then
  echo "$SRC has md5 $GOT, not the stock $ORIG_MD5. This patch only fits that exact library from the PixaPlay 72 Plus firmware, so nothing was written." >&2
  exit 1
fi
[ "$(at "$SRC" 44053 19)" = "wfd_video_formats: " ] || { echo "The wfd_video_formats string is not where expected, so nothing was written." >&2; exit 1; }
[ "$(at "$SRC" 44072 2)" = "38" ] && [ "$(at "$SRC" 44084 8)" = "00000080" ] || { echo "Unexpected bytes at 0xac28/0xac34, so nothing was written." >&2; exit 1; }

TMP="$DST.tmp.$$"
cp "$SRC" "$TMP"
printf '28' | dd of="$TMP" bs=1 seek=44072 conv=notrunc 2>/dev/null        # 0xac28
printf '00000020' | dd of="$TMP" bs=1 seek=44084 conv=notrunc 2>/dev/null  # 0xac34
OUT=$(md5 "$TMP")
if [ "$OUT" != "$PATCHED_MD5" ]; then
  rm -f "$TMP"
  echo "The patched result has md5 $OUT, expected $PATCHED_MD5, so nothing was written." >&2
  exit 1
fi
mv -f "$TMP" "$DST"
echo "ok: wrote $DST (md5 $OUT)"
echo "    wfd_video_formats now starts: $(at "$DST" 44053 39)"
