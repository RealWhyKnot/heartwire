<p align="center">
  <img src=".github/assets/banner.png" alt="Heartwire" width="100%">
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/heartwire/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/RealWhyKnot/heartwire/ci.yml?branch=main&label=ci&style=flat-square&labelColor=111827"></a>
  <a href="https://github.com/RealWhyKnot/heartwire/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/RealWhyKnot/heartwire?label=release&style=flat-square&labelColor=111827&color=f87171"></a>
  <a href="https://github.com/RealWhyKnot/heartwire/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/RealWhyKnot/heartwire/total?label=downloads&style=flat-square&labelColor=111827&color=f87171"></a>
  <img alt="Windows, Linux and macOS" src="https://img.shields.io/badge/platform-windows%20%7C%20linux%20%7C%20macos-f87171?style=flat-square&labelColor=111827">
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-f87171?style=flat-square&labelColor=111827"></a>
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/heartwire/releases/latest">Download</a> ·
  <a href="https://github.com/RealWhyKnot/heartwire/issues/new">Report a bug</a> ·
  <a href="https://github.com/RealWhyKnot/heartwire/releases">Releases</a> ·
  <a href=".github/SECURITY.md">Security</a>
</p>

Sends your heart rate to VRChat over OSC from a Bluetooth chest strap or watch, a Raspberry Pi Pico W over USB, HTTP POSTs, or a Pulsoid widget.

Inspired by kamyu's [hr-osc](https://github.com/kamyu1537/hr-osc) and written from scratch, keeping the same layout, settings, and OSC parameter names so existing hr-osc avatars work as-is.

## Install

- Windows: run `heartwire-<version>-win-x64-setup.exe` from the [latest release](https://github.com/RealWhyKnot/heartwire/releases/latest) (per-user install, no admin prompt), or unzip the portable archive and run `heartwire.exe`.
- Linux and macOS: extract the release archive and run `heartwire`.

Heartwire checks for updates automatically (toggle under **Settings > General**; stable tracks stable releases, beta tracks whichever is newest). If hr-osc was installed on your PC, Heartwire offers to import its settings on first launch. Close hr-osc first if you use HTTP mode, since both listen on port 8080.

Settings and logs live in `%APPDATA%\heartwire` (Windows), `~/.config/heartwire` (Linux), or `~/Library/Application Support/heartwire` (macOS).

## Heart rate sources

Pick a source under **Settings > General > Service Type**. The Home tab shows live BPM and the active device, and the taskbar icon beats in sync.

| Service | Source |
|---|---|
| Auto (default) | Pico W if plugged in, otherwise Bluetooth |
| Bluetooth | Any strap or watch with the standard heart rate service (`0x180D`) |
| Pico (USB) | Pico W or Pico 2 W running the firmware in `firmware/` |
| HTTP | Bare BPM number POSTed to port 8080 |
| Pulsoid / Stromno | Pulsoid widget ID |

### Bluetooth

**Settings > Bluetooth** lists nearby heart rate devices. Pick a specific device or leave it on "Any heart rate device" to use the strongest signal. Most straps allow one connection at a time, so disconnect your phone or Pico if yours doesn't show up.

### Pico W

For PCs without Bluetooth:

1. Hold BOOTSEL while plugging the board in and copy MicroPython (`.uf2` for [Pico 2 W](https://micropython.org/download/RPI_PICO2_W/) or [Pico W](https://micropython.org/download/RPI_PICO_W/)) onto the `RPI-RP2` drive.
2. In **Settings > Pico**, click **Install Firmware** (enter part of your strap's name in **Strap Name** first if multiple straps are nearby).
3. Put the strap on; the board's LED lights up once connected.

On Linux, grant serial access with `sudo usermod -a -G dialout $USER`, then log out and back in.

### HTTP

```bash
curl -X POST -d '60' http://localhost:8080
```

Listens on all network interfaces so apps on your phone can post over LAN.

## VRChat OSC parameters

Sent to `127.0.0.1:9000` by default; both names can be changed under **Settings > Parameters**.

| Parameter | Type | Value |
|---|---|---|
| `hr_connected` | Bool | `true` while readings arrive; `false` after Connected Timeout seconds |
| `hr_percent` | Float | BPM divided by Max Heart Rate (`0` to `1`) |

## SteamVR and startup

Under **Settings > General**:
- "Start with SteamVR" (Windows) launches Heartwire alongside SteamVR, adds a dashboard heart icon with live BPM and source, and closes Heartwire when SteamVR exits (unless you opened it manually).
- "Start at login" launches Heartwire minimized when you sign in.

## Building

Requires Rust 1.100 (`rust-toolchain.toml` selects it via rustup):

```bash
cargo build --release
```

Platform requirements:
- Windows: Visual Studio C++ build tools and Windows SDK (plus [NSIS](https://nsis.sourceforge.io) 3 for the setup exe).
- Linux: `pkg-config libudev-dev libdbus-1-dev libssl-dev libfontconfig1-dev libxkbcommon-dev`.
- macOS: Xcode command line tools.

See [CONTRIBUTING.md](CONTRIBUTING.md) for layout and CI checks. Open an [issue](https://github.com/RealWhyKnot/heartwire/issues/new) before sending a PR.

## License

GPL-3.0-or-later for Heartwire's source ([LICENSE](LICENSE)). Built binaries link Slint under GPL-3.0, so distributed builds are GPL-3.0. Font and icon licenses are in [NOTICE.md](NOTICE.md).
