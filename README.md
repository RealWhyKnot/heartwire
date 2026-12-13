<p align="center">
  <img src=".github/assets/banner.png" alt="Heartwire" width="100%">
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/heartwire/releases/latest"><img src=".github/assets/download.svg" alt="Download Heartwire"></a>
  <a href="#heart-rate-sources"><img src=".github/assets/sources.svg" alt="Heart rate sources"></a>
  <a href="#vrchat-osc-parameters"><img src=".github/assets/osc.svg" alt="VRChat OSC parameters"></a>
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/heartwire/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/RealWhyKnot/heartwire?label=release&amp;style=flat&amp;labelColor=182235&amp;color=a33c53"></a>
  <a href="https://github.com/RealWhyKnot/heartwire/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/RealWhyKnot/heartwire/total?label=downloads&amp;style=flat&amp;labelColor=182235&amp;color=42516d"></a>
</p>

Heartwire sends your heart rate to VRChat over OSC. Use a Bluetooth chest strap or watch, plug in a Raspberry Pi Pico W over USB, or send readings via HTTP POST or a Pulsoid widget.

Heartwire was built from scratch, inspired by kamyu's [hr-osc](https://github.com/kamyu1537/hr-osc). It keeps the same layout, settings, and OSC parameter names, so your existing hr-osc avatars still work.

## Install

Choose a build from the [latest release](https://github.com/RealWhyKnot/heartwire/releases/latest) or browse [all releases](https://github.com/RealWhyKnot/heartwire/releases).

- **Windows** · Run `heartwire-<version>-win-x64-setup.exe` to install for your account without an admin prompt. For a portable copy, unzip the archive and run `heartwire.exe`.
- **Linux and macOS** · Extract the release archive and run `heartwire`.

You can change automatic updates under **Settings > General**. Stable builds follow stable releases. Beta builds follow the newest release on either channel.

> [!TIP]
> If you used hr-osc, Heartwire offers to import its settings on first launch. Close hr-osc before using HTTP mode because both apps listen on port `8080`.

Settings and logs live in `%APPDATA%\heartwire` (Windows), `~/.config/heartwire` (Linux), or `~/Library/Application Support/heartwire` (macOS).

## Heart rate sources

Pick a source under **Settings > General > Service Type**. The Home tab shows live BPM and the active device, and the taskbar icon beats in sync.

| Service | Source |
|---|---|
| Auto (default) | Pico W if plugged in, otherwise Bluetooth |
| [Bluetooth](#bluetooth) | Any strap or watch with the standard heart rate service (`0x180D`) |
| [Pico (USB)](#pico-w) | Pico W or Pico 2 W running the firmware in `firmware/` |
| [HTTP](#http) | Bare BPM number POSTed to port 8080 |
| Pulsoid / Stromno | Pulsoid widget ID |

### Bluetooth

**Settings > Bluetooth** lists nearby heart rate devices. Pick a specific device or leave it on "Any heart rate device" to use the strongest signal. Most straps allow one connection at a time, so disconnect your phone or Pico if yours doesn't show up.

### Pico W

For PCs without Bluetooth:

1. Hold <kbd>BOOTSEL</kbd> while plugging the board in and copy MicroPython (`.uf2` for [Pico 2 W](https://micropython.org/download/RPI_PICO2_W/) or [Pico W](https://micropython.org/download/RPI_PICO_W/)) onto the `RPI-RP2` drive.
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

In **Settings > General**, choose when Heartwire starts.

- **Start with SteamVR** (Windows) launches Heartwire alongside SteamVR, adds a dashboard heart icon with live BPM and source, and closes Heartwire when SteamVR exits (unless you opened it manually).
- **Start at login** launches Heartwire minimized when you sign in.

## Building

Requires Rust 1.100 (`rust-toolchain.toml` selects it via rustup):

```bash
cargo build --release
```

Platform requirements:
- Windows: Visual Studio C++ build tools and Windows SDK (plus [NSIS](https://nsis.sourceforge.io) 3 for the setup exe).
- Linux: `pkg-config libudev-dev libdbus-1-dev libssl-dev libfontconfig1-dev libxkbcommon-dev`.
- macOS: Xcode command line tools.

See [CONTRIBUTING.md](CONTRIBUTING.md) for layout and CI checks. Open an [issue](https://github.com/RealWhyKnot/heartwire/issues/new) before sending a PR. [Report security issues privately](.github/SECURITY.md).

## License

GPL-3.0-or-later for Heartwire's source ([LICENSE](LICENSE)). Built binaries link Slint under GPL-3.0, so distributed builds are GPL-3.0. Font and icon licenses are in [NOTICE.md](NOTICE.md).
