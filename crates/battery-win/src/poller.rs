//! Главный координатор опроса батарей с быстрым push-каналом AirPods, GATT 1% и кэшем сна.

use crate::drivers::airpods::AirPodsService;
use crate::drivers::ble_gatt::{poll_ble_gatt, BleGattCache};
use crate::drivers::bluetooth::{bluetooth_inventory, BluetoothInventory, ConnectionWatch};
use crate::drivers::generic_hid::poll_generic_hid;
use crate::drivers::logitech::{poll_logitech, LogitechCache};
use crate::drivers::playstation::poll_playstation;
use crate::drivers::vendors::{
    poll_corsair, poll_extra_vendors, poll_hyperx, poll_razer, poll_steelseries,
    HeadsetControlBridge,
};
use crate::drivers::xbox::poll_xbox;
use crate::hid::{enum_hid, PollContext};
use battery_core::{ConnectionKind, DeviceSnapshot};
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
    ble_cache: BleGattCache,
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
            ble_cache: BleGattCache::default(),
            hsc_bridge: HeadsetControlBridge::new(),
            last_known: HashMap::new(),
        }
    }

    /// Опрашивает все устройства кроме AirPods (HID, Logitech++, BLE GATT 1%, Bluetooth PnP, Xbox),
    /// сохраняя последний заряд уснувших устройств.
    fn poll_non_airpods(
        &mut self,
        mut bt: BluetoothInventory,
        force_rescan: bool,
    ) -> Vec<DeviceSnapshot> {
        if force_rescan {
            self.logitech_cache.invalidate_absent_slots();
        }

        let colls = enum_hid();
        let mut ctx = PollContext::new(colls);

        poll_logitech(&mut ctx, &mut self.logitech_cache);
        poll_razer(&mut ctx);
        poll_steelseries(&mut ctx);
        poll_corsair(&mut ctx);
        poll_hyperx(&mut ctx);
        poll_extra_vendors(&mut ctx);
        poll_playstation(&mut ctx);
        self.hsc_bridge.poll(&mut ctx, true);
        poll_generic_hid(&mut ctx);
        let _ = poll_ble_gatt(&mut bt, &mut self.ble_cache, force_rescan);
        poll_xbox(&mut ctx, &mut bt.others);
        let mut list = ctx.into_snapshots();
        merge_bluetooth(&mut list, bt.others);
        let now = Instant::now();
        self.last_known.retain(|key, prev| {
            prev.recorded_at.elapsed() <= Duration::from_secs(1800)
                && list.iter().any(|d| d.key == *key)
        });
        for snap in &mut list {
            if !snap.connected {
                self.last_known.remove(&snap.key);
                continue;
            }
            if snap.asleep {
                if let Some(prev) = self.last_known.get(&snap.key) {
                    snap.percent = prev.snapshot.percent;
                    snap.millivolts = prev.snapshot.millivolts;
                    snap.accuracy = prev.snapshot.accuracy;
                    snap.updated_age_secs = prev.recorded_at.elapsed().as_secs();
                }
            } else if snap.percent.is_some()
                && snap.updated_age_secs == 0
                && !snap.connection.is_bluetooth()
            {
                self.last_known.insert(
                    snap.key.clone(),
                    LastKnown {
                        snapshot: snap.clone(),
                        recorded_at: now,
                    },
                );
            }
        }

        list.retain(|d| {
            d.connected
                && (d.connection.is_bluetooth() || d.percent.is_some() || d.level_text.is_some())
        });
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }
}

// Сравниваем с результатами специализированных драйверов по одному разу.
// Два одинаково названных Bluetooth-устройства остаются двумя строками.
fn merge_bluetooth(list: &mut Vec<DeviceSnapshot>, nodes: Vec<DeviceSnapshot>) {
    let mut used = vec![false; list.len()];
    for node in nodes {
        let existing = list.iter().zip(&used).position(|(d, used)| {
            !*used
                && (d.key == node.key
                    || (d.connection == ConnectionKind::Hid
                        && d.name.eq_ignore_ascii_case(&node.name)))
        });
        if let Some(i) = existing {
            used[i] = true;
            if list[i].percent.is_none() && node.percent.is_some() {
                list[i] = node;
            }
        } else {
            list.push(node);
        }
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

/// Выполняет однократный опрос всех устройств с адаптивным ожиданием BLE-пакетов AirPods (для CLI `--list`).
pub fn poll_once_with_airpods(max_wait_ble_ms: u64) -> Vec<DeviceSnapshot> {
    let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
    let mut airpods = AirPodsService::new(Arc::new(|| {}));
    let bt = bluetooth_inventory();
    let paired = bt.paired.clone();
    airpods.maintain(&paired, false);
    let deadline = Instant::now() + Duration::from_millis(max_wait_ble_ms);
    let mut devices = BatteryPoller::new().poll_non_airpods(bt, true);
    while Instant::now() < deadline && !airpods.has_fresh_for_connected(&paired) {
        thread::sleep(Duration::from_millis(80));
    }
    devices.extend(airpods.snapshot(&paired));
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    drop(airpods);
    if ro_ok {
        unsafe { RoUninitialize() };
    }
    devices
}

#[derive(Default)]
struct WakeState {
    packet: bool,
    resume: bool,
    refresh: bool,
    force_rescan: bool,
    stop: bool,
}

struct WakeSignal {
    lock: Mutex<WakeState>,
    cv: Condvar,
}

// Оставляем только последний снимок PnP, пока HID или GATT ждут ответа устройства.
// Производитель событий AirPods не ждёт потребителя.
#[derive(Default)]
struct PendingPoll {
    inventory: Option<BluetoothInventory>,
    force: bool,
    closed: bool,
}

#[derive(Default)]
struct PollQueue {
    pending: Mutex<PendingPoll>,
    cv: Condvar,
}

impl PollQueue {
    fn submit(&self, inventory: BluetoothInventory, force: bool) {
        let mut state = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        state.inventory = Some(inventory);
        state.force |= force;
        self.cv.notify_one();
    }

    fn receive(&self) -> Option<(BluetoothInventory, bool)> {
        let guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self
            .cv
            .wait_while(guard, |s| s.inventory.is_none() && !s.closed)
            .unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        Some((state.inventory.take()?, std::mem::take(&mut state.force)))
    }

    fn close(&self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        self.cv.notify_one();
    }
}

/// Фоновый сервис опроса для GUI: мгновенный push AirPods + реактивный опрос HID/GATT/BT.
pub struct BatteryService {
    signal: Arc<WakeSignal>,
    worker: Option<JoinHandle<()>>,
}

impl BatteryService {
    /// Запускает фоновый мониторинг с двумя независимыми callback'ами: быстрый AirPods push и HID/BT/GATT.
    pub fn start(
        poll_interval_secs: u64,
        on_connection: Arc<dyn Fn() + Send + Sync>,
        on_airpods: Arc<dyn Fn(Vec<DeviceSnapshot>) + Send + Sync>,
        on_others: Arc<dyn Fn(Vec<DeviceSnapshot>) + Send + Sync>,
    ) -> Self {
        let signal = Arc::new(WakeSignal {
            lock: Mutex::new(WakeState::default()),
            cv: Condvar::new(),
        });
        let sig = Arc::clone(&signal);
        let interval = Duration::from_secs(poll_interval_secs.clamp(5, 120));
        let worker = thread::spawn(move || {
            let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
            let mut watchers = ConnectionWatch::start(on_connection.clone());
            let wake = Arc::clone(&sig);
            let mut airpods = AirPodsService::new(Arc::new(move || {
                if let Ok(mut state) = wake.lock.lock() {
                    state.packet = true;
                    wake.cv.notify_one();
                }
            }));
            let queue = Arc::new(PollQueue::default());
            let receiver = Arc::clone(&queue);
            let io = thread::spawn(move || {
                let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
                let mut poller = BatteryPoller::new();
                let mut history = crate::history::History::default();
                while let Some((bt, force)) = receiver.receive() {
                    let others = poller.poll_non_airpods(bt, force);
                    history.record(&others);
                    on_others(others);
                }
                if initialized {
                    unsafe { RoUninitialize() };
                }
            });
            let mut ap_history = crate::history::History::default();
            let mut publish_airpods = |devices: Vec<DeviceSnapshot>| {
                ap_history.record(&devices);
                on_airpods(devices);
            };
            let mut paired = Vec::new();
            let mut next_poll = Instant::now();
            let mut next_health = next_poll;
            let mut next_probe = next_poll;
            let mut request = WakeState::default();
            loop {
                let now = Instant::now();
                if request.refresh || now >= next_poll {
                    if request.resume {
                        watchers.clear();
                        watchers = ConnectionWatch::start(on_connection.clone());
                    }
                    let bt = bluetooth_inventory();
                    paired = bt.paired.clone();
                    airpods.maintain(&paired, request.resume);
                    publish_airpods(airpods.snapshot(&paired));
                    queue.submit(bt, request.force_rescan);
                    next_poll = Instant::now() + interval;
                    next_health = Instant::now() + Duration::from_secs(15);
                } else {
                    if request.packet && now >= next_probe && !paired.iter().any(|d| d.connected) {
                        paired = bluetooth_inventory().paired;
                        next_probe = now + Duration::from_secs(3);
                    }
                    if now >= next_health {
                        airpods.maintain(&paired, false);
                        next_health = now + Duration::from_secs(15);
                    }
                    publish_airpods(airpods.snapshot(&paired));
                }
                let Ok(guard) = sig.lock.lock() else {
                    break;
                };
                let deadline = if paired.is_empty() {
                    next_poll
                } else {
                    next_poll.min(next_health)
                };
                let (mut guard, _) = sig
                    .cv
                    .wait_timeout_while(
                        guard,
                        deadline.saturating_duration_since(Instant::now()),
                        |s| !s.refresh && !s.packet && !s.stop,
                    )
                    .unwrap_or_else(|e| e.into_inner());
                if guard.stop {
                    break;
                }
                request = std::mem::take(&mut *guard);
            }
            drop(watchers);
            drop(airpods);
            queue.close();
            let _ = io.join();
            if ro_ok {
                unsafe { RoUninitialize() };
            }
        });
        Self {
            signal,
            worker: Some(worker),
        }
    }

    pub fn request_refresh(&self, force_rescan: bool) {
        if let Ok(mut g) = self.signal.lock.lock() {
            g.refresh = true;
            g.force_rescan |= force_rescan;
            self.signal.cv.notify_one();
        }
    }

    pub fn restart_ble(&self) {
        if let Ok(mut g) = self.signal.lock.lock() {
            g.resume = true;
            g.refresh = true;
            self.signal.cv.notify_one();
        }
    }
}

impl Drop for BatteryService {
    fn drop(&mut self) {
        if let Ok(mut g) = self.signal.lock.lock() {
            g.stop = true;
            self.signal.cv.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_hid_worker_does_not_block_producer_or_build_a_backlog() {
        let queue = Arc::new(PollQueue::default());
        let receiver = Arc::clone(&queue);
        let (entered, ready) = std::sync::mpsc::sync_channel(1);
        let (resume, paused) = std::sync::mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let _ = receiver.receive().unwrap();
            entered.send(()).unwrap();
            paused.recv_timeout(Duration::from_secs(2)).unwrap();
            receiver.receive().unwrap()
        });
        queue.submit(BluetoothInventory::default(), false);
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        for i in 0..100 {
            let mut bt = BluetoothInventory::default();
            bt.le_keys.insert(i, "test".into());
            queue.submit(bt, i == 5);
        }
        resume.send(()).unwrap();
        let (bt, force) = worker.join().unwrap();
        assert!(force);
        assert!(bt.le_keys.contains_key(&99));
        queue.close();
        assert!(queue.receive().is_none());
    }

    #[test]
    fn dualsense_prefers_hid_for_its_container_without_hiding_a_second_pad() {
        let pad = |key: &str, name: &str, percent| DeviceSnapshot {
            key: key.into(),
            name: name.into(),
            kind: battery_core::DeviceKind::Gamepad,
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
        let mut list = vec![pad("bt:A", "DualSense", Some(75))];
        merge_bluetooth(
            &mut list,
            vec![
                pad("bt:A", "DualSense Wireless Controller", None),
                pad("bt:B", "DualSense Wireless Controller", None),
            ],
        );
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].percent, Some(75));
        assert_eq!(list[1].key, "bt:B");
        assert_eq!(list[1].percent, None);
        let mut dongle = pad("xbox:1", "Xbox Wireless Controller", Some(66));
        dongle.connection = ConnectionKind::XboxWireless;
        let mut xbox = vec![dongle];
        merge_bluetooth(
            &mut xbox,
            vec![pad("bt:C", "Xbox Wireless Controller", None)],
        );
        assert_eq!(xbox.len(), 2);
        let mut linked = vec![pad("bt:C", "Xbox Wireless Controller", Some(66))];
        merge_bluetooth(&mut linked, vec![pad("bt:C", "Геймпад Xbox", None)]);
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].percent, Some(66));
    }
}
