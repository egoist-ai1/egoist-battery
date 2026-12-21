//! Драйвер Logitech HID++ с кэшированием индексов фич и корректной обработкой сна.

use crate::hid::{hid_product_name, HidCollection, HidDevice, PollContext};
use battery_core::logitech::{
    is_sleep_error, kind_from_hidpp_type, parse_hidpp10_register, parse_hidpp20_feature,
    ParsedBattery, FEATURE_ADC_MEASUREMENT, FEATURE_BATTERY_STATUS, FEATURE_BATTERY_VOLTAGE,
    FEATURE_DEVICE_NAME, FEATURE_ROOT, FEATURE_UNIFIED_BATTERY,
};
use battery_core::model::{guess_kind_from_name, ConnectionKind, DeviceKind, DeviceSnapshot};
use std::collections::HashMap;
use std::time::Instant;

const SW_ID: u8 = 0x0D;
const PING_MARKER: u8 = 0x5A;

#[derive(Debug, Default, Clone)]
struct CachedDeviceMeta {
    name: Option<String>,
    kind: Option<DeviceKind>,
    features: HashMap<u16, Option<u8>>,
    is_hidpp10: Option<bool>,
    absent_skips_left: u8,
}

/// Кэш протокола HID++, живущий между циклами опроса, чтобы не опрашивать Root Feature заново.
#[derive(Debug, Default)]
pub struct LogitechCache {
    devices: HashMap<(u16, u8), CachedDeviceMeta>,
}

impl LogitechCache {
    /// Сбрасывает пропуск пустых слотов ресивера (например, при переподключении USB или ручном обновлении).
    pub fn invalidate_absent_slots(&mut self) {
        for meta in self.devices.values_mut() {
            meta.absent_skips_left = 0;
        }
    }
}

struct HidppTransport {
    short_dev: Option<HidDevice>,
    long_dev: Option<HidDevice>,
}

enum Reply {
    Ok(Vec<u8>),
    Error(u8),
    Timeout,
}

impl HidppTransport {
    fn open(short_c: Option<&HidCollection>, long_c: Option<&HidCollection>) -> Option<Self> {
        let short_dev = short_c.and_then(HidDevice::open_rw);
        let long_dev = long_c.and_then(HidDevice::open_rw);
        if short_dev.is_none() && long_dev.is_none() {
            return None;
        }
        Some(Self { short_dev, long_dev })
    }

    fn request(
        &self,
        idx: u8,
        b2: u8,
        b3: u8,
        params: &[u8],
        force_short: bool,
        timeout_ms: u64,
    ) -> Reply {
        let use_long = self.long_dev.is_some() && !force_short;
        let writer = if use_long {
            self.long_dev.as_ref()
        } else {
            self.short_dev.as_ref()
        };
        let Some(writer) = writer else {
            return Reply::Timeout;
        };

        let mut msg = vec![0u8; if use_long { 20 } else { 7 }];
        msg[0] = if use_long { 0x11 } else { 0x10 };
        msg[1] = idx;
        msg[2] = b2;
        msg[3] = b3;
        let copy_len = params.len().min(msg.len() - 4);
        msg[4..4 + copy_len].copy_from_slice(&params[..copy_len]);

        if !writer.write(&msg, 250) {
            return Reply::Timeout;
        }

        let start = Instant::now();
        while start.elapsed().as_millis() < timeout_ms as u128 {
            for dev in [self.long_dev.as_ref(), self.short_dev.as_ref()]
                .into_iter()
                .flatten()
            {
                let Some(r) = dev.read(15) else { continue };
                if r.len() < 7 || (r[0] != 0x10 && r[0] != 0x11) || r[1] != idx {
                    continue;
                }
                if r[2] == b2 && r[3] == b3 {
                    return Reply::Ok(r[4..].to_vec());
                }
                if (r[2] == 0xFF || r[2] == 0x8F) && r[3] == b2 && r[4] == b3 {
                    return Reply::Error(r[5]);
                }
            }
        }
        Reply::Timeout
    }

    fn call(&self, idx: u8, feature_idx: u8, func: u8, params: &[u8]) -> Result<Vec<u8>, Option<u8>> {
        match self.request(idx, feature_idx, (func << 4) | SW_ID, params, false, 450) {
            Reply::Ok(p) => Ok(p),
            Reply::Error(e) => Err(Some(e)),
            Reply::Timeout => Err(None),
        }
    }

    fn cached_feature_index(
        &self,
        cache: &mut CachedDeviceMeta,
        idx: u8,
        feature_id: u16,
    ) -> Option<u8> {
        if let Some(&cached) = cache.features.get(&feature_id) {
            return cached;
        }
        let hi = (feature_id >> 8) as u8;
        let lo = (feature_id & 0xFF) as u8;
        let resolved = match self.call(idx, FEATURE_ROOT as u8, 0, &[hi, lo]) {
            Ok(p) if !p.is_empty() && p[0] != 0 => Some(p[0]),
            Ok(_) => None,
            Err(_) => return None, // При временном сне не кэшируем отсутствие фичи!
        };
        cache.features.insert(feature_id, resolved);
        resolved
    }
}

pub fn poll_logitech(ctx: &mut PollContext, cache: &mut LogitechCache) {
    let products = ctx.products(0x046D);
    for (vid, pid) in products {
        let shorts = ctx.find(vid, pid, |c| {
            c.page() == 0xFF00 && c.usage() == 0x0001 && c.out_len() == 7
        });
        let longs = ctx.find(vid, pid, |c| {
            ((c.page() == 0xFF00 && c.usage() == 0x0002)
                || (c.page() == 0xFF43 && c.usage() == 0x0202))
                && c.out_len() == 20
        });
        if shorts.is_empty() && longs.is_empty() {
            continue;
        }
        let Some(transport) =
            HidppTransport::open(shorts.first().copied(), longs.first().copied())
        else {
            continue;
        };

        let ref_coll = longs.first().or_else(|| shorts.first()).copied().unwrap();
        let product = hid_product_name(ref_coll);
        let is_receiver = product.contains("Receiver") || product.contains("LIGHTSPEED");
        let is_headset_page = longs.first().is_some_and(|c| c.page() == 0xFF43);

        let indices: Vec<u8> = if !is_receiver
            && matches!(
                transport.request(0xFF, 0x00, 0x10 | SW_ID, &[0, 0, PING_MARKER], false, 300),
                Reply::Ok(ref p) if p.len() >= 3 && p[0] >= 2
            ) {
            vec![0xFF]
        } else {
            vec![1, 2, 3, 4, 5, 6]
        };

        let cold_start = indices.first() == Some(&1) && !cache.devices.contains_key(&(pid, 1));
        let mut any = false;
        for idx in indices {
            let meta = cache.devices.entry((pid, idx)).or_default();
            if idx > 1 && meta.absent_skips_left > 0 {
                meta.absent_skips_left -= 1;
                continue;
            }
            if let Some(snap) = poll_single_slot(
                &transport,
                pid,
                idx,
                &product,
                is_headset_page,
                meta,
            ) {
                ctx.push_unclaimed(snap);
                any = true;
            }
        }
        // После простоя первый GET может только разбудить мышь. Повторяем один раз при запуске.
        if cold_start && !any {
            let meta = cache.devices.entry((pid, 1)).or_default();
            if let Some(snap) = poll_single_slot(&transport, pid, 1, &product, is_headset_page, meta) {
                ctx.push_unclaimed(snap);
                any = true;
            }
        }
        if any {
            ctx.claim(vid, pid);
        }
    }
}

fn poll_single_slot(
    h: &HidppTransport,
    pid: u16,
    idx: u8,
    product: &str,
    is_headset_page: bool,
    meta: &mut CachedDeviceMeta,
) -> Option<DeviceSnapshot> {
    let unknown = meta.name.is_none() && meta.features.is_empty() && meta.is_hidpp10.is_none();
    let ping_timeout_ms = if unknown && (2..=6).contains(&idx) { 75 } else { 300 };
    let ping = h.request(
        idx,
        0x00,
        0x10 | SW_ID,
        &[0, 0, PING_MARKER],
        false,
        ping_timeout_ms,
    );

    let mut asleep = false;
    let mut parsed: Option<ParsedBattery> = None;

    match ping {
        Reply::Ok(p) if p.len() >= 3 && p[0] >= 2 => {
            meta.absent_skips_left = 0;
            meta.is_hidpp10 = Some(false);
            if meta.name.is_none() {
                read_name_and_type_20(h, idx, meta);
            }
            match read_battery_20(h, idx, pid, meta) {
                Ok(b) => parsed = b,
                Err(true) => asleep = true,
                Err(false) => {}
            }
        }
        Reply::Error(0x01) => {
            meta.absent_skips_left = 0;
            meta.is_hidpp10 = Some(true);
            parsed = read_battery_10(h, idx);
        }
        Reply::Error(err)
            if is_sleep_error(err) && (meta.name.is_some() || !meta.features.is_empty()) =>
        {
            // Мышь на ресивере заснула — если мы уже знаем её имя/кэш, сообщаем asleep = true,
            // чтобы poller сохранил последний известный заряд!
            asleep = true;
        }
        Reply::Timeout
            if meta.name.is_some() || !meta.features.is_empty() || meta.is_hidpp10.is_some() =>
        {
            // Кратковременный таймаут опроса уже известного устройства трактуем как сон без флаппинга.
            asleep = true;
        }
        Reply::Error(0x08 | 0x09) | Reply::Timeout if unknown && idx > 1 => {
            meta.absent_skips_left = 3;
            return None;
        }
        _ => return None,
    }

    if !asleep && parsed.is_none() {
        return None;
    }

    let name = meta.name.clone().unwrap_or_else(|| {
        if idx == 0xFF && !product.is_empty() {
            product.to_string()
        } else {
            "Устройство Logitech".to_string()
        }
    });

    let mut kind = meta
        .kind
        .filter(|&k| k != DeviceKind::Other)
        .unwrap_or_else(|| guess_kind_from_name(&name));
    if kind == DeviceKind::Other && is_headset_page {
        kind = DeviceKind::Headset;
    }

    let connection = if idx == 0xFF {
        ConnectionKind::Usb
    } else if name.to_lowercase().contains("lightspeed") {
        ConnectionKind::Lightspeed
    } else {
        ConnectionKind::Wireless24Ghz
    };

    let b = parsed.unwrap_or(ParsedBattery {
        percent: None,
        level_text: None,
        charging: false,
        millivolts: None,
        accuracy: battery_core::BatteryAccuracy::Exact,
    });

    Some(DeviceSnapshot {
        key: format!("logi:{pid:04X}:{idx}"),
        name,
        kind,
        connection,
        percent: b.percent,
        level_text: b.level_text,
        accuracy: b.accuracy,
        charging: b.charging,
        asleep,
        connected: true,
        millivolts: b.millivolts,
        updated_age_secs: 0,
        airpods: None,
        hidden: false,
    })
}

fn read_name_and_type_20(h: &HidppTransport, idx: u8, meta: &mut CachedDeviceMeta) {
    let Some(f) = h.cached_feature_index(meta, idx, FEATURE_DEVICE_NAME) else {
        return;
    };
    if let Ok(p) = h.call(idx, f, 0, &[]) {
        if let Some(&len_byte) = p.first() {
            let target_len = len_byte as usize;
            let mut raw_name = Vec::with_capacity(target_len);
            while raw_name.len() < target_len {
                let Ok(chunk) = h.call(idx, f, 1, &[raw_name.len() as u8]) else {
                    break;
                };
                let before = raw_name.len();
                for &b in &chunk {
                    if raw_name.len() >= target_len || b == 0 {
                        break;
                    }
                    raw_name.push(b);
                }
                if raw_name.len() == before {
                    break;
                }
            }
            if !raw_name.is_empty() {
                let text = String::from_utf8_lossy(&raw_name).trim().to_string();
                let full = if text.starts_with("Logitech")
                    || text.starts_with("G ")
                    || text.starts_with("MX")
                {
                    text
                } else {
                    format!("Logitech {text}")
                };
                meta.name = Some(full);
            }
        }
    }
    if let Ok(p) = h.call(idx, f, 2, &[]) {
        if let Some(&t) = p.first() {
            meta.kind = Some(kind_from_hidpp_type(t));
        }
    }
}

fn read_battery_20(
    h: &HidppTransport,
    idx: u8,
    pid: u16,
    meta: &mut CachedDeviceMeta,
) -> Result<Option<ParsedBattery>, bool> {
    for (feature_id, func) in [
        (FEATURE_UNIFIED_BATTERY, 1u8),
        (FEATURE_BATTERY_STATUS, 0u8),
        (FEATURE_BATTERY_VOLTAGE, 0u8),
        (FEATURE_ADC_MEASUREMENT, 0u8),
    ] {
        let Some(f) = h.cached_feature_index(meta, idx, feature_id) else {
            continue;
        };
        match h.call(idx, f, func, &[]) {
            Ok(p) => {
                let mut res = parse_hidpp20_feature(feature_id, pid, &p);
                // Если заряд получен из 0x1004 / 0x1000, пробуем дополнительно прочитать мВ из 0x1001 (если поддерживается).
                if let Some(ref mut bat) = res {
                    if bat.millivolts.is_none()
                        && matches!(feature_id, FEATURE_UNIFIED_BATTERY | FEATURE_BATTERY_STATUS)
                    {
                        if let Some(fv) =
                            h.cached_feature_index(meta, idx, FEATURE_BATTERY_VOLTAGE)
                        {
                            if let Ok(vp) = h.call(idx, fv, 0, &[]) {
                                if let Some(vbat) =
                                    parse_hidpp20_feature(FEATURE_BATTERY_VOLTAGE, pid, &vp)
                                {
                                    bat.millivolts = vbat.millivolts;
                                }
                            }
                        }
                    }
                }
                return Ok(res);
            }
            Err(Some(e)) if is_sleep_error(e) => return Err(true),
            Err(_) => {}
        }
    }
    Ok(None)
}

fn read_battery_10(h: &HidppTransport, idx: u8) -> Option<ParsedBattery> {
    for reg in [0x0Du8, 0x07u8] {
        if let Reply::Ok(p) = h.request(idx, 0x81, reg, &[], true, 400) {
            if let Some(parsed) = parse_hidpp10_register(reg, &p) {
                return Some(parsed);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{CachedDeviceMeta, LogitechCache};

    #[test]
    fn invalidate_absent_slots_clears_skip_counters() {
        let mut cache = LogitechCache::default();
        cache.devices.insert(
            (0xC53F, 2),
            CachedDeviceMeta {
                absent_skips_left: 12,
                ..Default::default()
            },
        );
        cache.devices.insert(
            (0xC53F, 3),
            CachedDeviceMeta {
                absent_skips_left: 5,
                ..Default::default()
            },
        );
        cache.invalidate_absent_slots();
        assert_eq!(cache.devices[&(0xC53F, 2)].absent_skips_left, 0);
        assert_eq!(cache.devices[&(0xC53F, 3)].absent_skips_left, 0);
    }
}
