#!/usr/bin/env bash
# Build a Rust crate as a fully static armv7 musl binary for the PixaPlay projector
# (HiSilicon Hi3751, 32-bit Android 12 userland). No Android NDK required:
# links with the rust-lld + self-contained musl CRT shipped by rustup.
#
# Usage: ./build.sh [crate_dir] [--push] [--run [args...]]
#   crate_dir  default: pixahello (relative to this script)
#   --push     adb push to /data/local/tmp/<bin> and chmod 755
#   --run      push, then run it once via adb shell (remaining args passed through)
#
# One-time setup:  rustup target add armv7-unknown-linux-musleabihf
set -euo pipefail
export MSYS_NO_PATHCONV=1

HERE="$(cd "$(dirname "$0")" && (pwd -W 2>/dev/null || pwd))"
CRATE="pixahello"
if [[ $# -gt 0 && "$1" != --* ]]; then CRATE="$1"; shift; fi
[[ "$CRATE" = /* || "$CRATE" =~ ^[A-Za-z]: ]] || CRATE="$HERE/$CRATE"

PUSH=0; RUN=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --push) PUSH=1; shift ;;
    --run)  PUSH=1; RUN=1; shift; break ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

TARGET=armv7-unknown-linux-musleabihf
CARGO="${CARGO:-$HOME/.cargo/bin/cargo}"
RUSTUP="${RUSTUP:-$HOME/.cargo/bin/rustup}"
ADB="${ADB:-$LOCALAPPDATA/Android/Sdk/platform-tools/adb.exe}"
SERIAL="${SERIAL:-}"   # projector ADB address, e.g. <projector-ip>:5555 (only for --push/--run)

"$RUSTUP" target list --installed | grep -qx "$TARGET" || "$RUSTUP" target add "$TARGET"

# Flags are passed here too, so crates without their own .cargo/config.toml work.
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUSTFLAGS="-C linker-flavor=ld.lld -C link-self-contained=yes -C target-feature=+crt-static -C relocation-model=static"

( cd "$CRATE" && "$CARGO" build --release --target "$TARGET" )

BIN_NAME="$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$CRATE/Cargo.toml" | head -1)"
OUT="$CRATE/target/$TARGET/release/$BIN_NAME"

# Strip (Cargo profile strip=true usually already did it; this is a safety net).
SYSROOT="$("$HOME/.cargo/bin/rustc" --print sysroot)"
OBJCOPY="$(ls "$SYSROOT"/lib/rustlib/*/bin/rust-objcopy* 2>/dev/null | head -1 || true)"
if [[ -n "$OBJCOPY" ]]; then "$OBJCOPY" --strip-all "$OUT" "$OUT.tmp" && mv -f "$OUT.tmp" "$OUT"; fi

SIZE=$(stat -c %s "$OUT")
echo "built: $OUT ($SIZE bytes, $((SIZE/1024)) KiB)"
command -v file >/dev/null && file "$OUT" || true

if [[ $PUSH -eq 1 ]]; then
  [[ -n "$SERIAL" ]] || { echo "Set SERIAL to the projector's ADB address to push, for example SERIAL=<projector-ip>:5555." >&2; exit 1; }
  timeout 60 "$ADB" -s "$SERIAL" get-state >/dev/null 2>&1 || timeout 60 "$ADB" connect "$SERIAL"
  timeout 60 "$ADB" -s "$SERIAL" push "$OUT" "/data/local/tmp/$BIN_NAME"
  timeout 60 "$ADB" -s "$SERIAL" shell chmod 755 "/data/local/tmp/$BIN_NAME"
fi
if [[ $RUN -eq 1 ]]; then
  timeout 60 "$ADB" -s "$SERIAL" shell "/data/local/tmp/$BIN_NAME" "$@"
fi
