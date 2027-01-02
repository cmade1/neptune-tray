//! User-visible text. Turkish on a Turkish Windows, English everywhere else.

use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

use crate::protocol::{ChargeState, ConnectionMode, HeadsetStatus};

const DEVICE: &str = "ATK Neptune N9 V2 Ultimate";
const LANG_TURKISH: u16 = 0x1F;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    English,
    Turkish,
}

impl Lang {
    pub fn system() -> Self {
        Self::from_langid(unsafe { GetUserDefaultUILanguage() })
    }

    fn from_langid(langid: u16) -> Self {
        // The low 10 bits hold the primary language, the rest the regional variant.
        if langid & 0x3FF == LANG_TURKISH {
            Self::Turkish
        } else {
            Self::English
        }
    }

    fn pick(self, english: &'static str, turkish: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::Turkish => turkish,
        }
    }

    pub fn menu_refresh(self) -> &'static str {
        self.pick("Refresh Now", "Şimdi Yenile")
    }

    pub fn menu_autostart(self) -> &'static str {
        self.pick(
            "Launch at Windows Startup",
            "Windows Başlangıcında Çalıştır",
        )
    }

    pub fn menu_exit(self) -> &'static str {
        self.pick("Exit", "Çıkış")
    }

    pub fn low_battery_title(self) -> &'static str {
        self.pick("Low Headset Battery", "Kulaklık Şarjı Azaldı")
    }

    pub fn low_battery_body(self, level: u8) -> String {
        match self {
            Self::English => format!("{DEVICE} is at {level}%. Connect USB-C to charge."),
            Self::Turkish => {
                format!("{DEVICE} şarjı: %{level}. Şarj etmek için USB-C kablosunu tak.")
            }
        }
    }

    fn mode(self, mode: ConnectionMode) -> &'static str {
        match mode {
            ConnectionMode::Dongle => self.pick("2.4G Dongle", "2.4G Alıcı"),
            ConnectionMode::Wired => "USB-C",
        }
    }

    pub fn status(self, status: &HeadsetStatus) -> String {
        match status {
            HeadsetStatus::Connected(reading) => {
                let level = reading.level;
                let at_least = if reading.is_minimum() {
                    self.pick("at least ", "en az ")
                } else {
                    ""
                };
                let percent = match self {
                    Self::English => format!("{at_least}{level}%"),
                    Self::Turkish => format!("{at_least}%{level}"),
                };
                let suffix = match reading.state {
                    ChargeState::Charging => self.pick(" - Charging", " - Şarj Oluyor"),
                    ChargeState::Full => self.pick(" - Fully Charged", " - Tam Doldu"),
                    ChargeState::Discharging | ChargeState::Unknown(_) => "",
                };
                format!("{DEVICE}: {percent}{suffix} ({})", self.mode(reading.mode))
            }
            HeadsetStatus::Offline(mode) => format!(
                "{DEVICE}: {} ({})",
                self.pick("Offline", "Kapalı"),
                self.mode(*mode)
            ),
            HeadsetStatus::Disconnected => {
                format!("{DEVICE}: {}", self.pick("Disconnected", "Bağlı Değil"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::BatteryReading;

    fn connected(level: u8, state: ChargeState, mode: ConnectionMode) -> HeadsetStatus {
        HeadsetStatus::Connected(BatteryReading {
            level,
            state,
            mode,
            raw_state: 0,
        })
    }

    #[test]
    fn detects_turkish_from_primary_language_id() {
        assert_eq!(Lang::from_langid(0x041F), Lang::Turkish);
        assert_eq!(Lang::from_langid(0x0409), Lang::English);
        assert_eq!(Lang::from_langid(0x0407), Lang::English);
    }

    #[test]
    fn formats_status_in_both_languages() {
        let charging = connected(45, ChargeState::Charging, ConnectionMode::Wired);
        assert_eq!(
            Lang::English.status(&charging),
            "ATK Neptune N9 V2 Ultimate: at least 45% - Charging (USB-C)"
        );
        assert_eq!(
            Lang::Turkish.status(&charging),
            "ATK Neptune N9 V2 Ultimate: en az %45 - Şarj Oluyor (USB-C)"
        );
        assert_eq!(
            Lang::English.status(&HeadsetStatus::Offline(ConnectionMode::Dongle)),
            "ATK Neptune N9 V2 Ultimate: Offline (2.4G Dongle)"
        );
        assert_eq!(
            Lang::Turkish.status(&HeadsetStatus::Disconnected),
            "ATK Neptune N9 V2 Ultimate: Bağlı Değil"
        );
    }

    #[test]
    fn all_text_fits_the_notifyicondata_buffers() {
        for lang in [Lang::English, Lang::Turkish] {
            for mode in [ConnectionMode::Dongle, ConnectionMode::Wired] {
                for state in [
                    ChargeState::Charging,
                    ChargeState::Full,
                    ChargeState::Discharging,
                ] {
                    for level in [99, 100] {
                        let text = lang.status(&connected(level, state, mode));
                        assert!(text.encode_utf16().count() < 128);
                    }
                }
            }
            assert!(lang.low_battery_title().encode_utf16().count() < 64);
            assert!(lang.low_battery_body(20).encode_utf16().count() < 256);
        }
    }
}
