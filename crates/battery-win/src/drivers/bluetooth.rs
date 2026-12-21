//! Опрос стандартных Bluetooth (HFP / GATT Battery) устройств через Windows PnP свойства (`DEVPKEY_Bluetooth_Battery`).

use crate::hid::{container_id, DevInfoSet};
use battery_core::airpods::PairedAirPods;
use battery_core::model::{
    guess_kind_from_name, BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use windows::core::{w, GUID, HSTRING};
use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationUpdate, DeviceWatcher, DeviceWatcherStatus,
};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Devices::Bluetooth::{
    BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice,
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, HBLUETOOTH_DEVICE_FIND,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, CM_DEVNODE_STATUS_FLAGS, CM_PROB,
    CR_SUCCESS, DIGCF_ALLCLASSES, DIGCF_PRESENT, DN_HAS_PROBLEM, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName, DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN,
    DEVPROP_TYPE_BYTE, DEVPROP_TYPE_UINT16, DEVPROP_TYPE_UINT32,
};
use windows::Win32::Foundation::DEVPROPKEY;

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
    pid: 4,
};

const K_BT_PID: DEVPROPKEY = DEVPROPKEY {
    fmtid: K_CLASS_OF_DEVICE.fmtid,
    pid: 8,
};

#[derive(Default)]
struct Container {
    name: String,
    classic: Option<u64>,
    le: Option<u64>,
    connected: bool,
    battery: Option<u8>,
    model: Option<u16>,
    cod: u32,
    aap: bool,
}

#[derive(Default)]
pub struct BluetoothInventory {
    pub paired: Vec<PairedAirPods>,
    pub others: Vec<DeviceSnapshot>,
    pub le_keys: BTreeMap<u64, String>,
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

fn read_property<const N: usize>(
    di: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dd: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
    expected: DEVPROPTYPE,
) -> Option<[u8; N]> {
    let mut value = [0; N];
    let mut kind = DEVPROPTYPE(0);
    unsafe { SetupDiGetDevicePropertyW(di, dd, key, &mut kind, Some(&mut value), None, 0) }.ok()?;
    (kind == expected).then_some(value)
}

pub fn bluetooth_inventory() -> BluetoothInventory {
    let mut nodes = BTreeMap::<String, Container>::new();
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
            let inst_len = inst_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(inst_buf.len());
            let inst = String::from_utf16_lossy(&inst_buf[..inst_len]);
            if !(inst.starts_with("BTHENUM\\")
                || inst.starts_with("BTHLE\\")
                || inst.starts_with("BTHLEDEVICE\\"))
            {
                continue;
            }

            let cid = container_id(di, &dd).unwrap_or_else(|| inst.clone());
            let node = nodes.entry(cid).or_default();
            node.aap |= inst.starts_with(r"BTHENUM\{74EC2172-0BAD-4D01-8F77-997B2BE0722A}");
            let connected = read_property::<1>(di, &dd, &K_IS_CONNECTED, DEVPROP_TYPE_BOOLEAN)
                .map(|v| v[0] != 0);
            if let Some(id) = inst
                .strip_prefix(r"BTHENUM\DEV_")
                .or_else(|| inst.strip_prefix(r"BTHLE\DEV_"))
            {
                let address = id.get(..12).and_then(|s| u64::from_str_radix(s, 16).ok());
                if inst.starts_with("BTHENUM") {
                    node.classic = address;
                } else {
                    node.le = address;
                }
                node.connected |= connected == Some(true);
                if node.name.is_empty() {
                    node.name = str_prop(di, &dd, &DEVPKEY_Device_FriendlyName);
                    if node.name.is_empty() {
                        node.name = str_prop(di, &dd, &DEVPKEY_Device_DeviceDesc);
                    }
                }
                if let Some(cod) = read_property(di, &dd, &K_CLASS_OF_DEVICE, DEVPROP_TYPE_UINT32) {
                    node.cod = u32::from_le_bytes(cod);
                }
                if let Some(pid) = read_property(di, &dd, &K_BT_PID, DEVPROP_TYPE_UINT16) {
                    node.model = Some(u16::from_le_bytes(pid));
                }
            }
            // Отключённая служба HFP может хранить старый процент даже при активном A2DP.
            if connected == Some(false) {
                continue;
            }
            let Some([pct]) = read_property(di, &dd, &K_BT_BATTERY, DEVPROP_TYPE_BYTE) else {
                continue;
            };
            let mut st = CM_DEVNODE_STATUS_FLAGS(0);
            let mut prob = CM_PROB(0);
            if pct <= 100
                && (unsafe { CM_Get_DevNode_Status(&mut st, &mut prob, dd.DevInst, 0) }
                    != CR_SUCCESS
                    || st.0 & DN_HAS_PROBLEM.0 == 0)
            {
                node.battery = Some(pct);
            }
        }
    }
    merge_classic(&mut nodes);
    resolve(nodes)
}

struct BtFindGuard(HBLUETOOTH_DEVICE_FIND);

impl Drop for BtFindGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = BluetoothFindDeviceClose(self.0);
        }
    }
}

fn merge_classic(nodes: &mut BTreeMap<String, Container>) {
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        fReturnConnected: true.into(),
        fReturnUnknown: false.into(),
        fIssueInquiry: false.into(),
        cTimeoutMultiplier: 0,
        ..Default::default()
    };

    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };

    let Ok(find_handle) = (unsafe { BluetoothFindFirstDevice(&params, &mut info) }) else {
        return;
    };
    let _find_guard = BtFindGuard(find_handle);

    loop {
        let addr = unsafe { info.Address.Anonymous.ullLong };
        let name_end = info
            .szName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szName.len());
        let name = String::from_utf16_lossy(&info.szName[..name_end])
            .trim()
            .to_string();

        if let Some(node) = nodes.values_mut().find(|n| n.classic == Some(addr)) {
            node.connected |= info.fConnected.as_bool();
            if node.name.is_empty() {
                node.name = name;
            }
        } else if info.fConnected.as_bool() || info.fAuthenticated.as_bool() {
            nodes.insert(
                format!("{addr:012X}"),
                Container {
                    name,
                    classic: Some(addr),
                    connected: info.fConnected.as_bool(),
                    ..Default::default()
                },
            );
        }
        if unsafe { BluetoothFindNextDevice(find_handle, &mut info) }.is_err() {
            break;
        }
    }
}

fn resolve(nodes: BTreeMap<String, Container>) -> BluetoothInventory {
    let mut inventory = BluetoothInventory::default();
    for (cid, node) in nodes {
        let Some(address) = node.classic.or(node.le) else {
            continue;
        };
        let lower = node.name.to_lowercase();
        if node.aap || lower.contains("airpods") || lower.contains("beats") {
            inventory.paired.push(PairedAirPods {
                key_id: format!("{address:012X}"),
                display_name: if node.name.is_empty() {
                    "AirPods".into()
                } else {
                    node.name
                },
                address,
                model_id: node.model,
                connected: node.connected,
                hfp_percent: node.battery,
            });
            continue;
        }
        let key = format!("bt:{cid}");
        if let Some(le) = node.le {
            inventory.le_keys.insert(le, key.clone());
        }
        if !node.connected {
            continue;
        }
        let mut kind = kind_from_cod(node.cod);
        if kind == DeviceKind::Other {
            kind = guess_kind_from_name(&node.name);
        }
        inventory.others.push(DeviceSnapshot {
            key,
            name: if node.name.is_empty() {
                "Bluetooth-устройство".into()
            } else {
                node.name
            },
            kind,
            connection: if node.classic.is_some() {
                ConnectionKind::Bluetooth
            } else {
                ConnectionKind::BluetoothLe
            },
            percent: node.battery,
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
    inventory
}

/// Изменение подключения к уже сопряжённой гарнитуре не всегда создаёт новый узел PnP.
/// Слушаем только изменения выборки Connected, без поиска и подключения устройств.
pub(crate) struct ConnectionWatch(DeviceWatcher);

impl ConnectionWatch {
    pub fn start(notify: Arc<dyn Fn() + Send + Sync>) -> Vec<Self> {
        let connected = BluetoothConnectionStatus::Connected;
        [
            BluetoothDevice::GetDeviceSelectorFromConnectionStatus(connected),
            BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(connected),
        ]
        .into_iter()
        .filter_map(|selector| {
            selector
                .and_then(|s| Self::listen(&s, notify.clone()))
                .map_err(|err| {
                    crate::logging::log_line(&format!(
                        "Bluetooth: недоступны события подключения ({err})"
                    ));
                })
                .ok()
        })
        .collect()
    }

    fn listen(
        selector: &HSTRING,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> windows::core::Result<Self> {
        let watcher = DeviceInformation::CreateWatcherAqsFilter(selector)?;
        let complete = notify.clone();
        watcher.EnumerationCompleted(&TypedEventHandler::<
            DeviceWatcher,
            windows::core::IInspectable,
        >::new(move |_, _| {
            complete();
            Ok(())
        }))?;
        let added = notify.clone();
        watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
            move |sender, _| {
                if sender.as_ref().and_then(|w| w.Status().ok())
                    == Some(DeviceWatcherStatus::EnumerationCompleted)
                {
                    added();
                }
                Ok(())
            },
        ))?;
        watcher.Removed(
            &TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, _| {
                notify();
                Ok(())
            }),
        )?;
        watcher.Start()?;
        Ok(Self(watcher))
    }
}

impl Drop for ConnectionWatch {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pnp_without_classic_or_percent_is_visible_but_disconnected_cache_is_not() {
        let node = |addr, name: &str| Container {
            classic: Some(addr),
            name: name.into(),
            connected: true,
            ..Default::default()
        };
        let inv = resolve(BTreeMap::from([
            (
                "a".into(),
                Container {
                    aap: true,
                    model: Some(0x2027),
                    ..node(1, "Мои уши")
                },
            ),
            ("b".into(), node(2, "Станция")),
            (
                "c".into(),
                Container {
                    battery: Some(0),
                    ..node(3, "Станция")
                },
            ),
            (
                "d".into(),
                Container {
                    connected: false,
                    battery: Some(90),
                    ..node(4, "HONOR")
                },
            ),
        ]));
        assert_eq!(inv.paired.len(), 1);
        assert_eq!(inv.paired[0].model_id, Some(0x2027));
        assert_eq!(inv.others.len(), 2);
        assert_ne!(inv.others[0].key, inv.others[1].key);
        assert_eq!(inv.others[0].percent, None);
        assert_eq!(inv.others[1].percent, Some(0));
    }
}
