//! Keep one tray owner per interactive Windows session, including during MSI upgrades.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, WAIT_OBJECT_0},
        System::Threading::{CreateEventW, SetEvent, WaitForSingleObject},
    },
    core::w,
};

pub struct Instance {
    show: OwnedHandle,
    quit: OwnedHandle,
}

impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        // SAFETY: Both event names are static, nul-terminated UTF-16. The
        // returned handles belong to this process and are closed by OwnedHandle.
        unsafe {
            let show = CreateEventW(std::ptr::null(), 0, 0, w!("Local\\cfbrouter.desktop.show"));
            if show.is_null() {
                return Err(io::Error::last_os_error());
            }
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            let show = OwnedHandle::from_raw_handle(show);
            if exists {
                SetEvent(show.as_raw_handle());
                return Ok(None);
            }
            let quit = CreateEventW(std::ptr::null(), 0, 0, w!("Local\\cfbrouter.desktop.quit"));
            if quit.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(Self {
                show,
                quit: OwnedHandle::from_raw_handle(quit),
            }))
        }
    }

    pub fn poll(&self) -> Option<super::Action> {
        // SAFETY: Both handles remain open for the duration of this call.
        unsafe {
            if WaitForSingleObject(self.quit.as_raw_handle(), 0) == WAIT_OBJECT_0 {
                Some(super::Action::Quit)
            } else if WaitForSingleObject(self.show.as_raw_handle(), 0) == WAIT_OBJECT_0 {
                Some(super::Action::Show)
            } else {
                None
            }
        }
    }
}
