#!/usr/bin/env bash
# Builds the PixaCast Windows release: the NSIS installer and the portable zip, into <repo>/dist-release.
#   bash scripts/release.sh [--installer-only]
# Git Bash; rustup stable-x86_64-pc-windows-gnu, MinGW windres, Node.
# Build folders live outside the project (MinGW windres fails in a path with a space), under $PXBUILD.
# --remap-path-prefix keeps the builder's home folder and checkout path out of the panic messages in both exes.
set -euo pipefail
if [[ "$#" -gt 1 || ( "$#" -eq 1 && "$1" != --installer-only ) ]]; then
  echo "Usage: $0 [--installer-only]" >&2
  exit 2
fi
here="$(cd "$(dirname "$0")/.." && pwd)"          # pixacast/app
repo="$(cd "$here/../.." && pwd)"                  # repo root
PXBUILD="${PXBUILD:-C:/pxbuild}"
ver="$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/src-tauri/Cargo.toml" | head -n1)"
out="$repo/dist-release"
mkdir -p "$out"

winpath() { cygpath -w "$1" 2>/dev/null || echo "$1"; }
flags="--remap-path-prefix=$(winpath "$HOME")=~"
flags+=$'\x1f'"--remap-path-prefix=$(winpath "$repo")=/pixaos"
export CARGO_ENCODED_RUSTFLAGS="$flags"

echo "1/3 sender (pixacast.exe)"
cargo build --release --manifest-path "$repo/pixacast/sender/Cargo.toml" --target-dir "$PXBUILD/pixacast-sender-rel"
sender="$PXBUILD/pixacast-sender-rel/release/pixacast.exe"

echo "2/3 app + NSIS installer"
override="$(mktemp)"
printf '{"bundle":{"resources":{"../../sender/target/release/pixacast.exe":null,"%s":"pixacast.exe"}}}' "$sender" > "$override"
(cd "$here/src-tauri" && npx -y @tauri-apps/cli@2 build --bundles nsis --config "$override")
rm -f "$override"
setup="$PXBUILD/pixacast-app/release/bundle/nsis/PixaCast_${ver}_x64-setup.exe"
cp "$setup" "$out/PixaCast_${ver}_x64-setup.exe"

if [[ "$#" -eq 1 ]]; then
  (cd "$out" && sha256sum "PixaCast_${ver}_x64-setup.exe")
  exit 0
fi

echo "3/3 portable zip"
stage="$(mktemp -d)"
cp "$PXBUILD/pixacast-app/release/pixacast-app.exe" "$stage/PixaCast.exe"
# GNU builds load WebView2 through this DLL at run time (MSVC builds link it statically).
cp "$PXBUILD/pixacast-app/release/WebView2Loader.dll" "$stage/"
# Windows names ignore case, so "pixacast.exe" cannot sit next to "PixaCast.exe": it goes in resources\,
# the app's second place to look (cast::sender_path).
mkdir -p "$stage/resources"
cp "$sender" "$stage/resources/pixacast.exe"
sed "s/@VERSION@/$ver/g" "$here/scripts/portable-README.txt" | sed 's/$/\r/' > "$stage/README.txt"
zip="$out/PixaCast-v${ver}-portable.zip"
rm -f "$zip"
# Python's zipfile writes "/" separators (Windows PowerShell 5.1 Compress-Archive writes "\", which some unzippers
# turn into a file literally named "resources\pixacast.exe").
python -I -c '
import os, sys, zipfile
stage, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for root, _, files in os.walk(stage):
        for f in sorted(files):
            p = os.path.join(root, f)
            z.write(p, os.path.relpath(p, stage).replace(os.sep, "/"))
' "$(winpath "$stage")" "$(winpath "$zip")"
rm -rf "$stage"

# One checksum file for every asset in dist-release (the launcher APK, pixaks-armv7, ksbridge.dex and refrecv come
# from their own build scripts).
(cd "$out" && sha256sum $(ls | grep -v "^SHA256SUMS") | tee SHA256SUMS.txt)
