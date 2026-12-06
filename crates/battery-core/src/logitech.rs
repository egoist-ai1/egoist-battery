//! Чистая логика протокола Logitech HID++ (1.0 и 2.0): разбор фич 0x1004, 0x1000, 0x1001, 0x1F20,
//! калибровка напряжения Li-Ion и гарнитур, определение сна устройства.

use crate::model::{clamp_percent, interpolate_mv, BatteryAccuracy, DeviceKind};

/// Фичи HID++ 2.0, связанные с питанием и именем устройства.
pub const FEATURE_ROOT: u16 = 0x0000;
pub const FEATURE_DEVICE_NAME: u16 = 0x0005;
pub const FEATURE_BATTERY_STATUS: u16 = 0x1000;
pub const FEATURE_BATTERY_VOLTAGE: u16 = 0x1001;
pub const FEATURE_UNIFIED_BATTERY: u16 = 0x1004;
pub const FEATURE_ADC_MEASUREMENT: u16 = 0x1F20;

/// Коды ошибок HID++, указывающие, что беспроводное устройство спит / вне зоны, а не отключено навсегда.
pub fn is_sleep_error(err: u8) -> bool {
    matches!(err, 0x08 | 0x09)
}

/// Определяет тип устройства по значению функции `GetDeviceType` (`0x0005` fn 2).
pub fn kind_from_hidpp_type(device_type: u8) -> DeviceKind {
    match device_type {
        0x00 | 0x02 => DeviceKind::Keyboard,
        0x03..=0x05 => DeviceKind::Mouse,
        0x08 => DeviceKind::Headset,
        0x0B | 0x0C => DeviceKind::Gamepad,
        _ => DeviceKind::Other,
    }
}

/// Калибровка типичного Li-Ion элемента для мышей и клавиатур Logitech.
const LI_ION_TABLE: &[(u16, u8)] = &[
    (4186, 100),
    (4067, 90),
    (3989, 80),
    (3922, 70),
    (3859, 60),
    (3811, 50),
    (3778, 40),
    (3751, 30),
    (3717, 20),
    (3671, 10),
    (3646, 5),
    (3579, 2),
    (3500, 0),
];

/// Калибровка для беспроводных гарнитур Logitech G (по данным HeadsetControl).
fn headset_mv_to_percent(pid: u16, mv: u16) -> u8 {
    const G533: &[(u16, u8)] = &[(4200, 100), (3850, 50), (3790, 30), (3750, 20), (3680, 5), (3330, 0)];
    const G535: &[(u16, u8)] = &[(4175, 100), (3817, 50), (3766, 30), (3730, 20), (3664, 5), (3310, 0)];
    const G633: &[(u16, u8)] = &[
        (4100, 100),
        (3950, 80),
        (3850, 60),
        (3750, 40),
        (3650, 20),
        (3500, 10),
        (3300, 5),
        (3150, 0),
    ];
    const GPRO: &[(u16, u8)] = &[(4150, 100), (3830, 50), (3780, 30), (3740, 20), (3670, 5), (3320, 0)];
    const DEFAULT_HS: &[(u16, u8)] = &[(4100, 100), (3850, 50), (3780, 30), (3730, 20), (3650, 5), (3300, 0)];

    let table = match pid {
        0x0A66 => G533,
        0x0AC4 => G535,
        0x0A5C | 0x0A89 | 0x0A5B | 0x0A87 | 0x0AB5 | 0x0AFE => G633,
        0x0AA7 | 0x0AAA | 0x0ABA | 0x0AFB => GPRO,
        _ => DEFAULT_HS,
    };
    interpolate_mv(mv, table)
}

/// Результат разбора ответа о заряде Logitech HID++.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBattery {
    pub percent: Option<u8>,
    pub level_text: Option<String>,
    pub charging: bool,
    pub millivolts: Option<u16>,
    pub accuracy: BatteryAccuracy,
}

/// Разбирает ответ любой известной фичи питания HID++ 2.0.
pub fn parse_hidpp20_feature(feature_id: u16, pid: u16, params: &[u8]) -> Option<ParsedBattery> {
    match feature_id {
        FEATURE_UNIFIED_BATTERY => parse_unified_battery(params),
        FEATURE_BATTERY_STATUS => parse_battery_status(params),
        FEATURE_BATTERY_VOLTAGE => parse_battery_voltage(params),
        FEATURE_ADC_MEASUREMENT => parse_adc_measurement(pid, params),
        _ => None,
    }
}

/// Разбирает ответ регистра питания HID++ 1.0 (`0x0D` или `0x07`).
pub fn parse_hidpp10_register(reg: u8, params: &[u8]) -> Option<ParsedBattery> {
    match reg {
        0x0D => parse_hidpp10_reg_0d(params),
        0x07 => parse_hidpp10_reg_07(params),
        _ => None,
    }
}

/// Разбирает ответ HID++ 2.0 `0x1004` Unified Battery (`get_status`).
fn parse_unified_battery(params: &[u8]) -> Option<ParsedBattery> {
    if params.len() < 3 {
        return None;
    }
    let soc = params[0];
    let level = params[1];
    let st = params[2];
    let charging = matches!(st, 1..=3);

    if (1..=100).contains(&soc) {
        Some(ParsedBattery {
            percent: Some(soc),
            level_text: None,
            charging,
            millivolts: None,
            accuracy: BatteryAccuracy::Exact,
        })
    } else if level != 0 {
        let (percent, text) = if (level & 8) != 0 {
            (100, "Полный")
        } else if (level & 4) != 0 {
            (60, "Хороший")
        } else if (level & 2) != 0 {
            (20, "Низкий")
        } else {
            (5, "Критичный")
        };
        Some(ParsedBattery {
            percent: Some(percent),
            level_text: Some(text.to_string()),
            charging,
            millivolts: None,
            accuracy: BatteryAccuracy::CoarseText,
        })
    } else {
        None
    }
}

/// Разбирает ответ HID++ 2.0 `0x1000` (`GetBatteryLevelStatus`).
fn parse_battery_status(params: &[u8]) -> Option<ParsedBattery> {
    if params.len() < 3 {
        return None;
    }
    let st = params[2];
    let charging = (1..=4).contains(&st);
    let mut percent = (params[0] <= 100).then_some(params[0]);
    if percent == Some(0) && st == 3 {
        percent = Some(100);
    }
    percent.map(|p| ParsedBattery {
        percent: Some(p),
        level_text: None,
        charging,
        millivolts: None,
        accuracy: BatteryAccuracy::Exact,
    })
}

/// Разбирает ответ HID++ 2.0 `0x1001` (`GetBatteryInfo`).
fn parse_battery_voltage(params: &[u8]) -> Option<ParsedBattery> {
    if params.len() < 3 {
        return None;
    }
    let mv = u16::from_be_bytes([params[0], params[1]]);
    let charging = (params[2] & 0x80) != 0;
    let percent = (mv > 0).then(|| interpolate_mv(mv, LI_ION_TABLE));
    Some(ParsedBattery {
        percent,
        level_text: None,
        charging,
        millivolts: (mv > 0).then_some(mv),
        accuracy: BatteryAccuracy::VoltageEstimate,
    })
}

/// Разбирает ответ HID++ 2.0 `0x1F20` (`ADC Measurement`) для гарнитур.
fn parse_adc_measurement(pid: u16, params: &[u8]) -> Option<ParsedBattery> {
    if params.len() < 3 {
        return None;
    }
    let mv = u16::from_be_bytes([params[0], params[1]]);
    let charging = params[2] == 0x03;
    let percent = (mv > 0).then(|| headset_mv_to_percent(pid, mv));
    Some(ParsedBattery {
        percent,
        level_text: None,
        charging,
        millivolts: (mv > 0).then_some(mv),
        accuracy: BatteryAccuracy::VoltageEstimate,
    })
}

/// Разбирает ответ HID++ 1.0 регистра `0x0D` (проценты).
fn parse_hidpp10_reg_0d(params: &[u8]) -> Option<ParsedBattery> {
    if params.len() < 3 || params[0] == 0 || params[0] > 100 {
        return None;
    }
    Some(ParsedBattery {
        percent: Some(clamp_percent(params[0] as i32)),
        level_text: None,
        charging: (0x21..=0x26).contains(&params[2]),
        millivolts: None,
        accuracy: BatteryAccuracy::Exact,
    })
}

/// Разбирает ответ HID++ 1.0 регистра `0x07` (уровни 1..7).
fn parse_hidpp10_reg_07(params: &[u8]) -> Option<ParsedBattery> {
    if params.len() < 2 || params[0] == 0 {
        return None;
    }
    const LEVELS: [u8; 8] = [0, 5, 10, 20, 35, 50, 75, 100];
    let idx = (params[0] as usize).min(7);
    let text = if idx >= 7 {
        "Полный"
    } else if idx >= 5 {
        "Хороший"
    } else if idx >= 3 {
        "Низкий"
    } else {
        "Критичный"
    };
    Some(ParsedBattery {
        percent: Some(LEVELS[idx]),
        level_text: Some(text.to_string()),
        charging: (0x21..=0x26).contains(&params[1]),
        millivolts: None,
        accuracy: BatteryAccuracy::CoarseText,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_unified_soc_and_levels() {
        let exact = parse_unified_battery(&[90, 0, 0]).unwrap();
        assert_eq!(exact.percent, Some(90));
        assert!(!exact.charging);
        assert_eq!(exact.accuracy, BatteryAccuracy::Exact);

        let coarse = parse_unified_battery(&[0, 4, 1]).unwrap();
        assert_eq!(coarse.percent, Some(60));
        assert!(coarse.charging);
        assert_eq!(coarse.accuracy, BatteryAccuracy::CoarseText);
    }

    #[test]
    fn voltage_interpolation_bounds() {
        let full = parse_battery_voltage(&[0x10, 0x5A, 0x00]).unwrap(); // 4186 mV
        assert_eq!(full.percent, Some(100));
        assert_eq!(full.millivolts, Some(4186));

        let mid = parse_battery_voltage(&[0x0E, 0xE3, 0x80]).unwrap(); // 3811 mV + charging bit
        assert_eq!(mid.percent, Some(50));
        assert!(mid.charging);
    }
}
