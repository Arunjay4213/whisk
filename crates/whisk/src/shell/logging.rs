//! Tiny file logger: `%LOCALAPPDATA%\Whisk\logs\<instance>.log`. Owner: shell.
//!
//! `log` formats the line on the calling thread and hands it to a writer
//! thread over a channel, so the UI thread never waits on the disk (antivirus
//! scanners can make a single write take tens of milliseconds). The writer
//! thread blocks in `recv`, so it costs no CPU while idle.
//!
//! The file is capped at [`MAX_BYTES`]: when it grows past that it is renamed
//! to `<instance>.1.log` (replacing the older one) and a new file is started,
//! so logs never take more than about 2 MB.
//!
//! Never call `log` from the keyboard hook callback: it allocates.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::time::Duration;

use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;

pub const MAX_BYTES: u64 = 1024 * 1024;

enum Msg {
    Line(String),
    /// Write everything queued so far, then acknowledge.
    Flush(SyncSender<()>),
}

struct Logger {
    tx: Sender<Msg>,
    path: PathBuf,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Path of the current log file for `instance`.
pub fn path_for(instance: &str) -> PathBuf {
    super::paths::log_dir().join(format!("{instance}.log"))
}

/// The open log file's path, if `init` ran.
pub fn current_path() -> Option<PathBuf> {
    LOGGER.get().map(|l| l.path.clone())
}

/// Opens the log for `instance` and starts the writer thread. Later calls are no-ops.
pub fn init(instance: &str) {
    if LOGGER.get().is_some() {
        return;
    }
    let path = path_for(instance);
    let (tx, rx) = mpsc::channel();
    if LOGGER.set(Logger { tx, path: path.clone() }).is_ok() {
        let spawned = std::thread::Builder::new()
            .name("whisk-log".into())
            .stack_size(64 * 1024)
            .spawn(move || writer(path, rx));
        if spawned.is_err() {
            return;
        }
        log(&format!("whisk {} ({}) started, pid {}", crate::VERSION, std::env::consts::ARCH, std::process::id()));
    }
}

/// Appends one timestamped line. No-op before `init`.
pub fn log(line: &str) {
    if let Some(l) = LOGGER.get() {
        let _ = l.tx.send(Msg::Line(stamp(line)));
    }
}

/// Waits up to `timeout` for every queued line to reach the file.
pub fn flush(timeout: Duration) {
    if let Some(l) = LOGGER.get() {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if l.tx.send(Msg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }
}

/// Writes a line straight to the file from the calling thread, bypassing the
/// writer thread. For the panic and crash paths only (the process is about to end).
pub fn write_now(line: &str) {
    if let Some(l) = LOGGER.get()
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&l.path)
    {
        let _ = f.write_all(stamp(line).as_bytes());
    }
}

/// `2026-12-10 14:03:22.123 [t1234] text\r\n`.
fn stamp(line: &str) -> String {
    // SAFETY: GetLocalTime and GetCurrentThreadId have no preconditions.
    let (t, tid) = unsafe { (GetLocalTime(), GetCurrentThreadId()) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} [t{tid}] {line}\r\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

fn open(path: &PathBuf) -> Option<(File, u64)> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let f = OpenOptions::new().create(true).append(true).open(path).ok()?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    Some((f, len))
}

fn rotate(path: &PathBuf) {
    let old = path.with_extension("1.log");
    let _ = std::fs::rename(path, old);
}

fn writer(path: PathBuf, rx: Receiver<Msg>) {
    let mut file = open(&path);
    if let Some((_, len)) = &file
        && *len >= MAX_BYTES
    {
        drop(file.take()); // closes the handle before the rename
        rotate(&path);
        file = open(&path);
    }
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::Line(line) => {
                if file.is_none() {
                    file = open(&path); // the folder may have been deleted; try again
                }
                let Some((f, len)) = file.as_mut() else { continue };
                if f.write_all(line.as_bytes()).is_ok() {
                    *len += line.len() as u64;
                } else {
                    file = None;
                    continue;
                }
                if *len >= MAX_BYTES {
                    drop(file.take()); // closes the handle before the rename
                    rotate(&path);
                    file = open(&path);
                }
            }
            Msg::Flush(ack) => {
                if let Some((f, _)) = file.as_mut() {
                    let _ = f.flush();
                }
                let _ = ack.try_send(());
            }
        }
    }
}

/// `log!("fmt", args)` convenience.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::shell::logging::log(&format!($($t)*)) };
}
