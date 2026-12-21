//! Драйвер геймпадов Xbox и гарнитур Xbox Wireless (`Windows.Gaming.Input` + fallback на `XInput`).

use crate::hid::PollContext;
use battery_core::model::{BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};
use std::collections::{BTreeMap, BTreeSet};
use windows::core::Interface;
use windows::Gaming::Input::{IGameControllerBatteryInfo, RawGameController};
use windows::System::Power::BatteryStatus;
use windows::Win32::UI::Input::XboxController::{
    XInputGetBatteryInformation, XInputGetState, BATTERY_DEVTYPE, BATTERY_DEVTYPE_GAMEPAD,
    BATTERY_DEVTYPE_HEADSET, BATTERY_LEVEL_EMPTY, BATTERY_LEVEL_LOW, BATTERY_LEVEL_MEDIUM,
    BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_UNKNOWN, BATTERY_TYPE_WIRED,
    XINPUT_BATTERY_INFORMATION, XINPUT_STATE,
};

const MICROSOFT_VID: u16 = 0x045E;

fn bluetooth_pad<'a>(
    ctx: &PollContext,
    pid: Option<u16>,
    bluetooth: &'a [DeviceSnapshot],
) -> Option<&'a DeviceSnapshot> {
    let cid = ctx.gamepad_container(MICROSOFT_VID, pid)?;
    bluetooth
        .iter()
        .find(|d| d.key.strip_prefix("bt:") == Some(cid))
}

// Если все одинаковые контроллеры одной модели видны через оба API, оставляем один
// полный набор. Проценты разных контроллеров не сопоставляем по порядку перечисления.
fn select_group(
    containers: &BTreeSet<String>,
    readings: &mut Vec<DeviceSnapshot>,
    bluetooth: &mut Vec<DeviceSnapshot>,
) {
    if readings.len() < 2 || containers.len() != readings.len() {
        return;
    }
    let matching: Vec<_> = bluetooth
        .iter()
        .filter(|d| containers.contains(&d.key))
        .collect();
    if matching.len() != readings.len() {
        return;
    }
    if matching.iter().all(|d| d.percent.is_some()) {
        readings.clear();
    } else {
        bluetooth.retain(|d| !containers.contains(&d.key));
    }
}

fn poll_wgi(ctx: &mut PollContext, bluetooth: &mut Vec<DeviceSnapshot>) -> usize {
    let Ok(list) = RawGameController::RawGameControllers() else {
        return 0;
    };
    let count = list.Size().unwrap_or(0);
    let mut groups: BTreeMap<u16, Vec<DeviceSnapshot>> = BTreeMap::new();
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
        let Some(rem) = report
            .RemainingCapacityInMilliwattHours()
            .ok()
            .and_then(|r| r.Value().ok())
        else {
            continue;
        };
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

        let unique_model = (0..count)
            .filter_map(|j| list.GetAt(j).ok())
            .filter(|c| {
                c.HardwareVendorId().ok() == Some(vid) && c.HardwareProductId().ok() == Some(pid)
            })
            .count()
            == 1;
        let linked = if unique_model {
            bluetooth_pad(ctx, Some(pid), bluetooth)
        } else {
            None
        };
        groups.entry(pid).or_default().push(DeviceSnapshot {
            key: linked
                .map(|d| d.key.clone())
                .unwrap_or_else(|| format!("xbox:{pid:04X}:{i}")),
            name,
            kind: DeviceKind::Gamepad,
            connection: linked.map_or(ConnectionKind::XboxWireless, |d| d.connection),
            percent: Some((i64::from(rem) * 100 / i64::from(full)).clamp(0, 100) as u8),
            level_text: None,
            accuracy: BatteryAccuracy::Exact,
            charging: status == BatteryStatus::Charging,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs: 0,
            airpods: None,
            hidden: false,
        });
        added += 1;
    }

    for (pid, mut readings) in groups {
        if readings.len() > 1 {
            let pads = ctx.find(MICROSOFT_VID, pid, |c| c.page() == 1 && c.usage() == 5);
            if let Some(containers) = pads
                .into_iter()
                .map(|c| c.container.as_ref().map(|id| format!("bt:{id}")))
                .collect::<Option<BTreeSet<_>>>()
            {
                select_group(&containers, &mut readings, bluetooth);
            }
        }
        for reading in readings {
            ctx.add(reading, MICROSOFT_VID, pid);
        }
    }
    added
}

pub fn poll_xbox(ctx: &mut PollContext, bluetooth: &mut Vec<DeviceSnapshot>) {
    let mut xinput_active = [false; 4];
    let mut any_xinput = false;
    for (user, slot) in xinput_active.iter_mut().enumerate() {
        let mut st = XINPUT_STATE::default();
        if unsafe { XInputGetState(user as u32, &mut st) } == 0 {
            *slot = true;
            any_xinput = true;
        }
    }

    let single = xinput_active.iter().filter(|s| **s).count() == 1;
    // Не загружаем WinRT Gaming.Input, если в системе нет ни контроллера Microsoft (VID 045E), ни XInput.
    let precise = if any_xinput || ctx.has_vendor(MICROSOFT_VID) {
        poll_wgi(ctx, bluetooth)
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
            if dev_type == BATTERY_DEVTYPE_GAMEPAD && precise > 0 {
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

            let linked = if single && kind == DeviceKind::Gamepad {
                bluetooth_pad(ctx, None, bluetooth)
            } else {
                None
            };
            if linked.is_some_and(|d| d.percent.is_some()) {
                continue;
            }
            ctx.push_unclaimed(DeviceSnapshot {
                key: linked
                    .map(|d| d.key.clone())
                    .unwrap_or_else(|| format!("xinput:{user}:{}", dev_type.0)),
                name,
                kind,
                connection: linked.map_or(ConnectionKind::XboxWireless, |d| d.connection),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_same_model_group_uses_only_one_source_and_preserves_unrelated_devices() {
        let pad = |key: &str, percent| DeviceSnapshot {
            key: key.into(),
            name: "Xbox".into(),
            kind: DeviceKind::Gamepad,
            connection: ConnectionKind::Bluetooth,
            percent,
            level_text: None,
            accuracy: Default::default(),
            charging: false,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs: 0,
            airpods: None,
            hidden: false,
        };
        let ids = BTreeSet::from(["bt:A".into(), "bt:B".into()]);
        for pct in [None, Some(70)] {
            let mut bt = vec![pad("bt:A", Some(40)), pad("bt:B", pct), pad("bt:C", None)];
            let mut wgi = vec![pad("xbox:0", Some(70)), pad("xbox:1", Some(40))];
            select_group(&ids, &mut wgi, &mut bt);
            assert_eq!(bt.len() + wgi.len(), 3);
            assert_eq!(wgi.is_empty(), pct.is_some());
            assert!(bt.iter().any(|d| d.key == "bt:C"));
        }
    }
}
