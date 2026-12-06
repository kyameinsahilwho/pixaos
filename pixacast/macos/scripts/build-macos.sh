#!/usr/bin/env bash
# Build a self-contained Apple Silicon PixaCast app and disk image.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
resources="$root/app/src-tauri/resources"
if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
  echo "Build PixaCast on an Apple Silicon Mac." >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET=13.0
bash "$root/scripts/build-ffmpeg.sh"
swiftc -O -target arm64-apple-macosx13.0 \
  "$root/audio-helper/pixacast-audio.swift" -o "$resources/pixacast-audio"
(cd "$root/refrecv" && cargo test --release --locked && cargo build --release --locked)
(cd "$root/sender" && cargo test --release --locked && cargo build --release --locked)
cp "$root/sender/target/release/pixacast" "$resources/pixacast"
(cd "$root/app/src-tauri" && cargo test --release --locked)
if [[ "${1:-}" == --run ]]; then
  (cd "$root/app/src-tauri" && cargo build --release --locked)
  cp "$resources/pixacast" "$resources/ffmpeg" "$resources/pixacast-audio" "$root/app/src-tauri/target/release/"
  exec "$root/app/src-tauri/target/release/pixacast-app"
fi
if [[ -z "${APPLE_CERTIFICATE:-}" ]]; then
  unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
fi
(cd "$root/app/src-tauri" && npx -y @tauri-apps/cli@2 build --bundles app,dmg)

mkdir -p "$root/dist"
app="$root/app/src-tauri/target/release/bundle/macos/PixaCast.app"
version="$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$app/Contents/Info.plist")"
cp -R "$app" "$root/dist/"
set -- "$root/app/src-tauri/target/release/bundle/dmg/PixaCast_${version}_"*.dmg
test "$#" -eq 1
cp "$1" "$root/dist/PixaCast-v${version}-macOS-arm64.dmg"
cp "$root/target/ffmpeg/"ffmpeg-*.tar.xz "$root/dist/"
