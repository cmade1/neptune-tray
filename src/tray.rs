use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC,
    HGDIOBJ, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, QUNS_BUSY,
    QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DBT_DEVTYP_DEVICEINTERFACE,
    DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowExW, FindWindowW, GWLP_USERDATA, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, HDEVNOTIFY, HMENU, HWND_TOPMOST, IDC_ARROW, IsWindowVisible, KillTimer,
    LoadCursorW, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterDeviceNotificationW, RegisterWindowMessageW,
    SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, ULW_ALPHA, UnregisterDeviceNotification,
    UpdateLayeredWindow, WM_COMMAND, WM_DESTROY, WM_DEVICECHANGE, WM_DPICHANGED, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NULL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::autostart;
use crate::hid::query_headset;
use crate::icon::{OwnedIcon, is_light_taskbar, render_icon, render_widget_bgra};
use crate::protocol::HeadsetStatus;
use crate::state::{
    LowBatteryTracker, NotificationAlert, ReconnectHold, TrayView, build_tray_view,
};

const TOAST_ICON_ID: u32 = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_POLL: usize = 1;
const TIMER_HOTPLUG: usize = 2;
const TIMER_DOCK: usize = 3;
const TIMER_TOAST_CLEANUP: usize = 4;

const POLL_INTERVAL_MS: u32 = 30_000;
const HOTPLUG_INITIAL_MS: u32 = 600;
const HOTPLUG_RETRY_MS: u32 = 1_200;
const DOCK_SYNC_MS: u32 = 500;
const TOAST_LIFETIME_MS: u32 = 10_000;

const BASE_WIDGET_W: usize = 66;
const BASE_WIDGET_H: usize = 28;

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

struct DcGuard(HDC);
impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteDC(self.0);
            }
        }
    }
}

struct GdiObjGuard(HGDIOBJ);
impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
}

struct AppState {
    hwnd: HWND,
    taskbar_created_msg: u32,
    width: usize,
    height: usize,
    last_x: i32,
    last_y: i32,
    visible: bool,
    hovered: bool,
    tracking_mouse: bool,
    toast_active: bool,
    toast_icon: Option<OwnedIcon>,
    current_status: HeadsetStatus,
    current_view: TrayView,
    reconnect_hold: ReconnectHold,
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

fn widget_size_for_dpi(dpi: u32) -> (usize, usize) {
    let d = dpi.max(96) as usize;
    ((BASE_WIDGET_W * d) / 96, (BASE_WIDGET_H * d) / 96)
}

unsafe fn is_fullscreen_active(widget_hwnd: HWND, shell_tray: HWND) -> bool {
    let mut qstate = 0;
    if unsafe { SHQueryUserNotificationState(&mut qstate) } == 0
        && (qstate == QUNS_BUSY
            || qstate == QUNS_RUNNING_D3D_FULL_SCREEN
            || qstate == QUNS_PRESENTATION_MODE)
    {
        return true;
    }

    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() || fg == widget_hwnd || fg == shell_tray {
        return false;
    }

    let mut cls_buf = [0u16; 64];
    let cls_len = unsafe { GetClassNameW(fg, cls_buf.as_mut_ptr(), cls_buf.len() as i32) };
    if cls_len > 0 {
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]);
        if cls == "Progman" || cls == "WorkerW" {
            return false;
        }
    }

    let mut fg_rect: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(fg, &mut fg_rect) } == 0 {
        return false;
    }
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    fg_rect.left <= 0
        && fg_rect.top <= 0
        && fg_rect.right >= screen_w
        && fg_rect.bottom >= screen_h
}

impl AppState {
    fn refresh(&mut self) {
        let raw_status = query_headset();
        let (display_status, needs_fast_retry) = self.reconnect_hold.resolve(raw_status);

        if needs_fast_retry {
            unsafe {
                SetTimer(self.hwnd, TIMER_HOTPLUG, HOTPLUG_RETRY_MS, None);
            }
        } else {
            unsafe {
                KillTimer(self.hwnd, TIMER_HOTPLUG);
            }
        }

        let alert = self.low_battery.evaluate(&display_status);
        self.current_status = display_status;
        self.current_view = build_tray_view(&display_status);
        self.paint_widget();
        if let Some(toast) = alert {
            self.show_low_battery_toast(&toast);
        }
    }

    fn sync_taskbar_position(&mut self) {
        unsafe {
            let tray_cls = wide_null("Shell_TrayWnd");
            let tray = FindWindowW(tray_cls.as_ptr(), null());
            if tray.is_null() || IsWindowVisible(tray) == 0 {
                self.hide_widget();
                return;
            }

            if is_fullscreen_active(self.hwnd, tray) {
                self.hide_widget();
                return;
            }

            let mut tray_rect: RECT = zeroed();
            if GetWindowRect(tray, &mut tray_rect) == 0 {
                self.hide_widget();
                return;
            }

            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            // Auto-hidden taskbar parked off the bottom edge of the screen
            if tray_rect.top >= screen_h - 4 {
                self.hide_widget();
                return;
            }

            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let (new_w, new_h) = widget_size_for_dpi(dpi);
            let size_changed = new_w != self.width || new_h != self.height;
            if size_changed {
                self.width = new_w;
                self.height = new_h;
            }

            let notify_cls = wide_null("TrayNotifyWnd");
            let notify = FindWindowExW(tray, null_mut(), notify_cls.as_ptr(), null());
            let mut notify_rect: RECT = zeroed();
            let has_notify = !notify.is_null()
                && GetWindowRect(notify, &mut notify_rect) != 0
                && (notify_rect.right - notify_rect.left) > 20;

            // Tuck flush against the visible `^` overflow chevron (TrayNotifyWnd includes ~12px
            // invisible left padding before the chevron glyph).
            let inset = ((8 * dpi) / 96) as i32;
            let anchor_right = if has_notify {
                notify_rect.left + inset
            } else {
                tray_rect.right - ((232 * dpi) / 96) as i32
            };

            let x = (anchor_right - self.width as i32).max(0);
            let tray_h = (tray_rect.bottom - tray_rect.top).max(self.height as i32);
            let y = tray_rect.top + (tray_h - self.height as i32) / 2;

            self.last_x = x;
            self.last_y = y;

            if size_changed || !self.visible {
                self.paint_widget();
            }

            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                self.width as i32,
                self.height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            self.visible = true;
        }
    }

    fn hide_widget(&mut self) {
        if self.visible {
            unsafe {
                ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
            self.hovered = false;
            self.tracking_mouse = false;
        }
    }

    fn paint_widget(&mut self) {
        let light = is_light_taskbar();
        let Ok(pixels) = render_widget_bgra(
            &self.current_status,
            self.width,
            self.height,
            light,
            self.hovered,
        ) else {
            return;
        };

        unsafe {
            let mem_dc = CreateCompatibleDC(null_mut());
            if mem_dc.is_null() {
                return;
            }
            let _dc_guard = DcGuard(mem_dc);

            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.width as i32,
                biHeight: -(self.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };

            let mut bits_ptr: *mut core::ffi::c_void = null_mut();
            let color_bmp: HBITMAP = CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                null_mut(),
                0,
            );
            if color_bmp.is_null() || bits_ptr.is_null() {
                return;
            }
            let _bmp_guard = GdiObjGuard(color_bmp);

            {
                let dst = std::slice::from_raw_parts_mut(
                    bits_ptr.cast::<u32>(),
                    self.width * self.height,
                );
                dst.copy_from_slice(&pixels);
            }

            let old_bmp = SelectObject(mem_dc, color_bmp);
            let pt_dst = POINT {
                x: self.last_x,
                y: self.last_y,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: self.width as i32,
                cy: self.height as i32,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            UpdateLayeredWindow(
                self.hwnd,
                null_mut(),
                &pt_dst,
                &size,
                mem_dc,
                &pt_src,
                0,
                &blend,
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old_bmp);
        }
    }

    fn show_low_battery_toast(&mut self, toast: &NotificationAlert) {
        self.clear_toast_icon();
        let light = is_light_taskbar();
        let Ok(icon) = render_icon(&self.current_view.icon, light) else {
            return;
        };

        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = TOAST_ICON_ID;
        nid.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
        nid.hIcon = icon.0;
        nid.dwInfoFlags = NIIF_WARNING;
        copy_wide_truncated(&mut nid.szTip, &self.current_view.tooltip);
        copy_wide_truncated(&mut nid.szInfoTitle, toast.title);
        copy_wide_truncated(&mut nid.szInfo, &toast.body);

        if unsafe { Shell_NotifyIconW(NIM_ADD, &nid) != 0 } {
            self.toast_active = true;
            self.toast_icon = Some(icon);
            unsafe {
                SetTimer(self.hwnd, TIMER_TOAST_CLEANUP, TOAST_LIFETIME_MS, None);
            }
        }
    }

    fn clear_toast_icon(&mut self) {
        if self.toast_active {
            let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = TOAST_ICON_ID;
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
                KillTimer(self.hwnd, TIMER_TOAST_CLEANUP);
            }
            self.toast_active = false;
        }
        self.toast_icon = None;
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

fn snapshot_menu_context(state_cell: &RefCell<AppState>) -> Option<(HWND, String)> {
    let st = state_cell.try_borrow().ok()?;
    Some((st.hwnd, st.current_view.menu_status.clone()))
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
                if wparam == TIMER_POLL || wparam == TIMER_HOTPLUG {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.refresh();
                    }
                    return 0;
                } else if wparam == TIMER_DOCK {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.sync_taskbar_position();
                    }
                    return 0;
                } else if wparam == TIMER_TOAST_CLEANUP {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.clear_toast_icon();
                    }
                    return 0;
                }
            }
            WM_DEVICECHANGE => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.reconnect_hold.start_hotplug_grace();
                }
                unsafe {
                    SetTimer(hwnd, TIMER_HOTPLUG, HOTPLUG_INITIAL_MS, None);
                }
                return 0;
            }
            WM_SETTINGCHANGE | WM_DPICHANGED => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.sync_taskbar_position();
                    st.paint_widget();
                }
                return 0;
            }
            WM_MOUSEMOVE => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    if !st.tracking_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            TrackMouseEvent(&mut tme);
                        }
                        st.tracking_mouse = true;
                    }
                    if !st.hovered {
                        st.hovered = true;
                        st.paint_widget();
                    }
                }
                return 0;
            }
            WM_MOUSELEAVE => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.tracking_mouse = false;
                    if st.hovered {
                        st.hovered = false;
                        st.paint_widget();
                    }
                }
                return 0;
            }
            WM_LBUTTONUP => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.refresh();
                }
                return 0;
            }
            WM_RBUTTONUP => {
                if let Some((menu_hwnd, menu_status)) = snapshot_menu_context(state_cell) {
                    show_context_menu(menu_hwnd, &menu_status);
                }
                return 0;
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
                    st.clear_toast_icon();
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
                        st.visible = false;
                        st.sync_taskbar_position();
                        st.paint_widget();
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
        let class_name = wide_null("NeptuneTrayTaskbarWidget");

        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinstance;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.lpszClassName = class_name.as_ptr();

        if RegisterClassW(&wc) == 0 {
            return Err(GetLastError().max(1));
        }

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            BASE_WIDGET_W as i32,
            BASE_WIDGET_H as i32,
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
        let (init_w, init_h) = widget_size_for_dpi(GetDpiForWindow(hwnd).max(96));

        let initial_status = HeadsetStatus::Disconnected;
        let initial_view = build_tray_view(&initial_status);

        let state_box = Box::new(RefCell::new(AppState {
            hwnd,
            taskbar_created_msg,
            width: init_w,
            height: init_h,
            last_x: 0,
            last_y: 0,
            visible: false,
            hovered: false,
            tracking_mouse: false,
            toast_active: false,
            toast_icon: None,
            current_status: initial_status,
            current_view: initial_view,
            reconnect_hold: ReconnectHold::new(),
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
            st.sync_taskbar_position();
            st.paint_widget();
        }
        SetTimer(hwnd, TIMER_POLL, POLL_INTERVAL_MS, None);
        SetTimer(hwnd, TIMER_DOCK, DOCK_SYNC_MS, None);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        KillTimer(hwnd, TIMER_POLL);
        KillTimer(hwnd, TIMER_HOTPLUG);
        KillTimer(hwnd, TIMER_DOCK);
        KillTimer(hwnd, TIMER_TOAST_CLEANUP);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if let Ok(mut st) = (*state_raw).try_borrow_mut() {
            st.clear_toast_icon();
        }
        drop(Box::from_raw(state_raw));

        Ok(())
    }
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
            width: BASE_WIDGET_W,
            height: BASE_WIDGET_H,
            last_x: 0,
            last_y: 0,
            visible: false,
            hovered: false,
            tracking_mouse: false,
            toast_active: false,
            toast_icon: None,
            current_status: status,
            current_view: build_tray_view(&status),
            reconnect_hold: ReconnectHold::new(),
            low_battery: LowBatteryTracker::new(),
        });

        let (_hwnd, label) = snapshot_menu_context(&cell).expect("should snapshot");
        assert_eq!(label, "ATK Neptune N9 V2 Ultimate: Disconnected");
        assert!(cell.try_borrow_mut().is_ok());
    }
}
