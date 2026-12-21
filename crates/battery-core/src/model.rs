//! Базовые типы состояния устройств и их заряда.

use serde::{Deserialize, Serialize};

/// Категория беспроводного устройства для выбора пиктограммы и группировки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DeviceKind {
    Earbuds,
    Headset,
    Mouse,
    Keyboard,
    Gamepad,
    #[default]
    Other,
}

/// Физический или программный транспорт получения заряда.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ConnectionKind {
    Lightspeed,
    Wireless24Ghz,
    BluetoothLe,
    Bluetooth,
    Usb,
    XboxWireless,
    #[default]
    Hid,
    HeadsetControl,
}

impl ConnectionKind {
    /// Короткий бейдж подключения для карточки устройства в меню и CLI.
    pub fn label_ru(self) -> &'static str {
        match self {
            Self::Lightspeed => "Lightspeed",
            Self::Wireless24Ghz => "2.4 ГГц",
            Self::BluetoothLe => "Bluetooth LE",
            Self::Bluetooth => "Bluetooth",
            Self::Usb => "USB",
            Self::XboxWireless => "Xbox Wireless",
            Self::Hid => "HID",
            Self::HeadsetControl => "HeadsetControl",
        }
    }

    /// Является ли подключение Bluetooth-типом.
    pub fn is_bluetooth(self) -> bool {
        matches!(self, Self::BluetoothLe | Self::Bluetooth)
    }
}

/// Честная оценка точности показания заряда.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BatteryAccuracy {
    #[default]
    Exact,
    VoltageEstimate,
    CoarseStep10,
    CoarseText,
}

impl BatteryAccuracy {
    /// Пояснение точности для всплывающей подсказки и карточки.
    pub fn badge_ru(self) -> Option<&'static str> {
        match self {
            Self::Exact => None,
            Self::VoltageEstimate => Some("оценка по напряжению"),
            Self::CoarseStep10 => Some("шаг 10%"),
            Self::CoarseText => Some("грубая шкала"),
        }
    }
}

/// Состояние отдельного компонента AirPods (левый, правый, кейс).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AirPodsPart {
    pub percent: Option<u8>,
    pub charging: bool,
    pub last_seen_secs: u64,
    pub cached: bool,
}

impl AirPodsPart {
    /// Сохранённое значение всегда сопровождается давностью.
    pub fn display_ru(&self) -> String {
        match self.percent {
            None => "—".into(),
            Some(p) if self.cached && self.last_seen_secs >= 60 => {
                format!("{p}% · {}м", self.last_seen_secs / 60)
            }
            Some(p) if self.cached => format!("{p}% · {}с", self.last_seen_secs),
            Some(p) if self.charging => format!("{p}%+"),
            Some(p) => format!("{p}%"),
        }
    }
}

/// Детализация AirPods для карточки и подсказки.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AirPodsDetails {
    pub left: AirPodsPart,
    pub right: AirPodsPart,
    pub case: AirPodsPart,
    pub model_name: String,
    pub rssi: i16,
    pub hfp_fallback: bool,
}

/// Снимок состояния одного устройства для UI и CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSnapshot {
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub connection: ConnectionKind,
    pub percent: Option<u8>,
    pub level_text: Option<String>,
    pub accuracy: BatteryAccuracy,
    pub charging: bool,
    pub asleep: bool,
    pub connected: bool,
    pub millivolts: Option<u16>,
    pub updated_age_secs: u64,
    pub airpods: Option<AirPodsDetails>,
    pub hidden: bool,
}

impl DeviceSnapshot {
    /// Короткое строковое представление процента для трея/виджета.
    pub fn short_percent_text(&self) -> String {
        if let Some(p) = self.percent {
            format!("{p}%")
        } else if let Some(ref txt) = self.level_text {
            txt.clone()
        } else {
            "—".to_string()
        }
    }

    /// Проверяет, ниже ли заряд заданного порога (исключая активно заряжающиеся и уснувшие без данных).
    pub fn is_low(&self, threshold: u8) -> bool {
        !self.charging && !self.battery_cached() && self.percent.is_some_and(|p| p <= threshold)
    }

    pub fn battery_cached(&self) -> bool {
        self.asleep
            || self.updated_age_secs >= 20
            || (self.connection == ConnectionKind::BluetoothLe
                && self.airpods.is_none()
                && self.updated_age_secs > 0)
            || self.airpods.as_ref().is_some_and(|ap| {
                !ap.hfp_fallback
                    && self.percent.is_some()
                    && [&ap.left, &ap.right]
                        .iter()
                        .all(|b| b.percent.is_none() || b.cached)
            })
    }
}

/// Ограничивает значение процента диапазоном 0..=100.
pub(crate) fn clamp_percent(value: i32) -> u8 {
    value.clamp(0, 100) as u8
}

/// Линейно отображает значение из диапазона `[lo, hi]` в `0..=100`.
pub(crate) fn map_to_percent(value: i32, lo: i32, hi: i32) -> u8 {
    if hi <= lo {
        return clamp_percent(value);
    }
    clamp_percent((value - lo) * 100 / (hi - lo))
}

/// Линейно интерполирует напряжение (мВ) в процент по убывающей таблице калибровки.
pub(crate) fn interpolate_mv(mv: u16, table: &[(u16, u8)]) -> u8 {
    if table.is_empty() {
        return 0;
    }
    if mv >= table[0].0 {
        return table[0].1;
    }
    for pair in table.windows(2) {
        let (hi_mv, hi_pct) = pair[0];
        let (lo_mv, lo_pct) = pair[1];
        if mv >= lo_mv {
            let span = (hi_mv - lo_mv).max(1) as i32;
            let pos = (mv - lo_mv) as i32;
            let pct = lo_pct as i32 + (hi_pct as i32 - lo_pct as i32) * pos / span;
            return clamp_percent(pct);
        }
    }
    table[table.len() - 1].1
}

/// Определяет категорию устройства по человекочитаемому названию.
pub fn guess_kind_from_name(name: &str) -> DeviceKind {
    let lower = name.to_lowercase();
    if lower.contains("airpods")
        || lower.contains("earbuds")
        || lower.contains("buds")
        || lower.contains("pods")
    {
        return DeviceKind::Earbuds;
    }
    if lower.contains("mouse") || lower.contains("mice") || lower.contains("trackball") {
        return DeviceKind::Mouse;
    }
    if lower.contains("keyboard") || lower.contains("keys") {
        return DeviceKind::Keyboard;
    }
    if lower.contains("controller")
        || lower.contains("gamepad")
        || lower.contains("xbox")
        || lower.contains("dualsense")
        || lower.contains("dualshock")
        || lower.contains("joy-con")
    {
        return DeviceKind::Gamepad;
    }
    if lower.contains("head")
        || lower.contains("audio")
        || lower.contains("arctis")
        || lower.contains("cloud")
        || lower.contains("void")
        || lower.contains("virtuoso")
    {
        return DeviceKind::Headset;
    }
    DeviceKind::Other
}
