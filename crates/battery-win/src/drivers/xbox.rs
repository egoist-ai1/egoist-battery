//! Драйвер геймпадов Xbox и гарнитур Xbox Wireless (`Windows.Gaming.Input` + fallback на `XInput`).

use crate::hid::PollContext;
use battery_core::model::{BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};
use windows::core::Interface;
use windows::Gaming::Input::{IGameControllerBatteryInfo, RawGameController};
use windows::System::Power::BatteryStatus;
use windows::Win32::UI::Input::XboxController::{
    XInputGetBatteryInformation, XInputGetState, BATTERY_DEVTYPE, BATTERY_DEVTYPE_GAMEPAD,
    BATTERY_DEVTYPE_HEADSET, BATTERY_LEVEL_EMPTY, BATTERY_LEVEL_LOW, BATTERY_LEVEL_MEDIUM,
    BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_UNKNOWN, BATTERY_TYPE_WIRED, XINPUT_BATTERY_INFORMATION,
    XINPUT_STATE,
};

const MICROSOFT_VID: u16 = 0x045E;

fn poll_wgi(ctx: &mut PollContext) -> usize {
    let Ok(list) = RawGameController::RawGameControllers() else {
        return 0;
    };
    let count = list.Size().unwrap_or(0);
    let mut added = 0usize;

    for i in 0..count {
        let Ok(raw) = list.GetAt(i) else { continue };
        let vid = raw.HardwareVendorId().unwrap_or(0);
        let pid = raw.HardwareProductId().unwrap_or(0);
        if vid != MICROSOFT_VID {
            continue;
        }
        let Ok(info) = raw.cast::<IGameControllerBatteryInfo>() else {
            continue;
        };
        let Ok(report) = info.TryGetBatteryReport() else {
            continue;
        };
        let status = report.Status().unwrap_or(BatteryStatus::NotPresent);
        if status == BatteryStatus::NotPresent {
            continue;
        }
        let rem = report
            .RemainingCapacityInMilliwattHours()
            .ok()
            .and_then(|r| r.Value().ok())
            .unwrap_or(0);
        let full = report
            .FullChargeCapacityInMilliwattHours()
            .ok()
            .and_then(|f| f.Value().ok())
            .unwrap_or(0);
        if full <= 0 {
            continue;
        }

        let name = raw
            .DisplayName()
            .ok()
            .map(|h| h.to_string_lossy())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Геймпад Xbox".to_string());

        ctx.add(
            DeviceSnapshot {
                key: format!("xbox:{pid:04X}:{i}"),
                name,
                kind: DeviceKind::Gamepad,
                connection: ConnectionKind::XboxWireless,
                percent: Some((rem * 100 / full).clamp(0, 100) as u8),
                level_text: None,
                accuracy: BatteryAccuracy::Exact,
                charging: status == BatteryStatus::Charging,
                asleep: false,
                connected: true,
                millivolts: None,
                updated_age_secs: 0,
                airpods: None,
                hidden: false,
            },
            vid,
            pid,
        );
        added += 1;
    }

    added
}

pub fn poll_xbox(ctx: &mut PollContext) {
    let mut xinput_active = [false; 4];
    let mut any_xinput = false;
    for (user, slot) in xinput_active.iter_mut().enumerate() {
        let mut st = XINPUT_STATE::default();
        if unsafe { XInputGetState(user as u32, &mut st) } == 0 {
            *slot = true;
            any_xinput = true;
        }
    }

    let bt_xbox = ctx.has_bluetooth_device_named("Xbox");
    // Не загружаем WinRT Gaming.Input, если в системе нет ни контроллера Microsoft (VID 045E), ни XInput.
    let precise = if !bt_xbox && (any_xinput || ctx.has_vendor(MICROSOFT_VID)) {
        poll_wgi(ctx)
    } else {
        0
    };

    if !any_xinput {
        return;
    }

    for (user, active) in xinput_active.into_iter().enumerate() {
        if !active {
            continue;
        }
        let user = user as u32;

        for dev_type in [BATTERY_DEVTYPE_GAMEPAD, BATTERY_DEVTYPE_HEADSET] {
            if dev_type == BATTERY_DEVTYPE_GAMEPAD && (bt_xbox || precise > 0) {
                continue;
            }
            let mut bi = XINPUT_BATTERY_INFORMATION::default();
            if unsafe { XInputGetBatteryInformation(user, BATTERY_DEVTYPE(dev_type.0), &mut bi) }
                != 0
            {
                continue;
            }
            if bi.BatteryType == BATTERY_TYPE_DISCONNECTED || bi.BatteryType == BATTERY_TYPE_WIRED {
                continue;
            }
            if dev_type == BATTERY_DEVTYPE_HEADSET && bi.BatteryType == BATTERY_TYPE_UNKNOWN {
                continue;
            }

            let (percent, level_text) = match bi.BatteryLevel {
                BATTERY_LEVEL_EMPTY => (5, "Разряжен"),
                BATTERY_LEVEL_LOW => (25, "Низкий"),
                BATTERY_LEVEL_MEDIUM => (60, "Средний"),
                _ => (100, "Полный"),
            };

            let (name, kind) = if dev_type == BATTERY_DEVTYPE_GAMEPAD {
                (format!("Геймпад Xbox {}", user + 1), DeviceKind::Gamepad)
            } else {
                ("Гарнитура Xbox".to_string(), DeviceKind::Headset)
            };

            ctx.push_unclaimed(DeviceSnapshot {
                key: format!("xinput:{user}:{}", dev_type.0),
                name,
                kind,
                connection: ConnectionKind::XboxWireless,
                percent: Some(percent),
                level_text: Some(level_text.to_string()),
                accuracy: BatteryAccuracy::CoarseText,
                charging: false,
                asleep: false,
                connected: true,
                millivolts: None,
                updated_age_secs: 0,
                airpods: None,
                hidden: false,
            });
        }
    }
}
