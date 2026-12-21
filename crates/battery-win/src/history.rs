//! История наблюдений в существующем кольцевом журнале. Идентификаторы остаются в памяти.
use crate::logging::{log_line, log_path};
use battery_core::{model::AirPodsPart, DeviceSnapshot};
use std::collections::BTreeMap;
use windows::Win32::System::SystemInformation::GetLocalTime;

#[derive(Default)]
pub(crate) struct History {
    previous: BTreeMap<String, (String, String)>,
    started: bool,
}

#[derive(Debug, Clone)]
pub struct HistoryRow {
    pub time: String,
    pub name: String,
    pub detail: String,
}

fn status(d: &DeviceSnapshot) -> String {
    let source = if d.airpods.as_ref().is_some_and(|ap| ap.hfp_fallback) {
        "HFP"
    } else {
        d.connection.label_ru()
    };
    if let Some(ap) = &d.airpods {
        if [&ap.left, &ap.right, &ap.case]
            .iter()
            .any(|p| p.percent.is_some())
        {
            let part = |p: &AirPodsPart| match p.percent {
                Some(v) if p.cached => format!("{v}%*"),
                Some(v) if p.charging => format!("{v}%+"),
                Some(v) => format!("{v}%"),
                None => "—".into(),
            };
            let via = if ap.hfp_fallback {
                format!("HFP {}", d.short_percent_text())
            } else {
                "BLE".into()
            };
            return format!(
                "Л {}   П {}   Кейс {} · {via}",
                part(&ap.left),
                part(&ap.right),
                part(&ap.case)
            );
        }
    }
    let level = if d.percent.is_none() && d.level_text.is_none() {
        "нет данных".to_owned()
    } else {
        d.short_percent_text()
    };
    let state = if d.asleep {
        " · сон"
    } else if d.battery_cached() {
        " · сохранено"
    } else if d.charging {
        " · зарядка"
    } else {
        ""
    };
    format!("{level} · {source}{state}")
}

impl History {
    fn update(&mut self, devices: &[DeviceSnapshot], mut emit: impl FnMut(&str, &str)) {
        let mut next = BTreeMap::new();
        for d in devices {
            let value = status(d);
            let old = self.previous.remove(&d.key);
            match old {
                None if self.started => emit(&d.name, &format!("Появилось · {value}")),
                Some((name, text)) if name == d.name && text == value => {}
                _ => emit(&d.name, &value),
            }
            next.insert(d.key.clone(), (d.name.clone(), value));
        }
        for (name, _) in self.previous.values() {
            // Пропуск опроса сам по себе не доказывает разрыв радиосвязи.
            emit(name, "Пропало из списка");
        }
        self.previous = next;
        self.started = true;
    }

    pub fn record(&mut self, devices: &[DeviceSnapshot]) {
        self.update(devices, |name, detail| {
            let t = unsafe { GetLocalTime() };
            let name = name.replace(['\t', '\r', '\n'], " ");
            log_line(&format!(
                "Событие\t{:02}.{:02} {:02}:{:02}:{:02}\t{name}\t{detail}",
                t.wDay, t.wMonth, t.wHour, t.wMinute, t.wSecond
            ));
        });
    }
}

fn parse_row(line: &str) -> Option<HistoryRow> {
    let (_, event) = line.split_once("] Событие\t")?;
    let (time, data) = event.split_once('\t')?;
    let (name, detail) = data.split_once('\t')?;
    if time.len() != 14 || name.is_empty() || detail.is_empty() {
        return None;
    }
    Some(HistoryRow {
        time: time.into(),
        name: name.into(),
        detail: detail.into(),
    })
}

pub fn recent_history() -> Vec<HistoryRow> {
    let _guard = crate::logging::LOG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let path = log_path();
    let mut active = std::fs::read_to_string(&path).unwrap_or_default();
    let mut rows: Vec<_> = active
        .lines()
        .rev()
        .filter_map(parse_row)
        .take(100)
        .collect();
    if rows.len() < 100 {
        let older = std::fs::read_to_string(path.with_extension("log.old")).unwrap_or_default();
        // CLI и виджет живут в разных процессах. При ротации активный журнал стал архивом.
        if !active.is_empty() && older.starts_with(&active) {
            active = std::fs::read_to_string(&path).unwrap_or_default();
            rows = active
                .lines()
                .rev()
                .filter_map(parse_row)
                .take(100)
                .collect();
        }
        rows.extend(
            older
                .lines()
                .rev()
                .filter_map(parse_row)
                .take(100 - rows.len()),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use battery_core::airpods::{AirPodsTracker, PairedAirPods};

    #[test]
    fn missing_data_change_drop_return_and_restart_are_distinct() {
        let paired = [PairedAirPods {
            key_id: "device".into(),
            display_name: "Уши".into(),
            address: 1,
            model_id: Some(0x2027),
            connected: true,
            hfp_percent: None,
        }];
        let mut tracker = AirPodsTracker::new();
        let mut history = History::default();
        let mut rows = Vec::new();
        let mut feed =
            |devices: &[DeviceSnapshot]| history.update(devices, |_, d| rows.push(d.to_owned()));
        feed(&tracker.snapshots(&paired, 0));
        let mut bytes = [0; 27];
        bytes[..8].copy_from_slice(&[7, 25, 1, 0x27, 0x20, 0, 0x57, 4]);
        tracker.ingest_advertisement(1, -30, &bytes, 100);
        feed(&tracker.snapshots(&paired, 200));
        feed(&tracker.snapshots(&paired, 500));
        bytes[6] = 0x50;
        tracker.ingest_advertisement(1, -30, &bytes, 600);
        feed(&tracker.snapshots(&paired, 700));
        feed(&[]);
        feed(&tracker.snapshots(&paired, 900));
        assert_eq!(rows.len(), 5);
        assert!(rows[0].contains("нет данных"));
        assert!(rows[1].contains("Л 50%   П 70%   Кейс 40%"));
        assert!(rows[2].contains("П 0%"));
        assert!(rows[3].contains("Пропало"));
        assert!(rows[4].contains("Появилось"));
        assert_eq!(
            parse_row(&format!("[123] Событие\t21.12 15:00:00\tУши\t{}", rows[2]))
                .unwrap()
                .detail,
            rows[2]
        );
        assert!(parse_row("[1] Событие\tбез конца").is_none());
    }
}
