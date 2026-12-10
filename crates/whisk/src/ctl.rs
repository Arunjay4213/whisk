//! Control channel: named pipe `\\.\pipe\whisk-<instance>` served by a
//! background thread; requests are handed to the UI thread with
//! `WM_WHISK_CTL` and answered from there. Owner: testkit.
//!
//! Wire format: one UTF-8 line per request (`show`, `next`, `prev`, `commit`,
//! `cancel`, `quit`, `state`), one JSON line per response. `state` returns the
//! switcher phase, selection, query, rows, window count, timings, private
//! bytes and GDI/USER handle counts.

use windows::Win32::Foundation::HWND;

use crate::CtlVerb;

/// A request waiting for the UI thread.
pub struct CtlRequest {
    pub verb: CtlVerb,
}

/// Pipe server thread.
pub struct CtlServer {
    router: HWND,
}

impl CtlServer {
    /// Starts serving `instance`; requests are announced with `WM_WHISK_CTL` on `router`.
    pub fn start(instance: &str, router: HWND) -> windows::core::Result<CtlServer> {
        unimplemented!("CtlServer::start (owner: testkit)")
    }

    /// Takes the next pending request (UI thread, on `WM_WHISK_CTL`).
    pub fn take_request(&self) -> Option<CtlRequest> {
        unimplemented!("CtlServer::take_request (owner: testkit)")
    }

    /// Sends the JSON response for the request taken last.
    pub fn respond(&self, json: &str) {
        unimplemented!("CtlServer::respond (owner: testkit)")
    }
}

/// `whisk.exe ctl <verb>`: connect, send, print the response, exit 0 on success.
pub fn run_client(instance: &str, verb: CtlVerb) -> std::process::ExitCode {
    unimplemented!("ctl::run_client (owner: testkit)")
}
