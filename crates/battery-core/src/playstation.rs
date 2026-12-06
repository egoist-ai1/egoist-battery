//! Разбор HID-отчётов Sony DualSense и DualShock 4.

use crate::model::{clamp_percent, BatteryAccuracy};

pub const SONY_VID: u16 = 0x054C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayStationModel {
    DualShock4,
    DualSense,
    DualSenseEdge,
}

impl PlayStationModel {
    fn from_pid(pid: u16) -> Option<Self> {
        match pid {
            0x05C4 | 0x09CC | 0x0BA0 => Some(Self::DualShock4),
            0x0CE6 => Some(Self::DualSense),
            0x0DF2 => Some(Self::DualSenseEdge),
            _ => None,
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::DualShock4 => "DualShock 4",
            Self::DualSense => "DualSense",
            Self::DualSenseEdge => "DualSense Edge",
        }
    }
}

/// Проверяет, поддерживается ли указанный Product ID Sony PlayStation.
pub fn is_supported_pid(pid: u16) -> bool {
    PlayStationModel::from_pid(pid).is_some()
}

/// Результат разбора входного отчёта контроллера Sony.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayStationBattery {
    pub model_name: &'static str,
    pub percent: u8,
    pub charging: bool,
    pub accuracy: BatteryAccuracy,
}

/// Разбирает входной отчёт DualShock 4 или DualSense (USB и Bluetooth).
pub fn parse_playstation_report(
    pid: u16,
    bluetooth: bool,
    report: &[u8],
) -> Option<PlayStationBattery> {
    let model = PlayStationModel::from_pid(pid)?;
    if report.is_empty() {
        return None;
    }

    match model {
        PlayStationModel::DualShock4 => {
            let offset = match report[0] {
                0x01 if !bluetooth => 30,
                0x11 => 32,
                _ => return None,
            };
            let raw = *report.get(offset)?;
            if pid == 0x0BA0 && raw == 0 {
                return None;
            }
            let level = (raw & 0x0F) as i32;
            let cable = (raw & 0x10) != 0;
            let percent = if cable {
                if level >= 11 {
                    100
                } else {
                    clamp_percent(level * 10)
                }
            } else {
                clamp_percent(level * 10 + 5)
            };
            Some(PlayStationBattery {
                model_name: model.display_name(),
                percent,
                charging: cable && level < 11,
                accuracy: BatteryAccuracy::CoarseStep10,
            })
        }
        PlayStationModel::DualSense | PlayStationModel::DualSenseEdge => {
            let offset = match report[0] {
                0x01 if !bluetooth => 53,
                0x31 => 54,
                _ => return None,
            };
            let raw = *report.get(offset)?;
            let level = (raw & 0x0F) as i32;
            let state = raw >> 4;
            let (percent, charging) = match state {
                0x1 => (clamp_percent(level * 10 + 5), true),
                0x2 => (100, true),
                _ => (clamp_percent(level * 10 + 5), false),
            };
            Some(PlayStationBattery {
                model_name: model.display_name(),
                percent,
                charging,
                accuracy: BatteryAccuracy::CoarseStep10,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dualsense_bluetooth_and_usb() {
        let mut bt = vec![0u8; 64];
        bt[0] = 0x31;
        bt[54] = 0x16; // state=1 (charging), level=6 -> 65%
        let res = parse_playstation_report(0x0CE6, true, &bt).unwrap();
        assert_eq!(res.model_name, "DualSense");
        assert_eq!(res.percent, 65);
        assert!(res.charging);

        let mut full = vec![0u8; 64];
        full[0] = 0x01;
        full[53] = 0x20; // state=2 (full)
        let res_full = parse_playstation_report(0x0CE6, false, &full).unwrap();
        assert_eq!(res_full.percent, 100);
        assert!(res_full.charging);
    }
}
