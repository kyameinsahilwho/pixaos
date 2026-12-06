#!/usr/bin/env bash
# Build and launch PixaCast on macOS in one command.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: PixaCast for macOS must be run on macOS." >&2
  exit 1
fi

for cmd in cargo ffmpeg; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "error: '$cmd' is required." >&2
    if [[ "$cmd" == "ffmpeg" ]]; then
      echo "Install with: brew install ffmpeg" >&2
    else
      echo "Install Rust with: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
    fi
    exit 1
  fi
done

echo "==> Building PixaCast macOS sender (pixacast)..."
(cd "$ROOT/sender" && cargo build --release)

echo "==> Building PixaCast desktop app..."
(cd "$ROOT/app/src-tauri" && cargo build --release)

# Place sender next to the binary for direct non-bundled launch.
cp "$ROOT/sender/target/release/pixacast" "$ROOT/app/src-tauri/target/release/pixacast"
chmod +x "$ROOT/app/src-tauri/target/release/pixacast"

echo "==> Launching PixaCast..."
exec "$ROOT/app/src-tauri/target/release/pixacast-app" "$@"
