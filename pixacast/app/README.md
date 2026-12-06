# PixaCast (Windows app)

A small window that casts this laptop's screen to the **Zeb-Pixaplay 72 Plus** projector running PixaOS. It
replaces `../PixaCast.ps1`: it shows and switches the laptop's Mobile Hotspot, finds the projector, and runs the
native sender `pixacast.exe` (`../sender`) with live stats. Tauri v2, static `ui/` (no bundler), GNU toolchain.

![PixaCast ready](docs/mock-ready-dark.png) ![PixaCast casting](docs/mock-casting-light.png)

(Screenshots are of the UI with its browser mock backend, `ui/mock.js`, so they show placeholder values.)

## Install

Download [**PixaCast_1.0.1_x64-setup.exe**](https://github.com/kyameinsahilwho/pixaos/releases/download/v1.0.1-windows-x64/PixaCast_1.0.1_x64-setup.exe).
The setup EXE contains PixaCast, the casting engine, and Microsoft's offline WebView2 installer.
It installs per user, adds a Start menu shortcut, and installs WebView2 automatically when needed.
Setup works without Internet access. A running PixaCast is closed first so an active cast can stop cleanly.

The [v1.0.0 portable ZIP](https://github.com/kyameinsahilwho/pixaos/releases/tag/v1.0.0)
uses the WebView2 runtime already installed on the PC.

The files are not code-signed, so SmartScreen warns on first start (More info > Run anyway). Requirements: Windows
10/11 x64, a GPU with a hardware H.264 encoder (the sender prefers Intel Quick Sync; only Intel was tested), and the
projector running PixaOS with its PixaCast receiver.

```
ui/            index.html, styles.css, app.js, mock.js (browser-only fake backend)
src-tauri/     Cargo.toml, tauri.conf.json, installer/hooks.nsh, src/{main,cast,discovery,hotspot,prefs,winlist,util,perf}.rs
scripts/       make-icon.ps1, shot-quiet.ps1 (no-click window screenshot), measure.ps1 (startup + idle cost),
               release.sh + portable-README.txt (installer and portable zip)
.cargo/        config.toml: target-dir = C:/pxbuild/pixacast-app (MinGW windres can't build in a path with a space)
```

## Use

1. Start PixaCast (`pixacast-app.exe` in a build, `PixaCast.exe` in the portable zip; one instance: a second launch
   brings the first window forward).
2. **Laptop hotspot** shows Windows Mobile Hotspot (SSID and how many devices joined) with a switch. It shares the
   laptop's current Wi-Fi, so the laptop stays online.
3. The projector line says *Looking for the projector*, then **Zeb-Pixaplay 72 Plus / 192.168.137.x, ready**. When
   nothing answers for two rounds it says *Projector not found* and shows the hotspot name and password (with
   **Copy**) to join from the PixaPlay's Wi-Fi settings.
4. **Cast screen** starts mirroring (the app always duplicates the screen). Options, remembered between runs:
   quality **Balanced 8 / High 12 / Max 16 Mbps**, **30 / 60 fps**, **Sound**, **HEVC**, and **Entire screen** or
   one window from the list of open windows.
5. While casting: elapsed time and a strip with frame rate, bitrate, the projector's buffer (turns red under
   60 ms: the Wi-Fi isn't keeping up), dropped frames and ping, from the sender's `--stats` line once a second.
6. **Stop casting** (or the global shortcut, see below) ends it cleanly: the sender gets Ctrl+C, says BYE to the
   projector and exits (110 ms measured). When the cast ends anywhere else, the window returns to idle with one
   sentence, for example *Stopped on the projector (BACK pressed).*

Discovery runs every 4 s and the hotspot is re-read every 8 s, only while the window is visible and not casting.

## How it works

| Part | Implementation |
|---|---|
| Hotspot | WinRT `NetworkOperatorTetheringManager` (windows 0.62) from the internet connection profile: state, SSID, passphrase, client count, `StartTetheringAsync` / `StopTetheringAsync`. Async commands + `spawn_blocking`. Works unelevated. |
| Discovery | PROTOCOL.md section 10: UDP QUERY `PXC1`+0x01+`{"name":COMPUTERNAME}` to the directed broadcast of every IPv4 interface that is up (GetAdaptersAddresses), 192.168.137.255, 255.255.255.255 and the remembered IP; ANNOUNCE replies come back to the same socket (allowed by Windows Firewall as a response). The datagram's source address wins over the JSON `ip`. Fallback when nothing answers: TCP connect to :47800 on the remembered IP and the 192.168.137.x ARP entries, at most every 10 s. Measured: ANNOUNCE 8 ms after QUERY, a round takes ~170 ms. |
| Sender | Resolved next to the app first (`pixacast.exe`: the installer puts it there as a bundle resource, and `cargo build` copies it there from `bundle.resources`), then `resources\pixacast.exe` (the portable zip's layout), then, in debug builds only, `../sender/target/release/pixacast.exe`. Started with `CREATE_NO_WINDOW`, stdin null, stdout/stderr piped, and put in a **kill-on-close job object**, so it dies with the app (crash included). |
| Stop | A short-lived copy of the app (`--send-ctrl-c <pid>`) attaches to the sender's hidden console and raises Ctrl+C; the sender sends BYE and exits. Killed if still alive after 3 s (1.5 s on app exit). The app clears any inherited "ignore Ctrl+C" flag at start, otherwise the sender inherits it and ignores Stop (that happened when started from Git Bash). |
| End reasons | Built from the sender's `end:` line, its stderr and exit code (`cast::classify`, unit-tested): projector BACK, busy, screensaver, timeouts, Wi-Fi drop, closed window, encoder failure, unreachable projector. |
| Prefs | `%APPDATA%\com.pixaos.pixacast\prefs.json` (quality, fps, hevc, audio, window, last projector), written atomically. |
| Shortcut | `tauri-plugin-global-shortcut` 2.4 (builds fine on the GNU toolchain): stop when casting, else cast to the last projector found with the saved options. Tries **Ctrl+Alt+P**; on the developer's laptop another app already holds it (RegisterHotKey error 1409), so it falls back to **Ctrl+Alt+Shift+P**. The footer shows the active one, and hides when both are taken. |
| Window | 420x600, built hidden in setup() with the OS theme's background colour and title bar (`theme(None)` follows Windows), shown right after build. Light/dark follow the OS via `prefers-color-scheme`. Single instance via a named mutex + registered window message (from the rusty-apps template). |

### Commands and events

| Command | Returns |
|---|---|
| `app_info` | `{version, shortcut, senderPath, computerName}`; shortcut = "Ctrl+Alt+P", "Ctrl+Alt+Shift+P" or null |
| `get_prefs` / `set_prefs(prefs)` | `{quality, fps, hevc, audio, window, lastIp, lastName}` |
| `hotspot_status` / `hotspot_set(on)` | `{state: on\|off\|changing\|unavailable, ssid, passphrase, clients, maxClients, message}` |
| `discover` | `{found: Receiver \| null, others, atMs, tookMs}`; Receiver = `{name, ip, port, id, busy, via: udp\|tcp, hevc}` |
| `list_windows` | window titles |
| `cast_start(options: {ip, name, quality, fps, hevc, audio, window})` | `{ip, name, startedAtMs, mbps, fps, hevc, audio, window}` |
| `cast_stop` / `cast_status` | - / `{casting, info, stats}` |

Events: `cast-started` (CastInfo), `cast-stats` (`{source, fps, mbps, bufferMs, audioBufferMs, rttMs, rxKbps, drops, senderDrops, rxDrops, late, stalls, cpuPct, elapsedS}`), `cast-ended` (`{kind: user|projector|done|error, message, detail, code, elapsedS}`), `cast-error` (shortcut failures, a sentence), `discovery`.

## Build

Toolchain: rustup `stable-x86_64-pc-windows-gnu` (no MSVC), MinGW `windres` from Strawberry Perl, Node for the icon
CLI and the mock screenshots.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cd pixacast/app/src-tauri   # from the repo root
cargo test                 # 13 unit tests (+1 ignored live discovery test)
cargo build --release      # -> C:/pxbuild/pixacast-app/release/pixacast-app.exe (+ pixacast.exe copied next to it)
```

- The sender must be built first (`../sender`, `cargo build --release`): `bundle.resources` copies it next to the app.
- Icons: `powershell -File scripts/make-icon.ps1`, then `npx -y @tauri-apps/cli@2 icon icons/source.png -o icons` in
  `src-tauri` (android/ios folders deleted).
- Release (installer + portable zip into `<repo>/dist-release`): `bash scripts/release.sh`. Add
  `--installer-only` to build just the offline setup EXE. The script builds the sender
  and the app with `--remap-path-prefix` (keeps the builder's home folder out of panic messages), runs
  `npx -y @tauri-apps/cli@2 build --bundles nsis` with a config override that points `bundle.resources` at that
  sender build, then zips `PixaCast.exe` (renamed `pixacast-app.exe`), `WebView2Loader.dll`, `resources/pixacast.exe` and
  `scripts/portable-README.txt`. Installer hooks: `src-tauri/installer/hooks.nsh` (closes a running PixaCast with
  WM_CLOSE to its window class and waits for its single-instance mutex, before install and before uninstall).
- Debug-only test hooks: `pixacast-app.exe --selftest-cast 15` (discover, cast with the saved options, stop after N
  seconds, print every event; PASS/FAIL) and `--selftest-ctrlc` (Stop's Ctrl+C path against `ping`).
- Mock UI in a browser: open `ui/index.html` with Chrome `--allow-file-access-from-files`, with a hash such as
  `#theme=dark&state=casting` (`ready | searching | notfound | nohotspot | unavailable | casting | ended | error | busy`,
  `&source=window`). `scripts/shoot.mjs` from the rusty-apps skill screenshots it headless.

## What was tested (2026-11-30, the developer's laptop, hotspot on, projector on the hotspot)

| Check | Result |
|---|---|
| `cargo test` (debug) | 13 passed: stats-line parsing (with and without receiver stats), end-reason sentences, sender args, IP validation, ANNOUNCE parsing (source IP wins), broadcast maths, QUERY shape, prefs sanitising/defaults, window list, hotspot read (read-only), process clock |
| Live discovery (`discovery_live`, read-only) | two interfaces (Wi-Fi and the hotspot's 192.168.137.1/24); the projector as an ARP hotspot client on 192.168.137.x; ANNOUNCE from **Zeb-Pixaplay 72 Plus** via UDP in 164-187 ms per round |
| Hotspot (read) | state on, SSID (`DESKTOP-XXXX nnnn` form) and passphrase readable unelevated, 1 of 8 clients. `hotspot_set` was **not** called (it was already on; never turned off) |
| `--selftest-ctrlc` | Ctrl+C helper stops a hidden `ping` in 89 ms |
| Live cast 1 (`--selftest-cast 15`) | Projector answered with BYE "user" after 1.3 s: adb (no root) showed it in its screensaver (`DreamActivity`), which covers the PixaOS cast screen. Led to the "screensaver" sentence for a BYE within 3 s |
| Live cast 2 (15 s, projector woken with `input keyevent KEYCODE_WAKEUP`) | PASS: 17 `cast-stats` events, 29-31 fps, projector buffer 183-226 ms, RTT 2-9 ms, 2 late frames. Stop took 3.2 s and ended by kill: the Ctrl+C was ignored because the test was started from Git Bash, whose "ignore Ctrl+C" flag the sender inherited. Fixed by clearing it at app start |
| Live cast 3 (10 s, after the fix) | PASS: 9 stats events; Stop -> sender sent BYE and exited **110 ms** later with code 0, `cast-ended` = "Cast stopped."; projector back on the PixaOS home screen |
| Release exe, real window (no clicks) | Launched 3 times, screenshot with `scripts/shot-quiet.ps1`: found the projector, hotspot row, options, shortcut hint (the real-window screenshots are not published: they show the real hotspot name and addresses). The first run showed a horizontal scrollbar (long window titles widened the picker): fixed with `min-width: 0` |
| Mock UI (headless Chrome, `shoot.mjs`, 420x584 at 1.44x) | ready, searching, not found (join help + password), no answer, hotspot off, unavailable, starting, error, busy, hotspot error, ended, casting; light and dark (`docs/mock-*.png`, placeholder hotspot name and password) |
| v1.0.0 release | `cargo test` 13 passed after the scrub; NSIS installer built; portable `PixaCast.exe` started from the unzipped folder showed its window titled "PixaCast" and was then closed (no cast was started) |

Measured on the release build (`scripts/measure.ps1`, one launch each, 125 % scaling, user idle):

| | |
|---|---|
| `pixacast-app.exe` | 6,190,080 bytes (6.2 MB; fat LTO, stripped) + `pixacast.exe` 1,505,792 bytes next to it |
| Startup | window built 326-356 ms after `main`, shown at 331-361 ms, page loaded 404-437 ms, UI ready (first paint) **442-476 ms** (first launch after a build: 877 ms). Loader before `main`: 31-33 ms |
| Idle CPU (window open, discovery every 4 s, hotspot every 8 s) | 0.28-0.38 s CPU per 30 s = **0.9-1.3 % of one core**, app + 6 WebView2 processes |
| Memory | working set 404-413 MB summed over the 7 processes (app alone 57 MB); private bytes 160-164 MB |

Not tested: turning the hotspot on/off from the app (`hotspot_set`), the global shortcut by a real key press, "Cast a window",
HEVC / 60 fps / Max quality through the app (the sender itself was verified with them earlier), the TCP-probe fallback
against a projector without the UDP responder, clicking through the real window (only screenshots; no clicks were sent),
and installing with the NSIS installer (it was built, not run: install, upgrade, the close-running-app hook and
uninstall are untested), the portable build on a PC without WebView2, and any GPU other than the developer's Intel one.

## Future features (not in this version)

- **Display mode "Projector only"**: show the projector and black out the laptop panel, with a black cover window
  excluded from capture via `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`.
- **Display mode "Extend"**: the projector as a second desktop. Needs a virtual display driver (an IddCx indirect
  display) for the sender to capture.
- Today the app always mirrors (duplicates) the main screen or one window.
- Window size/position memory, an in-app theme switch and a tray icon were left out to keep it minimal.
