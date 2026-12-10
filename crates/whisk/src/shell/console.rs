//! Console attachment for a GUI-subsystem exe. Owner: shell.
//!
//! Whisk is built with `windows_subsystem = "windows"` so it never flashes a
//! console. When started from a terminal (cmd, PowerShell) it has no stdout,
//! so CLI modes attach to the parent's console. When started from WSL or with
//! redirected output, stdout is already a pipe or file and is left alone.

use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};

pub fn attach_parent_console() {
    // SAFETY: GetStdHandle has no preconditions; it only reads process parameters.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let has_stdout = matches!(out, Ok(h) if !h.is_invalid() && !h.0.is_null());
    if !has_stdout {
        // SAFETY: AttachConsole has no memory-safety preconditions; failure
        // (no parent console) is expected and ignored.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}
