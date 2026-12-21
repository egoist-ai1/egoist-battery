//! Перечисление HID-коллекций и безопасный RAII-доступ к устройствам через SetupAPI + Overlapped I/O.

use battery_core::model::{guess_kind_from_name, DeviceKind};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::slice;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPKEY_Device_ContainerId};
use windows::Win32::System::Com::StringFromGUID2;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, SetupDiGetDevicePropertyW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FlushQueue, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature,
    HidD_GetHidGuid, HidD_GetInputReport, HidD_GetPreparsedData, HidD_GetProductString,
    HidD_SetFeature, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};

/// RAII-обёртка над Win32 HANDLE.
pub struct SafeHandle(pub HANDLE);

impl Drop for SafeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// RAII-обёртка над `HDEVINFO`.
pub struct DevInfoSet(pub HDEVINFO);

impl Drop for DevInfoSet {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
}

/// RAII-обёртка над `PHIDP_PREPARSED_DATA`.
pub struct PreparsedGuard(pub PHIDP_PREPARSED_DATA);

impl Drop for PreparsedGuard {
    fn drop(&mut self) {
        if self.0 .0 != 0 {
            unsafe {
                let _ = HidD_FreePreparsedData(self.0);
            }
        }
    }
}

pub(crate) fn container_id(
    di: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dd: &SP_DEVINFO_DATA,
) -> Option<String> {
    let mut container_guid = GUID::zeroed();
    let mut t = DEVPROPTYPE(0);

    let guid_bytes = unsafe {
        std::slice::from_raw_parts_mut(
            (&mut container_guid as *mut GUID).cast::<u8>(),
            std::mem::size_of::<GUID>(),
        )
    };
    if unsafe {
        SetupDiGetDevicePropertyW(
            di,
            dd,
            &DEVPKEY_Device_ContainerId,
            &mut t,
            Some(guid_bytes),
            None,
            0,
        )
    }
    .is_ok() && container_guid != GUID::zeroed()
    {
        let mut gbuf = [0u16; 64];
        let n = unsafe { StringFromGUID2(&container_guid, &mut gbuf) };
        if n > 1 {
            return Some(String::from_utf16_lossy(&gbuf[..(n as usize - 1)]));
        }
    }

    None
}
/// Описание одной верхней HID-коллекции.
#[derive(Debug, Clone)]
pub struct HidCollection {
    pub path: String,
    pub path_wide: Vec<u16>,
    pub vid: u16,
    pub pid: u16,
    pub caps: HIDP_CAPS,
    pub iface: Option<i32>,
    pub container: Option<String>,
}

impl HidCollection {
    pub fn page(&self) -> u16 {
        self.caps.UsagePage
    }

    pub fn usage(&self) -> u16 {
        self.caps.Usage
    }

    pub fn in_len(&self) -> usize {
        self.caps.InputReportByteLength as usize
    }

    pub fn out_len(&self) -> usize {
        self.caps.OutputReportByteLength as usize
    }

    pub fn feat_len(&self) -> usize {
        self.caps.FeatureReportByteLength as usize
    }
}

/// Возвращает все присутствующие в системе HID-коллекции.
pub fn enum_hid() -> Vec<HidCollection> {
    let mut out = Vec::new();
    let hid_guid = unsafe { HidD_GetHidGuid() };
    let di = unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    let Ok(di) = di else {
        return out;
    };
    let _guard = DevInfoSet(di);

    let mut index = 0u32;
    loop {
        let mut ifd = SP_DEVICE_INTERFACE_DATA {
            cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let ok = unsafe { SetupDiEnumDeviceInterfaces(di, None, &hid_guid, index, &mut ifd) };
        if ok.is_err() {
            break;
        }
        index += 1;

        let mut needed = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(di, &ifd, None, 0, Some(&mut needed), None)
        };
        if needed < std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
            continue;
        }

        let mut buf = vec![0u8; needed as usize];
        let det = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        unsafe {
            (*det).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }
        let mut dd = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(di, &ifd, Some(det), needed, None, Some(&mut dd))
        }
        .is_err()
        {
            continue;
        }

        let path_wide = unsafe { read_wide_z((*det).DevicePath.as_ptr()) };
        if path_wide.is_empty() {
            continue;
        }
        let path_str = String::from_utf16_lossy(&path_wide[..path_wide.len() - 1]);

        let Ok(handle) = open_hid_handle(&path_wide, 0, false) else {
            continue;
        };

        let mut attrs = HIDD_ATTRIBUTES {
            Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let mut vid = 0u16;
        let mut pid = 0u16;
        if unsafe { HidD_GetAttributes(handle.0, &mut attrs) } {
            vid = attrs.VendorID;
            pid = attrs.ProductID;
        }

        let mut caps = HIDP_CAPS::default();
        let mut pp = PHIDP_PREPARSED_DATA::default();
        if unsafe { HidD_GetPreparsedData(handle.0, &mut pp) } {
            let _pp_guard = PreparsedGuard(pp);
            let _ = unsafe { HidP_GetCaps(pp, &mut caps) };
        }

        let lower = path_str.to_lowercase();
        let iface = lower
            .find("&mi_")
            .and_then(|pos| i32::from_str_radix(lower.get(pos + 4..pos + 6)?, 16).ok());

        out.push(HidCollection {
            path: path_str,
            path_wide,
            vid,
            pid,
            caps,
            iface,
            container: if caps.UsagePage == 1 && caps.Usage == 5
                && (vid == 0x045E || (vid == 0x054C && caps.InputReportByteLength > 64)) {
                container_id(di, &dd)
            } else { None },
        });
    }
    out
}

unsafe fn read_wide_z(ptr: *const u16) -> Vec<u16> {
    if ptr.is_null() {
        return Vec::new();
    }
    let mut len = 0usize;
    while len < 1024 && *ptr.add(len) != 0 {
        len += 1;
    }
    let mut v = slice::from_raw_parts(ptr, len).to_vec();
    v.push(0);
    v
}

fn open_hid_handle(path_wide: &[u16], access: u32, overlapped: bool) -> Result<SafeHandle, ()> {
    let flags = if overlapped {
        FILE_FLAG_OVERLAPPED
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let h = unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(|_| ())?;
    if h == INVALID_HANDLE_VALUE {
        return Err(());
    }
    Ok(SafeHandle(h))
}

/// Открытое HID-устройство с поддержкой асинхронных таймаутов и feature-отчётов.
pub struct HidDevice {
    handle: SafeHandle,
    coll: HidCollection,
    overlapped: bool,
    io_event: Option<SafeHandle>,
}

impl HidDevice {
    pub fn open_rw(coll: &HidCollection) -> Option<Self> {
        let access = FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0;
        let handle = open_hid_handle(&coll.path_wide, access, true).ok()?;
        let evt = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        Some(Self {
            handle,
            coll: coll.clone(),
            overlapped: true,
            io_event: Some(SafeHandle(evt)),
        })
    }

    pub fn open_feature_only(coll: &HidCollection) -> Option<Self> {
        let handle = open_hid_handle(&coll.path_wide, 0, false).ok()?;
        Some(Self {
            handle,
            coll: coll.clone(),
            overlapped: false,
            io_event: None,
        })
    }

    pub fn collection(&self) -> &HidCollection {
        &self.coll
    }

    pub fn flush(&self) {
        unsafe {
            let _ = HidD_FlushQueue(self.handle.0);
        }
    }

    pub fn write(&self, data: &[u8], timeout_ms: u32) -> bool {
        let out_len = self.coll.out_len();
        if !self.overlapped || out_len == 0 || data.is_empty() {
            return false;
        }
        let mut buf = vec![0u8; out_len];
        let copy_len = buf.len().min(data.len());
        buf[..copy_len].copy_from_slice(&data[..copy_len]);

        let Some(ref evt_guard) = self.io_event else {
            return false;
        };
        let evt = evt_guard.0;
        unsafe {
            let _ = ResetEvent(evt);
        }

        let mut ov = OVERLAPPED {
            hEvent: evt,
            ..Default::default()
        };
        let mut written = 0u32;
        let res = unsafe { WriteFile(self.handle.0, Some(&buf), None, Some(&mut ov)) };
        let pending = res.is_err()
            && unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_IO_PENDING;

        if res.is_ok() || pending {
            let wait = unsafe { WaitForSingleObject(evt, timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                unsafe { GetOverlappedResult(self.handle.0, &ov, &mut written, false) }.is_ok()
            } else {
                unsafe {
                    let _ = CancelIo(self.handle.0);
                }
                unsafe { GetOverlappedResult(self.handle.0, &ov, &mut written, true) }.is_ok()
            }
        } else {
            false
        }
    }

    pub fn read(&self, timeout_ms: u32) -> Option<Vec<u8>> {
        let in_len = self.coll.in_len();
        if !self.overlapped || in_len == 0 {
            return None;
        }
        let mut tmp = vec![0u8; in_len];
        let evt_guard = self.io_event.as_ref()?;
        let evt = evt_guard.0;
        unsafe {
            let _ = ResetEvent(evt);
        }

        let mut ov = OVERLAPPED {
            hEvent: evt,
            ..Default::default()
        };
        let mut got = 0u32;
        let res = unsafe { ReadFile(self.handle.0, Some(&mut tmp), None, Some(&mut ov)) };
        let pending = res.is_err()
            && unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_IO_PENDING;

        let done = if res.is_ok() || pending {
            let wait = if timeout_ms > 0 {
                unsafe { WaitForSingleObject(evt, timeout_ms) }
            } else {
                windows::Win32::Foundation::WAIT_TIMEOUT
            };
            if wait == WAIT_OBJECT_0 {
                unsafe { GetOverlappedResult(self.handle.0, &ov, &mut got, false) }.is_ok()
            } else {
                unsafe {
                    let _ = CancelIo(self.handle.0);
                }
                unsafe { GetOverlappedResult(self.handle.0, &ov, &mut got, true) }.is_ok()
            }
        } else {
            false
        };

        if !done || got == 0 {
            return None;
        }
        let got = got as usize;
        let offset = usize::from(tmp[0] == 0);
        Some(tmp[offset..got].to_vec())
    }

    pub fn set_feature(&self, data: &[u8]) -> bool {
        let feat_len = self.coll.feat_len();
        if feat_len == 0 {
            return false;
        }
        let mut buf = vec![0u8; feat_len];
        let copy_len = buf.len().min(data.len());
        buf[..copy_len].copy_from_slice(&data[..copy_len]);
        unsafe { HidD_SetFeature(self.handle.0, buf.as_ptr().cast::<c_void>(), buf.len() as u32) }
    }

    pub fn get_feature(&self, report_id: u8) -> Option<Vec<u8>> {
        let feat_len = self.coll.feat_len();
        if feat_len == 0 {
            return None;
        }
        let mut buf = vec![0u8; feat_len];
        buf[0] = report_id;
        let ok = unsafe {
            HidD_GetFeature(
                self.handle.0,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
            )
        };
        ok.then_some(buf)
    }

    pub fn get_input_report(&self, report_id: u8) -> Option<Vec<u8>> {
        let in_len = self.coll.in_len();
        if in_len == 0 {
            return None;
        }
        let mut buf = vec![0u8; in_len];
        buf[0] = report_id;
        let ok = unsafe {
            HidD_GetInputReport(
                self.handle.0,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
            )
        };
        ok.then_some(buf)
    }
}

/// Читает строковое имя продукта через `HidD_GetProductString`.
pub fn hid_product_name(coll: &HidCollection) -> String {
    let Ok(handle) = open_hid_handle(&coll.path_wide, 0, false) else {
        return String::new();
    };
    let mut name = [0u16; 128];
    let ok = unsafe {
        HidD_GetProductString(
            handle.0,
            name.as_mut_ptr().cast::<c_void>(),
            ((name.len() - 1) * 2) as u32,
        )
    };
    if !ok {
        return String::new();
    }
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end]).trim().to_string()
}

/// Определяет категорию устройства по совокупности его HID-коллекций.
pub fn kind_from_collections(all: &[HidCollection], vid: u16, pid: u16) -> DeviceKind {
    let mut mouse = false;
    let mut pad = false;
    let mut kbd = false;
    for c in all {
        if c.vid != vid || c.pid != pid || c.page() != 0x01 {
            continue;
        }
        mouse |= c.usage() == 0x02;
        pad |= c.usage() == 0x04 || c.usage() == 0x05;
        kbd |= c.usage() == 0x06;
    }
    if mouse {
        DeviceKind::Mouse
    } else if pad {
        DeviceKind::Gamepad
    } else if kbd {
        DeviceKind::Keyboard
    } else {
        DeviceKind::Other
    }
}

/// Контекст одного цикла опроса всех драйверов.
pub struct PollContext {
    colls: Vec<HidCollection>,
    claimed: BTreeSet<(u16, u16)>,
    out: Vec<battery_core::DeviceSnapshot>,
}

impl PollContext {
    pub fn new(colls: Vec<HidCollection>) -> Self {
        Self {
            colls,
            claimed: BTreeSet::new(),
            out: Vec::new(),
        }
    }

    pub fn is_claimed(&self, vid: u16, pid: u16) -> bool {
        self.claimed.contains(&(vid, pid))
    }

    pub fn claim(&mut self, vid: u16, pid: u16) {
        self.claimed.insert((vid, pid));
    }

    pub fn push_unclaimed(&mut self, snap: battery_core::DeviceSnapshot) {
        self.out.push(snap);
    }

    pub fn add(&mut self, snap: battery_core::DeviceSnapshot, vid: u16, pid: u16) {
        self.out.push(snap);
        self.claim(vid, pid);
    }

    pub fn contains_name(&self, name: &str) -> bool {
        self.out.iter().any(|o| o.name == name)
    }

    /// Идентификация по HID допустима только при однозначном соответствии.
    pub fn gamepad_container(&self, vid: u16, pid: Option<u16>) -> Option<&str> {
        let mut matches = self.colls.iter().filter(|c| {
            c.vid == vid && pid.is_none_or(|p| c.pid == p) && c.page() == 1 && c.usage() == 5
        });
        let first = matches.next()?.container.as_deref()?;
        matches.all(|c| c.container.as_deref() == Some(first)).then_some(first)
    }

    pub fn mark_charging_by_name(&mut self, name: &str) {
        for existing in &mut self.out {
            if existing.name == name {
                existing.charging = true;
            }
        }
    }

    pub fn into_snapshots(self) -> Vec<battery_core::DeviceSnapshot> {
        self.out
    }

    /// Необработанные пары `(vid, pid)` для указанного производителя.
    pub fn products(&self, vid: u16) -> Vec<(u16, u16)> {
        let mut set = BTreeSet::new();
        for c in &self.colls {
            if c.vid == vid && !self.is_claimed(c.vid, c.pid) {
                set.insert((c.vid, c.pid));
            }
        }
        set.into_iter().collect()
    }

    /// Проверяет, есть ли среди HID-коллекций хотя бы одно устройство указанного `vid`.
    pub fn has_vendor(&self, vid: u16) -> bool {
        self.colls.iter().any(|c| c.vid == vid)
    }

    /// Коллекции продукта `(vid, pid)`, удовлетворяющие фильтру.
    pub fn find<F>(&self, vid: u16, pid: u16, pred: F) -> Vec<&HidCollection>
    where
        F: Fn(&HidCollection) -> bool,
    {
        self.colls
            .iter()
            .filter(|c| c.vid == vid && c.pid == pid && pred(c))
            .collect()
    }

    /// Все коллекции, подходящие под предикат (клонированные для безопасного итерирования и мутации ctx).
    pub fn filter_collections<F>(&self, pred: F) -> Vec<HidCollection>
    where
        F: Fn(&HidCollection) -> bool,
    {
        self.colls.iter().filter(|c| pred(c)).cloned().collect()
    }

    /// Универсальная доводка типа устройства по имени и HID-коллекциям.
    pub fn resolve_kind(&self, vid: u16, pid: u16, name: &str) -> DeviceKind {
        let k = kind_from_collections(&self.colls, vid, pid);
        if k != DeviceKind::Other {
            k
        } else {
            guess_kind_from_name(name)
        }
    }
}
