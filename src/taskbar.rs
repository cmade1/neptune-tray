//! Reads the taskbar's geometry and decides where, and whether, the widget is shown.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GW_HWNDNEXT, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowRect, IsIconic, IsWindowVisible, IsZoomed,
};

use crate::win::wide_null;

const BASE_WIDGET_W: i32 = 64;
const BASE_WIDGET_H: i32 = 28;

/// How long the last good position outlives failing tray slot lookups.
const ANCHOR_HOLD: Duration = Duration::from_secs(5);

/// Shell surfaces that may cover the whole monitor without being a fullscreen app.
const SHELL_CLASSES: [&str; 10] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "XamlExplorerHostIslandWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "ForegroundStagingWindow",
    "MultitaskingViewFrame",
    "TaskSwitcherWnd",
    "Windows.UI.Core.CoreWindow",
];

#[derive(Clone, Copy)]
pub struct Taskbar {
    pub hwnd: HWND,
    pub dpi: i32,
    rect: RECT,
    monitor: RECT,
}

impl Taskbar {
    /// The primary taskbar, or `None` while Explorer is not running.
    pub fn find() -> Option<Self> {
        unsafe {
            let hwnd = FindWindowW(wide_null("Shell_TrayWnd").as_ptr(), null());
            if hwnd.is_null() {
                return None;
            }
            Some(Self {
                hwnd,
                dpi: GetDpiForWindow(hwnd).max(96) as i32,
                rect: window_rect(hwnd)?,
                monitor: monitor_rect(hwnd)?,
            })
        }
    }

    /// False while an auto-hiding taskbar is tucked below the screen edge.
    pub fn is_on_screen(&self) -> bool {
        let visible = unsafe { IsWindowVisible(self.hwnd) } != 0;
        visible && self.rect.top < self.monitor.bottom - 4
    }

    pub fn widget_size(&self) -> (i32, i32) {
        (BASE_WIDGET_W * self.dpi / 96, BASE_WIDGET_H * self.dpi / 96)
    }

    pub fn widget_y(&self) -> i32 {
        self.rect.top + (self.rect.bottom - self.rect.top - self.widget_size().1) / 2
    }

    /// Centers the widget over the two adjacent tray slots, if Explorer shows both on the taskbar.
    fn slot_x(&self, slots: [Option<RECT>; 2]) -> Option<i32> {
        let [Some(a), Some(b)] = slots else {
            return None;
        };
        let on_taskbar = |r: &RECT| {
            r.right - r.left > 8
                && r.bottom - r.top > 8
                && r.top >= self.rect.top - 4
                && r.bottom <= self.rect.bottom + 4
        };
        let tolerance = (8 * self.dpi / 96).max(6);
        let adjacent =
            (a.right - b.left).abs() <= tolerance || (b.right - a.left).abs() <= tolerance;
        if !on_taskbar(&a) || !on_taskbar(&b) || !adjacent {
            return None;
        }
        let left = a.left.min(b.left);
        let right = a.right.max(b.right);
        Some((left + (right - left - self.widget_size().0) / 2).max(0))
    }

    /// Position left of the notification area, for when the tray slots are in the overflow menu.
    fn fallback_x(&self, notify: Option<RECT>) -> i32 {
        let anchor_right = match notify {
            Some(r) if r.right - r.left > 20 => r.left + 8 * self.dpi / 96,
            _ => self.rect.right - 232 * self.dpi / 96,
        };
        (anchor_right - self.widget_size().0).max(0)
    }

    fn notify_rect(&self) -> Option<RECT> {
        let class = wide_null("TrayNotifyWnd");
        let hwnd = unsafe { FindWindowExW(self.hwnd, null_mut(), class.as_ptr(), null()) };
        window_rect(hwnd)
    }

    /// Changes only when remembered horizontal positions stop being meaningful.
    fn layout_key(&self) -> (i32, i32, i32) {
        (self.rect.left, self.rect.right, self.dpi)
    }

    fn covered_by(&self, hwnd: HWND) -> bool {
        unsafe {
            !hwnd.is_null()
                && IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0
                && !SHELL_CLASSES.contains(&class_name(hwnd).as_str())
                && window_rect(hwnd)
                    .is_some_and(|r| covers_monitor(r, self.monitor, IsZoomed(hwnd) != 0))
        }
    }
}

/// Remembers the last good horizontal position so that one failed slot lookup, common while
/// Explorer rearranges the tray, does not make the widget jump.
#[derive(Default)]
pub struct DockAnchor {
    last: Option<((i32, i32, i32), i32)>,
    missing_since: Option<Instant>,
}

impl DockAnchor {
    pub fn locate(&mut self, taskbar: &Taskbar, slots: [Option<RECT>; 2]) -> i32 {
        self.resolve(taskbar, slots, Instant::now(), || taskbar.notify_rect())
    }

    fn resolve(
        &mut self,
        taskbar: &Taskbar,
        slots: [Option<RECT>; 2],
        now: Instant,
        notify: impl FnOnce() -> Option<RECT>,
    ) -> i32 {
        let key = taskbar.layout_key();
        if let Some(x) = taskbar.slot_x(slots) {
            self.last = Some((key, x));
            self.missing_since = None;
            return x;
        }
        let since = *self.missing_since.get_or_insert(now);
        match self.last {
            Some((last_key, x)) if last_key == key && now - since < ANCHOR_HOLD => x,
            _ => {
                self.last = None;
                taskbar.fallback_x(notify())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fullscreen {
    No,
    /// Seen once; check again shortly, since window transitions briefly look the same.
    Suspected,
    Yes,
}

/// Tracks the app covering the taskbar's monitor.
pub struct FullscreenTracker {
    app: HWND,
    confirmed: bool,
}

impl FullscreenTracker {
    pub fn new() -> Self {
        Self {
            app: null_mut(),
            confirmed: false,
        }
    }

    /// `confirming` is true when this check was scheduled by an earlier `Suspected` result.
    pub fn update(&mut self, taskbar: &Taskbar, confirming: bool) -> Fullscreen {
        let foreground = unsafe { GetForegroundWindow() };
        // A video keeps covering this monitor while the user works on another one.
        let elsewhere = foreground.is_null()
            || unsafe { monitor_rect(foreground) }
                .is_some_and(|m| !same_rect(&m, &taskbar.monitor));
        let app = if elsewhere { self.app } else { foreground };
        let covered = taskbar.covered_by(app);
        self.advance(app, covered, confirming)
    }

    fn advance(&mut self, app: HWND, covered: bool, confirming: bool) -> Fullscreen {
        if !covered {
            *self = Self::new();
            return Fullscreen::No;
        }
        if app != self.app {
            // Switching between two fullscreen apps needs no new confirmation.
            self.app = app;
        } else if confirming {
            self.confirmed = true;
        }
        if self.confirmed {
            Fullscreen::Yes
        } else {
            Fullscreen::Suspected
        }
    }
}

fn covers_monitor(window: RECT, monitor: RECT, maximized: bool) -> bool {
    // Maximized windows overhang the screen by their resize border. With an auto-hiding taskbar
    // they span the whole monitor, but the taskbar still slides in above them.
    if maximized && window.left < monitor.left && window.top < monitor.top {
        return false;
    }
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

fn same_rect(a: &RECT, b: &RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = unsafe { zeroed() };
    (!hwnd.is_null() && unsafe { GetWindowRect(hwnd, &mut rect) } != 0).then_some(rect)
}

unsafe fn monitor_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcMonitor)
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// Screen rectangle of one of our own tray icons.
pub fn tray_icon_rect(owner: HWND, uid: u32) -> Option<RECT> {
    unsafe {
        let mut id: NOTIFYICONIDENTIFIER = zeroed();
        id.cbSize = size_of::<NOTIFYICONIDENTIFIER>() as u32;
        id.hWnd = owner;
        id.uID = uid;
        let mut rect = zeroed();
        (Shell_NotifyIconGetRect(&id, &mut rect) == 0).then_some(rect)
    }
}

/// Whether `upper` is in front of `lower` in the z-order.
pub fn is_above(upper: HWND, lower: HWND) -> bool {
    let mut current = upper;
    // The bound guards against the z-order changing underneath the walk.
    for _ in 0..512 {
        current = unsafe { GetWindow(current, GW_HWNDNEXT) };
        if current.is_null() {
            return false;
        }
        if current == lower {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn taskbar() -> Taskbar {
        Taskbar {
            hwnd: null_mut(),
            dpi: 96,
            rect: rect(0, 1032, 1920, 1080),
            monitor: rect(0, 0, 1920, 1080),
        }
    }

    const NOTIFY_LEFT: i32 = 1619;

    fn notify() -> Option<RECT> {
        Some(rect(NOTIFY_LEFT, 1032, 1920, 1080))
    }

    #[test]
    fn docks_over_adjacent_slots_in_either_order() {
        let tb = taskbar();
        let a = Some(rect(1651, 1032, 1683, 1080));
        let b = Some(rect(1683, 1032, 1715, 1080));
        assert_eq!(tb.slot_x([a, b]), Some(1651));
        assert_eq!(tb.slot_x([b, a]), Some(1651));
        assert_eq!(tb.widget_y(), 1042);

        let in_overflow = Some(rect(1650, 900, 1682, 932));
        assert_eq!(tb.slot_x([a, in_overflow]), None);
        assert_eq!(tb.slot_x([a, None]), None);
    }

    #[test]
    fn scales_with_dpi() {
        let mut tb = taskbar();
        tb.dpi = 144;
        assert_eq!(tb.widget_size(), (96, 42));
    }

    #[test]
    fn keeps_last_position_through_short_lookup_failures() {
        let mut tb = taskbar();
        let mut anchor = DockAnchor::default();
        let slots = [
            Some(rect(1651, 1032, 1683, 1080)),
            Some(rect(1683, 1032, 1715, 1080)),
        ];
        let start = Instant::now();
        let fallback = NOTIFY_LEFT + 8 - 64;

        assert_eq!(anchor.resolve(&tb, [None, None], start, notify), fallback);
        assert_eq!(anchor.resolve(&tb, slots, start, notify), 1651);

        let soon = start + Duration::from_secs(1);
        assert_eq!(anchor.resolve(&tb, [None, None], soon, notify), 1651);
        let late = soon + ANCHOR_HOLD;
        assert_eq!(anchor.resolve(&tb, [None, None], late, notify), fallback);

        // A resolution change invalidates the remembered position at once.
        assert_eq!(anchor.resolve(&tb, slots, late, notify), 1651);
        tb.rect.right = 2560;
        assert_eq!(anchor.resolve(&tb, [None, None], late, notify), fallback);
    }

    #[test]
    fn tells_fullscreen_from_maximized_windows() {
        let monitor = rect(0, 0, 1920, 1080);
        assert!(covers_monitor(monitor, monitor, false));
        assert!(covers_monitor(monitor, monitor, true));
        assert!(!covers_monitor(rect(-8, -8, 1928, 1040), monitor, true));
        assert!(!covers_monitor(rect(-8, -8, 1928, 1088), monitor, true));
        assert!(!covers_monitor(rect(100, 100, 900, 700), monitor, false));

        let second = rect(1920, 0, 3840, 1080);
        assert!(!covers_monitor(second, monitor, false));
    }

    #[test]
    fn hides_only_after_a_second_look_and_shows_immediately() {
        let mut tracker = FullscreenTracker::new();
        let game = 0x10 as HWND;
        let video = 0x20 as HWND;
        assert_eq!(tracker.advance(game, true, false), Fullscreen::Suspected);
        assert_eq!(tracker.advance(game, true, false), Fullscreen::Suspected);
        assert_eq!(tracker.advance(game, true, true), Fullscreen::Yes);
        assert_eq!(tracker.advance(video, true, false), Fullscreen::Yes);
        assert_eq!(tracker.advance(video, false, false), Fullscreen::No);
        assert_eq!(tracker.advance(game, true, true), Fullscreen::Suspected);
    }
}
