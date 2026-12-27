<div align="center">

<img src="assets/opennvd.png" alt="OpenNVD Logo" width="120" />

# OpenNVD

**A native, lightweight desktop client for Intelbras NVD recorders in Rust.**

Hardware-accelerated multi-camera RTSP live view, Picture-in-Picture, interactive 24-hour HDD playback, and lossless MP4 clip export — powered by **`egui` (`eframe` / `glow`)** and **`libmpv`** (tested against the **NVD 1404 P** on LAN), with zero Electron, zero cloud/P2P dependency, and clean **Linux** & **Windows** support.

[![CI](https://github.com/Emeseis/OpenNVD/actions/workflows/ci.yml/badge.svg)](https://github.com/Emeseis/OpenNVD/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Emeseis/OpenNVD?label=release&color=2ea043)](https://github.com/Emeseis/OpenNVD/releases)
![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20Windows-0078D4)
![Rust](https://img.shields.io/badge/rust-1.95%2B-F74C00)
[![License: MIT](https://img.shields.io/badge/license-MIT-555555)](LICENSE)

</div>

## Download & Installation

Pre-built packages for Linux and Windows (along with `SHA256SUMS.txt`) are published automatically on the **[GitHub Releases](https://github.com/Emeseis/OpenNVD/releases)** page:

- **Fedora (`x86_64`)** — includes desktop entry, icons, and AppStream metadata for KDE Discover / GNOME Software:
  ```bash
  sudo dnf install ./opennvd-<version>-1.fedora.x86_64.rpm
  ```
- **Ubuntu / Debian / Mint (`amd64`)** — includes desktop entry, icons, and AppStream metadata:
  ```bash
  sudo apt install ./opennvd_<version>_amd64.deb
  ```
- **Other Linux distros (`x86_64`)** — download `opennvd-<version>-linux-x86_64.tar.gz`, extract, and run `./install.sh` (or `./uninstall.sh` to remove). Requires `libmpv` installed on your distro.
- **Windows (`x86_64`)** — bundled with `libmpv-2.dll`, native app icon, and no console window:
  - **Installer:** `OpenNVD-<version>-windows-x86_64-setup.exe` (English & Português BR, per-user or system-wide, Start Menu/Desktop shortcuts & uninstaller).
  - **Portable:** `opennvd-<version>-windows-x86_64-portable.zip` (extract and run `opennvd.exe`).
  - *Note:* Windows builds are currently unsigned; if Windows SmartScreen warns on first launch, click **More info → Run anyway** (you can verify downloads against `SHA256SUMS.txt`).

## Features

### Live View
- **Hardware-accelerated multi-camera RTSP playback** (`libmpv` + OpenGL FBO rendering, `hwdec=auto-safe`, low-latency TCP transport, muted by default).
- **Clickable Presets** persisted in TOML (`~/.config/opennvd/config.toml` on Linux, `%APPDATA%\opennvd\config.toml` on Windows):
  - Create from layout templates (`1` Fullscreen, `2` Side by Side, `3` Featured `1+2`, `4` Grid `2×2`) or clone existing presets.
  - Right-click presets to **Edit**, **Duplicate**, or **Delete** (with instant **Undo** banner).
  - Reorder presets with `↑`/`↓` (saved immediately), with explicit contextual **Save / Undo** for per-preset edits.
- **Per-camera Aspect Ratio (`16:9`, `Original`, `Fill`, `4:3`)** saved per slot inside each preset — fixes streams opening squished in `4:3`.
- **Smooth draggable layout dividers** between camera slots (saved per preset, double-click a divider to reset), using deferred FBO reallocation + GPU `glBlitFramebuffer` scaling for stutter-free dragging.
- **Double-click any camera** to maximize it instantaneously without reconnecting (`Esc` or double-click again to restore), while hidden slots suspend OpenGL rendering and UI repaints.
- **Picture-in-Picture (PiP) mode** (`P`, top-bar **PiP** button, or `Right-click → Picture-in-Picture`): turns OpenNVD into a compact, borderless, draggable & aspect-locked floating single-camera monitor (opens at `640×360` in the bottom-left corner, restores previous window size/state on exit) with hover-only controls (switch channel, toggle `Main`/`Extra`, snapshot, restore) and `Ctrl+Scroll` scaling, automatically pausing the other slots to save CPU/GPU/bandwidth. Includes native Always-on-Top on Windows/X11 and a one-click **KDE Plasma Wayland KWin Overlay Rule** so PiP floats above fullscreen apps (such as Remmina).
- **Smart background power saving**: suspends OpenGL rendering & UI repaint wakeups immediately when minimized/occluded (for instant 0 ms resume) and automatically pauses idle live RTSP streams after 60 seconds hidden to drop CPU, GPU, and network usage to zero.
- **Automatic Keep Screen Awake** (enabled by default in **NVR Settings → Display & Power**): prevents the display from turning off due to inactivity while live cameras are visibly playing on screen (including PiP), using native session inhibitors (Linux D-Bus `ScreenSaver` / `PowerManagement` / XDG Portal and Windows `SetThreadExecutionState`), automatically restoring OS power settings when minimized, hidden, switched to Recordings, or closed.
- **Bounded auto-retries** (stops retrying disconnected/empty channels after 3 attempts and presents a manual **Retry** button).
- **Instant native-resolution PNG Snapshots** (`Right-click → Save Snapshot (.png)` → `Pictures/OpenNVD`).
- **Auto-connect in background** to fetch recorder model (`updateSerial`), NVR clock, and channel names via Intelbras/Dahua HTTP CGI Digest Authentication.

### HDD Recordings & Playback
- **Monthly Calendar Picker** synced with the NVR clock (`getCurrentTime`) and channel selector.
- **Intelbras/Dahua `mediaFileFind.cgi` search** with automatic classification of **Motion / Event** (orange) and **Continuous** (blue) clips.
- **Interactive 24-Hour Timeline** with zoom levels (`24h`, `6h`, `2h`, `30m`), horizontal panning, hover timestamp tooltip, and direct click-to-play.
- **Fast progressive HTTP `.dav` playback** via `/RPC2_Login` + `/RPC_Loadfile` into `libmpv`'s RAM cache (~3× LAN speed with all 25 fps frames), enabling **smooth `0.5×`–`8×` playback**, optional audio unmute, **YouTube-style buffered scrubber**, and **hybrid RTSP jumping** when seeking into unbuffered future timestamps.
- **Background Export Clip** (`Export Clip` button or right-click any clip in the list) saving directly to `Videos/OpenNVD` and losslessly remuxing to `.mp4` via `ffmpeg` (automatic `.dav` fallback if `ffmpeg` is not installed), plus **Open Folder** and **Snapshot** capture.

## Shortcuts & Controls

| Shortcut / Action | Behavior |
|---|---|
| `Ctrl+B` | Hide / show sidebar |
| `F11` | Toggle window fullscreen |
| `P` | Toggle Picture-in-Picture mode for 1 camera in Live View |
| `Ctrl+Scroll` (in PiP) | Resize PiP window smoothly locked to aspect ratio |
| `Esc` | Exit Picture-in-Picture, maximized camera slot, or fullscreen |
| `Space` | Play / Pause in Recordings view |
| Double-click camera | Maximize / restore camera slot in Live View |
| Right-click camera | Aspect ratio, stream (`Main`/`Extra`), channel, maximize, PiP, snapshot, reconnect |
| Drag divider / Double-click divider | Resize camera split / reset to default split |
| Right-click preset | Edit, Duplicate, Delete preset |
| Right-click recording clip | Play or Export clip |

## Tested Hardware

- **Intelbras NVD 1404 P** (LAN, H.265/HEVC 1080p@25fps PoE & Wi-Fi cameras)

## Architecture

```text
src/
├── main.rs              # Application entry point, LC_NUMERIC=C guard, eframe launch
├── app.rs               # Top-level egui shell, Live View grid, preset dialogs, fullscreen
├── config/
│   ├── mod.rs           # Cross-platform TOML AppConfig persistence (`directories`)
│   └── preset.rs        # Preset, LayoutKind, StreamProfile, AspectRatioMode, SlotAssignment
├── nvr/
│   ├── mod.rs           # NVR domain types & RTSP / RPC_Loadfile URL builders
│   ├── client.rs        # HTTP CGI Digest Auth (`mediaFileFind`, `ChannelTitle`) & `RPC2_Login`
│   ├── datetime.rs      # Lightweight Gregorian calendar & NVR timestamp utilities
│   └── export.rs        # Background clip downloader, lossless ffmpeg MP4 remux, PNG snapshots
├── player/
│   ├── mod.rs           # PlayerManager & PlaybackPlayer facade (`mpv` feature flag)
│   ├── mpv_gl.rs        # Multi-slot live libmpv2 OpenGL FBO renderer with deferred resize
│   └── playback.rs      # Dedicated recording playback libmpv2 engine (seek, speed, RAM cache)
└── ui/
    ├── mod.rs           # UI module exports
    ├── layout.rs        # Responsive 1..4 slot geometry, draggable dividers & aspect fitting
    ├── pip_kde.rs       # KDE Plasma Wayland KWin Overlay window rule helper for PiP
    ├── playback.rs      # Recordings view (calendar, 24h timeline, hybrid scrubber, export UI)
    └── screen_awake.rs  # Cross-platform display sleep inhibitor (Linux D-Bus & Windows)

assets/                  # Round SVG/PNG/ICO app icons, .desktop entry & AppStream MetaInfo
packaging/               # Fedora .rpm, Debian/Ubuntu .deb, Linux tarball & Windows Inno Setup scripts
.github/workflows/       # CI checks & automated cross-platform GitHub Releases
```

## Building from Source

### Fedora Linux

```bash
sudo dnf install rust cargo mpv mpv-devel clang-devel ffmpeg \
  mesa-libGL-devel mesa-libEGL-devel wayland-devel \
  libxkbcommon-devel libX11-devel fontconfig-devel freetype-devel
```

### Ubuntu / Debian

```bash
sudo apt install cargo rustc libmpv-dev libclang-dev pkg-config ffmpeg \
  libgl-dev libegl-dev libxkbcommon-dev libwayland-dev \
  libx11-dev libfontconfig-dev libfreetype-dev
```

### Arch Linux

```bash
sudo pacman -S rust mpv clang ffmpeg mesa wayland libxkbcommon libx11 fontconfig freetype2
```

### Windows

Install the Rust toolchain (MSVC) and provide `libmpv-2.dll` + its MSVC import library `mpv.lib` (see `.github/workflows/release.yml` for the automated setup using `mpv-dev-x86_64`, or verify the UI & NVR modules without `libmpv` using `--no-default-features`). Optional `ffmpeg.exe` on `PATH` enables lossless `.mp4` clip export.

### Build & Run

```bash
# Development build
cargo run

# Optimized release build (recommended for daily use)
cargo build --release
./target/release/opennvd
```

### Linux Desktop Integration (Optional)

```bash
install -Dm755 target/release/opennvd ~/.local/bin/opennvd
install -Dm644 assets/opennvd.svg ~/.local/share/icons/hicolor/scalable/apps/opennvd.svg
install -Dm644 assets/opennvd.png ~/.local/share/icons/hicolor/256x256/apps/opennvd.png
install -Dm644 assets/opennvd.desktop ~/.local/share/applications/opennvd.desktop
update-desktop-database ~/.local/share/applications
```

### Tests

```bash
cargo test
cargo check --no-default-features
```

## Roadmap (v0.2.0+)

- Multi-NVR profile support
- Monthly calendar indicators for days with stored recordings
- Synchronized multi-channel playback
- Optional PTZ controls and live event alerts
- Flatpak / AppImage distribution and code-signed Windows releases

## License

Licensed under the [MIT License](LICENSE).
