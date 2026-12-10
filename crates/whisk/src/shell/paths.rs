//! Where Whisk keeps its files. Owner: shell.
//!
//! - `%APPDATA%\Whisk\config.toml` (roams with the user profile)
//! - `%LOCALAPPDATA%\Whisk\logs\<instance>.log` (machine-local)

use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::GUID;

fn known_folder(id: &GUID, env_fallback: &str) -> PathBuf {
    // SAFETY: `id` is a valid GUID for the call; the returned PWSTR is
    // CoTaskMem-allocated, read once and freed exactly once below.
    let from_shell = unsafe {
        match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => None,
        }
    };
    from_shell
        .map(PathBuf::from)
        .or_else(|| std::env::var_os(env_fallback).map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
}

/// `%APPDATA%\Whisk`.
pub fn roaming_dir() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData, "APPDATA").join("Whisk")
}

/// `%LOCALAPPDATA%\Whisk`.
pub fn local_dir() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA").join("Whisk")
}

/// `%LOCALAPPDATA%\Whisk\logs`.
pub fn log_dir() -> PathBuf {
    local_dir().join("logs")
}

/// Null-terminated UTF-16 for Win32 calls.
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain([0]).collect()
}
