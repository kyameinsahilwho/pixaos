#!/usr/bin/env bash
# Build the FFmpeg subprocess shipped inside PixaCast using Apple system frameworks.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
version=8.1.4
sha256=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
archive="ffmpeg-${version}.tar.xz"
work="$root/target/ffmpeg"
resources="$root/app/src-tauri/resources"
mkdir -p "$work" "$resources"
cd "$work"
if [[ ! -f "$archive" ]]; then
  curl --fail --location --retry 3 "https://ffmpeg.org/releases/$archive" -o "$archive.part"
  mv "$archive.part" "$archive"
fi
printf '%s  %s\n' "$sha256" "$archive" | shasum -a 256 --check
tar -xf "$archive"
cd "ffmpeg-${version}"
export MACOSX_DEPLOYMENT_TARGET=13.0
./configure \
  --disable-autodetect --disable-network --disable-doc --disable-debug \
  --disable-ffplay --disable-ffprobe --disable-gpl --disable-nonfree \
  --enable-static --disable-shared --disable-everything \
  --enable-avfoundation --enable-videotoolbox \
  --enable-indev=avfoundation,lavfi --enable-protocol=file,pipe \
  --enable-decoder=rawvideo,wrapped_avframe,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le \
  --enable-encoder=h264_videotoolbox,hevc_videotoolbox,pcm_s16le,wrapped_avframe \
  --enable-muxer=h264,hevc,pcm_s16le,null \
  --enable-bsf=h264_metadata,hevc_metadata \
  --enable-filter=scale,crop,pad,format,setsar,fps,aresample,testsrc2
make -j "$(sysctl -n hw.logicalcpu)" ffmpeg
cp ffmpeg "$resources/ffmpeg"
cp COPYING.LGPLv2.1 "$resources/FFmpeg-LGPL-2.1.txt"
