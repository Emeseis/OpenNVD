# OpenNVD

Native, open-source desktop client focused on **Intelbras NVD** network video recorders (developed and tested against the **NVD 1404 P** on LAN).

Designed to be lightweight, fast, and cross-platform (**Linux** and **Windows**), with zero desktop-environment lock-in.

## Goals & Roadmap

### Phase 1 — Live View (Priority 1)
- **Clickable Presets** storing:
  - Preset name
  - Layout mode (`1` fullscreen, `2` side-by-side, `3` featured `1+2`, `4` grid `2×2`)
  - Channel-to-slot mapping and stream profile (`Main` / `Extra`)
  - **Per-preset aspect ratio** (`16:9`, `Original`, `Fill`, `4:3`) so streams never open squished in `4:3`
- Responsive layouts that adapt cleanly when resizing the window
- Hardware-accelerated RTSP playback via `libmpv` rendered directly inside `egui` (`eframe` / `glow`)

### Phase 2 — Recordings & Playback (Priority 2)
- Query recordings stored on the NVR hard drive via the Intelbras/Dahua HTTP CGI API (`mediaFileFind.cgi`) with HTTP Digest Authentication
- Calendar and timeline browsing
- Playback over RTSP/HTTP with seek and speed controls

## Architecture

- **Language:** Rust
- **UI & Windowing:** `egui` via `eframe` (`glow` OpenGL backend)
- **Video Engine:** `libmpv` (`libmpv2` OpenGL render API)
- **NVR Control API:** Intelbras / Dahua HTTP CGI with Digest Authentication (`reqwest` + `digest_auth`)
- **Configuration:** Cross-platform TOML config via `directories` (`~/.config/opennvd/config.toml` on Linux, `%APPDATA%\opennvd\config.toml` on Windows)

```text
src/
├── main.rs            # Application entry point, logging, eframe launch
├── app.rs             # Top-level egui application state & UI shell
├── config/
│   ├── mod.rs         # Persistent AppConfig (NVR connection + presets)
│   └── preset.rs      # Preset, LayoutKind, StreamProfile, AspectRatioMode
├── nvr/
│   ├── mod.rs         # NVR domain types & RTSP URL builders (live & playback)
│   └── client.rs      # Intelbras/Dahua HTTP CGI client with Digest Auth
├── player/
│   └── mod.rs         # Video playback engine abstraction (libmpv OpenGL target)
└── ui/
    ├── mod.rs         # UI helpers
    └── layout.rs      # Responsive 1..4 slot geometry & aspect-ratio fitting
```

## Building from Source

### Fedora Linux

Install the Rust toolchain, `libmpv` development headers, `clang-devel` (for `bindgen`), and OpenGL/Wayland/X11 headers:

```bash
sudo dnf install rust cargo mpv mpv-devel clang-devel \
  mesa-libGL-devel mesa-libEGL-devel wayland-devel \
  libxkbcommon-devel libX11-devel fontconfig-devel freetype-devel
```

### Build & Run

```bash
cargo run
```

To verify compilation of the UI and NVR modules without linking `libmpv`:

```bash
cargo check --no-default-features
```

### Running Tests

```bash
cargo test --no-default-features
```

## License

Licensed under the [MIT License](LICENSE).
