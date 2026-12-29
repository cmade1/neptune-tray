//! The running app: a hidden controller window that owns the tray slots, timers and menu, and
//! the visible widget window that Windows keeps in front of the taskbar.
//!
//! The widget is owned by Explorer's taskbar window, which ties this thread's input queue to
//! Explorer's. Nothing here may block, so headset I/O runs on its own thread.

use std::cell::RefCell;
use std::mem::{offset_of, size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use windows_sys::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, SIZE,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, SelectObject};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{
    ABM_NEW, ABM_REMOVE, APPBARDATA, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, SHAppBarMessage, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::autostart;
use crate::hid::HeadsetReader;
use crate::i18n::Lang;
use crate::icon::{OwnedIcon, is_light_taskbar, render_transparent_icon, render_widget_bgra};
use crate::protocol::{HeadsetStatus, is_headset_path};
use crate::state::{LowBatteryTracker, ReconnectHold};
use crate::taskbar::{
    DockAnchor, Fullscreen, FullscreenTracker, Taskbar, is_above, tray_icon_rect,
};
use crate::win::{DcGuard, DibSection, copy_wide_truncated, last_error, wide_null};

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_APPBAR: u32 = WM_APP + 2;
const WM_HEADSET_STATUS: u32 = WM_APP + 3;
// Sent (not posted) system messages can arrive in the middle of one of our own Win32 calls, while
// the app state is borrowed. They are re-posted as these so that none is lost.
const WM_HEADSET_CHANGED: u32 = WM_APP + 4;
const WM_TASKBAR_CREATED: u32 = WM_APP + 5;
const WM_THEME_CHANGED: u32 = WM_APP + 6;

const WM_MOUSELEAVE: u32 = 0x02A3;

// Two adjacent 32px Windows 11 system tray spacer slots reserve 64px right of the `^` chevron.
const SLOT_IDS: [u32; 2] = [1, 2];

const TIMER_POLL: usize = 1;
const TIMER_RETRY: usize = 2;
const TIMER_SYNC: usize = 3;
const TIMER_SYNC_FALLBACK: usize = 4;
const TIMER_CONFIRM_FULLSCREEN: usize = 5;

const POLL_INTERVAL_MS: u32 = 30_000;
const DEVICE_SETTLE_MS: u32 = 600;
const RETRY_MS: u32 = 1_200;
const SYNC_DELAY_MS: u32 = 40;
const SYNC_FALLBACK_MS: u32 = 2_000;
const CONFIRM_FULLSCREEN_MS: u32 = 150;

const IDM_REFRESH: usize = 1001;
const IDM_AUTOSTART: usize = 1002;
const IDM_EXIT: usize = 1003;

const CONTROLLER_CLASS: &str = "NeptuneTrayController";
const WIDGET_CLASS: &str = "NeptuneTrayTaskbarWidget";

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

static SYNC_PENDING: AtomicBool = AtomicBool::new(false);

/// Registered message Explorer broadcasts when it has created a new taskbar.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Runs `f` on the app state, or returns `None` if it is already in use further up the stack.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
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
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

struct EventHook(HWINEVENTHOOK);

impl EventHook {
    /// Watches one event type, limited to `thread` unless it is 0.
    fn new(event: u32, thread: u32) -> Self {
        Self(unsafe {
            SetWinEventHook(
                event,
                event,
                null_mut(),
                Some(on_win_event),
                0,
                thread,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        })
    }
}

impl Drop for EventHook {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                UnhookWinEvent(self.0);
            }
        }
    }
}

/// Background thread that sleeps until asked to read the headset, then posts
/// `WM_HEADSET_STATUS` to the controller window.
struct HeadsetWorker {
    requests: Sender<bool>,
    results: Receiver<HeadsetStatus>,
    busy: bool,
    queued: bool,
    rescan: bool,
}

impl HeadsetWorker {
    fn spawn(controller: HWND) -> std::io::Result<Self> {
        let (requests, incoming) = channel::<bool>();
        let (outgoing, results) = channel();
        let controller = controller as isize;
        std::thread::Builder::new()
            .name("headset".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut reader = HeadsetReader::default();
                while let Ok(rescan) = incoming.recv() {
                    if outgoing.send(reader.query(rescan)).is_err() {
                        break;
                    }
                    unsafe {
                        PostMessageW(controller as HWND, WM_HEADSET_STATUS, 0, 0);
                    }
                }
            })?;
        Ok(Self {
            requests,
            results,
            busy: false,
            queued: false,
            rescan: false,
        })
    }

    /// Requests made during a running query are merged into a single follow-up query.
    fn request(&mut self) {
        if self.busy {
            self.queued = true;
        } else {
            self.busy = self.requests.send(std::mem::take(&mut self.rescan)).is_ok();
        }
    }

    fn take_result(&mut self) -> Option<HeadsetStatus> {
        let status = self.results.try_recv().ok()?;
        self.busy = false;
        if std::mem::take(&mut self.queued) {
            self.request();
        }
        Some(status)
    }
}

/// Everything that affects the widget's pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Appearance {
    status: HeadsetStatus,
    size: (i32, i32),
    light: bool,
    hovered: bool,
}

struct App {
    controller: HWND,
    lang: Lang,

    widget: HWND,
    /// Taskbar window the widget was created for, whether or not ownership succeeded.
    widget_taskbar: HWND,
    location_hook: Option<EventHook>,
    placed_at: Option<(i32, i32)>,
    painted: Option<Appearance>,
    size: (i32, i32),
    light: bool,
    hovered: bool,

    anchor: DockAnchor,
    fullscreen: FullscreenTracker,

    slots_added: [bool; 2],
    slot_tooltip: String,
    spacer_icon: Option<OwnedIcon>,

    worker: HeadsetWorker,
    status: HeadsetStatus,
    reconnect_hold: ReconnectHold,
    low_battery: LowBatteryTracker,
}

impl App {
    fn new(controller: HWND) -> std::io::Result<Self> {
        Ok(Self {
            controller,
            lang: Lang::system(),
            widget: null_mut(),
            widget_taskbar: null_mut(),
            location_hook: None,
            placed_at: None,
            painted: None,
            size: (0, 0),
            light: is_light_taskbar(),
            hovered: false,
            anchor: DockAnchor::default(),
            fullscreen: FullscreenTracker::new(),
            slots_added: [false; 2],
            slot_tooltip: String::new(),
            spacer_icon: render_transparent_icon().ok(),
            worker: HeadsetWorker::spawn(controller)?,
            status: HeadsetStatus::Disconnected,
            reconnect_hold: ReconnectHold::new(),
            low_battery: LowBatteryTracker::new(),
        })
    }

    fn on_headset_status(&mut self) {
        let Some(raw) = self.worker.take_result() else {
            return;
        };
        let (status, retry) = self.reconnect_hold.resolve(raw);
        if retry {
            self.schedule_query(RETRY_MS);
        }
        let low_level = self.low_battery.evaluate(&status);
        self.status = status;
        self.update_slots(low_level);
        self.paint();
    }

    fn on_headset_changed(&mut self) {
        self.reconnect_hold.start_hotplug_grace();
        self.worker.rescan = true;
        self.schedule_query(DEVICE_SETTLE_MS);
    }

    fn schedule_query(&self, delay_ms: u32) {
        unsafe {
            SetTimer(self.controller, TIMER_RETRY, delay_ms, None);
        }
    }

    fn on_taskbar_created(&mut self) {
        self.slots_added = [false; 2];
        self.update_slots(None);
        register_appbar(self.controller);
        self.sync(false);
    }

    /// Adds missing tray slots, refreshes their tooltip, and optionally raises a battery warning.
    fn update_slots(&mut self, low_level: Option<u8>) {
        let tooltip = self.lang.status(&self.status);
        if low_level.is_none() && self.slots_added == [true; 2] && tooltip == self.slot_tooltip {
            return;
        }
        let Some(icon) = &self.spacer_icon else {
            return;
        };

        for (idx, added) in self.slots_added.iter_mut().enumerate() {
            let mut nid = slot_data(self.controller, SLOT_IDS[idx]);
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAYICON;
            nid.hIcon = icon.0;
            copy_wide_truncated(&mut nid.szTip, &tooltip);

            if idx == 0
                && let Some(level) = low_level
            {
                nid.uFlags |= NIF_INFO;
                nid.dwInfoFlags = NIIF_WARNING;
                copy_wide_truncated(&mut nid.szInfoTitle, self.lang.low_battery_title());
                copy_wide_truncated(&mut nid.szInfo, &self.lang.low_battery_body(level));
            }

            unsafe {
                *added = (*added && Shell_NotifyIconW(NIM_MODIFY, &nid) != 0)
                    || Shell_NotifyIconW(NIM_ADD, &nid) != 0;
            }
        }
        self.slot_tooltip = tooltip;
    }

    /// Brings the widget in line with the taskbar. Cheap and free of redraws when nothing moved.
    fn sync(&mut self, confirming_fullscreen: bool) {
        let Some(taskbar) = Taskbar::find() else {
            return self.hide();
        };
        if !self.ensure_widget(taskbar.hwnd) {
            return;
        }
        if !taskbar.is_on_screen() {
            return self.hide();
        }
        match self.fullscreen.update(&taskbar, confirming_fullscreen) {
            Fullscreen::Yes => return self.hide(),
            Fullscreen::Suspected => unsafe {
                SetTimer(
                    self.controller,
                    TIMER_CONFIRM_FULLSCREEN,
                    CONFIRM_FULLSCREEN_MS,
                    None,
                );
            },
            Fullscreen::No => {}
        }

        // Explorer may not have been ready for the slots yet, e.g. right after sign-in.
        self.update_slots(None);
        let slots = SLOT_IDS.map(|uid| tray_icon_rect(self.controller, uid));
        let position = (self.anchor.locate(&taskbar, slots), taskbar.widget_y());

        self.size = taskbar.widget_size();
        self.paint();

        let hidden = unsafe { IsWindowVisible(self.widget) } == 0;
        if hidden || self.placed_at != Some(position) || !is_above(self.widget, taskbar.hwnd) {
            unsafe {
                SetWindowPos(
                    self.widget,
                    HWND_TOPMOST,
                    position.0,
                    position.1,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            self.placed_at = Some(position);
        }
    }

    /// Makes sure a widget window exists for the current taskbar. Windows destroys the widget
    /// together with its owner whenever Explorer exits.
    fn ensure_widget(&mut self, taskbar: HWND) -> bool {
        let alive = !self.widget.is_null() && unsafe { IsWindow(self.widget) } != 0;
        if alive && self.widget_taskbar == taskbar {
            return true;
        }
        if alive {
            unsafe {
                DestroyWindow(self.widget);
            }
        }
        self.placed_at = None;
        self.painted = None;
        self.hovered = false;
        self.widget_taskbar = taskbar;
        self.widget = create_widget(taskbar);
        if self.widget.is_null() {
            // Without an owner, `sync` puts the widget back in front whenever it gets covered.
            self.widget = create_widget(null_mut());
        }

        let thread = unsafe { GetWindowThreadProcessId(taskbar, null_mut()) };
        self.location_hook =
            (thread != 0).then(|| EventHook::new(EVENT_OBJECT_LOCATIONCHANGE, thread));
        !self.widget.is_null()
    }

    fn hide(&mut self) {
        if !self.widget.is_null() {
            unsafe {
                ShowWindow(self.widget, SW_HIDE);
            }
        }
        self.hovered = false;
    }

    fn on_mouse_move(&mut self) {
        if self.hovered {
            return;
        }
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.widget,
            dwHoverTime: 0,
        };
        self.hovered = unsafe { TrackMouseEvent(&mut track) } != 0;
        self.paint();
    }

    fn paint(&mut self) {
        let wanted = Appearance {
            status: self.status,
            size: self.size,
            light: self.light,
            hovered: self.hovered,
        };
        if self.widget.is_null() || self.size.0 == 0 || self.painted == Some(wanted) {
            return;
        }
        if self.draw(&wanted).is_ok() {
            self.painted = Some(wanted);
        }
    }

    fn draw(&self, look: &Appearance) -> Result<(), u32> {
        let (width, height) = (look.size.0 as usize, look.size.1 as usize);
        let pixels = render_widget_bgra(&look.status, width, height, look.light, look.hovered)?;
        let mut dib = DibSection::new(width, height)?;
        dib.pixels_mut().copy_from_slice(&pixels);
        let dc = DcGuard::memory()?;

        let size = SIZE {
            cx: look.size.0,
            cy: look.size.1,
        };
        let origin = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let previous = SelectObject(dc.0, dib.handle());
            let ok = UpdateLayeredWindow(
                self.widget,
                null_mut(),
                null(),
                &size,
                dc.0,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            );
            let error = last_error();
            SelectObject(dc.0, previous);
            if ok == 0 { Err(error) } else { Ok(()) }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        unsafe {
            for (idx, &uid) in SLOT_IDS.iter().enumerate() {
                if self.slots_added[idx] {
                    Shell_NotifyIconW(NIM_DELETE, &slot_data(self.controller, uid));
                }
            }
            SHAppBarMessage(ABM_REMOVE, &mut appbar_data(self.controller));
            if !self.widget.is_null() {
                DestroyWindow(self.widget);
            }
        }
    }
}

fn slot_data(controller: HWND, uid: u32) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = controller;
    nid.uID = uid;
    nid
}

fn appbar_data(controller: HWND) -> APPBARDATA {
    let mut data: APPBARDATA = unsafe { zeroed() };
    data.cbSize = size_of::<APPBARDATA>() as u32;
    data.hWnd = controller;
    data.uCallbackMessage = WM_APPBAR;
    data
}

/// Registers for the shell's fullscreen notifications. No screen space is ever reserved.
fn register_appbar(controller: HWND) {
    unsafe {
        SHAppBarMessage(ABM_NEW, &mut appbar_data(controller));
    }
}

fn create_widget(owner: HWND) -> HWND {
    let class = wide_null(WIDGET_CLASS);
    unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    }
}

/// Schedules one `sync` shortly, however many events ask for it in the meantime.
fn request_sync(controller: HWND) {
    if !SYNC_PENDING.swap(true, Ordering::Relaxed)
        && unsafe { SetTimer(controller, TIMER_SYNC, SYNC_DELAY_MS, None) } == 0
    {
        SYNC_PENDING.store(false, Ordering::Relaxed);
    }
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    with_app(|app| {
        let relevant = event == EVENT_SYSTEM_FOREGROUND
            || (object == OBJID_WINDOW
                && (hwnd == app.widget_taskbar
                    || unsafe { IsChild(app.widget_taskbar, hwnd) } != 0));
        if relevant {
            request_sync(app.controller);
        }
    });
}

fn show_context_menu() {
    // Copy what the menu needs: TrackPopupMenu pumps messages, so the state must not stay borrowed.
    let Some((controller, lang, status)) =
        with_app(|app| (app.controller, app.lang, app.lang.status(&app.status)))
    else {
        return;
    };
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let _menu_guard = MenuGuard(menu);
        let add = |flags, id, text: &str| {
            AppendMenuW(menu, MF_STRING | flags, id, wide_null(text).as_ptr());
        };
        let autostart = if autostart::is_enabled() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        add(MF_GRAYED, 0, &status);
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(0, IDM_REFRESH, lang.menu_refresh());
        add(autostart, IDM_AUTOSTART, lang.menu_autostart());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(0, IDM_EXIT, lang.menu_exit());

        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(controller);
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            controller,
            null(),
        );
        PostMessageW(controller, WM_NULL, 0, 0);
    }
}

/// Reads the device path out of a WM_DEVICECHANGE notification and checks for our headset.
unsafe fn is_headset_event(wparam: WPARAM, lparam: LPARAM) -> bool {
    if !matches!(wparam as u32, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) || lparam == 0 {
        return false;
    }
    let header = lparam as *const DEV_BROADCAST_HDR;
    unsafe {
        if (*header).dbch_devicetype != DBT_DEVTYP_DEVICEINTERFACE {
            return false;
        }
        let name_offset = offset_of!(DEV_BROADCAST_DEVICEINTERFACE_W, dbcc_name);
        let units = ((*header).dbch_size as usize).saturating_sub(name_offset) / 2;
        let name = header.cast::<u8>().add(name_offset).cast::<u16>();
        is_headset_path(&String::from_utf16_lossy(std::slice::from_raw_parts(
            name, units,
        )))
    }
}

unsafe extern "system" fn controller_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let post = |message| unsafe {
        PostMessageW(hwnd, message, 0, 0);
    };
    match msg {
        WM_TIMER => match wparam {
            TIMER_POLL => {
                with_app(|app| app.worker.request());
            }
            TIMER_RETRY => {
                unsafe { KillTimer(hwnd, TIMER_RETRY) };
                with_app(|app| app.worker.request());
            }
            TIMER_SYNC => {
                unsafe { KillTimer(hwnd, TIMER_SYNC) };
                SYNC_PENDING.store(false, Ordering::Relaxed);
                with_app(|app| app.sync(false));
            }
            TIMER_SYNC_FALLBACK => {
                with_app(|app| app.sync(false));
            }
            TIMER_CONFIRM_FULLSCREEN => {
                unsafe { KillTimer(hwnd, TIMER_CONFIRM_FULLSCREEN) };
                with_app(|app| app.sync(true));
            }
            _ => {}
        },
        WM_HEADSET_STATUS => {
            with_app(App::on_headset_status);
        }
        WM_HEADSET_CHANGED => {
            with_app(App::on_headset_changed);
        }
        WM_TASKBAR_CREATED => {
            with_app(App::on_taskbar_created);
        }
        WM_THEME_CHANGED => {
            with_app(|app| {
                app.light = is_light_taskbar();
                app.paint();
            });
        }
        WM_APPBAR => request_sync(hwnd),
        WM_DEVICECHANGE => {
            if unsafe { is_headset_event(wparam, lparam) } {
                post(WM_HEADSET_CHANGED);
            }
            return 1;
        }
        WM_POWERBROADCAST => {
            if wparam as u32 == PBT_APMRESUMEAUTOMATIC {
                post(WM_HEADSET_CHANGED);
            }
            return 1;
        }
        WM_SETTINGCHANGE => {
            post(WM_THEME_CHANGED);
            request_sync(hwnd);
        }
        WM_DISPLAYCHANGE => request_sync(hwnd),
        WM_TRAYICON => on_click(lparam as u32 & 0xFFFF),
        WM_COMMAND => match wparam & 0xFFFF {
            IDM_REFRESH => on_click(WM_LBUTTONUP),
            IDM_AUTOSTART => {
                let _ = autostart::set_enabled(!autostart::is_enabled());
            }
            IDM_EXIT => {
                unsafe { DestroyWindow(hwnd) };
            }
            _ => {}
        },
        // Posted for the same reason as above: exiting must not happen inside a borrowed call.
        WM_CLOSE => unsafe {
            PostMessageW(hwnd, WM_COMMAND, IDM_EXIT, 0);
        },
        WM_DESTROY => {
            // Slots and appbar registration must go while their window still exists.
            drop(APP.take());
            unsafe { PostQuitMessage(0) };
        }
        other if other == TASKBAR_CREATED.load(Ordering::Relaxed) => post(WM_TASKBAR_CREATED),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

/// Shared by the widget and the tray slots underneath it.
fn on_click(event: u32) {
    match event {
        WM_LBUTTONUP => {
            with_app(|app| app.worker.request());
        }
        WM_RBUTTONUP => show_context_menu(),
        _ => {}
    }
}

unsafe extern "system" fn widget_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONUP | WM_RBUTTONUP => on_click(msg),
        WM_MOUSEMOVE => {
            with_app(App::on_mouse_move);
        }
        WM_MOUSELEAVE => {
            with_app(|app| {
                app.hovered = false;
                app.paint();
            });
        }
        // Explorer hands over the widget's scale through the taskbar, not through this message.
        WM_DPICHANGED => {
            with_app(|app| request_sync(app.controller));
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

fn register_class(name: &str, proc: WNDPROC) -> Result<(), u32> {
    let name = wide_null(name);
    unsafe {
        let mut class: WNDCLASSW = zeroed();
        class.lpfnWndProc = proc;
        class.hInstance = GetModuleHandleW(null());
        class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        class.lpszClassName = name.as_ptr();
        if RegisterClassW(&class) == 0 {
            return Err(last_error());
        }
    }
    Ok(())
}

pub fn run_tray_app() -> Result<(), u32> {
    unsafe {
        let mutex_name = wide_null("Local\\NeptuneTray_SingleInstance");
        let mutex = CreateMutexW(null(), 0, mutex_name.as_ptr());
        let mutex_error = GetLastError();
        if mutex.is_null() {
            return Err(mutex_error.max(1));
        }
        let _mutex_guard = MutexGuard(mutex);
        if mutex_error == ERROR_ALREADY_EXISTS {
            return Ok(());
        }

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide_null("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );
        register_class(CONTROLLER_CLASS, Some(controller_proc))?;
        register_class(WIDGET_CLASS, Some(widget_proc))?;

        // A hidden top-level window rather than a message-only one, which would miss broadcasts.
        let class = wide_null(CONTROLLER_CLASS);
        let controller = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if controller.is_null() {
            return Err(last_error());
        }

        let mut filter: DEV_BROADCAST_DEVICEINTERFACE_W = zeroed();
        filter.dbcc_size = size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32;
        filter.dbcc_devicetype = DBT_DEVTYP_DEVICEINTERFACE;
        filter.dbcc_classguid = GUID_DEVINTERFACE_HID;
        let _dev_notify_guard = DevNotifyGuard(RegisterDeviceNotificationW(
            controller,
            (&raw const filter).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        ));

        let mut app = App::new(controller).map_err(|e| e.raw_os_error().unwrap_or(1) as u32)?;
        app.worker.request();
        app.on_taskbar_created();
        APP.set(Some(app));

        let _foreground_hook = EventHook::new(EVENT_SYSTEM_FOREGROUND, 0);
        SetCoalescableTimer(controller, TIMER_POLL, POLL_INTERVAL_MS, None, 1_000);
        SetCoalescableTimer(controller, TIMER_SYNC_FALLBACK, SYNC_FALLBACK_MS, None, 500);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lays out a notification the way Windows does: fixed header, then the NUL-terminated path.
    fn notification(devicetype: u32, path: &str) -> Vec<u32> {
        let name_offset = offset_of!(DEV_BROADCAST_DEVICEINTERFACE_W, dbcc_name);
        let mut bytes = vec![0u8; name_offset];
        bytes.extend(wide_null(path).iter().flat_map(|unit| unit.to_le_bytes()));
        let size = bytes.len() as u32;
        bytes[..4].copy_from_slice(&size.to_le_bytes());
        bytes[4..8].copy_from_slice(&devicetype.to_le_bytes());
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect()
    }

    #[test]
    fn reacts_only_to_the_headset_arriving_or_leaving() {
        let check = |event: u32, buffer: &[u32]| unsafe {
            is_headset_event(event as WPARAM, buffer.as_ptr() as LPARAM)
        };
        let headset = notification(
            DBT_DEVTYP_DEVICEINTERFACE,
            r"\\?\HID#VID_373B&PID_1262&MI_02#8&1#{guid}",
        );
        let mouse = notification(
            DBT_DEVTYP_DEVICEINTERFACE,
            r"\\?\HID#VID_046D&PID_C08B#8&1#{guid}",
        );
        assert!(check(DBT_DEVICEARRIVAL, &headset));
        assert!(check(DBT_DEVICEREMOVECOMPLETE, &headset));
        assert!(!check(DBT_DEVNODES_CHANGED, &headset));
        assert!(!check(DBT_DEVICEARRIVAL, &mouse));
        assert!(!check(
            DBT_DEVICEARRIVAL,
            &notification(DBT_DEVTYP_DEVICEINTERFACE + 1, "vid_373b&pid_1262")
        ));
        assert!(!unsafe { is_headset_event(DBT_DEVICEARRIVAL as WPARAM, 0) });
    }
}
