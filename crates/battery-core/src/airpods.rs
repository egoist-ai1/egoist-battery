//! Декодирование Apple BLE Proximity Pairing (Company ID `0x004C`) и трекинг состояния AirPods.
//!
//! Особенность протокола Apple: закрытый кейс прекращает вещать через ~10 секунд, а наушник внутри
//! закрытого кейса не передаётся, когда активен второй наушник. Чтобы не терять информацию сразу,
//! применяются раздельные TTL: 10 минут для наушников и 60 минут для кейса с честной меткой возраста.

use crate::model::{
    AirPodsDetails, AirPodsPart, BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot,
};
use std::collections::BTreeMap;

/// Идентификатор компании Apple в BLE Manufacturer Data.
pub const APPLE_COMPANY_ID: u16 = 0x004C;

/// Сроки жизни и фильтрации BLE-пакетов AirPods (в миллисекундах).
const PACKET_TYPE_PROXIMITY_PAIRING: u8 = 0x07;
const PACKET_LEN_PROXIMITY: u8 = 0x19;
pub const MIN_PACKET_LEN: usize = 27;
pub const MIN_RSSI_DBM: i16 = -85;
const BUD_EXPIRE_MS: u64 = 600_000;
const CASE_EXPIRE_MS: u64 = 3_600_000;
const AMBIGUITY_WINDOW_MS: u64 = 15_000;

/// Информация об одном спаренном/подключённом устройстве AirPods со стороны ОС.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedAirPods {
    pub key_id: String,
    pub display_name: String,
    pub address: u64,
    pub model_id: Option<u16>,
    pub connected: bool,
    pub hfp_percent: Option<u8>,
}

/// Распакованный BLE-пакет Proximity Pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BleProximityPacket {
    model_id: u16,
    model_name: &'static str,
    left: Option<u8>,
    right: Option<u8>,
    case: Option<u8>,
    left_charging: bool,
    right_charging: bool,
    case_charging: bool,
}

fn model_name_from_id(model_id: u16) -> Option<&'static str> {
    let name = match model_id {
        0x2002 => "AirPods (1)",
        0x200F => "AirPods (2)",
        0x2013 => "AirPods (3)",
        0x2019 => "AirPods (4)",
        0x201B => "AirPods (4 ANC)",
        0x200E => "AirPods Pro",
        0x2014 => "AirPods Pro (2)",
        0x2024 => "AirPods Pro (2 USB-C)",
        0x2027 => "AirPods Pro 3",
        0x200A => "AirPods Max",
        0x201F => "AirPods Max (USB-C)",
        0x2003 => "Powerbeats3",
        0x200B => "Powerbeats Pro",
        0x200C => "Beats Solo Pro",
        0x2010 => "Beats Flex",
        0x2011 => "Beats Studio Buds",
        0x2016 => "Beats Studio Buds+",
        0x2012 => "Beats Fit Pro",
        0x2017 => "Beats Studio Pro",
        _ => return None,
    };
    Some(name)
}

/// Проверяет, является ли Apple Manufacturer Data (`0x004C`) валидным пакетом Proximity Pairing от AirPods/Beats.
pub fn is_proximity_pairing_packet(data: &[u8]) -> bool {
    decode_proximity_packet(data).is_some()
}

/// Декодирует сырой Manufacturer Data буфер Apple (`0x004C`, 27-байтный Proximity-пакет).
fn decode_proximity_packet(data: &[u8]) -> Option<BleProximityPacket> {
    if data.len() < MIN_PACKET_LEN {
        return None;
    }
    if data[0] != PACKET_TYPE_PROXIMITY_PAIRING
        || data[1] != PACKET_LEN_PROXIMITY
        || data[2] != 0x01
    {
        return None;
    }

    let model_id = u16::from_le_bytes([data[3], data[4]]);
    let model_name = model_name_from_id(model_id)?;

    let current = nibble_to_percent(data[6] & 0x0F);
    let current_charging = (data[7] & 0x10) != 0;

    // AirPods Max имеют одну общую батарею (без Л/П/Кейса).
    if matches!(model_id, 0x200A | 0x201F) {
        return Some(BleProximityPacket {
            model_id,
            model_name,
            left: None,
            right: current,
            case: None,
            left_charging: false,
            right_charging: current_charging,
            case_charging: false,
        });
    }

    let other = nibble_to_percent((data[6] >> 4) & 0x0F);
    let other_charging = (data[7] & 0x20) != 0;
    let left_broadcast = (data[5] & 0x20) != 0;

    Some(BleProximityPacket {
        model_id,
        model_name,
        left: if left_broadcast { current } else { other },
        right: if left_broadcast { other } else { current },
        case: nibble_to_percent(data[7] & 0x0F),
        left_charging: if left_broadcast {
            current_charging
        } else {
            other_charging
        },
        right_charging: if left_broadcast {
            other_charging
        } else {
            current_charging
        },
        case_charging: (data[7] & 0x40) != 0,
    })
}

fn nibble_to_percent(nibble: u8) -> Option<u8> {
    if nibble <= 10 {
        Some(nibble * 10)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default)]
struct CachedComponent {
    percent: Option<u8>,
    charging: bool,
    updated_ms: u64,
    missing: bool,
}

impl CachedComponent {
    fn update(&mut self, percent: Option<u8>, charging: bool, now_ms: u64) -> bool {
        let Some(p) = percent else {
            // 0xF означает отсутствие показания. Сохраняем сам замер с его исходным временем.
            if self.percent.is_some() && !self.missing {
                self.missing = true;
                return true;
            }
            return false;
        };
        let changed = self.percent != Some(p)
            || self.charging != charging
            || self.missing
            || now_ms.saturating_sub(self.updated_ms) >= 20_000;
        self.percent = Some(p);
        self.charging = charging;
        self.updated_ms = now_ms;
        self.missing = false;
        changed
    }

    fn is_fresh(&self, now_ms: u64, max_age_ms: u64) -> bool {
        self.percent.is_some()
            && !self.missing
            && now_ms.saturating_sub(self.updated_ms) <= max_age_ms
    }

    fn as_part(&self, now_ms: u64, ttl_ms: u64) -> AirPodsPart {
        if let Some(p) = self.percent {
            let age_ms = now_ms.saturating_sub(self.updated_ms);
            if age_ms <= ttl_ms {
                return AirPodsPart {
                    percent: Some(p),
                    charging: self.charging && !self.missing && age_ms < 20_000,
                    cached: self.missing || age_ms >= 20_000,
                    last_seen_secs: age_ms / 1000,
                };
            }
        }
        AirPodsPart::default()
    }

    fn carry_over_from(&mut self, prev: &Self, now_ms: u64, ttl_ms: u64) {
        if self.percent.is_none()
            && prev.percent.is_some()
            && now_ms.saturating_sub(prev.updated_ms) <= ttl_ms
        {
            *self = prev.clone();
            self.missing = true;
        }
    }
}

#[derive(Debug, Clone)]
struct BleCandidate {
    ble_addr: u64,
    rssi: i16,
    last_packet_ms: u64,
    model_id: u16,
    left: CachedComponent,
    right: CachedComponent,
    case: CachedComponent,
}

/// Трекер BLE-кандидатов AirPods, связывающий рекламные пакеты со спаренными устройствами ОС.
#[derive(Debug, Default)]
pub struct AirPodsTracker {
    candidates: BTreeMap<u64, BleCandidate>,
    preferred_ble_by_device: BTreeMap<String, u64>,
}

impl AirPodsTracker {
    /// Создаёт новый пустой трекер.
    pub fn new() -> Self {
        Self::default()
    }

    /// Фиксирует пришедший BLE-пакет от кандидата `ble_addr`. Возвращает `true`, если состояние обновилось.
    pub fn ingest_advertisement(
        &mut self,
        ble_addr: u64,
        rssi: i16,
        data: &[u8],
        now_ms: u64,
    ) -> bool {
        if rssi < MIN_RSSI_DBM {
            return false;
        }
        let Some(pkt) = decode_proximity_packet(data) else {
            return false;
        };

        let entry = self
            .candidates
            .entry(ble_addr)
            .or_insert_with(|| BleCandidate {
                ble_addr,
                rssi,
                last_packet_ms: now_ms,
                model_id: pkt.model_id,
                left: CachedComponent::default(),
                right: CachedComponent::default(),
                case: CachedComponent::default(),
            });

        let model_changed = entry.model_id != pkt.model_id;
        entry.rssi = rssi;
        entry.last_packet_ms = now_ms;
        entry.model_id = pkt.model_id;
        if model_changed {
            entry.left = CachedComponent::default();
            entry.right = CachedComponent::default();
            entry.case = CachedComponent::default();
        }

        let left_changed = entry.left.update(pkt.left, pkt.left_charging, now_ms);
        let right_changed = entry.right.update(pkt.right, pkt.right_charging, now_ms);
        let case_changed = entry.case.update(pkt.case, pkt.case_charging, now_ms);
        let changed = model_changed || left_changed || right_changed || case_changed;

        // Очищаем давно пропавших BLE-кандидатов, чтобы карта не росла бесконечно.
        self.candidates
            .retain(|_, c| now_ms.saturating_sub(c.last_packet_ms) <= CASE_EXPIRE_MS);

        changed
    }

    /// Проверяет, получен ли свежий BLE-пакет (не старше `max_age_ms`) для каждого подключённого устройства.
    /// Если подключённых AirPods нет, сразу возвращает `true`.
    pub fn has_fresh_ble_for_all(
        &mut self,
        paired: &[PairedAirPods],
        now_ms: u64,
        max_age_ms: u64,
    ) -> bool {
        paired.iter().filter(|d| d.connected).all(|dev| {
            self.select_candidate(dev, paired, now_ms).is_some_and(|c| {
                [&c.left, &c.right, &c.case]
                    .into_iter()
                    .any(|part| part.is_fresh(now_ms, max_age_ms))
            })
        })
    }

    pub fn snapshots(&mut self, paired: &[PairedAirPods], now_ms: u64) -> Vec<DeviceSnapshot> {
        self.preferred_ble_by_device
            .retain(|key, _| paired.iter().any(|d| d.connected && &d.key_id == key));
        paired
            .iter()
            .filter(|d| d.connected)
            .map(|dev| {
                let candidate = self.select_candidate(dev, paired, now_ms);
                Self::snapshot(dev, candidate, now_ms)
            })
            .collect()
    }

    fn snapshot(
        dev: &PairedAirPods,
        candidate: Option<&BleCandidate>,
        now_ms: u64,
    ) -> DeviceSnapshot {
        let mut details = AirPodsDetails::default();
        if let Some(c) = candidate {
            details.left = c.left.as_part(now_ms, BUD_EXPIRE_MS);
            details.right = c.right.as_part(now_ms, BUD_EXPIRE_MS);
            details.case = c.case.as_part(now_ms, CASE_EXPIRE_MS);
            details.rssi = c.rssi;
        }
        let model = candidate.map(|c| c.model_id).or(dev.model_id);
        details.model_name = model
            .and_then(model_name_from_id)
            .unwrap_or("AirPods")
            .to_owned();
        let single = matches!(model, Some(0x200A | 0x201F))
            || dev.display_name.to_lowercase().contains("airpods max");
        // Не выдаём процент кейса или пропавшего наушника за заряд работающего наушника.
        let buds = [&details.left, &details.right];
        let current = buds
            .iter()
            .copied()
            .filter(|b| b.percent.is_some() && !b.cached)
            .min_by_key(|b| (b.percent, b.charging));
        let fallback = current.is_none() && dev.hfp_percent.is_some();
        let selected = current.or_else(|| {
            if fallback {
                return None;
            }
            buds.into_iter()
                .filter(|b| b.percent.is_some())
                .min_by_key(|b| b.last_seen_secs)
        });
        let percent = selected.and_then(|p| p.percent).or(dev.hfp_percent);
        let charging = selected.is_some_and(|p| p.charging);
        let updated_age_secs = selected.map_or(0, |p| p.last_seen_secs);
        details.hfp_fallback = fallback;
        DeviceSnapshot {
            key: format!("airpods:{}", dev.key_id),
            name: dev.display_name.clone(),
            kind: if single {
                DeviceKind::Headset
            } else {
                DeviceKind::Earbuds
            },
            connection: if candidate.is_some() && !fallback {
                ConnectionKind::BluetoothLe
            } else {
                ConnectionKind::Bluetooth
            },
            percent,
            level_text: None,
            accuracy: BatteryAccuracy::CoarseStep10,
            charging,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs,
            airpods: (!single).then_some(details),
            hidden: false,
        }
    }

    fn select_candidate(
        &mut self,
        dev: &PairedAirPods,
        paired: &[PairedAirPods],
        now_ms: u64,
    ) -> Option<&BleCandidate> {
        let matches_model = |c: &&BleCandidate| {
            dev.model_id.is_none_or(|id| c.model_id == id)
                && now_ms.saturating_sub(c.last_packet_ms) <= CASE_EXPIRE_MS
        };
        // Прямая идентификация в Windows отменяет старую эвристику по случайному адресу.
        if self
            .preferred_ble_by_device
            .get(&dev.key_id)
            .is_some_and(|addr| {
                paired
                    .iter()
                    .any(|other| other.key_id != dev.key_id && other.address == *addr)
            })
        {
            self.preferred_ble_by_device.remove(&dev.key_id);
        }
        let previous = self.preferred_ble_by_device.get(&dev.key_id).copied();
        let preferred = previous
            .and_then(|addr| self.candidates.get(&addr))
            .filter(matches_model);
        let direct = self.candidates.get(&dev.address).filter(matches_model);
        let mut fresh = self.candidates.values().filter(matches_model).filter(|c| {
            (now_ms.saturating_sub(c.last_packet_ms) <= AMBIGUITY_WINDOW_MS
                || (previous.is_none() && self.candidates.len() == 1))
                && !self
                    .preferred_ble_by_device
                    .iter()
                    .any(|(key, addr)| key != &dev.key_id && *addr == c.ble_addr)
                && !paired.iter().any(|other| {
                    other.key_id != dev.key_id
                        && (other.address == c.ble_addr
                            || (other.connected
                                && other.model_id.is_none_or(|id| c.model_id == id)))
                })
        });
        let first = fresh.next();
        // При двух подходящих передатчиках нельзя назначать комплект по одному лишь RSSI.
        let unique = first.filter(|_| fresh.next().is_none());
        let recent =
            preferred.filter(|c| now_ms.saturating_sub(c.last_packet_ms) <= AMBIGUITY_WINDOW_MS);
        let chosen = direct.or(recent).or(unique).or(preferred)?.ble_addr;
        if previous != Some(chosen) {
            self.promote_candidate_for_device(&dev.key_id, chosen, now_ms);
        }
        self.candidates.get(&chosen)
    }

    /// При смене случайного BLE RPA-адреса переносит неистёкший кэш кейса (и наушников) со старого адреса.
    fn promote_candidate_for_device(&mut self, key_id: &str, new_addr: u64, now_ms: u64) {
        let old_addr = self
            .preferred_ble_by_device
            .insert(key_id.to_string(), new_addr);
        let Some(prev_addr) = old_addr.filter(|&a| a != new_addr) else {
            return;
        };
        let Some(prev) = self.candidates.get(&prev_addr).cloned() else {
            return;
        };
        let Some(curr) = self.candidates.get_mut(&new_addr) else {
            return;
        };
        if curr.model_id != prev.model_id {
            return;
        }
        curr.case
            .carry_over_from(&prev.case, now_ms, CASE_EXPIRE_MS);
        curr.left.carry_over_from(&prev.left, now_ms, BUD_EXPIRE_MS);
        curr.right
            .carry_over_from(&prev.right, now_ms, BUD_EXPIRE_MS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_packet(
        model_id: u16,
        left_broadcast: bool,
        current_nibble: u8,
        other_nibble: u8,
        case_nibble: u8,
        flags: u8,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 27];
        buf[0] = 0x07;
        buf[1] = 0x19;
        buf[2] = 0x01;
        let le = model_id.to_le_bytes();
        buf[3] = le[0];
        buf[4] = le[1];
        buf[5] = if left_broadcast { 0x20 } else { 0x00 };
        buf[6] = ((other_nibble & 0x0F) << 4) | (current_nibble & 0x0F);
        buf[7] = ((flags & 0x0F) << 4) | (case_nibble & 0x0F);
        buf
    }

    #[test]
    fn decode_airpods_pro_packet() {
        // left_broadcast=true: current (low nibble)=80% charging (flag 0x1), other=30%, case=70% charging (0x4)
        let data = sample_packet(0x2027, true, 8, 3, 7, 0b0101);
        let pkt = decode_proximity_packet(&data).expect("должен декодироваться пакет AirPods Pro");
        assert_eq!(pkt.model_name, "AirPods Pro 3");
        assert_eq!(pkt.left, Some(80));
        assert_eq!(pkt.right, Some(30));
        assert_eq!(pkt.case, Some(70));
        assert!(pkt.left_charging);
        assert!(!pkt.right_charging);
        assert!(pkt.case_charging);
    }

    #[test]
    fn decode_right_broadcast_packet() {
        // left_broadcast=false: вещает правый наушник (current=30%), левый неизвестен (0x0F)
        let data = sample_packet(0x2027, false, 3, 0x0F, 0x0F, 0);
        let pkt = decode_proximity_packet(&data).unwrap();
        assert_eq!(pkt.right, Some(30));
        assert_eq!(pkt.left, None);
    }

    #[test]
    fn tracker_preserves_case_longer_than_buds() {
        let mut tracker = AirPodsTracker::new();
        let paired = vec![PairedAirPods {
            key_id: "020000000001".to_string(),
            display_name: "AirPods Pro (тест)".to_string(),
            address: 0x0200_0000_0001,
            model_id: None,
            connected: true,
            hfp_percent: Some(30),
        }];

        // t = 0: вещает правый (30%), кейс 80%, левый в кейсе (0x0F)
        let pkt1 = sample_packet(0x2027, false, 3, 0x0F, 8, 0x00);
        assert!(tracker.ingest_advertisement(0x112233445566, -55, &pkt1, 1_000));

        // t = 5 мин: закрытый кейс давно замолчал, но его 80% всё ещё сохраняются!
        let snaps = tracker.snapshots(&paired, 301_000);
        assert_eq!(snaps.len(), 1);
        let details = snaps[0].airpods.as_ref().unwrap();
        assert_eq!(details.right.percent, Some(30));
        assert_eq!(details.left.percent, None);
        assert_eq!(details.case.percent, Some(80));
        assert_eq!(details.case.last_seen_secs, 300);

        // t = 15 мин: правый наушник истёк (TTL 10 мин), но HFP fallback и кейс (TTL 60 мин) работают
        let snaps_late = tracker.snapshots(&paired, 901_000);
        let details_late = snaps_late[0].airpods.as_ref().unwrap();
        assert_eq!(details_late.right.percent, None);
        assert_eq!(details_late.case.percent, Some(80));
        assert_eq!(snaps_late[0].percent, Some(30));
        assert!(details_late.hfp_fallback);
    }

    #[test]
    fn pro3_live_frame_and_no_battery_do_not_hide_a_connected_device() {
        let mut tracker = AirPodsTracker::new();
        let mut pair = PairedAirPods {
            key_id: "A".into(),
            address: 1,
            model_id: Some(0x2027),
            display_name: "Мои наушники".into(),
            connected: true,
            hfp_percent: None,
        };
        let first = tracker.snapshots(std::slice::from_ref(&pair), 0);
        assert_eq!(first[0].percent, None);
        assert!(!first[0].airpods.as_ref().unwrap().hfp_fallback);
        let mut bytes = [0u8; MIN_PACKET_LEN];
        bytes[..8].copy_from_slice(&[7, 25, 1, 0x27, 0x20, 0, 0xf7, 0x8f]);
        assert!(tracker.ingest_advertisement(77, -30, &bytes, 500));
        let snap = tracker.snapshots(std::slice::from_ref(&pair), 500);
        let ap = snap[0].airpods.as_ref().unwrap();
        assert_eq!(
            (ap.left.percent, ap.right.percent, ap.case.percent),
            (None, Some(70), None)
        );
        assert_eq!(ap.model_name, "AirPods Pro 3");
        bytes[6] = 0xff;
        bytes[7] = 0x45;
        tracker.ingest_advertisement(77, -30, &bytes, 900);
        let snap = tracker.snapshots(std::slice::from_ref(&pair), 601_000);
        assert_eq!(snap[0].percent, None);
        assert_eq!(snap[0].airpods.as_ref().unwrap().case.percent, Some(50));
        assert!(!snap[0].charging);
        pair.connected = false;
        assert!(tracker.snapshots(&[pair], 601_100).is_empty());
    }

    #[test]
    fn newly_identified_owner_reclaims_an_address_without_sharing_its_cache() {
        let mut tracker = AirPodsTracker::new();
        let a = PairedAirPods {
            key_id: "A".into(),
            display_name: "Уши".into(),
            address: 1,
            model_id: Some(0x2027),
            connected: true,
            hfp_percent: None,
        };
        let b = PairedAirPods {
            key_id: "B".into(),
            address: 77,
            ..a.clone()
        };
        let packet = sample_packet(0x2027, true, 9, 7, 4, 0);
        tracker.ingest_advertisement(77, -34, &packet, 0);
        assert_eq!(
            tracker.snapshots(std::slice::from_ref(&a), 1)[0].percent,
            Some(70)
        );
        let snapshots = tracker.snapshots(&[a, b], 2);
        assert_eq!(snapshots[0].percent, None);
        assert_eq!(snapshots[0].airpods.as_ref().unwrap().case.percent, None);
        assert_eq!(snapshots[1].percent, Some(70));
    }

    #[test]
    fn multiple_pairs_do_not_share_random_addresses_or_foreign_models() {
        let mut tracker = AirPodsTracker::new();
        let pair = |key: &str, address, model| PairedAirPods {
            key_id: key.into(),
            display_name: "AirPods".into(),
            address,
            model_id: Some(model),
            connected: true,
            hfp_percent: None,
        };
        let a = pair("A", 1, 0x2027);
        let b = pair("B", 2, 0x2027);
        let other = pair("C", 3, 0x2014);
        let packet = sample_packet(0x2027, true, 9, 7, 4, 0);
        tracker.ingest_advertisement(77, -34, &packet, 0);
        let snaps = tracker.snapshots(&[a.clone(), b.clone(), other.clone()], 5);
        assert!(snaps.iter().all(|d| d.percent.is_none()));
        tracker.ingest_advertisement(1, -55, &packet, 10);
        let snaps = tracker.snapshots(&[a, b, other], 15);
        assert_eq!(
            snaps.iter().map(|s| s.percent).collect::<Vec<_>>(),
            [Some(70), None, None]
        );
    }

    #[test]
    fn unchanged_level_resumes_after_gap_and_does_not_warn_from_cache() {
        let mut tracker = AirPodsTracker::new();
        let pair = [PairedAirPods {
            key_id: "A".into(),
            address: 1,
            model_id: None,
            display_name: "AirPods".into(),
            connected: true,
            hfp_percent: None,
        }];
        let packet = sample_packet(0x2027, false, 1, 0xf, 0xf, 0);
        tracker.ingest_advertisement(1, -55, &packet, 1);
        assert!(tracker.snapshots(&pair, 2)[0].is_low(15));
        assert!(!tracker.snapshots(&pair, 22_000)[0].is_low(15));
        assert!(tracker.ingest_advertisement(1, -55, &packet, 25_000));
        assert!(tracker.snapshots(&pair, 25_001)[0].is_low(15));
    }

    #[test]
    fn rejects_weak_signal_packets() {
        let mut tracker = AirPodsTracker::new();
        let pkt = sample_packet(0x200E, true, 9, 9, 9, 0);
        assert!(!tracker.ingest_advertisement(0xAAAA, -95, &pkt, 100));
    }

    #[test]
    fn switching_left_and_right_bud_updates_immediately() {
        let mut tracker = AirPodsTracker::new();
        let paired = vec![PairedAirPods {
            key_id: "020000000001".to_string(),
            display_name: "AirPods Pro (тест)".to_string(),
            address: 0x0200_0000_0001,
            model_id: None,
            connected: true,
            hfp_percent: None,
        }];

        // Был надет правый наушник (20%)
        let right_only = sample_packet(0x2027, false, 2, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -52, &right_only, 1_000));

        // Владелец поменял на левый (80%): первый пакет фиксирует пропажу правого
        let left_only_1 = sample_packet(0x2027, true, 8, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -52, &left_only_1, 2_000));

        // Сохраняем старый правый, но он больше не определяет текущий процент.
        assert!(!tracker.ingest_advertisement(0x1122, -52, &left_only_1, 6_500));
        let snaps = tracker.snapshots(&paired, 6_600);
        let ap = snaps[0].airpods.as_ref().unwrap();
        assert_eq!(ap.left.percent, Some(80));
        assert_eq!(ap.right.percent, Some(20));
        assert!(ap.right.cached);
        assert_eq!(snaps[0].percent, Some(80));
    }

    #[test]
    fn opening_case_updates_case_immediately() {
        let mut tracker = AirPodsTracker::new();
        let paired = vec![PairedAirPods {
            key_id: "020000000001".to_string(),
            display_name: "AirPods Pro (тест)".to_string(),
            address: 0x0200_0000_0001,
            model_id: None,
            connected: true,
            hfp_percent: None,
        }];

        let closed_case = sample_packet(0x2027, false, 2, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -55, &closed_case, 1_000));
        assert_eq!(
            tracker.snapshots(&paired, 1_100)[0]
                .airpods
                .as_ref()
                .unwrap()
                .case
                .percent,
            None
        );

        // Открыли кейс -> сразу показался заряд кейса 70% с зарядкой
        let opened_case = sample_packet(0x2027, false, 2, 0x0F, 7, 0b0100);
        assert!(tracker.ingest_advertisement(0x1122, -55, &opened_case, 2_000));
        let snaps = tracker.snapshots(&paired, 2_100);
        let case = &snaps[0].airpods.as_ref().unwrap().case;
        assert_eq!(case.percent, Some(70));
        assert!(case.charging);
    }

    #[test]
    fn rpa_rotation_preserves_cached_case_percent() {
        let mut tracker = AirPodsTracker::new();
        let paired = vec![PairedAirPods {
            key_id: "020000000001".to_string(),
            display_name: "AirPods Pro (тест)".to_string(),
            address: 0x0200_0000_0001,
            model_id: None,
            connected: true,
            hfp_percent: None,
        }];

        // t = 1s: кейс был открыт, заряд кейса 80%, левый 60%
        let pkt_open = sample_packet(0x2027, true, 6, 0x0F, 8, 0);
        assert!(tracker.ingest_advertisement(0x1111_0000_0001, -55, &pkt_open, 1_000));
        let snap1 = tracker.snapshots(&paired, 1_500);
        assert_eq!(snap1[0].airpods.as_ref().unwrap().case.percent, Some(80));

        // t = 15 минут: сменился BLE RPA-адрес, а закрытый кейс уже передаёт 0x0F (неизвестно)
        let pkt_rotated = sample_packet(0x2027, true, 5, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x2222_0000_0002, -52, &pkt_rotated, 900_000));
        let snap2 = tracker.snapshots(&paired, 900_500);
        let details = snap2[0].airpods.as_ref().unwrap();
        assert_eq!(details.left.percent, Some(50));
        assert_eq!(details.case.percent, Some(80));
        assert_eq!(details.case.last_seen_secs, 899);
    }

    #[test]
    fn has_fresh_ble_checks_connected_devices() {
        let mut tracker = AirPodsTracker::new();
        let disconnected = vec![PairedAirPods {
            key_id: "AA".to_string(),
            display_name: "AirPods".to_string(),
            address: 0xAA,
            model_id: None,
            connected: false,
            hfp_percent: None,
        }];
        assert!(tracker.has_fresh_ble_for_all(&disconnected, 1_000, 5_000));

        let connected = vec![PairedAirPods {
            key_id: "AA".to_string(),
            display_name: "AirPods".to_string(),
            address: 0xAA,
            model_id: None,
            connected: true,
            hfp_percent: None,
        }];
        assert!(!tracker.has_fresh_ble_for_all(&connected, 1_000, 5_000));

        let missing = sample_packet(0x2027, false, 0xf, 0xf, 0xf, 0);
        tracker.ingest_advertisement(0x9999, -50, &missing, 1_050);
        assert!(!tracker.has_fresh_ble_for_all(&connected, 1_051, 5_000));
        let pkt = sample_packet(0x2027, false, 4, 0x0F, 0x0F, 0);
        tracker.ingest_advertisement(0x9999, -50, &pkt, 1_100);
        assert!(tracker.has_fresh_ble_for_all(&connected, 2_000, 5_000));
        assert!(!tracker.has_fresh_ble_for_all(&connected, 10_000, 5_000));
    }

    #[test]
    fn filters_non_airpods_apple_packets() {
        // Пакеты iPhone Nearby Info (0x10) и Find My (0x12) не должны запускать Bluetooth-пробы AirPods.
        let iphone_nearby = [0x10u8; 27];
        let find_my = [0x12u8; 27];
        assert!(!is_proximity_pairing_packet(&iphone_nearby));
        assert!(!is_proximity_pairing_packet(&find_my));
        assert!(!is_proximity_pairing_packet(&[0x07u8; 16]));

        let airpods_pkt = sample_packet(0x2027, true, 8, 7, 9, 0);
        assert!(is_proximity_pairing_packet(&airpods_pkt));
    }
}
