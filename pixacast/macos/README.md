# PixaCast for macOS

Cast a Mac's screen and system sound to a Zebronics PixaPlay 72 Plus running PixaOS.

## Install

Download the [Apple Silicon disk image](https://github.com/kyameinsahilwho/pixaos/releases/tag/v1.0.1-macos-arm64)
on macOS 13 or later. Open it, drag PixaCast to Applications, and open the app.
Connect the Mac and projector to the same network, then choose **Cast screen**.
Allow macOS to record the screen and system audio when prompted. macOS may also
ask for local network access.

PixaCast includes the Rust sender, FFmpeg with VideoToolbox, and a ScreenCaptureKit
helper for system audio. You can use your Mac's normal sound output.

## Build from source

On an Apple Silicon Mac with Xcode Command Line Tools, Rust and Node.js, run:

```sh
./scripts/build-macos.sh
```

The app and disk image are written to `dist/`. Use `./run.sh` to build and launch
from the checkout. The repository's [macOS workflow](../../.github/workflows/macos.yml)
tests the sender, verifies the app inside the disk image, and builds for Apple Silicon.

| Path | Purpose |
|---|---|
| `app/` | Tauri desktop app |
| `sender/` | Rust PXC1 sender |
| `audio-helper/` | ScreenCaptureKit audio and window helper |
| `refrecv/` | Reference receiver and protocol tests |
| `scripts/` | Build scripts for the app and bundled FFmpeg |

PixaCast is available under the [MIT license](LICENSE). The app ships [FFmpeg](https://ffmpeg.org/)
as a separate executable under the LGPL v2.1 or later. The disk image contains
its license, and the macOS release includes the matching FFmpeg source archive.
