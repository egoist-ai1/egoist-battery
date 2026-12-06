//! Прямое чтение BLE GATT Battery Service (`0x180F` / `0x2A19`) с точностью до 1%.
//!
//! Опрашивает ТОЛЬКО уже подключённые к Windows устройства Bluetooth LE (не сканирует и не
//! инициирует подключение). Если в системе нет подключённых BTHLE-устройств, WinRT не вызывается.

use crate::hid::{DevInfoSet, PollContext};
use battery_core::model::{guess_kind_from_name, BatteryAccuracy, ConnectionKind, DeviceSnapshot};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicUuids, GattCommunicationStatus, GattDeviceService, GattServiceUuids,
};
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Storage::Streams::DataReader;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, DIGCF_ALLCLASSES,
    DIGCF_PRESENT, SP_DEVINFO_DATA,
};

fn has_present_bthle_node() -> bool {
    let Ok(di) = (unsafe { SetupDiGetClassDevsW(None, None, None, DIGCF_ALLCLASSES | DIGCF_PRESENT) })
    else {
        return false;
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
        let mut inst_buf = [0u16; 128];
        if unsafe { SetupDiGetDeviceInstanceIdW(di, &dd, Some(&mut inst_buf), None) }.is_err() {
            continue;
        }
        let len = inst_buf.iter().position(|&c| c == 0).unwrap_or(inst_buf.len());
        let inst = String::from_utf16_lossy(&inst_buf[..len]);
        if inst.starts_with("BTHLE\\") || inst.starts_with("BTHLEDEVICE\\") {
            return true;
        }
    }
    false
}

/// Читает точный 1%-уровень заряда через GATT Battery Service (`0x180F` -> `0x2A19`) у подключённых BLE-устройств.
pub fn poll_ble_gatt(ctx: &mut PollContext, exclude_names: &[String]) {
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

        if let Some(pct) = read_battery_level(&dev, svc_uuid, chr_uuid) {
            let addr = dev.BluetoothAddress().unwrap_or(0);
            let kind = guess_kind_from_name(&name);
            ctx.push_unclaimed(DeviceSnapshot {
                key: format!("ble:{addr:012X}"),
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
) -> Option<u8> {
    let svc_res = dev
        .GetGattServicesForUuidWithCacheModeAsync(svc_uuid, BluetoothCacheMode::Uncached)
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

    let chr_res = svc
        .GetCharacteristicsForUuidWithCacheModeAsync(chr_uuid, BluetoothCacheMode::Uncached)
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
        .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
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
