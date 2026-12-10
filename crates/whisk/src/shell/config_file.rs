//! `%APPDATA%\Whisk\config.toml`: created with commented defaults on first
//! run, parsed by `whisk_core::config`, watched for changes. Owner: shell.
//!
//! Loading never fails: an unreadable file is a warning and the last good
//! config stays in force. The watcher is one thread blocked in
//! `WaitForMultipleObjects` on a directory change notification and a stop
//! event, so it costs no CPU while nothing changes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use whisk_core::config::{self, Config, ConfigWarning};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::PCWSTR;

use super::paths::wide;

/// Files bigger than this are not read (a config is a few hundred bytes).
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// `--config PATH`, set once at startup before anything reads the config.
static OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Use this file instead of the default (from `--config`). Call before the
/// first [`load`]; later calls are ignored.
pub fn set_path_override(path: PathBuf) {
    let _ = OVERRIDE.set(path);
}

/// Path of the config file: the `--config` override, or `%APPDATA%\Whisk\config.toml`.
pub fn path() -> PathBuf {
    match OVERRIDE.get() {
        Some(p) => p.clone(),
        None => super::paths::roaming_dir().join("config.toml"),
    }
}

/// What reading the file produced.
pub enum Loaded {
    /// The file was read and parsed (possibly with warnings for single lines).
    Parsed { config: Config, warnings: Vec<ConfigWarning>, text: String },
    /// The file could not be read at all; the caller keeps its last good config.
    Unreadable(ConfigWarning),
}

static CREATED_THIS_RUN: AtomicBool = AtomicBool::new(false);

/// Whether this process wrote the default file (the first run for this user).
pub fn created_this_run() -> bool {
    CREATED_THIS_RUN.load(Ordering::Relaxed)
}

/// Creates the default file if there is none. Returns a warning if that failed.
pub fn ensure_exists() -> Option<ConfigWarning> {
    let p = path();
    if p.exists() {
        return None;
    }
    let text = config::default_file_text().replace('\n', "\r\n");
    let result = p.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&p, text));
    match result {
        Ok(()) => {
            CREATED_THIS_RUN.store(true, Ordering::Relaxed);
            None
        }
        Err(e) => Some(file_warning(format!("could not create {}: {e}", p.display()))),
    }
}

fn file_warning(message: String) -> ConfigWarning {
    ConfigWarning { line: 0, message }
}

/// Reads and parses the file; invalid values fall back to `last_good`.
pub fn read(last_good: &Config) -> Loaded {
    let p = path();
    let meta = match std::fs::metadata(&p) {
        Ok(m) => m,
        Err(e) => return Loaded::Unreadable(file_warning(format!("could not read {}: {e}", p.display()))),
    };
    if meta.len() > MAX_FILE_BYTES {
        return Loaded::Unreadable(file_warning(format!("{} is larger than 64 KB; not read", p.display())));
    }
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) => return Loaded::Unreadable(file_warning(format!("could not read {}: {e}", p.display()))),
    };
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => return Loaded::Unreadable(file_warning("config.toml is not UTF-8 text; save it as UTF-8".into())),
    };
    let (config, warnings) = config::parse_onto(&text, last_good);
    Loaded::Parsed { config, warnings, text }
}

/// Startup load: creates the default file if missing, reads and parses.
/// Never fails: I/O errors become warnings and defaults are used.
pub fn load() -> (Config, Vec<ConfigWarning>) {
    let mut warnings: Vec<ConfigWarning> = ensure_exists().into_iter().collect();
    match read(&Config::default()) {
        Loaded::Parsed { config, warnings: w, .. } => {
            warnings.extend(w);
            (config, warnings)
        }
        Loaded::Unreadable(w) => {
            warnings.push(w);
            (Config::default(), warnings)
        }
    }
}

/// Background watcher of the config folder. Posts `message` to `target` on
/// every change in the folder; the receiver debounces. Stops on drop.
pub struct Watcher {
    stop: HANDLE,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    pub fn start(target: HWND, message: u32) -> windows::core::Result<Watcher> {
        let dir = path().parent().map(PathBuf::from).unwrap_or_else(super::paths::roaming_dir);
        let _ = std::fs::create_dir_all(&dir);
        let dir_w = wide(&dir);
        // SAFETY: `dir_w` is a live null-terminated path; the returned handles are
        // owned by the watcher thread (change) and by Watcher (stop).
        let (change, stop) = unsafe {
            let change = FindFirstChangeNotificationW(
                PCWSTR(dir_w.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE,
            )?;
            let stop = match CreateEventW(None, true, false, PCWSTR::null()) {
                Ok(h) => h,
                Err(e) => {
                    let _ = FindCloseChangeNotification(change);
                    return Err(e);
                }
            };
            (change, stop)
        };
        // Raw values cross the thread boundary; the handles stay valid until the
        // thread exits (change) and until Drop after the join (stop).
        let (change_raw, stop_raw, target_raw) = (change.0 as isize, stop.0 as isize, target.0 as isize);
        let thread = std::thread::Builder::new()
            .name("whisk-config-watch".into())
            .stack_size(64 * 1024)
            .spawn(move || watch(HANDLE(change_raw as *mut _), HANDLE(stop_raw as *mut _), HWND(target_raw as *mut _), message));
        match thread {
            Ok(t) => Ok(Watcher { stop, thread: Some(t) }),
            Err(_) => {
                // SAFETY: the thread never started, so we still own both handles.
                unsafe {
                    let _ = FindCloseChangeNotification(change);
                    let _ = CloseHandle(stop);
                }
                Err(windows::core::Error::from_thread())
            }
        }
    }
}

fn watch(change: HANDLE, stop: HANDLE, target: HWND, message: u32) {
    loop {
        // SAFETY: both handles are valid until this function returns (see Watcher).
        let woke = unsafe { WaitForMultipleObjects(&[change, stop], false, INFINITE) };
        if woke != WAIT_OBJECT_0 {
            break; // stop event, or the folder vanished (WAIT_FAILED)
        }
        // SAFETY: posting to a window; a destroyed target just makes the post fail.
        let _ = unsafe { PostMessageW(Some(target), message, WPARAM(0), LPARAM(0)) };
        // SAFETY: re-arms our own change handle.
        if unsafe { FindNextChangeNotification(change) }.is_err() {
            break;
        }
    }
    // SAFETY: the change handle belongs to this thread and is closed once.
    let _ = unsafe { FindCloseChangeNotification(change) };
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: `stop` is our event handle; it is closed only after the thread has exited.
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: as above.
        unsafe {
            let _ = CloseHandle(self.stop);
        }
    }
}
