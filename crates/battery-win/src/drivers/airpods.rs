//! Обнаружение спаренных Apple AirPods (через AAP GUID + классический Bluetooth) и фоновый BLE-сканер.

use crate::drivers::bluetooth::query_bt_battery_by_name;
use crate::hid::DevInfoSet;
use crate::logging::log_line;
use battery_core::airpods::{
    is_proximity_pairing_packet, AirPodsTracker, PairedAirPods, APPLE_COMPANY_ID, MIN_PACKET_LEN,
    MIN_RSSI_DBM,
};
use battery_core::DeviceSnapshot;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::GUID;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEScanningMode,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;
use windows::Win32::Devices::Bluetooth::{
    BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice,
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, HBLUETOOTH_DEVICE_FIND,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
    SetupDiGetDevicePropertyW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN};
use windows::Win32::Foundation::DEVPROPKEY;

const APPLE_AAP_GUID: GUID = GUID::from_u128(0x74EC2172_0BAD_4D01_8F77_997B2BE0722A);
const K_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83DA6326_97A6_4088_9453_A1923F573B29),
    pid: 15,
};

struct TrackerState {
    started_at: Instant,
    last_conn_probe_ms: u64,
    tracker: AirPodsTracker,
}

impl TrackerState {
    fn now_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }
}

/// Управляет фоновым BLE-наблюдателем WinRT и связывает рекламу с подключёнными AirPods.
pub struct AirPodsService {
    state: Arc<Mutex<TrackerState>>,
    has_connected: Arc<AtomicBool>,
    on_change: Arc<dyn Fn() + Send + Sync>,
    watcher: Mutex<Option<BluetoothLEAdvertisementWatcher>>,
}

impl AirPodsService {
    /// Запускает WinRT `BluetoothLEAdvertisementWatcher` (не требует отдельного фонового опроса).
    pub fn start(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        let state = Arc::new(Mutex::new(TrackerState {
            started_at: Instant::now(),
            last_conn_probe_ms: 0,
            tracker: AirPodsTracker::new(),
        }));
        let has_connected = Arc::new(AtomicBool::new(false));

        let watcher = Self::start_watcher(
            Arc::clone(&state),
            Arc::clone(&has_connected),
            Arc::clone(&on_change),
        );
        Self {
            state,
            has_connected,
            on_change,
            watcher: Mutex::new(watcher),
        }
    }

    /// Перезапускает BLE-сканер (например, после сна Windows или перезапуска Bluetooth-адаптера).
    pub fn restart_watcher(&self) {
        if let Ok(mut guard) = self.watcher.lock() {
            if let Some(old) = guard.take() {
                let _ = old.Stop();
            }
            *guard = Self::start_watcher(
                Arc::clone(&self.state),
                Arc::clone(&self.has_connected),
                Arc::clone(&self.on_change),
            );
        }
    }

    fn start_watcher(
        state: Arc<Mutex<TrackerState>>,
        has_connected: Arc<AtomicBool>,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<BluetoothLEAdvertisementWatcher> {
        let watcher = BluetoothLEAdvertisementWatcher::new().ok()?;
        let _ = watcher.SetScanningMode(BluetoothLEScanningMode::Passive);

        let state_cb = Arc::clone(&state);
        let handler = TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_sender, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let Ok(ble_addr) = args.BluetoothAddress() else {
                return Ok(());
            };
            let rssi = args.RawSignalStrengthInDBm().unwrap_or(-127);
            if rssi < MIN_RSSI_DBM {
                return Ok(());
            }
            let Ok(adv) = args.Advertisement() else {
                return Ok(());
            };
            let Ok(mfg_list) = adv.GetManufacturerDataByCompanyId(APPLE_COMPANY_ID) else {
                return Ok(());
            };
            let count = mfg_list.Size().unwrap_or(0);
            if count == 0 {
                return Ok(());
            }

            let mut changed = false;
            let mut probe_due = false;
            for i in 0..count {
                let Ok(section) = mfg_list.GetAt(i) else { continue };
                let Ok(buf) = section.Data() else { continue };
                let Ok(len) = buf.Length() else { continue };
                if (len as usize) < MIN_PACKET_LEN {
                    continue;
                }
                let Ok(reader) = DataReader::FromBuffer(&buf) else {
                    continue;
                };
                let mut bytes = vec![0u8; len as usize];
                if reader.ReadBytes(&mut bytes).is_err() {
                    continue;
                }
                // Отбрасываем чужие Apple BLE пакеты (iPhone/MacBook/AirTag/FindMy) до захвата мьютекса и PnP-проб.
                if !is_proximity_pairing_packet(&bytes) {
                    continue;
                }
                if let Ok(mut st) = state_cb.lock() {
                    let now_ms = st.now_ms();
                    if st.tracker.ingest_advertisement(ble_addr, rssi, &bytes, now_ms) {
                        changed = true;
                    }
                    if !changed
                        && !has_connected.load(Ordering::Relaxed)
                        && now_ms.saturating_sub(st.last_conn_probe_ms) >= 2500
                    {
                        st.last_conn_probe_ms = now_ms;
                        probe_due = true;
                    }
                }
            }
            if !changed && probe_due && has_connected_paired_airpods() {
                changed = true;
            }
            if changed {
                on_change();
            }
            Ok(())
        });

        if watcher.Received(&handler).is_err() {
            return None;
        }

        if let Err(err) = watcher.Start() {
            log_line(&format!(
                "AirPods BLE Passive scan не запустился ({err}), пробуем Active"
            ));
            let _ = watcher.SetScanningMode(BluetoothLEScanningMode::Active);
            if let Err(err2) = watcher.Start() {
                log_line(&format!("AirPods BLE watcher не удалось запустить: {err2}"));
                return None;
            }
        }
        Some(watcher)
    }

    /// Проверяет, есть ли свежие BLE-данные (<= 5 с) для всех подключённых AirPods (или нет подключённых).
    pub fn has_fresh_for_connected(&self) -> bool {
        let paired = enumerate_paired_airpods_inner(false);
        let Ok(mut st) = self.state.lock() else {
            return true;
        };
        let now_ms = st.now_ms();
        st.tracker.has_fresh_ble_for_all(&paired, now_ms, 5_000)
    }

    /// Возвращает актуальные снимки всех подключённых AirPods (BLE + HFP fallback).
    pub fn snapshot(&self) -> Vec<DeviceSnapshot> {
        let paired = enumerate_paired_airpods();
        if paired.is_empty() {
            self.has_connected.store(false, Ordering::Relaxed);
            return Vec::new();
        }
        let Ok(mut st) = self.state.lock() else {
            return Vec::new();
        };
        let now_ms = st.now_ms();
        let out = st.tracker.snapshots(&paired, now_ms);
        self.has_connected.store(!out.is_empty(), Ordering::Relaxed);
        out
    }
}

impl Drop for AirPodsService {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.watcher.lock() {
            if let Some(watcher) = guard.take() {
                let _ = watcher.Stop();
            }
        }
    }
}

struct BtFindGuard(HBLUETOOTH_DEVICE_FIND);

impl Drop for BtFindGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = BluetoothFindDeviceClose(self.0);
        }
    }
}

/// Быстрая проверка, подключены ли спаренные AirPods (без тяжёлого опроса HFP-батареи).
fn has_connected_paired_airpods() -> bool {
    enumerate_paired_airpods_inner(false)
        .iter()
        .any(|d| d.connected)
}

/// Собирает список спаренных в Windows устройств Apple AirPods (по AAP GUID) и проверяет подключение.
fn enumerate_paired_airpods() -> Vec<PairedAirPods> {
    enumerate_paired_airpods_inner(true)
}

fn enumerate_paired_airpods_inner(include_hfp: bool) -> Vec<PairedAirPods> {
    let mut aap_addrs = BTreeSet::new();
    let mut conn_addrs = BTreeSet::new();

    if let Ok(di) =
        unsafe { SetupDiGetClassDevsW(Some(&APPLE_AAP_GUID), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) }
    {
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

            let mut inst_buf = [0u16; 256];
            if unsafe { SetupDiGetDeviceInstanceIdW(di, &dd, Some(&mut inst_buf), None) }.is_err() {
                continue;
            }
            let len = inst_buf.iter().position(|&c| c == 0).unwrap_or(inst_buf.len());
            let inst = String::from_utf16_lossy(&inst_buf[..len]);
            if let Some(addr) = parse_dev_mac_from_instance_id(&inst) {
                aap_addrs.insert(addr);
                let mut t = DEVPROPTYPE(0);
                let mut c_val = 0u8;
                if unsafe {
                    SetupDiGetDevicePropertyW(
                        di,
                        &dd,
                        &K_IS_CONNECTED,
                        &mut t,
                        Some(std::slice::from_mut(&mut c_val)),
                        None,
                        0,
                    )
                }
                .is_ok()
                    && t == DEVPROP_TYPE_BOOLEAN
                    && c_val != 0
                {
                    conn_addrs.insert(addr);
                }
            }
        }
    }

    let mut result = Vec::new();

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
        return result;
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

        let is_airpods = aap_addrs.contains(&addr)
            || name.to_lowercase().contains("airpods")
            || name.to_lowercase().contains("beats");

        if is_airpods {
            let connected = info.fConnected.as_bool() || conn_addrs.contains(&addr);
            result.push(PairedAirPods {
                key_id: format!("{addr:012X}"),
                display_name: if name.is_empty() {
                    "AirPods".to_string()
                } else {
                    name
                },
                address: addr,
                connected,
                hfp_percent: None,
            });
        }

        if unsafe { BluetoothFindNextDevice(find_handle, &mut info) }.is_err() {
            break;
        }
    }

    // HFP-резерв опрашиваем только когда есть хотя бы одни реально подключённые AirPods.
    if include_hfp && result.iter().any(|d| d.connected) {
        let hfp_map = query_bt_battery_by_name();
        for item in &mut result {
            if item.connected {
                item.hfp_percent = hfp_map.get(&item.display_name).copied();
            }
        }
    }

    result
}

/// Извлекает 48-битный Bluetooth MAC-адрес из Windows PnP Instance ID (`BTHENUM\DEV_XXXXXXXXXXXX\...`).
pub(crate) fn parse_dev_mac_from_instance_id(inst: &str) -> Option<u64> {
    let pos = inst.find("DEV_")?;
    let hex = inst.get(pos + 4..pos + 16)?;
    u64::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::parse_dev_mac_from_instance_id;

    #[test]
    fn extracts_bt_mac_from_pnp_instance_id() {
        assert_eq!(
            parse_dev_mac_from_instance_id(r"BTHENUM\DEV_F8D3F09EEF3E\8&12345&0&BLUETOOTHDEVICE_F8D3F09EEF3E"),
            Some(0xF8D3_F09E_EF3E)
        );
        assert_eq!(parse_dev_mac_from_instance_id(r"USB\VID_046D&PID_C53F\1234"), None);
    }
}
