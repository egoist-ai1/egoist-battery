//! Только подключённые LE-устройства. Даже неудачная попытка занимает минутный интервал.

use super::bluetooth::BluetoothInventory;
use battery_core::model::{guess_kind_from_name, BatteryAccuracy, ConnectionKind, DeviceSnapshot};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicUuids, GattCommunicationStatus, GattDeviceService, GattServiceUuids,
};
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Storage::Streams::DataReader;

const INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct BleGattCache {
    entries: HashMap<String, (Instant, Option<DeviceSnapshot>)>,
    next_start: u32,
}

impl BleGattCache {
    // Даже при полном расходе бюджета следующий цикл начинается с другого устройства.
    fn order(&mut self, count: u32) -> impl Iterator<Item = u32> {
        let start = self.next_start % count.max(1);
        self.next_start = start + 1;
        (start..count).chain(0..start)
    }

    fn begin_cycle(&mut self, now: Instant, manual: bool) {
        let limit = if manual {
            Duration::from_secs(10)
        } else {
            INTERVAL
        };
        self.entries
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < limit);
    }

    fn can_poll(&self, id: &str, deadline: Instant) -> bool {
        Instant::now() < deadline || self.entries.contains_key(id)
    }

    fn retain_connected(&mut self, connected: &HashSet<String>) {
        self.entries.retain(|id, _| connected.contains(id));
    }

    fn attempt(
        &mut self,
        id: String,
        now: Instant,
        read: impl FnOnce() -> Option<DeviceSnapshot>,
    ) -> Option<DeviceSnapshot> {
        if let Some((at, cached)) = self.entries.get(&id) {
            let elapsed = now.saturating_duration_since(*at);
            if elapsed < INTERVAL {
                let mut result = cached.clone()?;
                if result.percent.is_some() {
                    result.updated_age_secs = elapsed.as_secs();
                }
                return Some(result);
            }
        }
        let result = read();
        self.entries.insert(id, (now, result.clone()));
        result
    }
}

// Windows иногда ждёт недоступный GATT несколько секунд на каждую службу.
// Ограничиваем всю цепочку одного устройства и отменяем незавершённую операцию.
macro_rules! wait_until {
    ($op:expr, $deadline:expr) => {{
        let remaining = $deadline.checked_duration_since(Instant::now())?;
        let op = $op.ok()?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        op.when(move |r| {
            let _ = tx.send(r);
        })
        .ok()?;
        match rx.recv_timeout(remaining) {
            Ok(result) => result.ok()?,
            Err(_) => {
                let _ = op.Cancel();
                return None;
            }
        }
    }};
}

pub fn poll_ble_gatt(
    bt: &mut BluetoothInventory,
    cache: &mut BleGattCache,
    manual: bool,
) -> Option<()> {
    let now = Instant::now();
    cache.begin_cycle(now, manual);
    let budget = now + Duration::from_secs(3);
    let selector = BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(
        BluetoothConnectionStatus::Connected,
    )
    .ok()?;
    let infos = wait_until!(
        DeviceInformation::FindAllAsyncAqsFilter(&selector),
        now + Duration::from_millis(900)
    );
    let mut connected_ids = HashSet::new();
    for i in cache.order(infos.Size().ok()?) {
        let Ok(info) = infos.GetAt(i) else {
            continue;
        };
        let Ok(id) = info.Id() else {
            continue;
        };
        let name = info.Name().map(|n| n.to_string_lossy()).unwrap_or_default();
        let id_text = id.to_string_lossy();
        connected_ids.insert(id_text.clone());
        let addr = address_from_id(&id_text);
        if bt
            .paired
            .iter()
            .any(|d| Some(d.address) == addr || d.display_name.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        let fallback = || connected_le(&name, addr, &id_text, None);
        let reading = if cache.can_poll(&id_text, budget) {
            cache.attempt(id_text.clone(), Instant::now(), || {
                let deadline = budget.min(Instant::now() + Duration::from_millis(1500));
                let dev = wait_until!(BluetoothLEDevice::FromIdAsync(&id), deadline);
                let address = dev.BluetoothAddress().ok().filter(|a| *a != 0).or(addr);
                let connected =
                    dev.ConnectionStatus().ok() == Some(BluetoothConnectionStatus::Connected);
                let eligible = !bt.paired.iter().any(|d| Some(d.address) == address);
                let level = (connected && eligible)
                    .then(|| read_battery_level(&dev, deadline))
                    .flatten();
                let _ = dev.Close();
                Some(connected_le(&name, address, &id_text, level))
            })
        } else {
            None
        };
        merge_connected(bt, reading.unwrap_or_else(fallback));
    }
    cache.retain_connected(&connected_ids);
    Some(())
}

fn address_from_id(id: &str) -> Option<u64> {
    // Стандартный AEP BluetoothLE#BluetoothLE<локальный адрес>-<адрес устройства>.
    let suffix = id.rsplit_once('-')?.1;
    let hex = suffix.replace(':', "");
    if hex.len() != 12 {
        return None;
    }
    u64::from_str_radix(&hex, 16).ok()
}

fn connected_le(name: &str, address: Option<u64>, id: &str, percent: Option<u8>) -> DeviceSnapshot {
    let key = address
        .map(|addr| format!("ble:{addr:012X}"))
        .unwrap_or_else(|| format!("ble:{id}"));
    DeviceSnapshot {
        key,
        kind: guess_kind_from_name(name),
        name: if name.is_empty() {
            "Bluetooth LE".into()
        } else {
            name.into()
        },
        connection: ConnectionKind::BluetoothLe,
        percent,
        level_text: None,
        accuracy: BatteryAccuracy::Exact,
        charging: false,
        asleep: false,
        connected: true,
        millivolts: None,
        updated_age_secs: 0,
        airpods: None,
        hidden: false,
    }
}

fn merge_connected(bt: &mut BluetoothInventory, mut snapshot: DeviceSnapshot) {
    if let Some(address) = snapshot
        .key
        .strip_prefix("ble:")
        .and_then(|s| u64::from_str_radix(s, 16).ok())
    {
        if bt.paired.iter().any(|d| d.address == address) {
            return;
        }
        if let Some(key) = bt.le_keys.get(&address) {
            snapshot.key.clone_from(key);
        }
    }
    if let Some(node) = bt.others.iter_mut().find(|d| d.key == snapshot.key) {
        if snapshot.percent.is_some() && (node.percent.is_none() || snapshot.updated_age_secs == 0)
        {
            node.percent = snapshot.percent;
            node.connection = snapshot.connection;
            node.accuracy = snapshot.accuracy;
            node.updated_age_secs = snapshot.updated_age_secs;
        }
    } else {
        bt.others.push(snapshot);
    }
}

fn read_battery_level(dev: &BluetoothLEDevice, deadline: Instant) -> Option<u8> {
    let uuid = GattServiceUuids::Battery().ok()?;
    let svc_res = wait_until!(
        dev.GetGattServicesForUuidWithCacheModeAsync(uuid, BluetoothCacheMode::Cached),
        deadline
    );
    if svc_res.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let svc = svc_res.Services().ok()?.GetAt(0).ok()?;
    let val = read_characteristic_byte(&svc, deadline);
    let _ = svc.Close();
    val
}

fn read_characteristic_byte(svc: &GattDeviceService, deadline: Instant) -> Option<u8> {
    let uuid = GattCharacteristicUuids::BatteryLevel().ok()?;
    let chr_res = wait_until!(
        svc.GetCharacteristicsForUuidWithCacheModeAsync(uuid, BluetoothCacheMode::Cached),
        deadline
    );
    if chr_res.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    let ch = chr_res.Characteristics().ok()?.GetAt(0).ok()?;
    let val_res = wait_until!(
        ch.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached),
        deadline
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winrt_only_device_survives_without_battery_and_merges_by_address() {
        let addr = address_from_id("BluetoothLE#BluetoothLE00:11:22:33:44:55-01:02:03:04:05:06");
        assert_eq!(addr, Some(0x010203040506));
        let mut bt = BluetoothInventory::default();
        merge_connected(&mut bt, connected_le("Устройство", addr, "x", None));
        assert_eq!(bt.others.len(), 1);
        assert_eq!(bt.others[0].percent, None);
        bt.others[0].key = "bt:container".into();
        bt.le_keys.insert(addr.unwrap(), "bt:container".into());
        merge_connected(&mut bt, connected_le("Устройство", addr, "x", Some(57)));
        merge_connected(&mut bt, connected_le("Устройство", addr, "x", None));
        assert_eq!(bt.others.len(), 1);
        assert_eq!(bt.others[0].percent, Some(57));
    }

    #[test]
    fn first_slow_device_cannot_starve_the_rest() {
        let mut cache = BleGattCache::default();
        assert_eq!(cache.order(0).next(), None);
        let first: HashSet<_> = (0..3).map(|_| cache.order(3).next().unwrap()).collect();
        assert_eq!(first, HashSet::from([0, 1, 2]));
    }

    #[test]
    fn reconnect_drops_a_previous_failure_and_marks_reused_readings() {
        let mut cache = BleGattCache::default();
        let t = Instant::now();
        cache.attempt("pad".into(), t, || None);
        cache.retain_connected(&HashSet::new());
        let fresh = cache.attempt("pad".into(), t + Duration::from_secs(2), || {
            Some(connected_le("Геймпад", Some(1), "pad", Some(64)))
        });
        assert_eq!(fresh.unwrap().percent, Some(64));
        let reused = cache
            .attempt("pad".into(), t + Duration::from_secs(13), || {
                panic!("лишний запрос")
            })
            .unwrap();
        assert!(reused.battery_cached());
        assert_eq!(reused.updated_age_secs, 11);
        cache.retain_connected(&HashSet::new());
        assert!(cache
            .attempt("pad".into(), t + Duration::from_secs(14), || None)
            .is_none());
    }

    #[test]
    fn service_failure_and_hotplug_do_not_flood_gatt() {
        let mut cache = BleGattCache::default();
        let t = Instant::now();
        let mut hits = 0;
        for seconds in [0, 0, 1, 2, 4, 30, 59, 60] {
            cache.attempt("pad".into(), t + Duration::from_secs(seconds), || {
                hits += 1;
                None
            });
        }
        assert_eq!(hits, 2);
        cache.attempt("second".into(), t, || {
            hits += 1;
            None
        });
        assert_eq!(hits, 3);
    }
}
