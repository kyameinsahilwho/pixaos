# PixaCast for macOS

A standalone macOS screen & audio caster for the **Zeb-Pixaplay 72 Plus** projector running **PixaOS**, extracted from [pixaos](https://github.com/kyameinsahilwho/pixaos) and ported exclusively for macOS (Apple Silicon & Intel, macOS 12.0+).

It speaks the exact **PXC1 v1.0** wire protocol (`PROTOCOL.md`) using macOS **AVFoundation** screen capture and hardware **VideoToolbox** (`h264_videotoolbox` / `hevc_videotoolbox`) encoding, wrapped in a lightweight **Tauri v2** native desktop window.

## Downloads

See the [PixaOS v1.0.0 release](https://github.com/kyameinsahilwho/pixaos/releases/tag/v1.0.0)
for macOS downloads. To build from the source archive or this directory, follow the steps below.

## Requirements

- **macOS 12.0+** (Apple Silicon M1/M2/M3/M4 or Intel)
- **Rust** (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`)
- **ffmpeg** (`brew install ffmpeg`)
- *(Optional, for system audio)* **BlackHole 2ch** (`brew install blackhole-2ch`) — PixaCast auto-detects BlackHole / Soundflower / Loopback. Without a virtual audio driver, PixaCast sends continuous digital silence so the projector's master clock stays locked.
- *(Optional, for `.dmg` / `.app` packaging)* **Node.js 18+** (`brew install node`)

## Quick Start (One Command)

```bash
chmod +x run.sh scripts/build-macos.sh
./run.sh
```

`run.sh` builds the macOS `pixacast` sender and the `pixacast-app` Tauri GUI in release mode and launches PixaCast immediately.

### First-Run macOS Permissions

When you start your first cast, macOS will ask for:
1. **Screen Recording** (*System Settings > Privacy & Security > Screen Recording*) — required for capturing your display or a window.
2. **Local Network** — required for discovering your PixaPlay projector over Wi-Fi or Mac Internet Sharing (`UDP 47801` / `TCP 47800`).
3. **Accessibility / Automation** *(only if using "Cast a window")* — used to list and crop to a specific window.

## Building `PixaCast.app` & `.dmg`

```bash
./scripts/build-macos.sh
```

This runs all unit tests, compiles the release sender, and packages `dist/PixaCast.app` and `dist/PixaCast_*.dmg`.

The repository's [macOS workflow](https://github.com/kyameinsahilwho/pixaos/blob/main/.github/workflows/macos.yml)
builds disk images on Apple Silicon and Intel and runs the PXC1 test against the reference receiver.

## CLI Usage (Standalone Sender)

You can also run the sender directly from Terminal without the GUI:

```bash
cd sender && cargo build --release

# Cast primary screen at 720p30, 8 Mbps H.264 (VideoToolbox)
./target/release/pixacast --to 192.168.2.50 --stats

# Cast at 60 fps, 12 Mbps HEVC
./target/release/pixacast --to 192.168.2.50 --fps 60 --bitrate 12 --hevc --stats

# Cast a single window
./target/release/pixacast --to 192.168.2.50 --window "VLC" --stats

# Localhost test against the reference receiver (no projector needed)
../refrecv/target/release/pixacast-refrecv --bind 127.0.0.1:47821 --out /tmp/pxc --once &
./target/release/pixacast --to 127.0.0.1:47821 --source testsrc --seconds 5 --stats
```

## Project Layout

| Path | Purpose |
|---|---|
| `app/` | Tauri v2 macOS desktop app (`PixaCast.app`), `Cmd+Opt+P` global shortcut, UDP/TCP discovery, Internet Sharing status, preferences (`~/Library/Application Support/com.pixaos.pixacast/prefs.json`) |
| `sender/` | macOS `pixacast` PXC1 v1.0 sender: AVFoundation capture, VideoToolbox H.264/HEVC, make-before-break `REQ_IDR` & `REQ_BITRATE`, ABR backlog control, clean `SIGINT` `BYE` shutdown |
| `refrecv/` | Std-only `pixacast_proto` wire protocol library, `pixacast-refrecv` validator receiver, and `pixacast-testsend` |
| `PROTOCOL.md` | Frozen PXC1 v1.0 wire protocol specification |
| `run.sh` | One-command build & launch on macOS |
| `scripts/build-macos.sh` | Release `.app` and `.dmg` packager |

## License

MIT — see [`LICENSE`](LICENSE).
