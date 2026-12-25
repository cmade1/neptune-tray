# neptune-tray

Windows system tray battery indicator for the **ATK Neptune N9 V2 Ultimate** wireless headset.

ATK's configuration tool runs in a Chromium browser tab over WebHID. `neptune-tray` queries the same USB HID endpoint directly from Windows and draws the live battery percentage in the taskbar notification area, so you can close the browser tab.

## What it does

- Displays an ATK Hub-style battery indicator right next to the Windows 11 system tray (`[|||||] 100%` with 5 charge bars on battery, and `[⚡] 100%` with a glowing orange bolt while charging).
- Reads battery telemetry over both the **2.4 GHz USB dongle** and a direct **USB-C cable** connection. When both are plugged in, it prefers the wired interface and falls back to the dongle if needed.
- Opens the HID device in shared overlapped mode only for the duration of each poll (< 1 second every 30 seconds) and closes the handle right after, leaving the device free when you open ATK Web Hub for EQ changes.
- Bridges USB-C unplug transitions with fast retries so switching back to the 2.4 GHz dongle never flashes offline.
- Automatically docks beside the system tray, adapts to light and dark Windows taskbars (`SystemUsesLightTheme`), and hides during fullscreen games or videos.
- Sends one Windows notification when discharging drops to `20%` or below, and resets once charging starts or battery recovers to `25%`.
- Restores the tray icon if `explorer.exe` restarts (`TaskbarCreated`) and prevents duplicate instances via a named Win32 mutex.

## Footprint

- Standalone release binary: ~146 KB (`neptune-tray.exe`)
- Private memory usage: ~1.8 MB
- Direct Cargo dependencies: `windows-sys` (Win32 FFI bindings only; no GUI runtime or C wrapper library)

## Supported hardware

| Mode | Vendor ID | Product ID | HID Collection |
|------|-----------|------------|----------------|
| 2.4 GHz wireless dongle | `0x373B` | `0x1262` | Usage Page `0xFF90`, Usage `0x0001` |
| USB-C wired | `0x373B` | `0x1261` | Usage Page `0xFF90`, Usage `0x0001` |

Other ATK Neptune N9 V2 variants sharing the `0xFF90:0x0001` 64-byte HID protocol (such as `0x373B:0x12D4` N9 V2 Pro or `0x373B:0x12D6` N9 V2 Ultra) can be added in `src/protocol.rs`.

## HID protocol reference

Communication uses 64-byte input and output reports on vendor-defined collection `0xFF90:0x0001` with Report ID `0x55`:

- **Host query (64 bytes):** `55 65 01` followed by `61` zero bytes.
- **Device response (64 bytes):** `55 65 <level> <state> ...`
  - `byte[2]` (`<level>`): Battery percentage (`1`..=`100`). `0` or `> 100` (such as `0xFF`) indicates the headset is powered off or out of range while the dongle remains plugged in.
  - `byte[3]` (`<state>`): `0x02` discharging on battery; `0x00` / `0x01` / `0x03` charging; `0x04` fully charged.

## Build and run

Requires Windows 10/11 and the Rust `x86_64-pc-windows-msvc` toolchain (Rustup + MSVC Build Tools).

```powershell
cargo build --release
.\target\release\neptune-tray.exe
```

To install `neptune-tray.exe` into `%LOCALAPPDATA%\NeptuneTray`, enable Windows startup, create Desktop and Start Menu shortcuts, and launch it immediately:

```powershell
.\install.ps1
```

Right-click the tray icon to refresh manually, toggle **Launch at Windows Startup** (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\NeptuneTray`), or exit. Left-click refreshes the reading immediately.

### CLI diagnostic mode

Pass `--once` to probe all connected `0x373B` battery interfaces, print the raw 16-byte response prefix and parsed status, and exit:

```powershell
.\target\release\neptune-tray.exe --once
```

Example output:

```text
Interface Dongle: raw=[55 65 28 02 00 00 00 FF 00 04 00 00 01 03 00 00] -> Connected(BatteryReading { level: 40, state: Discharging, mode: Dongle, raw_state: 2 })
Resolved status: Connected(BatteryReading { level: 40, state: Discharging, mode: Dongle, raw_state: 2 })
Tray tooltip:    ATK Neptune N9 V2 Ultimate: 40% (2.4G Dongle)
Icon text/tone:  40 (Normal)
```

## Development

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

## License

MIT
