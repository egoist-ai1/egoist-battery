//! Главный координатор опроса батарей с быстрым push-каналом AirPods, GATT 1% и кэшем сна.

use crate::drivers::airpods::AirPodsService;
use crate::drivers::ble_gatt::poll_ble_gatt;
use crate::drivers::bluetooth::poll_bluetooth;
use crate::drivers::generic_hid::poll_generic_hid;
use crate::drivers::logitech::{poll_logitech, LogitechCache};
use crate::drivers::playstation::poll_playstation;
use crate::drivers::vendors::{
    poll_corsair, poll_hyperx, poll_razer, poll_steelseries, HeadsetControlBridge,
};
use crate::drivers::xbox::poll_xbox;
use crate::hid::{enum_hid, PollContext};
use battery_core::DeviceSnapshot;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

struct LastKnown {
    snapshot: DeviceSnapshot,
    recorded_at: Instant,
}

/// Движок однократного опроса (используется и в CLI `--list`, и в фоновом потоке GUI).
pub struct BatteryPoller {
    logitech_cache: LogitechCache,
    hsc_bridge: HeadsetControlBridge,
    last_known: HashMap<String, LastKnown>,
}

impl Default for BatteryPoller {
    fn default() -> Self {
        Self::new()
    }
}

impl BatteryPoller {
    pub fn new() -> Self {
        Self {
            logitech_cache: LogitechCache::default(),
            hsc_bridge: HeadsetControlBridge::new(),
            last_known: HashMap::new(),
        }
    }

    /// Опрашивает все устройства кроме AirPods (HID, Logitech++, BLE GATT 1%, Bluetooth PnP, Xbox),
    /// сохраняя последний заряд уснувших устройств.
    pub fn poll_non_airpods(
        &mut self,
        airpods_names: &[String],
        wait_hsc_initial: bool,
    ) -> Vec<DeviceSnapshot> {
        let colls = enum_hid();
        let mut ctx = PollContext::new(colls);

        poll_logitech(&mut ctx, &mut self.logitech_cache);
        poll_razer(&mut ctx);
        poll_steelseries(&mut ctx);
        poll_corsair(&mut ctx);
        poll_hyperx(&mut ctx);
        poll_playstation(&mut ctx);
        self.hsc_bridge.poll(&mut ctx, wait_hsc_initial);
        poll_generic_hid(&mut ctx);
        poll_ble_gatt(&mut ctx, airpods_names);
        poll_bluetooth(&mut ctx, airpods_names);
        poll_xbox(&mut ctx);

        let mut list = ctx.into_snapshots();
        let now = Instant::now();
        for snap in &mut list {
            if !snap.connected {
                self.last_known.remove(&snap.key);
                continue;
            }
            if snap.asleep || snap.percent.is_none() {
                if let Some(prev) = self.last_known.get(&snap.key) {
                    if prev.recorded_at.elapsed() <= Duration::from_secs(1800) {
                        snap.percent = prev.snapshot.percent;
                        snap.millivolts = prev.snapshot.millivolts;
                        snap.accuracy = prev.snapshot.accuracy;
                        snap.updated_age_secs = prev.recorded_at.elapsed().as_secs();
                    }
                }
            } else {
                self.last_known.insert(
                    snap.key.clone(),
                    LastKnown {
                        snapshot: snap.clone(),
                        recorded_at: now,
                    },
                );
            }
        }

        list.retain(|d| d.connected && (d.percent.is_some() || d.level_text.is_some()));
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// Выполняет полный цикл опроса, объединяя AirPods и все остальные устройства.
    pub fn poll_all(
        &mut self,
        airpods_service: Option<&AirPodsService>,
        wait_hsc_initial: bool,
    ) -> Vec<DeviceSnapshot> {
        let airpods_snaps = airpods_service.map(|s| s.snapshot()).unwrap_or_default();
        let airpods_names: Vec<String> = airpods_snaps.iter().map(|d| d.name.clone()).collect();
        let mut merged = self.poll_non_airpods(&airpods_names, wait_hsc_initial);
        merged.extend(airpods_snaps);
        merged.sort_by(|a, b| a.name.cmp(&b.name));
        merged
    }
}

/// Дамп всех HID-коллекций в читаемом тексте для CLI `--dump`.
pub fn dump_hid_collections() -> String {
    let mut out = String::new();
    for c in enum_hid() {
        out.push_str(&format!(
            "VID:{:04X} PID:{:04X} page:{:04X} usage:{:04X} in:{} out:{} feat:{} iface:{:?}\n  {}\n",
            c.vid,
            c.pid,
            c.page(),
            c.usage(),
            c.in_len(),
            c.out_len(),
            c.feat_len(),
            c.iface,
            c.path
        ));
    }
    out
}

/// Выполняет однократный опрос всех устройств с кратким окном приёма BLE-пакетов AirPods (для CLI `--list`).
pub fn poll_once_with_airpods(wait_ble_ms: u64) -> Vec<DeviceSnapshot> {
    let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
    let airpods = AirPodsService::start(Arc::new(|| {}));
    if wait_ble_ms > 0 {
        thread::sleep(Duration::from_millis(wait_ble_ms));
    }
    let mut poller = BatteryPoller::new();
    let devices = poller.poll_all(Some(&airpods), true);
    drop(airpods);
    if ro_ok {
        unsafe { RoUninitialize() };
    }
    devices
}

struct WakeSignal {
    lock: Mutex<(bool, bool)>, // (refresh_requested, stop_requested)
    cv: Condvar,
}

/// Фоновый сервис опроса для GUI: мгновенный push AirPods + реактивный опрос HID/GATT/BT.
pub struct BatteryService {
    signal: Arc<WakeSignal>,
    airpods: Arc<AirPodsService>,
    worker: Option<JoinHandle<()>>,
}

impl BatteryService {
    /// Запускает фоновый мониторинг с двумя независимыми callback'ами: быстрый AirPods push и HID/BT/GATT.
    pub fn start(
        poll_interval_secs: u64,
        on_airpods: Arc<dyn Fn(Vec<DeviceSnapshot>) + Send + Sync>,
        on_others: Arc<dyn Fn(Vec<DeviceSnapshot>) + Send + Sync>,
    ) -> Self {
        let signal = Arc::new(WakeSignal {
            lock: Mutex::new((true, false)),
            cv: Condvar::new(),
        });

        let fast_slot: Arc<Mutex<Option<Arc<AirPodsService>>>> = Arc::new(Mutex::new(None));
        let fast_slot_cb = Arc::clone(&fast_slot);
        let on_airpods_fast = Arc::clone(&on_airpods);

        let airpods = Arc::new(AirPodsService::start(Arc::new(move || {
            // Как только AirPods BLE изменился (смена Л/П, открытие кейса) — сразу шлём в UI!
            if let Ok(guard) = fast_slot_cb.lock() {
                if let Some(ref svc) = *guard {
                    on_airpods_fast(svc.snapshot());
                }
            }
        })));
        if let Ok(mut g) = fast_slot.lock() {
            *g = Some(Arc::clone(&airpods));
        }

        let sig_worker = Arc::clone(&signal);
        let airpods_worker = Arc::clone(&airpods);
        let interval = Duration::from_secs(poll_interval_secs.clamp(5, 120));

        let worker = thread::spawn(move || {
            let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
            let mut poller = BatteryPoller::new();

            loop {
                let ap = airpods_worker.snapshot();
                let ap_names: Vec<String> = ap.iter().map(|d| d.name.clone()).collect();
                on_airpods(ap);
                let others = poller.poll_non_airpods(&ap_names, true);
                on_others(others);

                let Ok(mut guard) = sig_worker.lock.lock() else {
                    break;
                };
                if guard.1 {
                    break;
                }
                if !guard.0 {
                    let (new_guard, _) = sig_worker
                        .cv
                        .wait_timeout_while(guard, interval, |st| !st.0 && !st.1)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = new_guard;
                }
                if guard.1 {
                    break;
                }
                guard.0 = false;
            }

            if ro_ok {
                unsafe { RoUninitialize() };
            }
        });

        Self {
            signal,
            airpods,
            worker: Some(worker),
        }
    }

    /// Немедленно будит поток опроса и обновляет AirPods.
    pub fn request_refresh(&self) {
        if let Ok(mut g) = self.signal.lock.lock() {
            g.0 = true;
            self.signal.cv.notify_one();
        }
    }

    /// Быстрый срез AirPods без ожидания полного опроса HID.
    pub fn airpods_snapshot(&self) -> Vec<DeviceSnapshot> {
        self.airpods.snapshot()
    }
}

impl Drop for BatteryService {
    fn drop(&mut self) {
        if let Ok(mut g) = self.signal.lock.lock() {
            g.1 = true;
            self.signal.cv.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
