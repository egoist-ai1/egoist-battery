//! Платформенный крейт Windows: HID, Logitech HID++, AirPods BLE, Bluetooth PnP, DualSense, Xbox, автозапуск и логирование.

pub mod autostart;
pub mod drivers;
pub mod hid;
pub mod history;
pub mod logging;
pub mod poller;

pub use poller::{dump_hid_collections, poll_once_with_airpods, BatteryPoller, BatteryService};
