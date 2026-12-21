#![windows_subsystem = "windows"]

mod ui;

use crate::ui::d2d::D2DContext;
use crate::ui::flyout::{FlyoutAction, FlyoutWindow};
use crate::ui::taskbar::TaskbarWidget;
use crate::ui::tooltip::TooltipWindow;
use crate::ui::tray::{build_app_icon, TrayController};
use battery_core::{format_age_ru, AppConfig, DeviceSnapshot, DisplayMode, RectI};
use battery_win::autostart;
use battery_win::logging::{config_path, log_line};
use battery_win::{dump_hid_collections, poll_once_with_airpods, BatteryService};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, SetConsoleOutputCP, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterDeviceNotificationW, RegisterWindowMessageW, SendMessageW,
    SetTimer, SetWindowLongPtrW, TranslateMessage, UnregisterDeviceNotification, CREATESTRUCTW,
    DBT_DEVTYP_DEVICEINTERFACE, DEVICE_NOTIFY_ALL_INTERFACE_CLASSES,
    DEVICE_NOTIFY_WINDOW_HANDLE, DEV_BROADCAST_DEVICEINTERFACE_W, GWLP_USERDATA, HDEVNOTIFY,
    HICON, ICON_BIG, ICON_SMALL, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_DEVICECHANGE, WM_LBUTTONUP, WM_NCCREATE, WM_POWERBROADCAST,
    WM_RBUTTONUP, WM_SETICON, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
};

const WM_RESULTS: u32 = WM_APP + 1;
const WM_AIRPODS_UPDATE: u32 = WM_APP + 2;
const WM_WIDGET_CLICK: u32 = WM_APP + 3;
const WM_WIDGET_HOVER: u32 = WM_APP + 4;
const WM_WIDGET_LEAVE: u32 = WM_APP + 5;
const WM_FLYOUT_ACTION: u32 = WM_APP + 6;
const WM_TRAY_CALLBACK: u32 = WM_APP + 7;
const WM_BLUETOOTH_CHANGE: u32 = WM_APP + 8;

const TIMER_REPOSITION_ID: usize = 1;
const TIMER_DEBOUNCE_REFRESH_ID: usize = 2;
const TIMER_FOLLOWUP_1_ID: usize = 4;

fn schedule_hotplug_wave(hwnd: HWND) {
    unsafe {
        SetTimer(Some(hwnd), TIMER_DEBOUNCE_REFRESH_ID, 350, None);
        SetTimer(Some(hwnd), TIMER_FOLLOWUP_1_ID, 2200, None);
    }
}

const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;
const NIN_POPUPOPEN: u32 = 0x0406;
const NIN_POPUPCLOSE: u32 = 0x0407;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

const HOST_CLASS_NAME: windows::core::PCWSTR = w!("EgoistBattery_Host");

fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn write_cli_line(text: &str) {
    let has_std = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
        .map(|h| !h.is_invalid() && !h.0.is_null())
        .unwrap_or(false);
    if has_std {
        println!("{text}");
        return;
    }
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            let _ = SetConsoleOutputCP(65001);
        }
    }
    if let Ok(mut con) = OpenOptions::new().write(true).open("CONOUT$") {
        let _ = writeln!(con, "{text}");
    }
}

fn read_system_light_taskbar() -> bool {
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            Some(0),
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status.is_err() {
        return false;
    }
    let mut val = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        RegQueryValueExW(
            key,
            w!("SystemUsesLightTheme"),
            None,
            None,
            Some((&mut val as *mut u32).cast::<u8>()),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    res.is_ok() && val == 1
}

fn run_cli(arg: &str) -> i32 {
    match arg {
        "--help" | "-h" => {
            write_cli_line(&format!("Egoist Battery v{}", env!("CARGO_PKG_VERSION")));
            write_cli_line("Использование:");
            write_cli_line("  EgoistBattery.exe           Запуск в панели задач / трее");
            write_cli_line("  EgoistBattery.exe --list    Показать обнаруженные устройства и заряд");
            write_cli_line("  EgoistBattery.exe --history Последние изменения заряда и подключения");
            write_cli_line("  EgoistBattery.exe --dump    Вывести все HID-коллекции для отладки");
            write_cli_line("  EgoistBattery.exe --quit    Завершить запущенный экземпляр");
            write_cli_line("  EgoistBattery.exe --version Показать версию");
            0
        }
        "--version" | "-v" => {
            write_cli_line(&format!("Egoist Battery {}", env!("CARGO_PKG_VERSION")));
            0
        }
        "--quit" => {
            if let Ok(hwnd) = unsafe { FindWindowW(HOST_CLASS_NAME, None) } {
                if !hwnd.0.is_null() {
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    for _ in 0..50 {
                        std::thread::sleep(Duration::from_millis(60));
                        let still = unsafe { FindWindowW(HOST_CLASS_NAME, None) }
                            .map(|h| !h.0.is_null())
                            .unwrap_or(false);
                        if !still {
                            return 0;
                        }
                    }
                    return 1;
                }
            }
            0
        }
        "--dump" => {
            write_cli_line(dump_hid_collections().trim_end());
            0
        }
        "--history" => {
            let rows = battery_win::history::recent_history();
            if rows.is_empty() {
                write_cli_line("Пока нет событий.");
            } else {
                for row in rows {
                    write_cli_line(&format!("{}  {}  {}", row.time, row.name, row.detail));
                }
                write_cli_line("* сохранено, + зарядка");
            }
            0
        }
        "--list" => {
            let devices = poll_once_with_airpods(5000);
            if devices.is_empty() {
                write_cli_line("Беспроводные устройства не обнаружены.");
            } else {
                for d in devices {
                    let mut extra = Vec::new();
                    if d.percent.is_none() && d.level_text.is_none() {
                        extra.push("подключено, нет данных о заряде".into());
                    } else if let Some(badge) = d.accuracy.badge_ru() {
                        extra.push(badge.to_string());
                    }
                    if d.charging {
                        extra.push("зарядка".to_string());
                    }
                    if let Some(mv) = d.millivolts {
                        extra.push(format!("{mv} мВ"));
                    }
                    if d.updated_age_secs >= 20 || d.asleep {
                        extra.push(format_age_ru(d.updated_age_secs, d.asleep));
                    }
                    if let Some(ref ap) = d.airpods {
                        if ap.hfp_fallback { extra.push("общий заряд HFP".into()); }
                        extra.push(format!(
                            "Л {} П {} Кейс {}",
                            ap.left.display_ru(), ap.right.display_ru(), ap.case.display_ru()
                        ));
                    }
                    let tail = if extra.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", extra.join("; "))
                    };
                    write_cli_line(&format!(
                        "{} [{}] {}{} [{}]",
                        d.name,
                        d.connection.label_ru(),
                        d.short_percent_text(),
                        tail,
                        d.key
                    ));
                }
            }
            0
        }
        _ => {
            write_cli_line(&format!("Неизвестный аргумент: {arg}. См. --help."));
            2
        }
    }
}

struct AppState {
    hwnd: HWND,
    d2d: Rc<D2DContext>,
    config: AppConfig,
    airpods_devices: Vec<DeviceSnapshot>,
    other_devices: Vec<DeviceSnapshot>,
    devices: Vec<DeviceSnapshot>,
    airpods_inbox: Arc<Mutex<Option<Vec<DeviceSnapshot>>>>,
    others_inbox: Arc<Mutex<Option<Vec<DeviceSnapshot>>>>,
    widget: Option<TaskbarWidget>,
    tooltip: Option<TooltipWindow>,
    flyout: Option<FlyoutWindow>,
    tray: TrayController,
    service: Option<BatteryService>,
    dev_notify: Option<HDEVNOTIFY>,
    app_icon: Option<HICON>,
    light_theme: bool,
    last_tray_toggle: Option<Instant>,
    reposition_timer_on: bool,
}

impl AppState {
    fn tray_needs_add(&self) -> bool {
        (self.widget.is_none() || self.config.display_mode == DisplayMode::TrayOnly)
            && !self.tray.is_added()
    }

    fn update_reposition_timer(&mut self) {
        let want = self.config.display_mode == DisplayMode::TaskbarWidget;
        if want == self.reposition_timer_on {
            return;
        }
        self.reposition_timer_on = want;
        unsafe {
            if want {
                SetTimer(Some(self.hwnd), TIMER_REPOSITION_ID, 1000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_REPOSITION_ID);
            }
        }
    }

    fn rebuild_merged_devices(&mut self) {
        let mut merged = Vec::with_capacity(self.airpods_devices.len() + self.other_devices.len());
        merged.extend(self.airpods_devices.iter().cloned());
        merged.extend(self.other_devices.iter().cloned());
        merged.sort_by(|a, b| a.name.cmp(&b.name));

        self.devices = merged;
    }

    fn sync_ui(&mut self) {
        for d in &mut self.devices {
            d.hidden = self.config.hidden_keys.contains(&d.key);
        }

        let want_widget = self.config.display_mode == DisplayMode::TaskbarWidget;
        if !want_widget {
            self.widget = None;
        } else if self.widget.as_ref().is_none_or(|w| !w.alive()) {
            self.widget = TaskbarWidget::try_create(
                Rc::clone(&self.d2d),
                self.hwnd,
                WM_WIDGET_CLICK,
                WM_WIDGET_HOVER,
                WM_WIDGET_LEAVE,
                self.light_theme,
            );
        }

        if let Some(ref w) = self.widget {
            w.set_items(&self.devices, self.config.low_battery_threshold);
        }

        let show_tray = self.widget.is_none() || self.config.display_mode == DisplayMode::TrayOnly;
        self.tray.set_visible(
            show_tray,
            &self.d2d,
            &self.devices,
            self.config.low_battery_threshold,
        );
        self.tray
            .check_low_battery_alerts(&self.devices, self.config.low_battery_threshold);
        self.update_reposition_timer();

        if let Some(tip) = &self.tooltip {
            tip.update_if_visible(&self.devices, self.config.low_battery_threshold);
        }
        if let Some(ref flyout) = self.flyout {
            if flyout.is_visible() {
                flyout.update_data(&self.devices, &self.config, autostart::is_enabled());
            }
        }
    }

    fn current_dpi(&self) -> u32 {
        if let Some(ref w) = self.widget {
            return w.dpi();
        }
        let d = unsafe { GetDpiForWindow(self.hwnd) };
        if d == 0 { 96 } else { d }
    }

    fn anchor_rect(&self, from_tray: bool) -> RectI {
        if from_tray {
            if let Some(rect) = self.tray.icon_rect() {
                return rect;
            }
        } else if let Some(ref w) = self.widget {
            if w.alive() {
                return w.screen_rect();
            }
        }
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        RectI {
            left: pt.x - 16,
            top: pt.y - 20,
            right: pt.x + 16,
            bottom: pt.y + 12,
        }
    }

    fn toggle_flyout(&mut self, from_tray: bool) {
        if let Some(ref tip) = self.tooltip {
            tip.hide();
        }
        let (is_vis, just_closed) = match self.flyout {
            Some(ref f) => (f.is_visible(), f.just_closed()),
            None => return,
        };
        if is_vis {
            if let Some(ref f) = self.flyout {
                f.hide();
            }
            trim_working_set();
            return;
        }
        if just_closed {
            return;
        }

        if let Some(ref svc) = self.service {
            svc.request_refresh(false);
        }

        let anchor = self.anchor_rect(from_tray);
        let dpi = self.current_dpi();
        if let Some(ref flyout) = self.flyout {
            flyout.show(anchor, &self.devices, &self.config, autostart::is_enabled(), dpi);
        }
    }

    fn show_tooltip_at(&mut self, anchor: RectI, dpi: u32) {
        if self.flyout.as_ref().is_some_and(FlyoutWindow::is_visible) {
            return;
        }
        if let Some(ref tip) = self.tooltip {
            tip.show(anchor, &self.devices, self.config.low_battery_threshold, dpi);
        }
    }

    fn show_widget_tooltip(&mut self) {
        let Some((rect, dpi)) = self
            .widget
            .as_ref()
            .filter(|w| w.alive())
            .map(|w| (w.screen_rect(), w.dpi()))
        else {
            return;
        };
        self.show_tooltip_at(rect, dpi);
    }

    fn show_tray_tooltip(&mut self) {
        let anchor = self.anchor_rect(true);
        let dpi = self.current_dpi();
        self.show_tooltip_at(anchor, dpi);
    }

    fn handle_flyout_actions(&mut self) {
        let actions = self
            .flyout
            .as_ref()
            .map(FlyoutWindow::take_actions)
            .unwrap_or_default();
        if actions.is_empty() {
            return;
        }
        let mut save_needed = false;
        for act in actions {
            match act {
                FlyoutAction::History => {
                    if let Some(ref flyout) = self.flyout {
                        flyout.toggle_history();
                    }
                }
                FlyoutAction::Refresh => {
                    if let Some(ref svc) = self.service {
                        svc.request_refresh(true);
                    }
                }
                FlyoutAction::ToggleHidden(key) => {
                    self.config.toggle_hidden(&key);
                    save_needed = true;
                }
                FlyoutAction::ToggleDisplayMode => {
                    self.config.display_mode = match self.config.display_mode {
                        DisplayMode::TaskbarWidget => DisplayMode::TrayOnly,
                        DisplayMode::TrayOnly => DisplayMode::TaskbarWidget,
                    };
                    save_needed = true;
                }
                FlyoutAction::ToggleAutostart => {
                    let target = !autostart::is_enabled();
                    autostart::set_enabled(target);
                }
                FlyoutAction::Quit => {
                    let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    return;
                }
            }
        }
        if save_needed {
            let _ = self.config.save(&config_path());
        }
        self.sync_ui();
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        if let Some(notify) = self.dev_notify.take() {
            unsafe {
                let _ = UnregisterDeviceNotification(notify);
            }
        }
        self.service = None;
        self.widget = None;
        self.tooltip = None;
        self.flyout = None;
        self.tray.remove();
        if let Some(ico) = self.app_icon.take() {
            unsafe {
                let _ = DestroyIcon(ico);
            }
        }
    }
}

fn register_all_device_notifications(hwnd: HWND) -> Option<HDEVNOTIFY> {
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
        ..Default::default()
    };
    unsafe {
        RegisterDeviceNotificationW(
            hwnd.into(),
            std::ptr::from_ref(&filter).cast::<c_void>(),
            DEVICE_NOTIFY_WINDOW_HANDLE | DEVICE_NOTIFY_ALL_INTERFACE_CLASSES,
        )
    }
    .ok()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        let code = run_cli(first);
        std::process::exit(code);
    }

    std::panic::set_hook(Box::new(|info| {
        log_line(&format!("PANIC: {info}"));
    }));

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

    let mutex = unsafe { CreateMutexW(None, true, w!("Local\\EgoistBattery_SingleInstance_v2")) };
    if unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
        log_line("Повторный запуск отклонён: приложение уже запущено");
        unsafe { CoUninitialize() };
        return;
    }
    let _mutex_guard = mutex;

    let Ok(d2d) = D2DContext::new().map(Rc::new) else {
        log_line("Критическая ошибка инициализации Direct2D / DirectWrite");
        unsafe { CoUninitialize() };
        return;
    };

    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else {
        unsafe { CoUninitialize() };
        return;
    };

    static HOST_REGISTERED: AtomicBool = AtomicBool::new(false);
    if !HOST_REGISTERED.swap(true, Ordering::SeqCst) {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: HOST_CLASS_NAME,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&wc) };
    }

    let config = AppConfig::load_or_default(&config_path());
    let poll_secs = config.poll_interval_secs;
    let light_theme = read_system_light_taskbar();
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(taskbar_created_msg, Ordering::Relaxed);

    let airpods_inbox: Arc<Mutex<Option<Vec<DeviceSnapshot>>>> = Arc::new(Mutex::new(None));
    let others_inbox: Arc<Mutex<Option<Vec<DeviceSnapshot>>>> = Arc::new(Mutex::new(None));
    let app_icon = build_app_icon(&d2d);

    let state = Box::new(RefCell::new(AppState {
        hwnd: HWND::default(),
        d2d: Rc::clone(&d2d),
        config,
        airpods_devices: Vec::new(),
        other_devices: Vec::new(),
        devices: Vec::new(),
        airpods_inbox: Arc::clone(&airpods_inbox),
        others_inbox: Arc::clone(&others_inbox),
        widget: None,
        tooltip: None,
        flyout: None,
        tray: TrayController::new(HWND::default(), WM_TRAY_CALLBACK),
        service: None,
        dev_notify: None,
        app_icon,
        light_theme,
        last_tray_toggle: None,
        reposition_timer_on: false,
    }));

    let state_ptr = Box::into_raw(state);
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            Default::default(),
            HOST_CLASS_NAME,
            w!("Egoist Battery"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            Some(state_ptr.cast::<c_void>()),
        )
    }) else {
        unsafe { drop(Box::from_raw(state_ptr)) };
        unsafe { CoUninitialize() };
        return;
    };

    if let Some(ico) = app_icon {
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(ico.0 as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(ico.0 as isize)),
            );
        }
    }

    let dpi = {
        let mut st = unsafe { &*state_ptr }.borrow_mut();
        st.hwnd = hwnd;
        st.tray = TrayController::new(hwnd, WM_TRAY_CALLBACK);
        st.dev_notify = register_all_device_notifications(hwnd);
        st.current_dpi()
    };

    let tooltip = TooltipWindow::new(Rc::clone(&d2d), dpi).ok();
    let flyout = FlyoutWindow::new(Rc::clone(&d2d), hwnd, WM_FLYOUT_ACTION, dpi).ok();

    {
        let mut st = unsafe { &*state_ptr }.borrow_mut();
        st.tooltip = tooltip;
        st.flyout = flyout;
        st.sync_ui();

        let hwnd_raw = hwnd.0 as usize;
        let ap_cb = Arc::clone(&airpods_inbox);
        let ot_cb = Arc::clone(&others_inbox);

        st.service = Some(BatteryService::start(
            poll_secs,
            Arc::new(move || {
                let target = HWND(hwnd_raw as *mut c_void);
                let _ = unsafe { PostMessageW(Some(target), WM_BLUETOOTH_CHANGE, WPARAM(0), LPARAM(0)) };
            }),
            Arc::new(move |ap| {
                if let Ok(mut guard) = ap_cb.lock() {
                    *guard = Some(ap);
                }
                let target = HWND(hwnd_raw as *mut c_void);
                let _ =
                    unsafe { PostMessageW(Some(target), WM_AIRPODS_UPDATE, WPARAM(0), LPARAM(0)) };
            }),
            Arc::new(move |others| {
                if let Ok(mut guard) = ot_cb.lock() {
                    *guard = Some(others);
                }
                let target = HWND(hwnd_raw as *mut c_void);
                let _ = unsafe { PostMessageW(Some(target), WM_RESULTS, WPARAM(0), LPARAM(0)) };
            }),
        ));
    }

    trim_working_set();

    log_line(&format!(
        "Egoist Battery v{} запущен (Software Direct2D)",
        env!("CARGO_PKG_VERSION")
    ));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }

    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_REPOSITION_ID);
        let _ = KillTimer(Some(hwnd), TIMER_DEBOUNCE_REFRESH_ID);
        let _ = KillTimer(Some(hwnd), TIMER_FOLLOWUP_1_ID);
        drop(Box::from_raw(state_ptr));
        CoUninitialize();
    }
    log_line("Egoist Battery завершил работу");
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppState>;
    if msg == WM_NCCREATE {
        let cs = lp.0 as *const CREATESTRUCTW;
        if !cs.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
        }
        return LRESULT(1);
    }

    let Some(cell) = ptr.as_ref() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };

    let tc_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if msg == tc_msg && msg != 0 {
        let mut st = cell.borrow_mut();
        st.widget = None;
        st.sync_ui();
        return LRESULT(0);
    }

    match msg {
        WM_AIRPODS_UPDATE => {
            let mut st = cell.borrow_mut();
            let next = st.airpods_inbox.lock().ok().and_then(|mut g| g.take());
            if let Some(ap) = next {
                let changed = st.airpods_devices != ap;
                if changed {
                    st.airpods_devices = ap;
                    st.rebuild_merged_devices();
                }
                if changed || st.tray_needs_add() {
                    st.sync_ui();
                }
            }
            LRESULT(0)
        }
        WM_RESULTS => {
            let mut st = cell.borrow_mut();
            let next = st.others_inbox.lock().ok().and_then(|mut g| g.take());
            if let Some(others) = next {
                let changed = st.other_devices != others;
                if changed {
                    st.other_devices = others;
                    st.rebuild_merged_devices();
                }
                if changed || st.tray_needs_add() {
                    st.sync_ui();
                }
            }
            LRESULT(0)
        }
        WM_WIDGET_CLICK => {
            cell.borrow_mut().toggle_flyout(false);
            LRESULT(0)
        }
        WM_WIDGET_HOVER => {
            cell.borrow_mut().show_widget_tooltip();
            LRESULT(0)
        }
        WM_WIDGET_LEAVE => {
            if let Some(ref tip) = cell.borrow().tooltip {
                tip.hide();
            }
            LRESULT(0)
        }
        WM_FLYOUT_ACTION => {
            cell.borrow_mut().handle_flyout_actions();
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            let event = (lp.0 & 0xFFFF) as u32;
            match event {
                NIN_POPUPOPEN => {
                    cell.borrow_mut().show_tray_tooltip();
                }
                NIN_POPUPCLOSE => {
                    if let Some(ref tip) = cell.borrow().tooltip {
                        tip.hide();
                    }
                }
                WM_LBUTTONUP | WM_RBUTTONUP | NIN_SELECT | NIN_KEYSELECT => {
                    let mut st = cell.borrow_mut();
                    let recently = st
                        .last_tray_toggle
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(180));
                    if !recently {
                        st.last_tray_toggle = Some(Instant::now());
                        st.toggle_flyout(true);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let mut st = cell.borrow_mut();
            if wp.0 == TIMER_REPOSITION_ID {
                let want_widget = st.config.display_mode == DisplayMode::TaskbarWidget;
                let detached = if let Some(ref w) = st.widget {
                    !w.reposition()
                } else {
                    false
                };
                if detached {
                    st.widget = None;
                }
                if (detached || st.widget.is_none()) && want_widget {
                    st.sync_ui();
                }
            } else if matches!(
                wp.0,
                TIMER_DEBOUNCE_REFRESH_ID | TIMER_FOLLOWUP_1_ID
            ) {
                let _ = KillTimer(Some(hwnd), wp.0);
                if let Some(ref svc) = st.service {
                    svc.request_refresh(false);
                }
            }
            LRESULT(0)
        }
        WM_BLUETOOTH_CHANGE => {
            schedule_hotplug_wave(hwnd);
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            // Реагируем только на реальное подключение/удаление/пересборку узлов устройств (DBT_DEVICEARRIVAL / DBT_DEVICEREMOVECOMPLETE / DBT_DEVNODES_CHANGED).
            if matches!(wp.0, 0x8000 | 0x8004 | 0x0007) {
                schedule_hotplug_wave(hwnd);
            }
            LRESULT(1)
        }
        WM_POWERBROADCAST => {
            let ev = wp.0 as u32;
            if ev == PBT_APMRESUMEAUTOMATIC || ev == PBT_APMRESUMESUSPEND {
                if let Some(ref svc) = cell.borrow().service {
                    svc.restart_ble();
                }
                schedule_hotplug_wave(hwnd);
            }
            LRESULT(1)
        }
        WM_SETTINGCHANGE => {
            let light = read_system_light_taskbar();
            let mut st = cell.borrow_mut();
            if st.light_theme != light {
                st.light_theme = light;
                if let Some(ref w) = st.widget {
                    w.set_light_theme(light);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
