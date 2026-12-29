//! GPUI owns the popup. Keep it alive while hidden so the tray can reopen it.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
        Shell::{ABE_LEFT, ABE_TOP, ABM_GETTASKBARPOS, APPBARDATA, SHAppBarMessage},
        WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetWindowLongW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED,
            LoadImageW, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER,
            SendMessageW, SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow,
            WM_SETICON, WS_CAPTION, WS_SYSMENU,
        },
    },
};

pub const ICON_ID: u16 = 101;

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

// GPUI popups are tool windows with no system menu. Enable the native
// Close button and Alt+F4 without exposing maximize or resize controls.
fn frame(hwnd: HWND, width: i32, height: i32, dpi: u32) -> (i32, i32) {
    let mut rect = RECT {
        right: width,
        bottom: height,
        ..Default::default()
    };
    // SAFETY: The caller resolved a live GPUI window on its owning thread.
    // Shared resource icons live for the lifetime of the executable.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE).cast_unsigned();
        let wanted = style | WS_CAPTION | WS_SYSMENU;
        if style != wanted {
            SetWindowLongW(hwnd, GWL_STYLE, wanted.cast_signed());
            for (kind, side) in [(ICON_SMALL, 16), (ICON_BIG, 32)] {
                let icon = LoadImageW(
                    GetModuleHandleW(std::ptr::null()),
                    usize::from(ICON_ID) as *const u16,
                    IMAGE_ICON,
                    side,
                    side,
                    LR_SHARED,
                );
                if !icon.is_null() {
                    SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
                }
            }
        }
        let extended = GetWindowLongW(hwnd, GWL_EXSTYLE).cast_unsigned();
        AdjustWindowRectExForDpi(&raw mut rect, wanted, 0, extended, dpi);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

pub fn resize(view: gpui::AnyWindowHandle, width: u16, height: u16, cx: &mut gpui::AsyncApp) {
    let Ok(Some(hwnd)) = view.update(cx, |_, window, _| handle(window)) else {
        return;
    };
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
    let dpi = if dpi == 0 { 96 } else { dpi };
    let scale = |value: u16| {
        let scaled = (u32::from(value) * dpi + 48) / 96;
        i32::try_from(scaled).unwrap_or(i32::MAX)
    };
    let RECT {
        left,
        top,
        right,
        bottom,
    } = monitor.rcWork;
    let (width, height) = frame(hwnd, scale(width), scale(height), dpi);
    let width = width.min(right - left);
    let height = height.min(bottom - top);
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
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
    }
}
