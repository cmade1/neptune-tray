use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DBT_DEVTYP_DEVICEINTERFACE,
    DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    HDEVNOTIFY, HMENU, KillTimer, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterDeviceNotificationW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, UnregisterDeviceNotification,
    WM_APP, WM_COMMAND, WM_DESTROY, WM_DEVICECHANGE, WM_DPICHANGED, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::autostart;
use crate::hid::query_headset;
use crate::icon::{OwnedIcon, is_light_taskbar, render_icon};
use crate::protocol::HeadsetStatus;
use crate::state::{LowBatteryTracker, NotificationAlert, TrayView, build_tray_view};

const WM_TRAYICON: u32 = WM_APP + 1;
const TRAY_ICON_ID: u32 = 1;

const TIMER_POLL: usize = 1;
const TIMER_HOTPLUG: usize = 2;
const POLL_INTERVAL_MS: u32 = 30_000;
const HOTPLUG_DEBOUNCE_MS: u32 = 600;

const IDM_REFRESH: usize = 1001;
const IDM_AUTOSTART: usize = 1002;
const IDM_EXIT: usize = 1003;

struct MutexGuard(HANDLE);
impl Drop for MutexGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct DevNotifyGuard(HDEVNOTIFY);
impl Drop for DevNotifyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                UnregisterDeviceNotification(self.0);
            }
        }
    }
}

struct MenuGuard(HMENU);
impl Drop for MenuGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DestroyMenu(self.0);
            }
        }
    }
}

struct AppState {
    hwnd: HWND,
    taskbar_created_msg: u32,
    icon_added: bool,
    current_icon: Option<OwnedIcon>,
    current_status: HeadsetStatus,
    current_view: TrayView,
    low_battery: LowBatteryTracker,
}

pub fn copy_wide_truncated(dst: &mut [u16], text: &str) {
    if dst.is_empty() {
        return;
    }
    dst.fill(0);
    let max_units = dst.len() - 1;
    let mut written = 0usize;

    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        if written + encoded.len() > max_units {
            break;
        }
        dst[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    }
    dst[written] = 0;
}

fn wide_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

impl AppState {
    fn refresh(&mut self) {
        let status = query_headset();
        let alert = self.low_battery.evaluate(&status);
        self.current_status = status;
        self.current_view = build_tray_view(&status);
        self.push_to_tray(alert.as_ref());
    }

    fn redraw_theme_or_dpi(&mut self) {
        self.push_to_tray(None);
    }

    fn recreate_after_explorer_restart(&mut self) {
        self.icon_added = false;
        self.push_to_tray(None);
    }

    fn push_to_tray(&mut self, alert: Option<&NotificationAlert>) {
        let light = is_light_taskbar();
        let Ok(new_icon) = render_icon(&self.current_view.icon, light) else {
            return;
        };

        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = new_icon.0;
        copy_wide_truncated(&mut nid.szTip, &self.current_view.tooltip);

        if let Some( toast ) = alert {
            nid.uFlags |= NIF_INFO;
            nid.dwInfoFlags = NIIF_WARNING;
            copy_wide_truncated(&mut nid.szInfoTitle, toast.title);
            copy_wide_truncated(&mut nid.szInfo, &toast.body);
        }

        let cmd = if self.icon_added { NIM_MODIFY } else { NIM_ADD };
        let ok = unsafe { Shell_NotifyIconW(cmd, &nid) != 0 };
        if ok {
            self.icon_added = true;
        } else if self.icon_added {
            // Fallback in case Explorer dropped the icon before TaskbarCreated arrived.
            self.icon_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) != 0 };
        }

        // Replace previous OwnedIcon AFTER Shell_NotifyIconW copies the HICON so old HICON is cleanly destroyed.
        self.current_icon = Some(new_icon);
    }

    fn remove_from_tray(&mut self) {
        if self.icon_added {
            let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = TRAY_ICON_ID;
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.icon_added = false;
        }
        self.current_icon = None;
    }
}

fn show_context_menu(hwnd: HWND, menu_status: &str) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let _menu_guard = MenuGuard(menu);

        let status_w = wide_null(menu_status);
        let refresh_w = wide_null("Refresh Now");
        let autostart_w = wide_null("Launch at Windows Startup");
        let exit_w = wide_null("Exit");

        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, status_w.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, IDM_REFRESH, refresh_w.as_ptr());

        let autostart_flags = MF_STRING
            | if autostart::is_enabled() {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        AppendMenuW(menu, autostart_flags, IDM_AUTOSTART, autostart_w.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, IDM_EXIT, exit_w.as_ptr());

        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);

        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppState> };
    if !state_ptr.is_null() {
        let state_cell = unsafe { &*state_ptr };
        match msg {
            WM_TIMER => {
                if wparam == TIMER_POLL {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.refresh();
                    }
                    return 0;
                } else if wparam == TIMER_HOTPLUG {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        unsafe {
                            KillTimer(hwnd, TIMER_HOTPLUG);
                        }
                        st.refresh();
                    }
                    return 0;
                }
            }
            WM_DEVICECHANGE => {
                unsafe {
                    SetTimer(hwnd, TIMER_HOTPLUG, HOTPLUG_DEBOUNCE_MS, None);
                }
                return 0;
            }
            WM_SETTINGCHANGE | WM_DPICHANGED => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.redraw_theme_or_dpi();
                }
                return 0;
            }
            WM_TRAYICON => {
                let event = (lparam as u32) & 0xFFFF;
                if event == WM_LBUTTONUP {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.refresh();
                    }
                    return 0;
                } else if event == WM_RBUTTONUP {
                    if let Some((menu_hwnd, menu_status)) = snapshot_menu_context(state_cell) {
                        show_context_menu(menu_hwnd, &menu_status);
                    }
                    return 0;
                }
            }
            WM_COMMAND => {
                let cmd_id = wparam & 0xFFFF;
                match cmd_id {
                    IDM_REFRESH => {
                        if let Ok(mut st) = state_cell.try_borrow_mut() {
                            st.refresh();
                        }
                        return 0;
                    }
                    IDM_AUTOSTART => {
                        let next = !autostart::is_enabled();
                        let _ = autostart::set_enabled(next);
                        return 0;
                    }
                    IDM_EXIT => {
                        unsafe {
                            DestroyWindow(hwnd);
                        }
                        return 0;
                    }
                    _ => {}
                }
            }
            WM_DESTROY => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.remove_from_tray();
                }
                unsafe {
                    PostQuitMessage(0);
                }
                return 0;
            }
            other => {
                let recreated = state_cell
                    .try_borrow()
                    .map(|st| st.taskbar_created_msg != 0 && other == st.taskbar_created_msg)
                    .unwrap_or(false);
                if recreated {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.recreate_after_explorer_restart();
                    }
                    return 0;
                }
            }
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn run_tray_app() -> Result<(), u32> {
    unsafe {
        let mutex_name = wide_null("Local\\NeptuneTray_SingleInstance");
        let mutex = CreateMutexW(null(), 0, mutex_name.as_ptr());
        if mutex.is_null() {
            return Err(GetLastError().max(1));
        }
        let _mutex_guard = MutexGuard(mutex);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }

        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let hinstance = GetModuleHandleW(null());
        let class_name = wide_null("NeptuneTrayHiddenWindow");

        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class_name.as_ptr();

        if RegisterClassW(&wc) == 0 {
            return Err(GetLastError().max(1));
        }

        // Hidden top-level tool window (NOT HWND_MESSAGE) so broadcast messages like
        // TaskbarCreated and WM_SETTINGCHANGE are delivered.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            return Err(GetLastError().max(1));
        }

        let taskbar_msg_name = wide_null("TaskbarCreated");
        let taskbar_created_msg = RegisterWindowMessageW(taskbar_msg_name.as_ptr());

        let initial_status = HeadsetStatus::Disconnected;
        let initial_view = build_tray_view(&initial_status);

        let state_box = Box::new(RefCell::new(AppState {
            hwnd,
            taskbar_created_msg,
            icon_added: false,
            current_icon: None,
            current_status: initial_status,
            current_view: initial_view,
            low_battery: LowBatteryTracker::new(),
        }));
        let state_raw = Box::into_raw(state_box);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw as isize);

        let mut filter: DEV_BROADCAST_DEVICEINTERFACE_W = zeroed();
        filter.dbcc_size = size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32;
        filter.dbcc_devicetype = DBT_DEVTYP_DEVICEINTERFACE;
        filter.dbcc_classguid = GUID_DEVINTERFACE_HID;

        let dev_notify = RegisterDeviceNotificationW(
            hwnd,
            (&filter as *const DEV_BROADCAST_DEVICEINTERFACE_W).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );
        let _dev_notify_guard = DevNotifyGuard(dev_notify);

        if let Ok(mut st) = (*state_raw).try_borrow_mut() {
            st.refresh();
        }
        SetTimer(hwnd, TIMER_POLL, POLL_INTERVAL_MS, None);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        KillTimer(hwnd, TIMER_POLL);
        KillTimer(hwnd, TIMER_HOTPLUG);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if let Ok(mut st) = (*state_raw).try_borrow_mut() {
            st.remove_from_tray();
        }
        drop(Box::from_raw(state_raw));

        Ok(())
    }
}

fn snapshot_menu_context(state_cell: &RefCell<AppState>) -> Option<(HWND, String)> {
    let st = state_cell.try_borrow().ok()?;
    Some((st.hwnd, st.current_view.menu_status.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_utf16_with_guaranteed_null_terminator_and_no_split_surrogate() {
        let mut buf = [0xFFFFu16; 8];
        copy_wide_truncated(&mut buf, "ATK 40%");
        assert_eq!(
            String::from_utf16(&buf[..7]).expect("valid utf16"),
            "ATK 40%"
        );
        assert_eq!(buf[7], 0);

        let mut small = [0xFFFFu16; 4];
        copy_wide_truncated(&mut small, "AB\u{1F50B}");
        assert_eq!(small[0], u16::from(b'A'));
        assert_eq!(small[1], u16::from(b'B'));
        assert_eq!(small[2], 0);
    }

    #[test]
    fn menu_snapshot_releases_refcell_borrow_before_modal_menu_pump() {
        let status = HeadsetStatus::Disconnected;
        let cell = RefCell::new(AppState {
            hwnd: null_mut(),
            taskbar_created_msg: 0,
            icon_added: false,
            current_icon: None,
            current_status: status,
            current_view: build_tray_view(&status),
            low_battery: LowBatteryTracker::new(),
        });

        let (_hwnd, label) = snapshot_menu_context(&cell).expect("should snapshot");
        assert_eq!(label, "ATK Neptune N9 V2 Ultimate: Disconnected");
        // While modal TrackPopupMenu would be open using `label`, mutable borrow must succeed for timers/hotplug.
        assert!(cell.try_borrow_mut().is_ok());
    }
}
