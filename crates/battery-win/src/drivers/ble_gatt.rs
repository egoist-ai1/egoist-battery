//! Прямое чтение BLE GATT Battery Service (`0x180F` / `0x2A19`) с точностью до 1%.
//!
//! Опрашивает ТОЛЬКО уже подключённые к Windows устройства Bluetooth LE (не сканирует и не
//! инициирует подключение). Проверяет присутствие через узкий интерфейс BLE, троттлит `Uncached`
//! запросы до 60 с (или по `force_rescan`) и явно закрывает WinRT-сессии (`Close()`).

use crate::hid::{DevInfoSet, PollContext};
use battery_core::model::{guess_kind_from_name, BatteryAccuracy, ConnectionKind, DeviceSnapshot};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::GUID;
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicUuids, GattCommunicationStatus, GattDeviceService, GattServiceUuids,
};
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Storage::Streams::DataReader;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA,
};

const GUID_BLUETOOTHLE_DEVICE_INTERFACE: GUID =
    GUID::from_u128(0x781AEE18_7733_4CE4_ADD0_91F41C67B592);
const UNCACHED_INTERVAL: Duration = Duration::from_secs(60);

/// Кэш интервалов `Uncached`-чтения BLE GATT, чтобы не будить BLE-периферию каждые 15 секунд.
#[derive(Debug, Default)]
pub struct BleGattCache {
    entries: HashMap<String, (u8, Instant)>,
}

impl BleGattCache {
    pub fn invalidate(&mut self) {
        self.entries.clear();
    }
}

fn has_present_bthle_node() -> bool {
    let Ok(di) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_BLUETOOTHLE_DEVICE_INTERFACE),
            None,
            None,
            DIGCF_DEVICEINTERFACE | DIGCF_PRESENT,
        )
    }) else {
        return false;
    };
    let _guard = DevInfoSet(di);
    let mut ifd = SP_DEVICE_INTERFACE_DATA {
        cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
        ..Default::default()
    };
    unsafe { SetupDiEnumDeviceInterfaces(di, None, &GUID_BLUETOOTHLE_DEVICE_INTERFACE, 0, &mut ifd) }
        .is_ok()
}

/// Читает точный 1%-уровень заряда через GATT Battery Service (`0x180F` -> `0x2A19`) у подключённых BLE-устройств.
pub fn poll_ble_gatt(
    ctx: &mut PollContext,
    exclude_names: &[String],
    exclude_macs: &[u64],
    cache: &mut BleGattCache,
    force_rescan: bool,
) {
    if !has_present_bthle_node() {
        return;
    }

    let Ok(selector) =
        BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)
    else {
        return;
    };
    let Ok(find_op) = DeviceInformation::FindAllAsyncAqsFilter(&selector) else {
        return;
    };
    let Ok(infos) = find_op.join() else {
        return;
    };

    let Ok(svc_uuid) = GattServiceUuids::Battery() else {
        return;
    };
    let Ok(chr_uuid) = GattCharacteristicUuids::BatteryLevel() else {
        return;
    };

    let now = Instant::now();
    let count = infos.Size().unwrap_or(0);
    for i in 0..count {
        let Ok(info) = infos.GetAt(i) else { continue };
        let Ok(id) = info.Id() else { continue };
        let name = info
            .Name()
            .map(|n| n.to_string_lossy().trim().to_string())
            .unwrap_or_else(|_| "Bluetooth LE".to_string());

        if exclude_names.iter().any(|ex| ex.eq_ignore_ascii_case(&name))
            || ctx.contains_name(&name)
        {
            continue;
        }

        let Ok(dev_op) = BluetoothLEDevice::FromIdAsync(&id) else {
            continue;
        };
        let Ok(dev) = dev_op.join() else {
            continue;
        };

        let addr = dev.BluetoothAddress().unwrap_or(0);
        if addr != 0 && exclude_macs.contains(&addr) {
            let _ = dev.Close();
            continue;
        }

        let key = format!("ble:{addr:012X}");
        let due_uncached = force_rescan
            || cache
                .entries
                .get(&key)
                .is_none_or(|(_, at)| now.saturating_duration_since(*at) >= UNCACHED_INTERVAL);

        let pct = if due_uncached {
            let res = read_battery_level(&dev, svc_uuid, chr_uuid, BluetoothCacheMode::Uncached);
            if let Some(p) = res {
                cache.entries.insert(key.clone(), (p, now));
            }
            res
        } else {
            read_battery_level(&dev, svc_uuid, chr_uuid, BluetoothCacheMode::Cached)
                .or_else(|| cache.entries.get(&key).map(|(p, _)| *p))
        };

        let _ = dev.Close();

        if let Some(pct) = pct {
            let kind = guess_kind_from_name(&name);
            ctx.push_unclaimed(DeviceSnapshot {
                key,
                name,
                kind,
                connection: ConnectionKind::BluetoothLe,
                percent: Some(pct),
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
    }
}

fn read_battery_level(
    dev: &BluetoothLEDevice,
    svc_uuid: windows::core::GUID,
    chr_uuid: windows::core::GUID,
    mode: BluetoothCacheMode,
) -> Option<u8> {
    let svc_res = dev
        .GetGattServicesForUuidWithCacheModeAsync(svc_uuid, mode)
        .ok()?
        .join()
        .ok()?;
    if svc_res.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let services = svc_res.Services().ok()?;
    if services.Size().ok()? == 0 {
        return None;
    }
    let svc: GattDeviceService = services.GetAt(0).ok()?;

    let val = read_characteristic_byte(&svc, chr_uuid, mode);
    let _ = svc.Close();
    val
}

fn read_characteristic_byte(
    svc: &GattDeviceService,
    chr_uuid: windows::core::GUID,
    mode: BluetoothCacheMode,
) -> Option<u8> {
    let chr_res = svc
        .GetCharacteristicsForUuidWithCacheModeAsync(chr_uuid, mode)
        .ok()?
        .join()
        .ok()?;
    if chr_res.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let chars = chr_res.Characteristics().ok()?;
    if chars.Size().ok()? == 0 {
        return None;
    }
    let ch = chars.GetAt(0).ok()?;

    let val_res = ch
        .ReadValueWithCacheModeAsync(mode)
        .ok()?
        .join()
        .ok()?;
    if val_res.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let buf = val_res.Value().ok()?;
    if buf.Length().ok()? < 1 {
        return None;
    }
    let reader = DataReader::FromBuffer(&buf).ok()?;
    let pct = reader.ReadByte().ok()?;
    (pct <= 100).then_some(pct)
}
