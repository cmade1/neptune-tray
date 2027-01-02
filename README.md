# neptune-tray

[![CI](https://github.com/cmade1/neptune-tray/actions/workflows/ci.yml/badge.svg)](https://github.com/cmade1/neptune-tray/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Native Windows 11 taskbar battery indicator in Rust for the **ATK Neptune N9 V2 Ultimate** wireless headset.

ATK's web configurator reads battery status from a Chromium tab over WebHID. `neptune-tray` queries the same USB HID endpoint directly from Windows and renders a compact battery indicator right beside the system tray, so you can keep the browser closed.

![neptune-tray on the Windows 11 taskbar](assets/preview.png)

## Features

- **ATK Hub-style taskbar widget:** Renders a compact `64x28` indicator directly to the right of the `^` overflow chevron (`[|||||] 100%`). It shows 1 to 5 bars on battery, amber at `<= 20%`, red at `<= 10%`, an orange bolt while charging (`30%+` over USB-C, see [Charging over USB-C](#charging-over-usb-c)), and a solid green battery once fully charged.
- **Stays in front of the taskbar:** The widget window is owned by the taskbar, so Windows itself keeps it visible when you minimize, restore, or switch apps.
- **2.4 GHz dongle and USB-C wired support:** Reads both the wireless receiver (`0x373B:0x1262`) and direct USB-C mode (`0x373B:0x1261`), prioritizing wired when both are connected.
- **Unplug transition smoothing:** Uses fast reconnect retries (`ReconnectHold`) when unplugging USB-C so the 2.4 GHz radio wake-up does not flash offline.
- **Zero Web Hub lockouts:** Opens the HID interface in shared overlapped mode (`FILE_SHARE_READ | FILE_SHARE_WRITE`) only for each poll (usually well under a second, every 30 seconds) and closes the handle right after.
- **Native Windows 11 integration:** Adapts to light and dark taskbars (`SystemUsesLightTheme`), hides during fullscreen games or videos on the taskbar's monitor, recovers after `explorer.exe` restarts (`TaskbarCreated`), enforces a single instance, and sends one low-battery Windows notification at `<= 20%` (re-arming on charge or `>= 25%`).
- **English and Turkish:** Menu, tooltip, and notification text follow the Windows display language.

## Footprint

- Standalone release binary: under 400 KB (`neptune-tray.exe`, with embedded icon and version metadata)
- Private memory usage: ~1.8 MB
- Idle CPU: 0%
- Direct Cargo dependencies: `windows-sys` only (no GUI framework, Electron, or C HID wrapper)

## How it stays light

- Window and taskbar changes arrive as events. A slow 2-second check only covers what Windows does not announce.
- Nothing is redrawn unless the battery, theme, size, or hover state changed.
- The headset's device path is remembered, so a poll does not enumerate every HID device.
- Headset I/O runs on its own sleeping thread and never blocks the taskbar or the menu.

## Supported hardware

| Mode | Vendor ID | Product ID | HID Collection |
|------|-----------|------------|----------------|
| 2.4 GHz wireless dongle | `0x373B` | `0x1262` | Usage Page `0xFF90`, Usage `0x0001` |
| USB-C wired | `0x373B` | `0x1261` | Usage Page `0xFF90`, Usage `0x0001` |

Other ATK Neptune N9 V2 models using the same `0xFF90:0x0001` 64-byte HID protocol (such as `0x373B:0x12D4` N9 V2 Pro or `0x373B:0x12D6` N9 V2 Ultra) can be added in `src/protocol.rs`.

## HID protocol reference

Communication uses 64-byte input and output reports on vendor-defined collection `0xFF90:0x0001` with Report ID `0x55`:

- **Host query (64 bytes):** `55 65 01` followed by `61` zero bytes.
- **Device response (64 bytes):** `55 65 <level> <state> ...`
  - `byte[2]` (`<level>`): Battery percentage (`1`..=`100`). `0` or `> 100` (such as `0xFF`) means the headset is powered off or out of range while the dongle remains plugged in.
  - `byte[3]` (`<state>`): `0x02` discharging on battery; `0x00`, `0x01`, or `0x03` charging (over USB-C `byte[2]` stays at the level from when the cable was plugged in); `0x04` fully charged (treated as `100%`, matching ATK Web Hub when wired firmware leaves `byte[2]` stale).

### Charging over USB-C

While the headset charges over USB-C, its firmware keeps reporting the battery level from the moment the cable was plugged in. The real level only appears once the headset reports that it is full or is unplugged. ATK's web configurator reads the same value, and the response has no other known battery field. `neptune-tray` therefore shows such a level as a minimum: `30%+` on the widget and "at least 30%" in the tooltip.

## Install and run

### Prebuilt package

Download `NeptuneTray` from the latest successful [CI run](https://github.com/cmade1/neptune-tray/actions/workflows/ci.yml), extract the zip, and double-click `Kur.cmd` ("Install"). It needs no administrator rights and also updates an existing installation.

### Build from source

Requires Windows 10/11 and the Rust `x86_64-pc-windows-msvc` toolchain (Rustup + MSVC C++ Build Tools and Windows 10/11 SDK).

```powershell
cargo build --release
.\install.ps1 -SkipBuild
```

`install.ps1` copies `neptune-tray.exe` to `%LOCALAPPDATA%\NeptuneTray`, enables **Launch at Windows Startup** (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\NeptuneTray`), creates Desktop and Start Menu shortcuts, promotes the system tray slots, and starts the widget.

Right-click the taskbar widget to refresh manually, toggle startup, or exit. Left-click refreshes immediately.

### CLI diagnostic mode

Pass `--once` to probe all connected `0x373B` battery interfaces, print the raw 64-byte response and parsed status, and exit:

```powershell
.\target\release\neptune-tray.exe --once
```

Example output (raw bytes shortened):

```text
Interface Dongle: raw=[55 65 64 02 00 00 00 FF 00 04 00 00 01 03 00 00 ...] -> Connected(BatteryReading { level: 100, state: Discharging, mode: Dongle, raw_state: 2 })
Resolved status: Connected(BatteryReading { level: 100, state: Discharging, mode: Dongle, raw_state: 2 })
Tray tooltip:    ATK Neptune N9 V2 Ultimate: 100% (2.4G Dongle)
Icon tone:       Normal
```

## Development

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

## License

[MIT](LICENSE)
