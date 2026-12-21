//! Драйвер контроллеров Sony DualShock 4 / DualSense / DualSense Edge (USB и Bluetooth).

use crate::hid::{HidDevice, PollContext};
use battery_core::model::{ConnectionKind, DeviceKind, DeviceSnapshot};
use battery_core::playstation::{is_supported_pid, parse_playstation_report, SONY_VID};
use std::time::Instant;

fn fnv1a_32(text: &str) -> u32 {
    let mut hash = 2_166_136_261u32;
    for b in text.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

pub fn poll_playstation(ctx: &mut PollContext) {
    let gamepad_colls = ctx.filter_collections(|c| {
        c.vid == SONY_VID && is_supported_pid(c.pid) && c.page() == 0x01 && c.usage() == 0x05
    });

    for c in gamepad_colls {
        let Some(dev) = HidDevice::open_rw(&c) else {
            continue;
        };
        let bt = c.in_len() > 64;

        let mut parsed = None;
        let mut requested_calibration = false;
        let deadline = Instant::now();

        while parsed.is_none() && deadline.elapsed().as_millis() < 450 {
            if let Some(report) = dev.read(90) {
                // По Bluetooth DualSense/DS4 иногда сначала шлют урезанный отчёт 0x01;
                // тогда запрашиваем calibration report 0x05 один раз.
                if bt && report.first() == Some(&0x01) && !requested_calibration {
                    requested_calibration = true;
                    let _ = dev.get_feature(0x05);
                    continue;
                }
                parsed = parse_playstation_report(c.pid, bt, &report);
            }
        }

        let Some(bat) = parsed else {
            continue;
        };

        let connection = if bt {
            ConnectionKind::Bluetooth
        } else if c.pid == 0x0BA0 {
            ConnectionKind::Wireless24Ghz
        } else {
            ConnectionKind::Usb
        };

        ctx.add(
            DeviceSnapshot {
                key: c.container.as_ref().map(|id| format!("bt:{id}"))
                    .unwrap_or_else(|| format!("ps:{:04X}:{}", c.pid, fnv1a_32(&c.path))),
                name: bat.model_name.to_string(),
                kind: DeviceKind::Gamepad,
                connection,
                percent: Some(bat.percent),
                level_text: None,
                accuracy: bat.accuracy,
                charging: bat.charging,
                asleep: false,
                connected: true,
                millivolts: None,
                updated_age_secs: 0,
                airpods: None,
                hidden: false,
            },
            c.vid,
            c.pid,
        );
    }
}
