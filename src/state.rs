use crate::protocol::{ChargeState, HeadsetStatus};

pub const LOW_BATTERY_THRESHOLD: u8 = 20;
pub const LOW_BATTERY_RESET_LEVEL: u8 = 25;

pub const CRITICAL_BATTERY_THRESHOLD: u8 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconTone {
    Normal,
    Charging,
    Full,
    Low,
    Critical,
    Muted,
}

pub fn icon_tone(status: &HeadsetStatus) -> IconTone {
    let HeadsetStatus::Connected(reading) = status else {
        return IconTone::Muted;
    };
    match reading.state {
        ChargeState::Charging => IconTone::Charging,
        ChargeState::Full => IconTone::Full,
        ChargeState::Discharging | ChargeState::Unknown(_) => {
            if reading.level <= CRITICAL_BATTERY_THRESHOLD {
                IconTone::Critical
            } else if reading.level <= LOW_BATTERY_THRESHOLD {
                IconTone::Low
            } else {
                IconTone::Normal
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct LowBatteryTracker {
    notified: bool,
}

pub fn battery_bar_count(level: u8) -> u8 {
    if level == 0 {
        0
    } else {
        level.saturating_add(19).saturating_div(20).min(5)
    }
}

#[derive(Debug, Default)]
pub struct ReconnectHold {
    last_connected: Option<HeadsetStatus>,
    grace_polls_left: u8,
    in_grace: bool,
}

impl ReconnectHold {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_hotplug_grace(&mut self) {
        self.in_grace = true;
        self.grace_polls_left = 8;
    }

    pub fn resolve(&mut self, incoming: HeadsetStatus) -> (HeadsetStatus, bool) {
        match incoming {
            HeadsetStatus::Connected(_) => {
                self.last_connected = Some(incoming);
                self.grace_polls_left = 0;
                self.in_grace = false;
                (incoming, false)
            }
            HeadsetStatus::Offline(_) | HeadsetStatus::Disconnected => {
                if !self.in_grace && self.last_connected.is_some() {
                    self.in_grace = true;
                    self.grace_polls_left = 4;
                }
                if self.grace_polls_left > 0 {
                    self.grace_polls_left -= 1;
                    let display = self.last_connected.unwrap_or(incoming);
                    (display, true)
                } else {
                    self.in_grace = false;
                    self.last_connected = None;
                    (incoming, false)
                }
            }
        }
    }
}

impl LowBatteryTracker {
    pub fn new() -> Self {
        Self { notified: false }
    }

    /// Returns the battery level to warn about, once per discharge.
    pub fn evaluate(&mut self, status: &HeadsetStatus) -> Option<u8> {
        let HeadsetStatus::Connected(reading) = status else {
            return None;
        };

        match reading.state {
            ChargeState::Charging | ChargeState::Full => {
                self.notified = false;
                None
            }
            ChargeState::Discharging | ChargeState::Unknown(_) => {
                if reading.level >= LOW_BATTERY_RESET_LEVEL {
                    self.notified = false;
                    return None;
                }
                if reading.level <= LOW_BATTERY_THRESHOLD && !self.notified {
                    self.notified = true;
                    return Some(reading.level);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BatteryReading, ChargeState, ConnectionMode};

    fn reading(level: u8, state: ChargeState, mode: ConnectionMode) -> HeadsetStatus {
        HeadsetStatus::Connected(BatteryReading {
            level,
            state,
            mode,
            raw_state: 0,
        })
    }

    #[test]
    fn maps_status_to_icon_tone_at_threshold_boundaries() {
        let tone = |level, state| icon_tone(&reading(level, state, ConnectionMode::Dongle));
        assert_eq!(tone(21, ChargeState::Discharging), IconTone::Normal);
        assert_eq!(tone(20, ChargeState::Discharging), IconTone::Low);
        assert_eq!(tone(11, ChargeState::Discharging), IconTone::Low);
        assert_eq!(tone(10, ChargeState::Discharging), IconTone::Critical);
        assert_eq!(tone(5, ChargeState::Charging), IconTone::Charging);
        assert_eq!(tone(100, ChargeState::Full), IconTone::Full);
        assert_eq!(
            icon_tone(&HeadsetStatus::Offline(ConnectionMode::Dongle)),
            IconTone::Muted
        );
        assert_eq!(icon_tone(&HeadsetStatus::Disconnected), IconTone::Muted);
    }

    #[test]
    fn low_battery_hysteresis_alerts_once_and_rearms_on_charge_or_recovery() {
        let mut tracker = LowBatteryTracker::new();

        // Normal level: no alert
        assert_eq!(
            tracker.evaluate(&reading(
                21,
                ChargeState::Discharging,
                ConnectionMode::Dongle
            )),
            None
        );

        // Drop to 20%: fires once
        assert_eq!(
            tracker.evaluate(&reading(
                20,
                ChargeState::Discharging,
                ConnectionMode::Dongle
            )),
            Some(20)
        );

        // Repeated polls at 20%, 19%, 24%, or Offline do NOT re-fire
        assert_eq!(
            tracker.evaluate(&reading(
                20,
                ChargeState::Discharging,
                ConnectionMode::Dongle
            )),
            None
        );
        assert_eq!(
            tracker.evaluate(&reading(
                19,
                ChargeState::Discharging,
                ConnectionMode::Dongle
            )),
            None
        );
        assert_eq!(
            tracker.evaluate(&HeadsetStatus::Offline(ConnectionMode::Dongle)),
            None
        );
        assert_eq!(
            tracker.evaluate(&reading(
                24,
                ChargeState::Discharging,
                ConnectionMode::Dongle
            )),
            None
        );

        // Recovery to >= 25% re-arms
        assert_eq!(
            tracker.evaluate(&reading(
                25,
                ChargeState::Discharging,
                ConnectionMode::Dongle
            )),
            None
        );
        assert!(
            tracker
                .evaluate(&reading(
                    18,
                    ChargeState::Discharging,
                    ConnectionMode::Dongle
                ))
                .is_some()
        );

        // Charging even at 18% never alerts and re-arms for next discharge
        assert_eq!(
            tracker.evaluate(&reading(18, ChargeState::Charging, ConnectionMode::Wired)),
            None
        );
        assert!(
            tracker
                .evaluate(&reading(
                    18,
                    ChargeState::Discharging,
                    ConnectionMode::Dongle
                ))
                .is_some()
        );
    }

    #[test]
    fn offline_and_disconnected_never_trigger_low_battery() {
        let mut tracker = LowBatteryTracker::new();
        assert_eq!(
            tracker.evaluate(&HeadsetStatus::Offline(ConnectionMode::Dongle)),
            None
        );
        assert_eq!(tracker.evaluate(&HeadsetStatus::Disconnected), None);
    }

    #[test]
    fn maps_battery_percentage_to_five_discrete_bars() {
        assert_eq!(battery_bar_count(0), 0);
        assert_eq!(battery_bar_count(1), 1);
        assert_eq!(battery_bar_count(20), 1);
        assert_eq!(battery_bar_count(21), 2);
        assert_eq!(battery_bar_count(40), 2);
        assert_eq!(battery_bar_count(60), 3);
        assert_eq!(battery_bar_count(80), 4);
        assert_eq!(battery_bar_count(81), 5);
        assert_eq!(battery_bar_count(100), 5);
    }

    #[test]
    fn reconnect_hold_bridges_cable_unplug_radio_wakeup_without_offline_flash() {
        let mut hold = ReconnectHold::new();
        let wired_full = reading(100, ChargeState::Full, ConnectionMode::Wired);
        let dongle_100 = reading(100, ChargeState::Discharging, ConnectionMode::Dongle);

        assert_eq!(hold.resolve(wired_full), (wired_full, false));

        // User unplugs USB-C: WM_DEVICECHANGE starts hotplug grace; dongle is Offline for first 2 polls
        hold.start_hotplug_grace();
        let (disp1, retry1) = hold.resolve(HeadsetStatus::Offline(ConnectionMode::Dongle));
        assert_eq!(disp1, wired_full);
        assert!(retry1);

        // Dongle radio finishes waking up on next fast poll -> immediately switches to live 100% Dongle
        assert_eq!(hold.resolve(dongle_100), (dongle_100, false));

        // If user actually turns headset off, grace expires and displays Offline
        let mut off_disp = dongle_100;
        let mut still_retrying = true;
        for _ in 0..10 {
            let (d, r) = hold.resolve(HeadsetStatus::Offline(ConnectionMode::Dongle));
            off_disp = d;
            still_retrying = r;
            if !r {
                break;
            }
        }
        assert_eq!(off_disp, HeadsetStatus::Offline(ConnectionMode::Dongle));
        assert!(!still_retrying);
    }
}
