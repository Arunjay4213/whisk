//! Start with Windows via the HKCU Run value named "Whisk". Owner: shell.
//!
//! Only `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Whisk` is ever
//! written. Task Manager's "Startup apps" switch lives in
//! `...\Explorer\StartupApproved\Run\Whisk`; Whisk only reads it, so the
//! menu can say truthfully when startup was turned off there.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const VALUE: PCWSTR = w!("Whisk");

/// What the Run value says about this exe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutostartState {
    /// No Run value.
    Off,
    /// The Run value starts this exe with this instance.
    On,
    /// The Run value starts this exe, but Task Manager's Startup apps switch is off.
    DisabledInTaskManager,
    /// The Run value starts something else (another copy of Whisk).
    OtherCommand(String),
}

/// The Run command for this exe: `"C:\...\whisk.exe"` plus `--instance NAME`
/// when the instance is not "default".
pub fn command_for(instance: &str) -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    if instance == "default" { format!("\"{exe}\"") } else { format!("\"{exe}\" --instance {instance}") }
}

fn read_string(key: PCWSTR, value: PCWSTR) -> Result<Option<String>, WIN32_ERROR> {
    let mut buf = [0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: buf/bytes describe a writable buffer of `bytes` bytes for the call.
    let err = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if err == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if err.is_err() {
        return Err(err);
    }
    let n = (bytes as usize / 2).saturating_sub(1);
    Ok(Some(String::from_utf16_lossy(&buf[..n.min(buf.len())])))
}

/// Whether Task Manager's Startup apps switch is off for the "Whisk" entry.
fn disabled_in_task_manager() -> bool {
    let mut buf = [0u8; 16];
    let mut bytes = buf.len() as u32;
    // SAFETY: buf/bytes describe a writable buffer of `bytes` bytes for the call.
    let err = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, APPROVED_KEY, VALUE, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes))
    };
    // First byte 0x02/0x06 = enabled, 0x03/0x07 = disabled (odd = off).
    err.is_ok() && bytes > 0 && buf[0] & 1 == 1
}

pub fn state(instance: &str) -> AutostartState {
    match read_string(RUN_KEY, VALUE) {
        Ok(None) | Err(_) => AutostartState::Off,
        Ok(Some(cmd)) if cmd.trim().eq_ignore_ascii_case(&command_for(instance)) => {
            if disabled_in_task_manager() { AutostartState::DisabledInTaskManager } else { AutostartState::On }
        }
        Ok(Some(cmd)) => AutostartState::OtherCommand(cmd),
    }
}

/// Adds (pointing at this exe) or removes the HKCU Run value. Never touches HKLM.
pub fn set_enabled(instance: &str, enabled: bool) -> windows::core::Result<()> {
    if enabled {
        let cmd: Vec<u16> = command_for(instance).encode_utf16().chain([0]).collect();
        // SAFETY: `cmd` is a live null-terminated UTF-16 buffer of the given byte length.
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, REG_SZ.0, Some(cmd.as_ptr().cast()), (cmd.len() * 2) as u32)
        }
        .ok()
    } else {
        // SAFETY: constant null-terminated strings.
        let err = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
        if err == ERROR_FILE_NOT_FOUND { Ok(()) } else { err.ok() }
    }
}
