//! Декодирование Apple BLE Proximity Pairing (Company ID `0x004C`) и трекинг состояния AirPods.
//!
//! Особенность протокола Apple: закрытый кейс прекращает вещать через ~10 секунд, а наушник внутри
//! закрытого кейса не передаётся, когда активен второй наушник. Чтобы не терять информацию сразу,
//! применяются раздельные TTL: 10 минут для наушников и 60 минут для кейса с честной меткой возраста.

use crate::model::{AirPodsDetails, AirPodsPart, BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};
use std::collections::BTreeMap;

/// Идентификатор компании Apple в BLE Manufacturer Data.
pub const APPLE_COMPANY_ID: u16 = 0x004C;

/// Сроки жизни и фильтрации BLE-пакетов AirPods (в миллисекундах).
const PACKET_TYPE_PROXIMITY_PAIRING: u8 = 0x07;
const PACKET_LEN_PROXIMITY: u8 = 0x19;
pub const MIN_PACKET_LEN: usize = 27;
pub const MIN_RSSI_DBM: i16 = -85;
const BUD_FRESH_MS: u64 = 90_000;
const BUD_ABSENT_CLEAR_MS: u64 = 4_000;
const BUD_EXPIRE_MS: u64 = 600_000;
const CASE_EXPIRE_MS: u64 = 3_600_000;
const AMBIGUITY_WINDOW_MS: u64 = 15_000;
const MIN_RSSI_MARGIN_DBM: i16 = 10;

/// Информация об одном спаренном/подключённом устройстве AirPods со стороны ОС.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedAirPods {
    pub key_id: String,
    pub display_name: String,
    pub address: u64,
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
    is_headphone_single: bool,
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
        0x2024 | 0x2027 => "AirPods Pro (2 USB-C)",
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
    if data[0] != PACKET_TYPE_PROXIMITY_PAIRING || data[1] != PACKET_LEN_PROXIMITY || data[2] != 0x01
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
            is_headphone_single: true,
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
        left_charging: if left_broadcast { current_charging } else { other_charging },
        right_charging: if left_broadcast { other_charging } else { current_charging },
        case_charging: (data[7] & 0x40) != 0,
        is_headphone_single: false,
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
    missing_since_ms: Option<u64>,
}

impl CachedComponent {
    fn update_bud(&mut self, percent: Option<u8>, charging: bool, other_present: bool, now_ms: u64) -> bool {
        if let Some(p) = percent {
            let changed = self.percent != Some(p) || self.charging != charging;
            self.percent = Some(p);
            self.charging = charging;
            self.updated_ms = now_ms;
            self.missing_since_ms = None;
            return changed;
        }

        // Если второй наушник активно вещает, а этот пропал дольше чем на 4 с — значит он убран в кейс.
        if other_present && self.percent.is_some() {
            let start = *self.missing_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(start) >= BUD_ABSENT_CLEAR_MS {
                self.percent = None;
                self.charging = false;
                self.missing_since_ms = None;
                return true;
            }
        }
        false
    }

    fn update_case(&mut self, percent: Option<u8>, charging: bool, now_ms: u64) -> bool {
        if let Some(p) = percent {
            let changed = self.percent != Some(p) || self.charging != charging;
            self.percent = Some(p);
            self.charging = charging;
            self.updated_ms = now_ms;
            self.missing_since_ms = None;
            return changed;
        }
        false
    }

    fn as_part(&self, now_ms: u64, ttl_ms: u64) -> AirPodsPart {
        if let Some(p) = self.percent {
            let age_ms = now_ms.saturating_sub(self.updated_ms);
            if age_ms <= ttl_ms {
                return AirPodsPart {
                    percent: Some(p),
                    charging: self.charging,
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
        }
    }
}

#[derive(Debug, Clone)]
struct BleCandidate {
    ble_addr: u64,
    rssi: i16,
    last_packet_ms: u64,
    model_id: u16,
    model_name: String,
    is_headphone_single: bool,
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

        let entry = self.candidates.entry(ble_addr).or_insert_with(|| BleCandidate {
            ble_addr,
            rssi,
            last_packet_ms: now_ms,
            model_id: pkt.model_id,
            model_name: pkt.model_name.to_string(),
            is_headphone_single: pkt.is_headphone_single,
            left: CachedComponent::default(),
            right: CachedComponent::default(),
            case: CachedComponent::default(),
        });

        let model_changed = entry.model_id != pkt.model_id;
        entry.rssi = rssi;
        entry.last_packet_ms = now_ms;
        entry.model_id = pkt.model_id;
        entry.model_name = pkt.model_name.to_string();
        entry.is_headphone_single = pkt.is_headphone_single;

        let left_changed = entry
            .left
            .update_bud(pkt.left, pkt.left_charging, pkt.right.is_some(), now_ms);
        let right_changed = entry
            .right
            .update_bud(pkt.right, pkt.right_charging, pkt.left.is_some(), now_ms);
        let case_changed = entry.case.update_case(pkt.case, pkt.case_charging, now_ms);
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
        let total = paired.len();
        for dev in paired {
            if !dev.connected {
                continue;
            }
            let Some(cand) = self.select_candidate(&dev.key_id, total, now_ms) else {
                return false;
            };
            if now_ms.saturating_sub(cand.last_packet_ms) > max_age_ms {
                return false;
            }
        }
        true
    }

    /// Формирует актуальные снимки `DeviceSnapshot` для подключённых AirPods.
    pub fn snapshots(&mut self, paired: &[PairedAirPods], now_ms: u64) -> Vec<DeviceSnapshot> {
        let mut out = Vec::new();
        for dev in paired {
            if !dev.connected {
                self.preferred_ble_by_device.remove(&dev.key_id);
                continue;
            }
            if let Some(snap) = self.build_device_snapshot(dev, paired.len(), now_ms) {
                out.push(snap);
            }
        }
        out
    }

    fn build_device_snapshot(
        &mut self,
        dev: &PairedAirPods,
        total_paired_count: usize,
        now_ms: u64,
    ) -> Option<DeviceSnapshot> {
        let candidate = self.select_candidate(&dev.key_id, total_paired_count, now_ms);

        if let Some(c) = candidate {
            let left = c.left.as_part(now_ms, BUD_EXPIRE_MS);
            let right = c.right.as_part(now_ms, BUD_EXPIRE_MS);
            let case = c.case.as_part(now_ms, CASE_EXPIRE_MS);

            let mut active_buds = Vec::new();
            if let Some(p) = left.percent {
                if left.last_seen_secs * 1000 <= BUD_FRESH_MS || right.percent.is_none() {
                    active_buds.push(p);
                }
            }
            if let Some(p) = right.percent {
                if right.last_seen_secs * 1000 <= BUD_FRESH_MS || left.percent.is_none() {
                    active_buds.push(p);
                }
            }

            let ble_percent = active_buds.into_iter().min();
            let (percent, accuracy, hfp_fallback) = match (ble_percent, dev.hfp_percent) {
                (Some(p), _) => (Some(p), BatteryAccuracy::CoarseStep10, false),
                (None, Some(hfp)) => (Some(hfp), BatteryAccuracy::CoarseStep10, true),
                (None, None) => (case.percent, BatteryAccuracy::CoarseStep10, false),
            };

            let any_bud_charging = (left.percent.is_some() && left.charging)
                || (right.percent.is_some() && right.charging)
                || (left.percent.is_none() && right.percent.is_none() && case.charging);

            let updated_age_secs = now_ms.saturating_sub(c.last_packet_ms) / 1000;

            return Some(DeviceSnapshot {
                key: format!("airpods:{}", dev.key_id),
                name: dev.display_name.clone(),
                kind: if c.is_headphone_single {
                    DeviceKind::Headset
                } else {
                    DeviceKind::Earbuds
                },
                connection: if hfp_fallback {
                    ConnectionKind::Bluetooth
                } else {
                    ConnectionKind::BluetoothLe
                },
                percent,
                level_text: None,
                accuracy,
                charging: any_bud_charging,
                asleep: false,
                connected: true,
                millivolts: None,
                updated_age_secs,
                airpods: (!c.is_headphone_single).then_some(AirPodsDetails {
                    left,
                    right,
                    case,
                    model_name: c.model_name.clone(),
                    rssi: c.rssi,
                    hfp_fallback,
                }),
                hidden: false,
            });
        }

        dev.hfp_percent.map(|hfp| DeviceSnapshot {
            key: format!("airpods:{}", dev.key_id),
            name: dev.display_name.clone(),
            kind: DeviceKind::Earbuds,
            connection: ConnectionKind::Bluetooth,
            percent: Some(hfp),
            level_text: None,
            accuracy: BatteryAccuracy::CoarseStep10,
            charging: false,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs: 0,
            airpods: Some(AirPodsDetails {
                left: AirPodsPart::default(),
                right: AirPodsPart::default(),
                case: AirPodsPart::default(),
                model_name: "AirPods (HFP)".to_string(),
                rssi: 0,
                hfp_fallback: true,
            }),
            hidden: false,
        })
    }

    fn select_candidate(
        &mut self,
        key_id: &str,
        total_paired_count: usize,
        now_ms: u64,
    ) -> Option<BleCandidate> {
        let mut active: Vec<&BleCandidate> = self
            .candidates
            .values()
            .filter(|c| now_ms.saturating_sub(c.last_packet_ms) <= CASE_EXPIRE_MS)
            .collect();

        if active.is_empty() {
            return None;
        }

        if active.len() == 1 && total_paired_count <= 1 {
            let chosen_addr = active[0].ble_addr;
            self.promote_candidate_for_device(key_id, chosen_addr, now_ms);
            return self.candidates.get(&chosen_addr).cloned();
        }

        if let Some(&preferred_addr) = self.preferred_ble_by_device.get(key_id) {
            if let Some(c) = active.iter().find(|c| c.ble_addr == preferred_addr) {
                if now_ms.saturating_sub(c.last_packet_ms) <= BUD_FRESH_MS {
                    return Some((*c).clone());
                }
            }
        }

        active.retain(|c| now_ms.saturating_sub(c.last_packet_ms) <= AMBIGUITY_WINDOW_MS);
        active.sort_by_key(|a| std::cmp::Reverse(a.rssi));

        let best = active.first().copied()?;
        if let Some(second) = active.get(1).copied() {
            if best.rssi - second.rssi < MIN_RSSI_MARGIN_DBM {
                if let Some(&pref) = self.preferred_ble_by_device.get(key_id) {
                    if let Some(c) = self.candidates.get(&pref) {
                        return Some(c.clone());
                    }
                }
            }
        }

        let chosen_addr = best.ble_addr;
        self.promote_candidate_for_device(key_id, chosen_addr, now_ms);
        self.candidates.get(&chosen_addr).cloned()
    }

    /// При смене случайного BLE RPA-адреса переносит неистёкший кэш кейса (и наушников) со старого адреса.
    fn promote_candidate_for_device(&mut self, key_id: &str, new_addr: u64, now_ms: u64) {
        let old_addr = self.preferred_ble_by_device.insert(key_id.to_string(), new_addr);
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
        curr.case.carry_over_from(&prev.case, now_ms, CASE_EXPIRE_MS);
        curr.left.carry_over_from(&prev.left, now_ms, BUD_EXPIRE_MS);
        curr.right.carry_over_from(&prev.right, now_ms, BUD_EXPIRE_MS);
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
        assert_eq!(pkt.model_name, "AirPods Pro (2 USB-C)");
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
            key_id: "F8D3F09EEF3E".to_string(),
            display_name: "AirPods Pro (Я)".to_string(),
            address: 0xF8D3F09EEF3E,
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
    fn rejects_weak_signal_packets() {
        let mut tracker = AirPodsTracker::new();
        let pkt = sample_packet(0x200E, true, 9, 9, 9, 0);
        assert!(!tracker.ingest_advertisement(0xAAAA, -95, &pkt, 100));
    }

    #[test]
    fn switching_left_and_right_bud_updates_immediately() {
        let mut tracker = AirPodsTracker::new();
        let paired = vec![PairedAirPods {
            key_id: "F8D3F09EEF3E".to_string(),
            display_name: "AirPods Pro (Я)".to_string(),
            address: 0xF8D3F09EEF3E,
            connected: true,
            hfp_percent: None,
        }];

        // Был надет правый наушник (20%)
        let right_only = sample_packet(0x2027, false, 2, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -52, &right_only, 1_000));

        // Владелец поменял на левый (80%): первый пакет фиксирует пропажу правого
        let left_only_1 = sample_packet(0x2027, true, 8, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -52, &left_only_1, 2_000));

        // Через >4 секунды правый должен автоматически сброситься (убран в кейс), остаётся только левый 80%!
        let left_only_2 = sample_packet(0x2027, true, 8, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -52, &left_only_2, 6_500));

        let snaps = tracker.snapshots(&paired, 6_600);
        let ap = snaps[0].airpods.as_ref().unwrap();
        assert_eq!(ap.left.percent, Some(80));
        assert_eq!(ap.right.percent, None);
        assert_eq!(snaps[0].percent, Some(80));
    }

    #[test]
    fn opening_case_updates_case_immediately() {
        let mut tracker = AirPodsTracker::new();
        let paired = vec![PairedAirPods {
            key_id: "F8D3F09EEF3E".to_string(),
            display_name: "AirPods Pro (Я)".to_string(),
            address: 0xF8D3F09EEF3E,
            connected: true,
            hfp_percent: None,
        }];

        let closed_case = sample_packet(0x2027, false, 2, 0x0F, 0x0F, 0);
        assert!(tracker.ingest_advertisement(0x1122, -55, &closed_case, 1_000));
        assert_eq!(tracker.snapshots(&paired, 1_100)[0].airpods.as_ref().unwrap().case.percent, None);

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
            key_id: "F8D3F09EEF3E".to_string(),
            display_name: "AirPods Pro (Я)".to_string(),
            address: 0xF8D3F09EEF3E,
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
            connected: false,
            hfp_percent: None,
        }];
        assert!(tracker.has_fresh_ble_for_all(&disconnected, 1_000, 5_000));

        let connected = vec![PairedAirPods {
            key_id: "AA".to_string(),
            display_name: "AirPods".to_string(),
            address: 0xAA,
            connected: true,
            hfp_percent: None,
        }];
        assert!(!tracker.has_fresh_ble_for_all(&connected, 1_000, 5_000));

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
