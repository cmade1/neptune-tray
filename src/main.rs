#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod hid;
pub mod icon;
pub mod protocol;
pub mod state;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--once") {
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
                        println!("Interface {:?}: no response -> {:?}", snap.mode, snap.status);
                    }
                }
            }
        }
        let resolved = hid::query_headset();
        println!("Resolved status: {resolved:?}");
    }
}
