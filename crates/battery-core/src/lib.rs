//! Чистая доменная логика Egoist Battery: модели устройств, парсеры протоколов,
//! трекер состояния AirPods, конфигурация и геометрия всплывающих окон.

pub mod airpods;
pub mod config;
pub mod layout;
pub mod logitech;
pub mod model;
pub mod playstation;
pub mod vendors;

pub use config::{AppConfig, DisplayMode};
pub use layout::{clamp_popup_rect, format_age_ru, tone_for_device, BatteryTone, RectI, SizeI};
pub use model::{BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};
