//! Драйверы Razer, SteelSeries, Corsair, HyperX + асинхронный мост к `headsetcontrol.exe`.

use crate::hid::{hid_product_name, HidCollection, HidDevice, PollContext};
use battery_core::model::{BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};
use battery_core::vendors::{
    clean_razer_name, parse_corsair_bragi_level, parse_headsetcontrol_json, parse_vendor_packet,
    HeadsetControlDevice, VendorProtocol, VendorReading,
};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn write_and_read(dev: &HidDevice, req: &[u8], timeout_ms: u32) -> Option<Vec<u8>> {
    dev.flush();
    if !dev.write(req, 250) {
        return None;
    }
    dev.read(timeout_ms)
}

fn query_until<F>(dev: &HidDevice, req: &[u8], timeout_ms: u64, pred: F) -> Option<Vec<u8>>
where
    F: Fn(&[u8]) -> bool,
{
    if !dev.write(req, 250) {
        return None;
    }
    let start = Instant::now();
    while start.elapsed().as_millis() < timeout_ms as u128 {
        let left = (timeout_ms as u128).saturating_sub(start.elapsed().as_millis()) as u32;
        if left == 0 {
            break;
        }
        let resp = dev.read(left.min(250))?;
        if pred(&resp) {
            return Some(resp);
        }
    }
    None
}

// ---- Razer (VID 1532) ---------------------------------------------------------------------------

enum RazerReply {
    Ok(Vec<u8>),
    Offline,
    Unsupported,
    NoReply,
}

fn razer_cmd(dev: &HidDevice, tid: u8, cls: u8, id: u8, size: u8) -> RazerReply {
    let mut rep = [0u8; 91];
    rep[2] = tid;
    rep[6] = size;
    rep[7] = cls;
    rep[8] = id;
    let crc = rep[3..89].iter().fold(0u8, |acc, &b| acc ^ b);
    rep[89] = crc;
    if !dev.set_feature(&rep) {
        return RazerReply::NoReply;
    }
    for attempt in 0..8 {
        thread::sleep(Duration::from_millis(if attempt == 0 { 15 } else { 40 }));
        let Some(resp) = dev.get_feature(0) else {
            return RazerReply::NoReply;
        };
        if resp.len() < 91 {
            return RazerReply::NoReply;
        }
        let a = &resp[1..];
        if a[0] == 0x01 {
            continue;
        }
        if a[6] != cls || a[7] != id {
            return RazerReply::NoReply;
        }
        return match a[0] {
            0x02 => RazerReply::Ok(a[8..88].to_vec()),
            0x04 => RazerReply::Offline,
            0x03 | 0x05 => RazerReply::Unsupported,
            _ => RazerReply::NoReply,
        };
    }
    RazerReply::NoReply
}

pub fn poll_razer(ctx: &mut PollContext) {
    let mut seen_names: Vec<String> = Vec::new();
    for (vid, pid) in ctx.products(0x1532) {
        let colls = ctx.find(vid, pid, |c| c.feat_len() == 91);
        for c in colls {
            let Some(dev) = HidDevice::open_feature_only(c) else {
                continue;
            };
            let mut tid_ok = None;
            let mut args_ok = None;
            let mut saw_offline = false;
            for tid in [0x1F, 0x3F, 0xFF, 0x08, 0x9F] {
                match razer_cmd(&dev, tid, 0x07, 0x80, 0x02) {
                    RazerReply::Ok(args) => {
                        tid_ok = Some(tid);
                        args_ok = Some(args);
                        break;
                    }
                    RazerReply::Offline => saw_offline = true,
                    _ => {}
                }
            }
            if tid_ok.is_none() && !saw_offline {
                continue;
            }
            let name = clean_razer_name(&hid_product_name(c));
            let kind = ctx.resolve_kind(vid, pid, &name);

            let (connected, percent, charging) = if let (Some(tid), Some(args)) = (tid_ok, args_ok) {
                let raw = args.get(1).copied().unwrap_or(0) as i32;
                let pct = ((raw * 100 + 127) / 255).clamp(0, 100) as u8;
                let ch = matches!(
                    razer_cmd(&dev, tid, 0x07, 0x84, 0x02),
                    RazerReply::Ok(ch_args) if ch_args.get(1).copied() == Some(1)
                );
                (true, Some(pct), ch)
            } else {
                (false, None, false)
            };

            if seen_names.iter().any(|n| n == &name) {
                ctx.claim(vid, pid);
                if charging {
                    ctx.mark_charging_by_name(&name);
                }
            } else {
                seen_names.push(name.clone());
                ctx.add(
                    DeviceSnapshot {
                        key: format!("razer:{pid:04X}"),
                        name,
                        kind,
                        connection: ConnectionKind::Wireless24Ghz,
                        percent,
                        level_text: None,
                        accuracy: BatteryAccuracy::Exact,
                        charging,
                        asleep: false,
                        connected,
                        millivolts: None,
                        updated_age_secs: 0,
                        airpods: None,
                        hidden: false,
                    },
                    vid,
                    pid,
                );
            }
            break;
        }
    }
}

// ---- SteelSeries (VID 1038) ---------------------------------------------------------------------

fn vendor_snapshot(key: String, name_override: Option<String>, v: VendorReading) -> DeviceSnapshot {
    DeviceSnapshot {
        key,
        name: name_override.filter(|s| !s.is_empty()).unwrap_or_else(|| v.name.to_string()),
        kind: v.kind,
        connection: v.connection,
        percent: v.percent,
        level_text: None,
        accuracy: v.accuracy,
        charging: v.charging,
        asleep: false,
        connected: v.connected,
        millivolts: v.millivolts,
        updated_age_secs: 0,
        airpods: None,
        hidden: false,
    }
}

pub fn poll_steelseries(ctx: &mut PollContext) {
    for (vid, pid) in ctx.products(0x1038) {
        let (proto, accept, req): (VendorProtocol, fn(&HidCollection) -> bool, Vec<u8>) =
            if matches!(pid, 0x12B3 | 0x12B6 | 0x12D7) {
                (VendorProtocol::SteelSeriesArctis1, |c| c.page() == 0xFF43 && c.usage() == 0x0202, vec![0x06, 0x12])
            } else if matches!(pid, 0x1260 | 0x12AD | 0x1252) {
                (VendorProtocol::SteelSeriesArctis7, |c| c.page() == 0xFF43 && c.usage() == 0x0202, vec![0x06, 0x18])
            } else if matches!(
                pid,
                0x220E | 0x2212 | 0x2216 | 0x2236 | 0x2269 | 0x226D | 0x2232 | 0x2253 | 0x230A
                    | 0x2202 | 0x22A1 | 0x227E | 0x2206 | 0x2258 | 0x229E | 0x22AD | 0x223A
                    | 0x22A9 | 0x227A | 0x22A4 | 0x22A5 | 0x220A | 0x22A7
            ) {
                (VendorProtocol::SteelSeriesNova, |c| c.page() == 0xFFC0 && c.usage() == 0x0001, vec![0x00, 0xB0])
            } else if matches!(pid, 0x1838 | 0x183A | 0x1852 | 0x1854 | 0x1858 | 0x185A | 0x1840 | 0x1842) {
                let wired = matches!(pid, 0x183A | 0x1854 | 0x185A | 0x1842);
                (
                    VendorProtocol::SteelSeriesAerox { wired },
                    |c| c.iface == Some(3) && c.out_len() > 0,
                    vec![0x00, if wired { 0x92 } else { 0xD2 }],
                )
            } else {
                continue;
            };

        for c in ctx.find(vid, pid, accept) {
            if let Some(d) = HidDevice::open_rw(c) {
                if let Some(r) = write_and_read(&d, &req, 800) {
                    if let Some(reading) = parse_vendor_packet(proto, pid, &r) {
                        ctx.add(
                            vendor_snapshot(format!("steelseries:{pid:04X}"), None, reading),
                            vid,
                            pid,
                        );
                        break;
                    }
                }
            }
        }
    }
}

// ---- Corsair (VID 1B1C) -------------------------------------------------------------------------

const VOID_PIDS: &[u16] = &[
    0x1B1C, 0x1B27, 0x0A14, 0x0A16, 0x0A17, 0x0A1D, 0x0A1A, 0x1B2A, 0x1B23, 0x1B29, 0x0A55,
    0x0A51, 0x0A52, 0x0A38, 0x0A4F, 0x0A2B, 0x0A75, 0x0A56,
];
const BRAGI_PIDS: &[u16] = &[0x2A08, 0x2A02, 0x0A97, 0x0A64, 0x0A62, 0x0A3E, 0x0A3D];

fn bragi_get(dev: &HidDevice, numbered: bool, target: u8, prop: u8) -> Option<u32> {
    let req: Vec<u8> = if numbered {
        vec![0x02, target, 0x02, prop]
    } else {
        vec![0x00, 0x02, target, 0x02, prop]
    };
    dev.flush();
    if !dev.write(&req, 250) {
        return None;
    }
    let source = if target == 0x08 { 0x00 } else { 0x01 };
    let start = Instant::now();
    while start.elapsed().as_millis() < 300 {
        let r = dev.read(150)?;
        if r.len() < 8 || r[2] != 0x02 || r[1] != source {
            continue;
        }
        if r[3] != 0x00 {
            return None;
        }
        return Some(u32::from_le_bytes([r[4], r[5], r[6], r[7]]));
    }
    None
}

pub fn poll_corsair(ctx: &mut PollContext) {
    for (vid, pid) in ctx.products(0x1B1C) {
        if VOID_PIDS.contains(&pid) {
            for c in ctx.find(vid, pid, |c| (c.page() == 0xFFC5 || c.page() == 0xFF00) && c.out_len() > 0) {
                if let Some(d) = HidDevice::open_rw(c) {
                    if let Some(r) = write_and_read(&d, &[0xC9, 0x64], 800) {
                        if let Some(reading) = parse_vendor_packet(VendorProtocol::CorsairVoid, pid, &r) {
                            let product = hid_product_name(c);
                            ctx.add(
                                vendor_snapshot(format!("corsair:{pid:04X}"), Some(product), reading),
                                vid,
                                pid,
                            );
                            break;
                        }
                    }
                }
            }
            continue;
        }

        let known_bragi = BRAGI_PIDS.contains(&pid);
        let colls: Vec<HidCollection> = ctx
            .find(vid, pid, |c| {
                let sizes = (c.out_len() == 64 || c.out_len() == 65)
                    && (c.in_len() == 64 || c.in_len() == 65);
                sizes
                    && (c.page() == 0xFF42
                        || (known_bragi && (c.page() >= 0xFF00 || c.iface == Some(4))))
            })
            .into_iter()
            .cloned()
            .collect();
        for c in &colls {
            let Some(dev) = HidDevice::open_rw(c) else { continue };
            let numbered = c.out_len() == 64;
            let product = hid_product_name(c);
            let mut any = false;
            for target in [0x09u8, 0x0A, 0x0B, 0x08] {
                if target == 0x08 && any {
                    break;
                }
                let Some(raw_lvl) = bragi_get(&dev, numbered, target, 0x0F) else {
                    continue;
                };
                let Some(pct) = parse_corsair_bragi_level(raw_lvl) else {
                    continue;
                };
                let charging = matches!(bragi_get(&dev, numbered, target, 0x10), Some(1 | 3));
                let name = if product.is_empty() { "Corsair".to_string() } else { product.clone() };
                let kind = ctx.resolve_kind(vid, pid, &name);
                ctx.push_unclaimed(DeviceSnapshot {
                    key: format!("corsair:{pid:04X}:{target}"),
                    name,
                    kind,
                    connection: if target == 0x08 { ConnectionKind::Usb } else { ConnectionKind::Wireless24Ghz },
                    percent: Some(pct),
                    level_text: None,
                    accuracy: BatteryAccuracy::Exact,
                    charging,
                    asleep: false,
                    connected: true,
                    millivolts: None,
                    updated_age_secs: 0,
                    airpods: None,
                    hidden: false,
                });
                any = true;
            }
            if any {
                ctx.claim(vid, pid);
                break;
            }
        }
    }
}

// ---- HyperX (VID 03F0 / 0951) -------------------------------------------------------------------

pub fn poll_hyperx(ctx: &mut PollContext) {
    // Cloud III / Cloud II Core Wireless
    for pid in [0x05B7u16, 0x0C9D, 0x069F, 0x0995] {
        if ctx.is_claimed(0x03F0, pid) {
            continue;
        }
        let colls = ctx.find(0x03F0, pid, |c| c.page() >= 0xFF00 && c.out_len() >= 62 && c.in_len() >= 62);
        for c in colls {
            let Some(d) = HidDevice::open_rw(c) else { continue };
            let Some(conn_r) = query_until(&d, &[0x66, 0x82], 600, |r| r.len() >= 5 && r[0] == 0x66 && r[1] == 0x82) else {
                continue;
            };
            let connected = conn_r[2] != 0;
            let mut charging = false;
            let mut percent = None;
            let mut millivolts = None;
            if connected {
                if let Some(ch) = query_until(&d, &[0x66, 0x8A], 600, |r| r.len() >= 5 && r[0] == 0x66 && r[1] == 0x8A) {
                    charging = ch[2] == 1;
                }
                if let Some(bat) = query_until(&d, &[0x66, 0x89], 600, |r| r.len() >= 5 && r[0] == 0x66 && r[1] == 0x89) {
                    if bat[4] <= 100 {
                        percent = Some(bat[4]);
                        millivolts = Some(u16::from_be_bytes([bat[2], bat[3]]));
                    }
                }
            }
            let name = if matches!(pid, 0x069F | 0x0995) {
                "HyperX Cloud II Core Wireless"
            } else {
                "HyperX Cloud III Wireless"
            };
            ctx.add(
                DeviceSnapshot {
                    key: format!("hyperx:{pid:04X}"),
                    name: name.to_string(),
                    kind: DeviceKind::Headset,
                    connection: ConnectionKind::Wireless24Ghz,
                    percent,
                    level_text: None,
                    accuracy: BatteryAccuracy::Exact,
                    charging,
                    asleep: false,
                    connected,
                    millivolts,
                    updated_age_secs: 0,
                    airpods: None,
                    hidden: false,
                },
                0x03F0,
                pid,
            );
            break;
        }
    }

    // Cloud Flight
    for (vid, pid) in [(0x0951u16, 0x16C4u16), (0x0951, 0x1723), (0x0951, 0x1749), (0x03F0, 0x0E90)] {
        if ctx.is_claimed(vid, pid) {
            continue;
        }
        for c in ctx.find(vid, pid, |c| c.page() >= 0xFF00 && c.out_len() >= 3) {
            let Some(d) = HidDevice::open_rw(c) else { continue };
            if let Some(r) = query_until(&d, &[0x21, 0xFF, 0x05], 700, |r| r.len() >= 5) {
                if let Some(reading) = parse_vendor_packet(VendorProtocol::HyperXCloudFlight, pid, &r) {
                    ctx.add(
                        vendor_snapshot(format!("hyperx:{pid:04X}"), None, reading),
                        vid,
                        pid,
                    );
                    break;
                }
            }
        }
    }
}

// ---- Неблокирующий мост к внешнему headsetcontrol.exe ------------------------------------------

struct HscShared {
    devices: Vec<HeadsetControlDevice>,
    last_refresh: Option<Instant>,
    running: bool,
    exe_checked: bool,
    exe_path: Option<std::path::PathBuf>,
}

/// Опциональный фоновый мост к `headsetcontrol.exe -b -o json --timeout 1500`.
pub struct HeadsetControlBridge {
    shared: Arc<Mutex<HscShared>>,
}

impl Default for HeadsetControlBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadsetControlBridge {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(HscShared {
                devices: Vec::new(),
                last_refresh: None,
                running: false,
                exe_checked: false,
                exe_path: None,
            })),
        }
    }

    fn resolve_exe() -> Option<std::path::PathBuf> {
        if let Ok(self_exe) = std::env::current_exe() {
            if let Some(dir) = self_exe.parent() {
                let local = dir.join("headsetcontrol.exe");
                if local.is_file() {
                    return Some(local);
                }
            }
        }
        None
    }

    /// Возвращает актуальный кэш гарнитур из HeadsetControl и асинхронно запускает обновление раз в 45с.
    pub fn poll(&self, ctx: &mut PollContext, wait_initial: bool) {
        let exe = {
            let Ok(mut st) = self.shared.lock() else {
                return;
            };
            if !st.exe_checked {
                st.exe_checked = true;
                st.exe_path = Self::resolve_exe();
            }
            let Some(exe) = st.exe_path.clone() else {
                return;
            };

            let due = st
                .last_refresh
                .is_none_or(|t| t.elapsed() > Duration::from_secs(45));
            if st.last_refresh.is_none() && wait_initial {
                st.running = true;
                drop(st);
                let found = run_hsc(&exe);
                if let Ok(mut st2) = self.shared.lock() {
                    st2.devices = found;
                    st2.last_refresh = Some(Instant::now());
                    st2.running = false;
                }
            } else if due && !st.running {
                st.running = true;
                let shared_bg = Arc::clone(&self.shared);
                let exe_bg = exe.clone();
                thread::spawn(move || {
                    let found = run_hsc(&exe_bg);
                    if let Ok(mut st2) = shared_bg.lock() {
                        st2.devices = found;
                        st2.last_refresh = Some(Instant::now());
                        st2.running = false;
                    }
                });
            }
            Some(exe)
        };

        if exe.is_none() {
            return;
        }
        if let Ok(st) = self.shared.lock() {
            for h in &st.devices {
                if !ctx.is_claimed(h.vid, h.pid) {
                    ctx.add(h.snapshot.clone(), h.vid, h.pid);
                }
            }
        }
    }
}

fn run_hsc(exe: &std::path::Path) -> Vec<HeadsetControlDevice> {
    let mut cmd = Command::new(exe);
    cmd.args(["-b", "-o", "json", "--timeout", "1500"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    parse_headsetcontrol_json(&text)
}
