//! GPUI owns the popup. Keep it alive while hidden so the tray can reopen it.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{ABE_LEFT, ABE_TOP, ABM_GETTASKBARPOS, APPBARDATA, SHAppBarMessage},
        WindowsAndMessaging::{
            SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos,
            ShowWindow,
        },
    },
};

fn handle(window: &gpui::Window) -> Option<HWND> {
    let RawWindowHandle::Win32(win) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    Some(win.hwnd.get() as HWND)
}

pub fn show(window: &gpui::Window) {
    if let Some(hwnd) = handle(window) {
        // SAFETY: GPUI keeps the HWND alive for the lifetime of the borrowed window.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
    }
}

pub fn hide(window: &gpui::Window) {
    if let Some(hwnd) = handle(window) {
        // SAFETY: The HWND belongs to this window. Hiding it preserves the handle.
        unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

pub fn resize(window: &gpui::Window, width: u16, height: u16) {
    let Some(hwnd) = handle(window) else { return };
    let mut bar = APPBARDATA {
        cbSize: size_of::<APPBARDATA>().try_into().expect("APPBARDATA size"),
        ..Default::default()
    };
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>()
            .try_into()
            .expect("MONITORINFO size"),
        ..Default::default()
    };
    // SAFETY: Both out parameters have the documented sizes. If the taskbar
    // cannot be located, use the monitor that already contains this window.
    let dpi = unsafe {
        let display = if SHAppBarMessage(ABM_GETTASKBARPOS, &raw mut bar) == 0 {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromRect(&raw const bar.rc, MONITOR_DEFAULTTONEAREST)
        };
        if display.is_null() || GetMonitorInfoW(display, &raw mut monitor) == 0 {
            return;
        }
        GetDpiForWindow(hwnd)
    };
    let scale = |value: u16| {
        let scaled = u32::from(value) * if dpi == 0 { 96 } else { dpi } / 96;
        i32::try_from(scaled).unwrap_or(i32::MAX)
    };
    let RECT {
        left,
        top,
        right,
        bottom,
    } = monitor.rcWork;
    let width = scale(width).min(right - left);
    let height = scale(height).min(bottom - top);
    let margin = scale(8);
    let x = if bar.uEdge == ABE_LEFT {
        left + margin
    } else {
        right - width - margin
    };
    let y = if bar.uEdge == ABE_TOP {
        top + margin
    } else {
        bottom - height - margin
    };
    // SAFETY: The HWND is live. Changing views must not take focus from another app.
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x.clamp(left, right - width),
            y.clamp(top, bottom - height),
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}
