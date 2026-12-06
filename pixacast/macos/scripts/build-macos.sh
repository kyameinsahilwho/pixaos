#!/usr/bin/env bash
# Build PixaCast.app and PixaCast.dmg for macOS into dist/.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: scripts/build-macos.sh must be run on macOS." >&2
  exit 1
fi

echo "==> Running unit tests..."
(cd "$ROOT/refrecv" && cargo test --release --locked)
(cd "$ROOT/sender" && cargo test --release --locked)

echo "==> Building release sender..."
(cd "$ROOT/refrecv" && cargo build --release --locked)
(cd "$ROOT/sender" && cargo build --release --locked)
(cd "$ROOT/app/src-tauri" && cargo test --release --locked)

echo "==> Building macOS .app and .dmg via Tauri CLI..."
(cd "$ROOT/app/src-tauri" && npx -y @tauri-apps/cli@2 build --bundles app,dmg)

mkdir -p "$ROOT/dist"
cp -R "$ROOT/app/src-tauri/target/release/bundle/macos/PixaCast.app" "$ROOT/dist/"
cp "$ROOT/app/src-tauri/target/release/bundle/dmg/"*.dmg "$ROOT/dist/"

echo "==> Done! Outputs in $ROOT/dist:"
ls -la "$ROOT/dist"
