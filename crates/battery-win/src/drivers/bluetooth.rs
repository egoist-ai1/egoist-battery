//! Опрос стандартных Bluetooth (HFP / GATT Battery) устройств через Windows PnP свойства (`DEVPKEY_Bluetooth_Battery`).

use crate::hid::{DevInfoSet, PollContext};
use battery_core::model::{guess_kind_from_name, BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};
use battery_core::vendors::strip_bt_service_suffix;
use std::collections::BTreeMap;
use windows::core::{w, GUID};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, CM_DEVNODE_STATUS_FLAGS, CM_PROB,
    CR_SUCCESS, DIGCF_ALLCLASSES, DIGCF_PRESENT, DN_HAS_PROBLEM, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName,
    DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_BYTE, DEVPROP_TYPE_UINT32,
};
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::System::Com::StringFromGUID2;

const DEVPROP_TYPE_STRING: DEVPROPTYPE = DEVPROPTYPE(18);

const K_BT_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};
const K_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
    pid: 15,
};
const K_CLASS_OF_DEVICE: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x2BD67D8B_8BEB_48D5_87E0_6CDA3428040A),
    pid: 10,
};

#[derive(Debug, Clone)]
struct FoundBattery {
    pct: u8,
    name: String,
    connected: bool,
}

fn kind_from_cod(cod: u32) -> DeviceKind {
    let major = (cod >> 8) & 0x1F;
    let minor = (cod >> 2) & 0x3F;
    if major == 0x04 {
        return DeviceKind::Headset;
    }
    if major == 0x05 {
        if (minor & 0x0F) == 0x01 || (minor & 0x0F) == 0x02 {
            return DeviceKind::Gamepad;
        }
        if (minor >> 4) == 1 {
            return DeviceKind::Keyboard;
        }
        if (minor >> 4) == 2 {
            return DeviceKind::Mouse;
        }
    }
    DeviceKind::Other
}

fn str_prop(
    di: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dd: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
) -> String {
    let mut prop_type = DEVPROPTYPE(0);
    let mut buf = [0u16; 256];
    let ok = unsafe {
        SetupDiGetDevicePropertyW(
            di,
            dd,
            key,
            &mut prop_type,
            Some(slice_as_mut_bytes(&mut buf)),
            None,
            0,
        )
    };
    if ok.is_ok() && prop_type == DEVPROP_TYPE_STRING {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    } else {
        String::new()
    }
}

fn slice_as_mut_bytes<T>(s: &mut [T]) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(s.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
}

/// Читает карту `{имя_устройства -> процент}` для подключённых Bluetooth-устройств Windows (HFP/GATT).
/// Также добавляет в `PollContext` все Bluetooth-устройства, не покрытые специализированными драйверами.
pub fn poll_bluetooth(ctx: &mut PollContext, exclude_names: &[String]) {
    let mut container_name: BTreeMap<String, String> = BTreeMap::new();
    let mut container_cod: BTreeMap<String, u32> = BTreeMap::new();
    let mut container_conn: BTreeMap<String, bool> = BTreeMap::new();
    let mut battery: BTreeMap<String, FoundBattery> = BTreeMap::new();

    // Фильтруем на уровне PnP-энумератора ядра вместо перебора всех ~600 устройств системы.
    for enumerator in [w!("BTHENUM"), w!("BTHLE"), w!("BTHLEDEVICE")] {
        let Ok(di) = (unsafe {
            SetupDiGetClassDevsW(None, enumerator, None, DIGCF_ALLCLASSES | DIGCF_PRESENT)
        }) else {
            continue;
        };
        let _guard = DevInfoSet(di);

        let mut idx = 0u32;
        loop {
            let mut dd = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInfo(di, idx, &mut dd) }.is_err() {
                break;
            }
            idx += 1;

            let mut inst_buf = [0u16; 512];
            if unsafe { SetupDiGetDeviceInstanceIdW(di, &dd, Some(&mut inst_buf), None) }.is_err() {
                continue;
            }
            let inst_len = inst_buf.iter().position(|&c| c == 0).unwrap_or(inst_buf.len());
            let inst = String::from_utf16_lossy(&inst_buf[..inst_len]);
            if !(inst.starts_with("BTHENUM\\")
                || inst.starts_with("BTHLE\\")
                || inst.starts_with("BTHLEDEVICE\\"))
            {
                continue;
            }

            let mut container_guid = GUID::zeroed();
            let mut t = DEVPROPTYPE(0);
            let mut cid = inst.clone();
            let guid_bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    (&mut container_guid as *mut GUID).cast::<u8>(),
                    std::mem::size_of::<GUID>(),
                )
            };
            if unsafe {
                SetupDiGetDevicePropertyW(
                    di,
                    &dd,
                    &DEVPKEY_Device_ContainerId,
                    &mut t,
                    Some(guid_bytes),
                    None,
                    0,
                )
            }
            .is_ok()
            {
                let mut gbuf = [0u16; 64];
                let n = unsafe { StringFromGUID2(&container_guid, &mut gbuf) };
                if n > 1 {
                    cid = String::from_utf16_lossy(&gbuf[..(n as usize - 1)]);
                }
            }

            let mut name = str_prop(di, &dd, &DEVPKEY_Device_FriendlyName);
            if name.is_empty() {
                name = str_prop(di, &dd, &DEVPKEY_Device_DeviceDesc);
            }

            if inst.starts_with("BTHENUM\\DEV_") || inst.starts_with("BTHLE\\DEV_") {
                if !name.is_empty() {
                    // BTHENUM идёт первым — не даём последующему BTHLE\DEV_ перезаписать Classic-имя у dual-mode устройств.
                    container_name.entry(cid.clone()).or_insert_with(|| name.clone());
                }
                let mut cod = 0u32;
                let cod_bytes = unsafe {
                    std::slice::from_raw_parts_mut((&mut cod as *mut u32).cast::<u8>(), 4)
                };
                if unsafe {
                    SetupDiGetDevicePropertyW(
                        di,
                        &dd,
                        &K_CLASS_OF_DEVICE,
                        &mut t,
                        Some(cod_bytes),
                        None,
                        0,
                    )
                }
                .is_ok()
                    && t == DEVPROP_TYPE_UINT32
                {
                    container_cod.entry(cid.clone()).or_insert(cod);
                }

                let mut conn_val = 0u8;
                if unsafe {
                    SetupDiGetDevicePropertyW(
                        di,
                        &dd,
                        &K_IS_CONNECTED,
                        &mut t,
                        Some(std::slice::from_mut(&mut conn_val)),
                        None,
                        0,
                    )
                }
                .is_ok()
                    && t == DEVPROP_TYPE_BOOLEAN
                {
                    // У dual-mode (Classic + BLE) устройств один ContainerId: не затираем true значением false.
                    *container_conn.entry(cid.clone()).or_insert(false) |= conn_val != 0;
                }
            }

            let mut pct = 0u8;
            if unsafe {
                SetupDiGetDevicePropertyW(
                    di,
                    &dd,
                    &K_BT_BATTERY,
                    &mut t,
                    Some(std::slice::from_mut(&mut pct)),
                    None,
                    0,
                )
            }
            .is_err()
                || t != DEVPROP_TYPE_BYTE
                || pct > 100
            {
                continue;
            }

            let mut svc_conn = 1u8;
            if unsafe {
                SetupDiGetDevicePropertyW(
                    di,
                    &dd,
                    &K_IS_CONNECTED,
                    &mut t,
                    Some(std::slice::from_mut(&mut svc_conn)),
                    None,
                    0,
                )
            }
            .is_err()
                || t != DEVPROP_TYPE_BOOLEAN
            {
                svc_conn = 1;
            }

            let mut st = CM_DEVNODE_STATUS_FLAGS(0);
            let mut prob = CM_PROB(0);
            if unsafe { CM_Get_DevNode_Status(&mut st, &mut prob, dd.DevInst, 0) } == CR_SUCCESS
                && (st.0 & DN_HAS_PROBLEM.0) != 0
            {
                continue;
            }

            let connected = svc_conn != 0;
            if let Some(prev) = battery.get(&cid) {
                if prev.connected && !connected {
                    continue;
                }
            }
            battery.insert(
                cid,
                FoundBattery {
                    pct,
                    name: strip_bt_service_suffix(&name),
                    connected,
                },
            );
        }
    }

    for (cid, found) in battery {
        let is_connected = container_conn
            .get(&cid)
            .copied()
            .unwrap_or(found.connected);
        if !is_connected {
            continue;
        }

        let resolved_name = container_name
            .get(&cid)
            .filter(|n| !n.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                if found.name.is_empty() {
                    "Bluetooth-устройство".to_string()
                } else {
                    found.name.clone()
                }
            });

        if exclude_names
            .iter()
            .any(|ex| ex.eq_ignore_ascii_case(&resolved_name))
            || ctx.contains_name(&resolved_name)
        {
            continue;
        }

        let mut kind = container_cod
            .get(&cid)
            .copied()
            .map(kind_from_cod)
            .unwrap_or(DeviceKind::Other);
        if kind == DeviceKind::Other {
            kind = guess_kind_from_name(&resolved_name);
        }

        ctx.push_unclaimed(DeviceSnapshot {
            key: format!("bt:{cid}"),
            name: resolved_name,
            kind,
            connection: ConnectionKind::Bluetooth,
            percent: Some(found.pct),
            level_text: None,
            accuracy: BatteryAccuracy::CoarseStep10,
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

/// Быстро собирает карту `{имя_устройства -> процент}` по `DEVPKEY_Bluetooth_Battery` (для HFP-резерва AirPods).
pub fn query_bt_battery_by_name() -> BTreeMap<String, u8> {
    let mut ctx = PollContext::new(Vec::new());
    poll_bluetooth(&mut ctx, &[]);
    ctx.into_snapshots()
        .into_iter()
        .filter_map(|d| d.percent.map(|p| (d.name, p)))
        .collect()
}
