//! One running Whisk per instance name: a named mutex `Local\Whisk-<instance>`. Owner: shell.
//!
//! A second start finds the first instance's shell window (class
//! [`super::tray::WINDOW_CLASS`], title `Whisk-<instance>`), posts it the
//! registered message [`super::tray::SECOND_INSTANCE_MESSAGE`] and exits. The
//! first instance then resumes if it was paused and shows a notification.

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, RegisterWindowMessageW};
use windows::core::PCWSTR;

use super::paths::wide;
use super::tray;

/// Held for the life of the process; dropping it releases the instance name.
pub struct InstanceGuard {
    handle: HANDLE,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: we own this handle and close it exactly once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Which way acquiring the instance went.
pub enum Acquire {
    /// This process is the instance.
    Acquired(InstanceGuard),
    /// Another process already runs this instance.
    AlreadyRunning,
}

pub fn mutex_name(instance: &str) -> String {
    format!("Local\\Whisk-{instance}")
}

pub fn acquire(instance: &str) -> windows::core::Result<Acquire> {
    let name = wide(mutex_name(instance));
    // SAFETY: `name` is a live null-terminated UTF-16 string for the call;
    // GetLastError is read immediately after, on the same thread.
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr()))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return Ok(Acquire::AlreadyRunning);
        }
        Ok(Acquire::Acquired(InstanceGuard { handle }))
    }
}

/// How signalling the running instance went.
#[derive(Debug, PartialEq, Eq)]
pub enum Signal {
    Delivered,
    /// The other instance holds the name but has no shell window (yet, or it is hung in startup).
    NoWindow,
}

/// Tells the running instance that the user started Whisk again. Retries for
/// up to one second in case the first instance is still starting.
pub fn signal_running(instance: &str) -> Signal {
    let class = wide(tray::WINDOW_CLASS);
    let title = wide(tray::window_title(instance));
    let msg_name = wide(tray::SECOND_INSTANCE_MESSAGE);
    for _ in 0..20 {
        // SAFETY: all strings are live null-terminated UTF-16 for the calls.
        unsafe {
            if let Ok(hwnd) = FindWindowW(PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr())) {
                let msg = RegisterWindowMessageW(PCWSTR(msg_name.as_ptr()));
                if PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)).is_ok() {
                    return Signal::Delivered;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Signal::NoWindow
}
