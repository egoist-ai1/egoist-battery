//! Чистые парсеры вендорских протоколов (Razer, SteelSeries, Corsair, HyperX)
//! и JSON-вывода `headsetcontrol.exe`.

use crate::model::{
    clamp_percent, map_to_percent, BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot,
};
use serde::Deserialize;

/// Семейство вендорского протокола для единого разбора сырого HID-отчёта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VendorProtocol {
    SteelSeriesArctis1,
    SteelSeriesArctis7,
    SteelSeriesNova,
    SteelSeriesAerox { wired: bool },
    CorsairVoid,
    HyperXCloudFlight,
}

/// Распакованное состояние батареи вендорского устройства.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorReading {
    pub name: &'static str,
    pub kind: DeviceKind,
    pub connection: ConnectionKind,
    pub connected: bool,
    pub percent: Option<u8>,
    pub charging: bool,
    pub accuracy: BatteryAccuracy,
    pub millivolts: Option<u16>,
}

/// Разбирает сырой HID-ответ известного вендорского протокола в единую структуру `VendorReading`.
pub fn parse_vendor_packet(
    proto: VendorProtocol,
    pid: u16,
    raw: &[u8],
) -> Option<VendorReading> {
    match proto {
        VendorProtocol::SteelSeriesArctis1 => parse_arctis_1(raw),
        VendorProtocol::SteelSeriesArctis7 => parse_arctis_7(pid, raw),
        VendorProtocol::SteelSeriesNova => parse_nova_family(pid, raw),
        VendorProtocol::SteelSeriesAerox { wired } => parse_aerox(pid, wired, raw),
        VendorProtocol::CorsairVoid => parse_corsair_void(raw),
        VendorProtocol::HyperXCloudFlight => parse_hyperx_flight(raw),
    }
}

fn parse_arctis_1(r: &[u8]) -> Option<VendorReading> {
    if r.len() < 4 {
        return None;
    }
    let connected = r[2] != 0x01;
    Some(VendorReading {
        name: "SteelSeries Arctis 1 Wireless",
        kind: DeviceKind::Headset,
        connection: ConnectionKind::Wireless24Ghz,
        connected,
        percent: connected.then(|| clamp_percent(r[3] as i32)),
        charging: false,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

fn parse_arctis_7(pid: u16, r: &[u8]) -> Option<VendorReading> {
    if r.len() < 3 {
        return None;
    }
    let connected = r[2] != 0;
    Some(VendorReading {
        name: if pid == 0x1252 {
            "SteelSeries Arctis Pro"
        } else {
            "SteelSeries Arctis 7"
        },
        kind: DeviceKind::Headset,
        connection: ConnectionKind::Wireless24Ghz,
        connected,
        percent: connected.then(|| clamp_percent(r[2] as i32)),
        charging: false,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

fn parse_nova_family(pid: u16, r: &[u8]) -> Option<VendorReading> {
    if r.len() < 7 {
        return None;
    }
    let (name, connected, percent, charging, approx) = if matches!(pid, 0x220E | 0x2212 | 0x2216 | 0x2236) {
        (
            "SteelSeries Arctis 7+",
            r[1] != 0x01,
            Some(parse_discrete_level(r[2], 4)),
            r[3] == 0x01,
            true,
        )
    } else if matches!(pid, 0x2269 | 0x226D | 0x2232 | 0x2253) {
        let nm = if matches!(pid, 0x2232 | 0x2253) {
            "SteelSeries Arctis Nova 5"
        } else {
            "SteelSeries Arctis Nova 3P Wireless"
        };
        (nm, r[1] != 0x02, Some(clamp_percent(r[3] as i32)), r[4] == 0x01, false)
    } else if pid == 0x230A {
        let mut lvl = None;
        if r[3] == 0x03 {
            lvl = Some(r[5]);
        }
        if r[4] == 0x03 {
            lvl = Some(lvl.map_or(r[6], |prev| prev.min(r[6])));
        }
        (
            "SteelSeries Arctis GameBuds",
            lvl.is_some(),
            lvl.map(|v| clamp_percent(v as i32)),
            false,
            false,
        )
    } else {
        let discrete = matches!(pid, 0x2202 | 0x2206 | 0x220A | 0x223A | 0x227A | 0x22A4);
        let pct = if discrete {
            parse_discrete_level(r[2], 4)
        } else {
            clamp_percent(r[2] as i32)
        };
        (
            "SteelSeries Arctis Nova 7",
            r[3] != 0x00,
            Some(pct),
            r[3] == 0x01 || r[3] == 0x02,
            discrete,
        )
    };

    Some(VendorReading {
        name,
        kind: DeviceKind::Headset,
        connection: ConnectionKind::Wireless24Ghz,
        connected,
        percent: if connected { percent } else { None },
        charging,
        accuracy: if approx {
            BatteryAccuracy::CoarseStep10
        } else {
            BatteryAccuracy::Exact
        },
        millivolts: None,
    })
}

fn parse_aerox(pid: u16, wired: bool, r: &[u8]) -> Option<VendorReading> {
    if r.len() < 2 {
        return None;
    }
    let (charging, pct) = parse_steelseries_aerox_byte(r[1]);
    let name = match pid {
        0x1838 | 0x183A => "SteelSeries Aerox 3 Wireless",
        0x1852 | 0x1854 => "SteelSeries Aerox 5 Wireless",
        0x1858 | 0x185A => "SteelSeries Aerox 9 Wireless",
        _ => "SteelSeries Prime Wireless",
    };
    Some(VendorReading {
        name,
        kind: DeviceKind::Mouse,
        connection: if wired {
            ConnectionKind::Usb
        } else {
            ConnectionKind::Wireless24Ghz
        },
        connected: pct.is_some(),
        percent: pct,
        charging,
        accuracy: BatteryAccuracy::CoarseStep10,
        millivolts: None,
    })
}

fn parse_corsair_void(r: &[u8]) -> Option<VendorReading> {
    if r.len() < 5 {
        return None;
    }
    let st = r[4];
    let charging = st == 4 || st == 5;
    let connected = st != 0;
    let percent = if st == 1 || st == 2 || charging {
        Some(clamp_percent((r[2] & 0x7F) as i32))
    } else {
        None
    };
    Some(VendorReading {
        name: "Corsair Headset",
        kind: DeviceKind::Headset,
        connection: ConnectionKind::Wireless24Ghz,
        connected,
        percent,
        charging,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

fn parse_hyperx_flight(r: &[u8]) -> Option<VendorReading> {
    if r.len() < 5 {
        return None;
    }
    let mv = u16::from_be_bytes([r[3], r[4]]);
    let (percent, charging) = hyperx_cloud_flight_percent(mv);
    Some(VendorReading {
        name: "HyperX Cloud Flight",
        kind: DeviceKind::Headset,
        connection: ConnectionKind::Wireless24Ghz,
        connected: true,
        percent,
        charging,
        accuracy: BatteryAccuracy::VoltageEstimate,
        millivolts: Some(mv),
    })
}

/// Очищает суффиксы донгла в именах Razer.
pub fn clean_razer_name(raw: &str) -> String {
    const SUFFIXES: &[&str] = &[
        " HyperSpeed Dongle",
        " Wireless Receiver",
        " (Wireless)",
        " (Wired)",
        " Receiver",
        " Dongle",
    ];
    let mut name = raw.trim().to_string();
    for suffix in SUFFIXES {
        if let Some(stripped) = name.strip_suffix(suffix) {
            name = stripped.to_string();
            break;
        }
    }
    if name.is_empty() {
        "Razer".to_string()
    } else {
        name
    }
}

/// Убирает суффиксы служебных Bluetooth-профилей Windows (HFP/AVRCP/Stereo).
pub fn strip_bt_service_suffix(raw: &str) -> String {
    const SUFFIXES: &[&str] = &[
        " Hands-Free AG",
        " Hands-Free",
        " Avrcp Transport",
        " Stereo",
        " Audio Gateway",
    ];
    let trimmed = raw.trim();
    for suffix in SUFFIXES {
        if let Some(stripped) = trimmed.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    trimmed.to_string()
}

fn hyperx_cloud_flight_percent(mv: u16) -> (Option<u8>, bool) {
    if mv > 0x100B {
        return (None, true);
    }
    let pct = if mv <= 3648 {
        clamp_percent((0.00125 * mv as f64) as i32)
    } else if mv > 3975 {
        100
    } else {
        let v = mv as f64;
        let calc = 0.000_000_025_475_05 * v.powi(4) - 0.000_390_029_9 * v.powi(3)
            + 2.238_321 * v.powi(2)
            - 5706.256 * v
            + 5_452_299.0;
        clamp_percent(calc.round() as i32)
    };
    (Some(pct), false)
}

/// Масштабирует значение Corsair Bragi (0..1000 промилле) в проценты.
pub fn parse_corsair_bragi_level(raw: u32) -> Option<u8> {
    (raw <= 1000).then(|| clamp_percent(((raw + 5) / 10) as i32))
}

fn parse_steelseries_aerox_byte(byte: u8) -> (bool, Option<u8>) {
    let charging = (byte & 0x80) != 0;
    let raw = byte & 0x7F;
    if raw == 0 {
        (charging, None)
    } else {
        (charging, Some(clamp_percent(((raw - 1) as i32) * 5)))
    }
}

fn parse_discrete_level(raw: u8, max_step: u8) -> u8 {
    map_to_percent(raw as i32, 0, max_step as i32)
}

#[derive(Debug, Deserialize)]
struct HscOutput {
    #[serde(default)]
    devices: Vec<HscDeviceJson>,
}

#[derive(Debug, Deserialize)]
struct HscDeviceJson {
    id_vendor: Option<String>,
    id_product: Option<String>,
    device: Option<String>,
    battery: Option<HscBatteryJson>,
}

#[derive(Debug, Deserialize)]
struct HscBatteryJson {
    status: Option<String>,
    level: Option<i32>,
}

/// Элемент результата парсинга `headsetcontrol -o json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadsetControlDevice {
    pub vid: u16,
    pub pid: u16,
    pub snapshot: DeviceSnapshot,
}

/// Разбирает stdout JSON от `headsetcontrol -b -o json`.
pub fn parse_headsetcontrol_json(raw_json: &str) -> Vec<HeadsetControlDevice> {
    let Some(start) = raw_json.find('{') else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<HscOutput>(&raw_json[start..]) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for dev in parsed.devices {
        let Some(vid_str) = dev.id_vendor else { continue };
        let Some(pid_str) = dev.id_product else { continue };
        let Ok(vid) = u16::from_str_radix(vid_str.trim_start_matches("0x"), 16) else {
            continue;
        };
        let Ok(pid) = u16::from_str_radix(pid_str.trim_start_matches("0x"), 16) else {
            continue;
        };
        let Some(bat) = dev.battery else { continue };
        let st = bat.status.as_deref().unwrap_or("");
        let charging = st == "BATTERY_CHARGING";
        let connected = st == "BATTERY_AVAILABLE" || charging;
        let percent = if connected {
            bat.level.and_then(|v| (v >= 0).then(|| clamp_percent(v)))
        } else {
            None
        };

        out.push(HeadsetControlDevice {
            vid,
            pid,
            snapshot: DeviceSnapshot {
                key: format!("hsc:{vid:04X}:{pid:04X}"),
                name: dev
                    .device
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Гарнитура".to_string()),
                kind: DeviceKind::Headset,
                connection: ConnectionKind::HeadsetControl,
                percent,
                level_text: None,
                accuracy: BatteryAccuracy::Exact,
                charging,
                asleep: false,
                connected,
                millivolts: None,
                updated_age_secs: 0,
                airpods: None,
                hidden: false,
            },
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_headsetcontrol_sample() {
        let json = r#"INFO something
{"devices":[{"id_vendor":"1038","id_product":"2202","device":"Arctis Nova 7","battery":{"status":"BATTERY_AVAILABLE","level":85}}]}"#;
        let res = parse_headsetcontrol_json(json);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].vid, 0x1038);
        assert_eq!(res[0].pid, 0x2202);
        assert_eq!(res[0].snapshot.percent, Some(85));
        assert!(res[0].snapshot.connected);
    }

    #[test]
    fn clean_names_work() {
        assert_eq!(clean_razer_name("Razer Viper V3 Pro HyperSpeed Dongle"), "Razer Viper V3 Pro");
        assert_eq!(strip_bt_service_suffix("HONOR CHOICE Headphones Pro Hands-Free"), "HONOR CHOICE Headphones Pro");
    }

    #[test]
    fn parse_vendor_steelseries_and_hyperx() {
        let r_ss = parse_vendor_packet(VendorProtocol::SteelSeriesArctis1, 0x12B3, &[0, 0, 0x03, 72]).unwrap();
        assert_eq!(r_ss.percent, Some(72));
        assert!(r_ss.connected);

        let r_flight = parse_vendor_packet(VendorProtocol::HyperXCloudFlight, 0x16C4, &[0, 0, 0, 0x0F, 0x87]).unwrap();
        assert_eq!(r_flight.millivolts, Some(0x0F87));
        assert!(r_flight.percent.is_some());
    }
}
