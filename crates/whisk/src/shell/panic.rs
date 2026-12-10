//! Crash handling. Owner: shell.
//!
//! On a Rust panic (any thread) or an unhandled SEH exception the process must
//! end at once, so the system Alt+Tab comes back immediately:
//!
//! 1. The keyboard hook registered with [`register_keyboard_hook`] is removed.
//! 2. The message, location and thread are written to the log (queued lines
//!    are flushed first, waiting at most 200 ms) and a crash marker file is
//!    written, so the next start can tell the user what happened.
//! 3. The process ends with `TerminateProcess`, exit code [`EXIT_PANIC`] or
//!    [`EXIT_EXCEPTION`].
//!
//! Why `TerminateProcess` and not the default abort: `abort` raises a fast-fail
//! exception that Windows Error Reporting handles, and WER can keep the process
//! suspended for seconds while it writes a report. A suspended process that
//! still owns a low-level keyboard hook delays every keystroke on the desktop
//! until Windows times the hook out. Terminating ourselves removes the hook now.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{HHOOK, UnhookWindowsHookEx};

use super::logging;

pub const EXIT_PANIC: u32 = 101;
pub const EXIT_EXCEPTION: u32 = 102;

/// Raw HHOOK of the keyboard hook, 0 when none. Written by the hook thread.
static KEYBOARD_HOOK: AtomicIsize = AtomicIsize::new(0);
static CRASH_MARKER: OnceLock<PathBuf> = OnceLock::new();

/// Installs the panic hook and the unhandled-exception filter.
/// Call first thing in `main` for long-running modes, after `logging::init`.
pub fn install(instance: &str) {
    let _ = CRASH_MARKER.set(crash_marker_path(instance));
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".into());
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        die(EXIT_PANIC, &format!("PANIC on thread '{name}' at {location}: {payload}"));
    }));
    // SAFETY: registers a plain function pointer; it stays valid for the life of the process.
    unsafe { SetUnhandledExceptionFilter(Some(on_exception)) };
}

/// The keyboard hook thread calls this right after `SetWindowsHookExW`
/// succeeds (and with `None` after it unhooks), so a crash can unhook first.
pub fn register_keyboard_hook(hook: Option<HHOOK>) {
    KEYBOARD_HOOK.store(hook.map_or(0, |h| h.0 as isize), Ordering::SeqCst);
}

/// `%LOCALAPPDATA%\Whisk\logs\<instance>.crash`: present after a crash.
pub fn crash_marker_path(instance: &str) -> PathBuf {
    super::paths::log_dir().join(format!("{instance}.crash"))
}

/// Takes the crash marker left by a previous run, if any, and returns its text.
pub fn take_crash_marker(instance: &str) -> Option<String> {
    let path = crash_marker_path(instance);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    Some(text)
}

fn unhook_keyboard() {
    let raw = KEYBOARD_HOOK.swap(0, Ordering::SeqCst);
    if raw != 0 {
        // SAFETY: `raw` is an HHOOK this process installed and has not unhooked
        // (the swap guarantees it is only unhooked once). Failure is harmless:
        // TerminateProcess below removes it anyway.
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(raw as *mut _)) };
    }
}

fn die(code: u32, message: &str) -> ! {
    unhook_keyboard();
    logging::flush(Duration::from_millis(200));
    logging::write_now(message);
    if let Some(marker) = CRASH_MARKER.get() {
        let _ = std::fs::write(marker, message);
    }
    eprintln!("whisk: {message}");
    // SAFETY: terminating our own process; the pseudo-handle is always valid.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code);
    }
    std::process::abort()
}

unsafe extern "system" fn on_exception(info: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the OS passes valid exception pointers for the duration of the call.
    let (code, addr) = unsafe {
        match info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) {
            Some(r) => (r.ExceptionCode, r.ExceptionAddress as usize),
            None => (NTSTATUS(0), 0),
        }
    };
    die(EXIT_EXCEPTION, &format!("UNHANDLED EXCEPTION 0x{:08X} at 0x{addr:X}", code.0 as u32))
}
