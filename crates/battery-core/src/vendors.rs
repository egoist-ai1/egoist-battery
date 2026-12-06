//! Чистые парсеры вендорских протоколов (Razer, SteelSeries, Corsair, HyperX,
//! Kysona/ATK/Pulsar, LAMZU, AULA, Keychron, Rongyuan, Sony INZONE)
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
    Kysona { vid: u16, cmd: u8 },
    Lamzu { vid: u16 },
    Aula,
    Keychron { cmd: u8 },
    SonyInzone { expected_tid: u16 },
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

/// Список известных 2.4 ГГц ресиверов Rongyuan (Attack Shark, Ajazz, MSI) в формате `(vid << 16) | pid`.
pub const RONGYUAN_RECEIVERS: &[u32] = &[
    0x0DB0_197E, 0x0DB0_8E9A, 0x145F_0376, 0x145F_038D, 0x14A5_C045, 0x25AA_2008, 0x25AA_4008,
    0x25AA_4018, 0x3151_4011, 0x3151_4014, 0x3151_4017, 0x3151_4021, 0x3151_4027, 0x3151_402D,
    0x3151_4038, 0x3151_5006, 0x3151_5007, 0x3151_5008, 0x3151_5020, 0x3151_5026, 0x3151_502B,
    0x3151_5031, 0x3151_5037, 0x3151_5038, 0x3151_503D, 0x3151_503F, 0x3151_5040, 0x3151_5042,
    0x3151_5045, 0x3151_504B, 0x3151_504E, 0x3151_5050, 0x3151_5052, 0x3151_5055, 0x3151_505A,
    0x342D_E3E0, 0x342D_E3E1, 0x342D_E3E2, 0x342D_E3E6, 0x342D_E3E7, 0x342D_E3E8, 0x342D_E3F5,
    0x342D_E3F6, 0x342D_E3F7, 0x342D_E3FB, 0x342D_E3FC, 0x342D_E3FD, 0x347A_A302, 0x347A_A305,
    0x374A_A205, 0x374A_A217, 0x374A_A220, 0x374A_A223, 0x374A_A226, 0x374A_A229, 0x374A_A234,
    0x374A_A237, 0x374A_A251, 0x374A_A263, 0x374A_A268, 0x374A_A311, 0x374A_A314, 0x374A_A319,
    0x374A_A322, 0x374A_A329, 0x374A_A355, 0x379A_1804, 0x379A_1807, 0x38A9_0002, 0x38EE_0000,
    0x38EE_0002, 0x38EE_0039, 0x391D_1A04, 0x391D_1A08, 0x391D_1A0E, 0x391D_1A13, 0x391D_1A25,
    0x391D_1A2B, 0x391D_1A34, 0x391D_2017, 0x391D_2A05,
];

/// Формирует готовый HID-пакет запроса для протоколов с контрольной суммой.
pub fn build_vendor_request(proto: VendorProtocol) -> Vec<u8> {
    match proto {
        VendorProtocol::Kysona { cmd, .. } => {
            let mut buf = vec![0u8; 17];
            buf[0] = 0x08;
            buf[1] = cmd;
            buf[16] = kysona_checksum(&buf[..16]);
            buf
        }
        VendorProtocol::Lamzu { .. } => {
            let mut buf = vec![0u8; 65];
            buf[3] = 0x02;
            buf[4] = 0x02;
            buf[6] = 0x83;
            buf
        }
        VendorProtocol::Aula => {
            let mut buf = vec![0u8; 20];
            buf[0] = 0x13;
            buf[1] = 0x4A;
            buf[19] = byte_sum(&buf[..19]);
            buf
        }
        VendorProtocol::Keychron { cmd } => {
            let mut buf = vec![0u8; 65]; // leading 0x00 report id + 64-byte payload
            buf[1] = cmd;
            buf[3] = 0x81;
            buf[4] = 0x01;
            buf[64] = 0xA1u8.wrapping_sub(byte_sum(&buf[1..64]));
            buf
        }
        VendorProtocol::SonyInzone { expected_tid } => {
            let mut buf = vec![0u8; 64];
            buf[0] = 0x02;
            buf[1] = 12;
            buf[2] = 0x01;
            buf[4] = 0xFC;
            buf[5] = 8;
            buf[6] = 0x96;
            buf[7] = 0xC3;
            buf[8] = 0x41;
            buf[9] = 0x04;
            buf[10] = 0x01;
            let [lo, hi] = expected_tid.to_le_bytes();
            buf[11] = lo;
            buf[12] = hi;
            buf[13] = byte_sum(&buf[6..=12]);
            buf
        }
        _ => Vec::new(),
    }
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
        VendorProtocol::Kysona { vid, cmd } => parse_kysona(vid, cmd, raw),
        VendorProtocol::Lamzu { vid } => parse_lamzu(vid, pid, raw),
        VendorProtocol::Aula => parse_aula(raw),
        VendorProtocol::Keychron { cmd } => parse_keychron(cmd, raw),
        VendorProtocol::SonyInzone { expected_tid } => parse_sony_inzone(pid, expected_tid, raw),
    }
}

/// Разбирает один Feature-ответ двухслотового 2.4 ГГц ресивера Rongyuan (клавиатура и/или мышь).
pub fn parse_rongyuan_slots(vid: u16, pid: u16, product: &str, r: &[u8]) -> Vec<DeviceSnapshot> {
    if r.len() < 7 || (r[2] | r[3] | r[4] | r[5] | r[6]) == 0 {
        return Vec::new();
    }
    let generic = product.is_empty() || product.contains("Receiver") || product.contains("2.4G");
    let mut out = Vec::with_capacity(2);
    for (slot_idx, is_kb, offline_idx, level_idx, tag, kind, fallback) in [
        (0, true, 4usize, 2usize, "kb", DeviceKind::Keyboard, "Беспроводная клавиатура"),
        (1, false, 5usize, 3usize, "ms", DeviceKind::Mouse, "Беспроводная мышь"),
    ] {
        let _ = slot_idx;
        if r[offline_idx] != 0 {
            continue;
        }
        let level = r[level_idx];
        let percent = ((1..=100).contains(&level)).then_some(level);
        let name = if vid == 0x3151 && pid == 0x402D && !is_kb {
            "Attack Shark R3".to_string()
        } else if generic {
            fallback.to_string()
        } else {
            product.to_string()
        };
        out.push(DeviceSnapshot {
            key: format!("rongyuan:{vid:04X}:{pid:04X}:{tag}"),
            name,
            kind,
            connection: ConnectionKind::Wireless24Ghz,
            percent,
            level_text: None,
            accuracy: BatteryAccuracy::Exact,
            charging: false,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs: 0,
            airpods: None,
            hidden: false,
        });
    }
    out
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

fn byte_sum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

fn kysona_checksum(bytes16: &[u8]) -> u8 {
    0x55u8.wrapping_sub(byte_sum(bytes16))
}

fn parse_kysona(vid: u16, cmd: u8, r: &[u8]) -> Option<VendorReading> {
    if r.len() < 17 || r[0] != 0x08 || r[1] != cmd || r[16] != kysona_checksum(&r[..16]) {
        return None;
    }
    let name = match vid {
        0x3770 => "Hitscan Hyperlight",
        0x373B => "ATK Wireless Mouse",
        0x33E4 => "G-Wolves Wireless Mouse",
        _ => "Беспроводная мышь",
    };
    if cmd == 0x03 {
        return Some(VendorReading {
            name,
            kind: DeviceKind::Mouse,
            connection: ConnectionKind::Wireless24Ghz,
            connected: r[6] != 0,
            percent: None,
            charging: false,
            accuracy: BatteryAccuracy::Exact,
            millivolts: None,
        });
    }
    if cmd == 0x04 {
        let pct = (r[6] <= 100).then_some(r[6]);
        let mv = u16::from_be_bytes([r[8], r[9]]);
        return Some(VendorReading {
            name,
            kind: DeviceKind::Mouse,
            connection: ConnectionKind::Wireless24Ghz,
            connected: true,
            percent: pct,
            charging: r[7] != 0,
            accuracy: BatteryAccuracy::Exact,
            millivolts: (mv > 0).then_some(mv),
        });
    }
    None
}

fn lamzu_model_name(vid: u16, pid: u16) -> &'static str {
    const TABLE: &[(u16, &[u16], &str)] = &[
        (0x373E, &[0x001C, 0x001D, 0x001E], "LAMZU Maya X"),
        (0x373E, &[0x0016], "LAMZU Maya X V2"),
        (0x37B0, &[0x001F], "LAMZU Maya X V2"),
        (0x37B0, &[0x0005, 0x000B, 0x000C], "LAMZU Tachi"),
        (0x37B0, &[0x001C, 0x001E], "LAMZU Tachi Lite"),
        (0x37B0, &[0x0009, 0x000F, 0x0010], "LAMZU Inca"),
        (0x37B0, &[0x0011, 0x0013, 0x0015], "LAMZU Maya"),
        (0x37B0, &[0x0007, 0x000D, 0x000E], "LAMZU Paro"),
        (0x37B0, &[0x0017, 0x0019, 0x001B], "LAMZU Thorn"),
        (0x37B0, &[0x0021, 0x0003, 0x0023, 0x0030, 0x0032, 0x0040], "LAMZU Thorn V2"),
        (0x37B0, &[0x0025, 0x0027], "LAMZU Atlantis OG Champion"),
        (0x37B0, &[0x0028, 0x002A, 0x002B, 0x003E, 0x003F], "LAMZU Atlantis Mini"),
        (0x37B0, &[0x002C, 0x0052], "LAMZU Maya M"),
        (0x37B0, &[0x003A, 0x003B, 0x0044], "LAMZU Maya X"),
        (0x37B0, &[0x003C, 0x0050], "LAMZU Maya"),
        (0x37B0, &[0x0042, 0x0056], "LAMZU Orcus"),
        (0x37B0, &[0x0046, 0x0054], "LAMZU Mini"),
    ];
    for &(tv, pids, name) in TABLE {
        if tv == vid && pids.contains(&pid) {
            return name;
        }
    }
    "LAMZU Wireless Mouse"
}

fn lamzu_is_cable(vid: u16, pid: u16) -> bool {
    if vid == 0x373E {
        return pid == 0x001C;
    }
    matches!(
        pid,
        0x0005 | 0x0007 | 0x0009 | 0x0011 | 0x0017 | 0x001C | 0x001F | 0x0021
            | 0x0025 | 0x0028 | 0x002C | 0x0030 | 0x0034 | 0x0038 | 0x003A | 0x003C
            | 0x003E | 0x0040 | 0x0042 | 0x0044 | 0x0046 | 0x0050 | 0x0052 | 0x0056
    )
}

fn parse_lamzu(vid: u16, pid: u16, r: &[u8]) -> Option<VendorReading> {
    let (chg, pct) = if r.len() >= 10 && r[1] == 0xA1 && r[4] == 0x02 && r[6] == 0x83 {
        (r[7], r[8])
    } else if r.len() >= 8 && r[0] == 0xA1 && r[3] == 0x02 && r[5] == 0x83 {
        (r[6], r[7])
    } else {
        return None;
    };
    if pct > 100 {
        return None;
    }
    let cable = lamzu_is_cable(vid, pid);
    Some(VendorReading {
        name: lamzu_model_name(vid, pid),
        kind: DeviceKind::Mouse,
        connection: if cable {
            ConnectionKind::Usb
        } else {
            ConnectionKind::Wireless24Ghz
        },
        connected: pct > 0 || cable,
        percent: (pct > 0).then_some(pct),
        charging: chg == 1,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

fn parse_aula(r: &[u8]) -> Option<VendorReading> {
    if r.len() < 20 || r[0] != 0x13 || (r[1] & 0x7F) != 0x4A || r[19] != byte_sum(&r[..19]) {
        return None;
    }
    let level = r[5];
    if !(1..=100).contains(&level) {
        return None;
    }
    Some(VendorReading {
        name: "AULA Wireless Keyboard",
        kind: DeviceKind::Keyboard,
        connection: ConnectionKind::Wireless24Ghz,
        connected: true,
        percent: Some(level),
        charging: r[6] == 0x10,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

fn parse_keychron(cmd: u8, r: &[u8]) -> Option<VendorReading> {
    if r.len() < 13 || r[0] != cmd || r[3] != 0x01 {
        return None;
    }
    let (pct, charging, wireless) = if cmd == 0x01
        && u16::from_le_bytes([r[6], r[7]]) == 0x3434
        && r[11] <= 100
    {
        (r[11], r[10] != 0, true)
    } else if cmd == 0x41 && r[10] <= 3 && r[11] <= 100 {
        (r[11], r[10] == 1, true)
    } else if cmd == 0x01 && r[10] <= 3 && (1..=100).contains(&r[11]) && (1..=8).contains(&r[5]) {
        (r[11], r[10] == 1, false)
    } else {
        return None;
    };
    Some(VendorReading {
        name: "Keychron Mouse",
        kind: DeviceKind::Mouse,
        connection: if wireless {
            ConnectionKind::Wireless24Ghz
        } else {
            ConnectionKind::Usb
        },
        connected: true,
        percent: Some(pct),
        charging,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

fn parse_sony_inzone(pid: u16, expected_tid: u16, r: &[u8]) -> Option<VendorReading> {
    if r.len() < 15 || r[0] != 0x02 {
        return None;
    }
    let len = r[1] as usize;
    if !(12..=62).contains(&len) || r.len() < len + 2 {
        return None;
    }
    if r[2] != 0x04 || r[3] != 0xFF || r[5] != 0x00 || r[6] != 0x96 || r[7] != 0xC3 {
        return None;
    }
    if (r[8] >> 4) != 0x1 {
        return None;
    }
    if byte_sum(&r[5..=len]) != r[len + 1] {
        return None;
    }
    let event_id = r[9];
    let event_type = r[10];
    let tid = u16::from_le_bytes([r[11], r[12]]);
    let payload = &r[13..=len];
    if event_id != 0x04
        || tid != expected_tid
        || payload.len() < 2
        || (event_type != 0x10 && event_type != 0xA0)
    {
        return None;
    }
    let offline = payload[1] == 0xFF;
    let percent = (!offline && payload[1] <= 100).then_some(payload[1]);
    Some(VendorReading {
        name: if pid == 0x0FA8 {
            "Sony INZONE H9 II"
        } else {
            "Sony INZONE H5"
        },
        kind: DeviceKind::Headset,
        connection: ConnectionKind::Wireless24Ghz,
        connected: !offline,
        percent,
        charging: payload[0] != 0,
        accuracy: BatteryAccuracy::Exact,
        millivolts: None,
    })
}

/// Очищает суффиксы донгла в именах Razer и беспроводных мышей.
pub fn clean_razer_name(raw: &str) -> String {
    const SUFFIXES: &[&str] = &[
        " HyperSpeed Dongle",
        " Wireless Receiver",
        " (Wireless)",
        " (Wired)",
        " Receiver",
        " Dongle",
        " 2.4G",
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

    #[test]
    fn parse_kysona_lamzu_aula_keychron_rongyuan_inzone() {
        // Kysona cmd 0x04 + валидная контрольная сумма
        let mut kys = vec![0u8; 17];
        kys[0] = 0x08;
        kys[1] = 0x04;
        kys[6] = 67;
        kys[7] = 1;
        kys[8] = 0x0F;
        kys[9] = 0xA0; // 4000 мВ
        kys[16] = kysona_checksum(&kys[..16]);
        let rk = parse_vendor_packet(VendorProtocol::Kysona { vid: 0x373B, cmd: 0x04 }, 0x0001, &kys).unwrap();
        assert_eq!(rk.percent, Some(67));
        assert!(rk.charging);
        assert_eq!(rk.millivolts, Some(4000));
        kys[16] ^= 0xFF;
        assert!(parse_vendor_packet(VendorProtocol::Kysona { vid: 0x373B, cmd: 0x04 }, 0x0001, &kys).is_none());

        // LAMZU (с leading report id)
        let lamzu_pkt = [0x00, 0xA1, 0x00, 0x00, 0x02, 0x00, 0x83, 1, 88, 0x00];
        let rl = parse_vendor_packet(VendorProtocol::Lamzu { vid: 0x373E }, 0x001D, &lamzu_pkt).unwrap();
        assert_eq!(rl.name, "LAMZU Maya X");
        assert_eq!(rl.percent, Some(88));
        assert!(rl.charging);
        assert_eq!(rl.connection, ConnectionKind::Wireless24Ghz);

        // AULA F75
        let mut aula_pkt = vec![0u8; 20];
        aula_pkt[0] = 0x13;
        aula_pkt[1] = 0xCA; // 0x4A | 0x80
        aula_pkt[5] = 74;
        aula_pkt[6] = 0x10;
        aula_pkt[19] = byte_sum(&aula_pkt[..19]);
        let ra = parse_vendor_packet(VendorProtocol::Aula, 0xFA09, &aula_pkt).unwrap();
        assert_eq!(ra.percent, Some(74));
        assert!(ra.charging);
        assert_eq!(ra.kind, DeviceKind::Keyboard);

        // Keychron 8K receiver (cmd 0x41)
        let mut kch = vec![0u8; 64];
        kch[0] = 0x41;
        kch[3] = 0x01;
        kch[10] = 1;
        kch[11] = 92;
        let rkc = parse_vendor_packet(VendorProtocol::Keychron { cmd: 0x41 }, 0xD001, &kch).unwrap();
        assert_eq!(rkc.percent, Some(92));
        assert!(rkc.charging);

        // Rongyuan: клавиатура в сети 55%, мышь отключена (offline=1)
        let rong = [0x00, 0x01, 55, 0, 0, 1, 0];
        let rr = parse_rongyuan_slots(0x3151, 0x402D, "2.4G Wireless Receiver", &rong);
        assert_eq!(rr.len(), 1);
        assert_eq!(rr[0].kind, DeviceKind::Keyboard);
        assert_eq!(rr[0].percent, Some(55));

        // Sony INZONE H9 II
        let mut inz = vec![0u8; 64];
        inz[0] = 0x02;
        inz[1] = 14;
        inz[2] = 0x04;
        inz[3] = 0xFF;
        inz[6] = 0x96;
        inz[7] = 0xC3;
        inz[8] = 0x14;
        inz[9] = 0x04;
        inz[10] = 0x10;
        inz[11] = 0x02;
        inz[12] = 0x00; // tid = 2
        inz[13] = 1;    // charging
        inz[14] = 81;   // percent
        inz[15] = byte_sum(&inz[5..=14]);
        let ri = parse_vendor_packet(VendorProtocol::SonyInzone { expected_tid: 2 }, 0x0FA8, &inz).unwrap();
        assert_eq!(ri.name, "Sony INZONE H9 II");
        assert_eq!(ri.percent, Some(81));
        assert!(ri.charging);
    }
}
