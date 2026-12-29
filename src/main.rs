#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod hid;
mod i18n;
mod icon;
mod protocol;
mod state;
mod taskbar;
mod tray;
mod win;

fn run_once_cli() {
    unsafe {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    let snapshots = hid::probe_all_interfaces();
    if snapshots.is_empty() {
        println!("No ATK Neptune HID battery interfaces found (Disconnected).");
    } else {
        for snap in &snapshots {
            match snap.raw_bytes {
                Some(raw) => {
                    let hex: Vec<String> = raw.iter().map(|b| format!("{b:02X}")).collect();
                    println!(
                        "Interface {:?}: raw=[{}] -> {:?}",
                        snap.mode,
                        hex.join(" "),
                        snap.status
                    );
                }
                None => {
                    println!(
                        "Interface {:?}: no response -> {:?}",
                        snap.mode, snap.status
                    );
                }
            }
        }
    }
    let resolved = hid::query_ordered_candidates(&snapshots, |snap| snap.status);
    println!("Resolved status: {resolved:?}");
    println!(
        "Tray tooltip:    {}",
        i18n::Lang::system().status(&resolved)
    );
    println!("Icon tone:       {:?}", state::icon_tone(&resolved));
}

fn main() {
    if std::env::args().any(|a| a == "--once") {
        run_once_cli();
        return;
    }

    if let Err(code) = tray::run_tray_app() {
        std::process::exit(code as i32);
    }
}
