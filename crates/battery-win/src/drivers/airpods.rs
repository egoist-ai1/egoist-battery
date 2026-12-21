//! Пассивное наблюдение за AirPods. Обработчик WinRT не перечисляет устройства и не выполняет I/O.

use crate::logging::log_line;
use battery_core::airpods::{
    AirPodsTracker, PairedAirPods, APPLE_COMPANY_ID, MIN_PACKET_LEN, MIN_RSSI_DBM,
};
use battery_core::DeviceSnapshot;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStatus as Status, BluetoothLEScanningMode,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;

#[derive(Default)]
struct Reception {
    tracker: AirPodsTracker,
    last_apple: Option<Instant>,
}

pub struct AirPodsService {
    epoch: Instant,
    reception: Arc<Mutex<Reception>>,
    on_change: Arc<dyn Fn() + Send + Sync>,
    watcher: Option<BluetoothLEAdvertisementWatcher>,
    attempted: Option<Instant>,
}

impl AirPodsService {
    pub fn new(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            epoch: Instant::now(),
            reception: Arc::default(),
            on_change,
            watcher: None,
            attempted: None,
        }
    }

    // Всё управление наблюдателем остаётся в MTA-потоке, в том числе после сна Windows.
    pub fn maintain(&mut self, paired: &[PairedAirPods], resume: bool) {
        if paired.is_empty() {
            self.stop();
            self.attempted = None;
            return;
        }
        let since_start = self.attempted.map(|t| t.elapsed()).unwrap_or(Duration::MAX);
        let active = matches!(
            self.watcher.as_ref().and_then(|w| w.Status().ok()),
            Some(Status::Started | Status::Created)
        );
        let stalled = since_start >= Duration::from_secs(120)
            && paired.iter().any(|d| d.connected)
            && self.reception.lock().is_ok_and(|r| {
                r.last_apple
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(90))
            });
        if !resume && ((active && !stalled) || since_start < Duration::from_secs(10)) {
            return;
        }
        if self.attempted.is_some() {
            log_line(if resume {
                "BLE: возобновление после сна"
            } else if active {
                "BLE: нет пакетов AirPods, перезапуск приёма"
            } else {
                "BLE: сканер остановлен, повторный запуск"
            });
        }
        self.stop();
        self.attempted = Some(Instant::now());
        match self.start_watcher() {
            Ok(watcher) => self.watcher = Some(watcher),
            Err(e) => log_line(&format!("BLE: ошибка запуска наблюдателя {e}")),
        }
    }

    fn start_watcher(&self) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
        let watcher = BluetoothLEAdvertisementWatcher::new()?;
        watcher.SetScanningMode(BluetoothLEScanningMode::Passive)?;
        let state = Arc::clone(&self.reception);
        let on_change = Arc::clone(&self.on_change);
        let epoch = self.epoch;
        let handler = TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            let Some(args) = args.as_ref() else {
                return Ok(());
            };
            let rssi = args.RawSignalStrengthInDBm().unwrap_or(-127);
            if rssi < MIN_RSSI_DBM {
                return Ok(());
            }
            let list = args
                .Advertisement()?
                .GetManufacturerDataByCompanyId(APPLE_COMPANY_ID)?;
            let mut changed = false;
            for i in 0..list.Size()? {
                let buf = list.GetAt(i)?.Data()?;
                if (buf.Length()? as usize) < MIN_PACKET_LEN {
                    continue;
                }
                let mut bytes = [0u8; MIN_PACKET_LEN];
                DataReader::FromBuffer(&buf)?.ReadBytes(&mut bytes)?;
                if !bytes.starts_with(&[0x07, 0x19, 0x01]) {
                    continue;
                }
                let addr = args.BluetoothAddress()?;
                if let Ok(mut st) = state.lock() {
                    st.last_apple = Some(Instant::now());
                    changed |= st.tracker.ingest_advertisement(
                        addr,
                        rssi,
                        &bytes,
                        epoch.elapsed().as_millis() as u64,
                    );
                }
            }
            if changed {
                on_change();
            }
            Ok(())
        });
        watcher.Received(&handler)?;
        watcher.Start()?;
        Ok(watcher)
    }

    pub fn has_fresh_for_connected(&self, paired: &[PairedAirPods]) -> bool {
        let Ok(mut st) = self.reception.lock() else {
            return true;
        };
        st.tracker
            .has_fresh_ble_for_all(paired, self.epoch.elapsed().as_millis() as u64, 5_000)
    }

    pub fn snapshot(&self, paired: &[PairedAirPods]) -> Vec<DeviceSnapshot> {
        let mut st = self.reception.lock().unwrap_or_else(|e| e.into_inner());
        st.tracker
            .snapshots(paired, self.epoch.elapsed().as_millis() as u64)
    }

    fn stop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.Stop();
        }
    }
}

impl Drop for AirPodsService {
    fn drop(&mut self) {
        self.stop();
    }
}
