//! Универсальный fallback для стандартных HID-устройств с Battery Strength (`0x06:0x20` / `0x85:0x65`).

use crate::hid::{hid_product_name, HidDevice, PollContext, PreparsedGuard};
use battery_core::model::{BatteryAccuracy, ConnectionKind, DeviceSnapshot};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_GetPreparsedData, HidP_GetUsageValue, HidP_GetValueCaps, HidP_Feature, HidP_Input,
    HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

const APPLE_VID: u16 = 0x05AC;

fn is_battery_usage(page: u16, usage: u16) -> bool {
    (page == 0x06 && usage == 0x20) || (page == 0x85 && usage == 0x65)
}

pub fn poll_generic_hid(ctx: &mut PollContext) {
    let candidates = ctx.filter_collections(|c| {
        !ctx.is_claimed(c.vid, c.pid)
            && c.page() != 0x84
            && c.page() != 0x85
            && (c.caps.NumberFeatureValueCaps > 0 || c.caps.NumberInputValueCaps > 0)
    });

    for c in candidates {
        if ctx.is_claimed(c.vid, c.pid) {
            continue;
        }
        let Ok(h) = (unsafe {
            CreateFileW(
                windows::core::PCWSTR(c.path_wide.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }) else {
            continue;
        };
        if h == INVALID_HANDLE_VALUE {
            continue;
        }
        let _handle_guard = crate::hid::SafeHandle(h);

        let mut pp = PHIDP_PREPARSED_DATA::default();
        if !unsafe { HidD_GetPreparsedData(h, &mut pp) } {
            continue;
        }
        let _pp_guard = PreparsedGuard(pp);

        let Some(dev) = HidDevice::open_feature_only(&c) else {
            continue;
        };

        let mut pct = None;
        for (rtype, n_caps, report_len) in [
            (HidP_Feature, c.caps.NumberFeatureValueCaps, c.feat_len()),
            (HidP_Input, c.caps.NumberInputValueCaps, c.in_len()),
        ] {
            if n_caps == 0 || report_len == 0 {
                continue;
            }
            let mut vc = vec![HIDP_VALUE_CAPS::default(); n_caps as usize];
            let mut count = n_caps;
            if unsafe { HidP_GetValueCaps(rtype, vc.as_mut_ptr(), &mut count, pp) }
                != HIDP_STATUS_SUCCESS
            {
                continue;
            }
            for v in vc.iter().take(count as usize) {
                let usage = unsafe {
                    if v.IsRange {
                        v.Anonymous.Range.UsageMin
                    } else {
                        v.Anonymous.NotRange.Usage
                    }
                };
                if !is_battery_usage(v.UsagePage, usage) {
                    continue;
                }
                let report = if rtype == HidP_Feature {
                    dev.get_feature(v.ReportID)
                } else {
                    dev.get_input_report(v.ReportID)
                };
                let Some(buf) = report else { continue };
                let mut val = 0u32;
                let st = unsafe {
                    HidP_GetUsageValue(
                        rtype,
                        v.UsagePage,
                        Some(v.LinkCollection),
                        usage,
                        &mut val,
                        pp,
                        &buf,
                    )
                };
                if st != HIDP_STATUS_SUCCESS {
                    continue;
                }

                let resolved = if c.vid == APPLE_VID && val <= 100 {
                    val as u8
                } else if v.LogicalMax > v.LogicalMin {
                    let span = (v.LogicalMax - v.LogicalMin) as i64;
                    let rel = (val as i64 - v.LogicalMin as i64) * 100 / span;
                    rel.clamp(0, 100) as u8
                } else if val <= 100 {
                    val as u8
                } else {
                    continue;
                };
                pct = Some(resolved);
                break;
            }
            if pct.is_some() {
                break;
            }
        }

        let Some(percent) = pct else { continue };
        let mut name = hid_product_name(&c);
        if name.is_empty() {
            name = "Беспроводное устройство".to_string();
        }
        let kind = ctx.resolve_kind(c.vid, c.pid, &name);

        ctx.add(
            DeviceSnapshot {
                key: format!("hid:{:04X}:{:04X}", c.vid, c.pid),
                name,
                kind,
                connection: ConnectionKind::Hid,
                percent: Some(percent),
                level_text: None,
                accuracy: BatteryAccuracy::Exact,
                charging: false,
                asleep: false,
                connected: true,
                millivolts: None,
                updated_age_secs: 0,
                airpods: None,
                hidden: false,
            },
            c.vid,
            c.pid,
        );
    }
}
