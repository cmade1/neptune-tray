pub const VID_ATK: u16 = 0x373B;
pub const PID_WIRED: u16 = 0x1261;
pub const PID_DONGLE: u16 = 0x1262;
pub const USAGE_PAGE_BATTERY: u16 = 0xFF90;
pub const USAGE_BATTERY: u16 = 0x0001;
pub const REPORT_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectionMode {
    Wired,
    Dongle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeState {
    Discharging,
    Charging,
    Full,
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryReading {
    pub level: u8,
    pub state: ChargeState,
    pub mode: ConnectionMode,
    pub raw_state: u8,
}

impl BatteryReading {
    /// Over USB-C the firmware keeps reporting the level from when the cable was plugged in until
    /// the headset is full or unplugged, so the real level is this one or higher.
    pub fn is_minimum(&self) -> bool {
        self.mode == ConnectionMode::Wired
            && self.state == ChargeState::Charging
            && self.level < 100
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadsetStatus {
    Connected(BatteryReading),
    Offline(ConnectionMode),
    Disconnected,
}

pub fn mode_for_pid(pid: u16) -> Option<ConnectionMode> {
    match pid {
        PID_WIRED => Some(ConnectionMode::Wired),
        PID_DONGLE => Some(ConnectionMode::Dongle),
        _ => None,
    }
}

pub fn build_battery_query() -> [u8; REPORT_LEN] {
    let mut pkt = [0u8; REPORT_LEN];
    pkt[0] = 0x55;
    pkt[1] = 0x65;
    pkt[2] = 0x01;
    pkt
}

pub fn parse_battery_response(buf: &[u8], mode: ConnectionMode) -> Option<HeadsetStatus> {
    if buf.len() < 4 || buf[0] != 0x55 || buf[1] != 0x65 {
        return None;
    }

    let level = buf[2];
    if level == 0 || level > 100 {
        return Some(HeadsetStatus::Offline(mode));
    }

    let raw_state = buf[3];
    let state = match raw_state {
        0x02 => ChargeState::Discharging,
        0x00 | 0x01 | 0x03 => ChargeState::Charging,
        0x04 => ChargeState::Full,
        other => ChargeState::Unknown(other),
    };
    let effective_level = if state == ChargeState::Full {
        100
    } else {
        level
    };

    Some(HeadsetStatus::Connected(BatteryReading {
        level: effective_level,
        state,
        mode,
        raw_state,
    }))
}

/// Recognizes the headset or its dongle from a device path such as
/// `\\?\hid#vid_373b&pid_1262&mi_02#...`, so unrelated devices are never opened.
pub fn is_headset_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let hex_after = |key: &str| {
        let start = path.find(key)? + key.len();
        u16::from_str_radix(path.get(start..start + 4)?, 16).ok()
    };
    hex_after("vid_") == Some(VID_ATK) && hex_after("pid_").and_then(mode_for_pid).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_pids_to_connection_mode() {
        assert_eq!(mode_for_pid(PID_WIRED), Some(ConnectionMode::Wired));
        assert_eq!(mode_for_pid(PID_DONGLE), Some(ConnectionMode::Dongle));
        assert_eq!(mode_for_pid(0x9999), None);
    }

    #[test]
    fn wired_sorts_before_dongle_for_priority() {
        assert!(ConnectionMode::Wired < ConnectionMode::Dongle);
    }

    #[test]
    fn builds_64_byte_battery_query_packet() {
        let pkt = build_battery_query();
        assert_eq!(pkt.len(), 64);
        assert_eq!(&pkt[..3], &[0x55, 0x65, 0x01]);
        assert!(pkt[3..].iter().all(|&b| b == 0));
    }

    #[test]
    fn parses_live_dongle_discharging_response() {
        let mut raw = [0u8; 64];
        raw[..16].copy_from_slice(&[
            0x55, 0x65, 0x28, 0x02, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x04, 0x00, 0x00, 0x01, 0x03,
            0x00, 0x00,
        ]);

        let parsed = parse_battery_response(&raw, ConnectionMode::Dongle);
        assert_eq!(
            parsed,
            Some(HeadsetStatus::Connected(BatteryReading {
                level: 40,
                state: ChargeState::Discharging,
                mode: ConnectionMode::Dongle,
                raw_state: 0x02,
            }))
        );
    }

    #[test]
    fn parses_charging_full_and_unknown_states() {
        for raw_state in [0x00u8, 0x01, 0x03] {
            let pkt = [0x55, 0x65, 45, raw_state];
            assert_eq!(
                parse_battery_response(&pkt, ConnectionMode::Wired),
                Some(HeadsetStatus::Connected(BatteryReading {
                    level: 45,
                    state: ChargeState::Charging,
                    mode: ConnectionMode::Wired,
                    raw_state,
                }))
            );
        }

        let full_pkt = [0x55, 0x65, 100, 0x04];
        assert_eq!(
            parse_battery_response(&full_pkt, ConnectionMode::Wired),
            Some(HeadsetStatus::Connected(BatteryReading {
                level: 100,
                state: ChargeState::Full,
                mode: ConnectionMode::Wired,
                raw_state: 0x04,
            }))
        );

        // ATK N9 V2 firmware reports state=0x04 with stale byte[2]=0x3C (60) when fully charged over USB-C;
        // ATK Web Hub displays 100% for state=0x04.
        let full_stale_pkt = [0x55, 0x65, 0x3C, 0x04];
        assert_eq!(
            parse_battery_response(&full_stale_pkt, ConnectionMode::Wired),
            Some(HeadsetStatus::Connected(BatteryReading {
                level: 100,
                state: ChargeState::Full,
                mode: ConnectionMode::Wired,
                raw_state: 0x04,
            }))
        );

        let unk_pkt = [0x55, 0x65, 72, 0x09];
        assert_eq!(
            parse_battery_response(&unk_pkt, ConnectionMode::Dongle),
            Some(HeadsetStatus::Connected(BatteryReading {
                level: 72,
                state: ChargeState::Unknown(0x09),
                mode: ConnectionMode::Dongle,
                raw_state: 0x09,
            }))
        );
    }

    #[test]
    fn only_wired_charging_levels_are_minimums() {
        let is_minimum =
            |level: u8, raw_state: u8, mode: ConnectionMode| match parse_battery_response(
                &[0x55, 0x65, level, raw_state],
                mode,
            ) {
                Some(HeadsetStatus::Connected(reading)) => reading.is_minimum(),
                other => panic!("unexpected status: {other:?}"),
            };
        assert!(is_minimum(30, 0x03, ConnectionMode::Wired));
        assert!(!is_minimum(100, 0x03, ConnectionMode::Wired));
        assert!(!is_minimum(30, 0x04, ConnectionMode::Wired));
        assert!(!is_minimum(30, 0x02, ConnectionMode::Wired));
        assert!(!is_minimum(30, 0x03, ConnectionMode::Dongle));
    }

    #[test]
    fn treats_zero_and_out_of_range_levels_as_offline() {
        for bad_level in [0u8, 101, 0xFF] {
            let pkt = [0x55, 0x65, bad_level, 0x02];
            assert_eq!(
                parse_battery_response(&pkt, ConnectionMode::Dongle),
                Some(HeadsetStatus::Offline(ConnectionMode::Dongle))
            );
        }
    }

    #[test]
    fn rejects_short_or_mismatched_headers() {
        assert_eq!(
            parse_battery_response(&[0x55, 0x65, 40], ConnectionMode::Dongle),
            None
        );
        assert_eq!(
            parse_battery_response(&[0x55, 0x64, 40, 0x02], ConnectionMode::Dongle),
            None
        );
        assert_eq!(
            parse_battery_response(&[0x00, 0x65, 40, 0x02], ConnectionMode::Dongle),
            None
        );
    }

    #[test]
    fn recognizes_only_headset_device_paths() {
        assert!(is_headset_path(
            r"\\?\hid#vid_373b&pid_1262&mi_02&col05#8&1#{guid}"
        ));
        assert!(is_headset_path(r"\\?\HID#VID_373B&PID_1261#8&1#{guid}"));
        assert!(!is_headset_path(r"\\?\hid#vid_373b&pid_9999#8&1#{guid}"));
        assert!(!is_headset_path(r"\\?\hid#vid_046d&pid_1262#8&1#{guid}"));
        assert!(!is_headset_path("vid_373b&pid_12"));
        assert!(!is_headset_path(""));
    }
}
