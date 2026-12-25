use crate::protocol::{ChargeState, ConnectionMode, HeadsetStatus};

pub const LOW_BATTERY_THRESHOLD: u8 = 20;
pub const LOW_BATTERY_RESET_LEVEL: u8 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconTone {
    Normal,
    Charging,
    Low,
    Critical,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconSpec {
    pub text: String,
    pub tone: IconTone,
    pub charging_bar: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    pub icon: IconSpec,
    pub tooltip: String,
    pub menu_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationAlert {
    pub title: &'static str,
    pub body: String,
}

#[derive(Debug, Default)]
pub struct LowBatteryTracker {
    notified: bool,
}

fn mode_label(mode: ConnectionMode) -> &'static str {
    match mode {
        ConnectionMode::Dongle => "2.4G Dongle",
        ConnectionMode::Wired => "USB-C",
    }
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

pub fn build_tray_view(status: &HeadsetStatus) -> TrayView {
    match status {
        HeadsetStatus::Connected(reading) => {
            let mode = mode_label(reading.mode);
            let (tone, charging_bar, summary) = match reading.state {
                ChargeState::Charging => (
                    IconTone::Charging,
                    true,
                    format!(
                        "ATK Neptune N9 V2 Ultimate: {}% - Charging ({mode})",
                        reading.level
                    ),
                ),
                ChargeState::Full => (
                    IconTone::Charging,
                    true,
                    format!(
                        "ATK Neptune N9 V2 Ultimate: {}% - Fully Charged ({mode})",
                        reading.level
                    ),
                ),
                ChargeState::Discharging | ChargeState::Unknown(_) => {
                    let tone = if reading.level <= 10 {
                        IconTone::Critical
                    } else if reading.level <= LOW_BATTERY_THRESHOLD {
                        IconTone::Low
                    } else {
                        IconTone::Normal
                    };
                    (
                        tone,
                        false,
                        format!("ATK Neptune N9 V2 Ultimate: {}% ({mode})", reading.level),
                    )
                }
            };

            TrayView {
                icon: IconSpec {
                    text: reading.level.to_string(),
                    tone,
                    charging_bar,
                },
                tooltip: summary.clone(),
                menu_status: summary,
            }
        }
        HeadsetStatus::Offline(mode) => {
            let summary = format!(
                "ATK Neptune N9 V2 Ultimate: Offline ({})",
                mode_label(*mode)
            );
            TrayView {
                icon: IconSpec {
                    text: "--".to_string(),
                    tone: IconTone::Muted,
                    charging_bar: false,
                },
                tooltip: summary.clone(),
                menu_status: summary,
            }
        }
        HeadsetStatus::Disconnected => {
            let summary = "ATK Neptune N9 V2 Ultimate: Disconnected".to_string();
            TrayView {
                icon: IconSpec {
                    text: "--".to_string(),
                    tone: IconTone::Muted,
                    charging_bar: false,
                },
                tooltip: summary.clone(),
                menu_status: summary,
            }
        }
    }
}

impl LowBatteryTracker {
    pub fn new() -> Self {
        Self { notified: false }
    }

    pub fn evaluate(&mut self, status: &HeadsetStatus) -> Option<NotificationAlert> {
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
                    return Some(NotificationAlert {
                        title: "Low Headset Battery",
                        body: format!(
                            "ATK Neptune N9 V2 Ultimate is at {}%. Connect USB-C to charge.",
                            reading.level
                        ),
                    });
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
    fn maps_discharging_levels_to_normal_low_and_critical_tones() {
        let normal = build_tray_view(&reading(40, ChargeState::Discharging, ConnectionMode::Dongle));
        assert_eq!(normal.icon.text, "40");
        assert_eq!(normal.icon.tone, IconTone::Normal);
        assert!(!normal.icon.charging_bar);
        assert_eq!(normal.tooltip, "ATK Neptune N9 V2 Ultimate: 40% (2.4G Dongle)");

        let low = build_tray_view(&reading(20, ChargeState::Discharging, ConnectionMode::Dongle));
        assert_eq!(low.icon.text, "20");
        assert_eq!(low.icon.tone, IconTone::Low);

        let critical = build_tray_view(&reading(10, ChargeState::Discharging, ConnectionMode::Dongle));
        assert_eq!(critical.icon.text, "10");
        assert_eq!(critical.icon.tone, IconTone::Critical);
    }

    #[test]
    fn formats_charging_full_offline_and_disconnected_views() {
        let charging = build_tray_view(&reading(45, ChargeState::Charging, ConnectionMode::Wired));
        assert_eq!(charging.icon.text, "45");
        assert_eq!(charging.icon.tone, IconTone::Charging);
        assert!(charging.icon.charging_bar);
        assert_eq!(
            charging.tooltip,
            "ATK Neptune N9 V2 Ultimate: 45% - Charging (USB-C)"
        );

        let full = build_tray_view(&reading(100, ChargeState::Full, ConnectionMode::Wired));
        assert_eq!(full.icon.text, "100");
        assert_eq!(full.icon.tone, IconTone::Charging);
        assert!(full.icon.charging_bar);
        assert_eq!(
            full.tooltip,
            "ATK Neptune N9 V2 Ultimate: 100% - Fully Charged (USB-C)"
        );

        let offline = build_tray_view(&HeadsetStatus::Offline(ConnectionMode::Dongle));
        assert_eq!(offline.icon.text, "--");
        assert_eq!(offline.icon.tone, IconTone::Muted);
        assert!(!offline.icon.charging_bar);
        assert_eq!(
            offline.tooltip,
            "ATK Neptune N9 V2 Ultimate: Offline (2.4G Dongle)"
        );

        let disconnected = build_tray_view(&HeadsetStatus::Disconnected);
        assert_eq!(disconnected.icon.text, "--");
        assert_eq!(disconnected.icon.tone, IconTone::Muted);
        assert_eq!(disconnected.tooltip, "ATK Neptune N9 V2 Ultimate: Disconnected");
    }

    #[test]
    fn all_tooltips_fit_notifyicondataw_128_wide_char_limit() {
        let samples = [
            reading(100, ChargeState::Full, ConnectionMode::Dongle),
            reading(15, ChargeState::Charging, ConnectionMode::Dongle),
            reading(5, ChargeState::Discharging, ConnectionMode::Wired),
            HeadsetStatus::Offline(ConnectionMode::Dongle),
            HeadsetStatus::Disconnected,
        ];
        for sample in &samples {
            let view = build_tray_view(sample);
            assert!(view.tooltip.encode_utf16().count() < 128);
            assert!(!view.tooltip.contains('\u{2014}'));
        }
    }

    #[test]
    fn low_battery_hysteresis_alerts_once_and_rearms_on_charge_or_recovery() {
        let mut tracker = LowBatteryTracker::new();

        // Normal level: no alert
        assert_eq!(
            tracker.evaluate(&reading(21, ChargeState::Discharging, ConnectionMode::Dongle)),
            None
        );

        // Drop to 20%: fires once
        let alert = tracker
            .evaluate(&reading(20, ChargeState::Discharging, ConnectionMode::Dongle))
            .expect("should fire at 20%");
        assert_eq!(alert.title, "Low Headset Battery");
        assert_eq!(
            alert.body,
            "ATK Neptune N9 V2 Ultimate is at 20%. Connect USB-C to charge."
        );

        // Repeated polls at 20%, 19%, 24%, or Offline do NOT re-fire
        assert_eq!(
            tracker.evaluate(&reading(20, ChargeState::Discharging, ConnectionMode::Dongle)),
            None
        );
        assert_eq!(
            tracker.evaluate(&reading(19, ChargeState::Discharging, ConnectionMode::Dongle)),
            None
        );
        assert_eq!(
            tracker.evaluate(&HeadsetStatus::Offline(ConnectionMode::Dongle)),
            None
        );
        assert_eq!(
            tracker.evaluate(&reading(24, ChargeState::Discharging, ConnectionMode::Dongle)),
            None
        );

        // Recovery to >= 25% re-arms
        assert_eq!(
            tracker.evaluate(&reading(25, ChargeState::Discharging, ConnectionMode::Dongle)),
            None
        );
        assert!(
            tracker
                .evaluate(&reading(18, ChargeState::Discharging, ConnectionMode::Dongle))
                .is_some()
        );

        // Charging even at 18% never alerts and re-arms for next discharge
        assert_eq!(
            tracker.evaluate(&reading(18, ChargeState::Charging, ConnectionMode::Wired)),
            None
        );
        assert!(
            tracker
                .evaluate(&reading(18, ChargeState::Discharging, ConnectionMode::Dongle))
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
