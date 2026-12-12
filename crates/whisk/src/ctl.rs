//! Control channel: named pipe `\\.\pipe\whisk-<instance>` served by a
//! background thread; requests are handed to the UI thread with
//! `WM_WHISK_CTL` and answered from there. Owner: testkit.
//!
//! Tests and the benchmark drive a running Whisk through this channel without
//! touching the keyboard.
//!
//! # Wire format
//!
//! One UTF-8 request line per connection, one JSON reply line back, then the
//! client closes. Every reply starts with `{"ok":true` or `{"ok":false`.
//!
//! | Request                         | Handled on  | Meaning                                         |
//! |---------------------------------|-------------|-------------------------------------------------|
//! | `show` `next` `prev` `commit` `cancel` | UI thread | the [`CtlVerb`]s; `show` is `Command::Open`  |
//! | `quit`                          | UI thread   | reply, then the app shuts down                  |
//! | `state`                         | UI thread   | [`state_json`]                                  |
//! | `cmd NAME[:ARG]`                | UI thread   | any [`Command`], see [`parse_command`]          |
//! | `ping`                          | pipe thread | liveness, works even if the UI thread hangs     |
//! | `probe ...`                     | pipe thread | latency probe control, see [`crate::bench::probe`] |
//!
//! # Threads and states
//!
//! The pipe thread owns the pipe and blocks in `WaitForMultipleObjects` while
//! idle (no polling, 0% CPU). A UI request moves through the named
//! [`Slot`] states `Empty -> Queued -> Taken -> Empty`: the pipe thread queues
//! it and posts `WM_WHISK_CTL`; the UI thread [`CtlServer::take_request`]s it
//! and [`CtlServer::respond`]s. If the UI thread does not answer within
//! [`UI_TIMEOUT_MS`] the client gets an error and a late answer is dropped (its
//! id no longer matches), so a hung UI thread can never wedge the channel.
//!
//! Security: the pipe's DACL grants access only to the current user and
//! SYSTEM, remote clients are rejected, and `FILE_FLAG_FIRST_PIPE_INSTANCE`
//! makes start-up fail if another process already owns the name.

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use whisk_core::switcher::Phase;
use whisk_core::view::{RowKind, ViewModel};
use whisk_core::{Command, WindowId};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, HWND, INVALID_HANDLE_VALUE, LPARAM, LocalFree, WAIT_OBJECT_0,
    WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    CreateEventW, GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetCurrentProcessId, GetGuiResources,
    GetProcessHandleCount, INFINITE, OpenProcessToken, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{PCWSTR, PWSTR};

use crate::CtlVerb;
use crate::bench::probe;
use crate::msg::WM_WHISK_CTL;

/// How long the pipe thread waits for the UI thread to answer a request.
pub const UI_TIMEOUT_MS: u32 = 2000;
/// How long a connected client may take to send its request line.
const REQUEST_TIMEOUT_MS: u32 = 2000;
/// How long the client waits for a reply (UI timeout plus slack).
const CLIENT_TIMEOUT_MS: u32 = UI_TIMEOUT_MS + 3000;
/// Longest request line the server accepts.
const MAX_LINE: usize = 512;
/// Longest reply the client accepts (`state` with many rows is several KB).
const MAX_REPLY: usize = 1 << 20;

/// A request for the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtlRequest {
    /// Feed this command to the switcher exactly as if the hook had posted it
    /// (including `bench::probe::command_received`), then reply with [`ack_json`].
    Command(Command),
    /// Reply with [`state_json`].
    State,
    /// Reply with [`ack_json`], then shut down (call [`CtlServer::stop`] on the way out).
    Quit,
}

impl CtlRequest {
    pub fn from_verb(verb: CtlVerb) -> CtlRequest {
        match verb {
            CtlVerb::Show => CtlRequest::Command(Command::Open { reverse: false }),
            CtlVerb::Next => CtlRequest::Command(Command::Next),
            CtlVerb::Prev => CtlRequest::Command(Command::Prev),
            CtlVerb::Commit => CtlRequest::Command(Command::Commit),
            CtlVerb::Cancel => CtlRequest::Command(Command::Cancel),
            CtlVerb::Quit => CtlRequest::Quit,
            CtlVerb::State => CtlRequest::State,
        }
    }
}

/// The wire name of a verb (inverse of [`CtlVerb::parse`]).
pub fn verb_name(verb: CtlVerb) -> &'static str {
    match verb {
        CtlVerb::Show => "show",
        CtlVerb::Next => "next",
        CtlVerb::Prev => "prev",
        CtlVerb::Commit => "commit",
        CtlVerb::Cancel => "cancel",
        CtlVerb::Quit => "quit",
        CtlVerb::State => "state",
    }
}

/// `cmd` argument grammar: `open`, `open-reverse`, `next`, `prev`, `first`,
/// `last`, `commit`, `cancel`, `close`, `same-app`, `backspace`,
/// `windows-changed`, `char:X` (one character), `hover:N`, `click:N`.
pub fn parse_command(s: &str) -> Option<Command> {
    Some(match s {
        "open" => Command::Open { reverse: false },
        "open-reverse" => Command::Open { reverse: true },
        "next" => Command::Next,
        "prev" => Command::Prev,
        "first" => Command::First,
        "last" => Command::Last,
        "commit" => Command::Commit,
        "cancel" => Command::Cancel,
        "close" => Command::CloseSelected,
        "same-app" => Command::SameAppNext,
        "backspace" => Command::Backspace,
        "windows-changed" => Command::WindowsChanged,
        _ => {
            let (name, arg) = s.split_once(':')?;
            match name {
                "char" => {
                    let mut it = arg.chars();
                    let c = it.next()?;
                    if it.next().is_some() {
                        return None;
                    }
                    Command::Char(c)
                }
                "hover" => Command::Hover(arg.parse().ok()?),
                "click" => Command::Click(arg.parse().ok()?),
                _ => return None,
            }
        }
    })
}

/// What a request line asks for, and which thread answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Wire {
    Ui(CtlRequest),
    Ping,
    Probe(String),
    Invalid(String),
}

fn parse_wire(line: &str) -> Wire {
    let line = line.trim();
    if let Some(v) = CtlVerb::parse(line) {
        return Wire::Ui(CtlRequest::from_verb(v));
    }
    if line == "ping" {
        return Wire::Ping;
    }
    if let Some(rest) = line.strip_prefix("cmd ") {
        return match parse_command(rest.trim()) {
            Some(c) => Wire::Ui(CtlRequest::Command(c)),
            None => Wire::Invalid(format!("unknown command '{}'", rest.trim())),
        };
    }
    if let Some(rest) = line.strip_prefix("probe ") {
        return Wire::Probe(rest.trim().to_owned());
    }
    Wire::Invalid(format!("unknown request '{line}'"))
}

// ---------------------------------------------------------------- JSON helpers

/// JSON string literal for `s`.
pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn error_json(msg: &str) -> String {
    format!("{{\"ok\":false,\"error\":{}}}", json_str(msg))
}

pub fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Hidden => "hidden",
        Phase::Pending => "pending",
        Phase::Visible => "visible",
        Phase::Sticky => "sticky",
    }
}

/// Reply to a `Command` or `Quit` request: the phase after handling it.
pub fn ack_json(phase_after: Phase) -> String {
    format!("{{\"ok\":true,\"phase\":\"{}\"}}", phase_name(phase_after))
}

/// Everything `state` reports that only the app knows.
pub struct StateSnapshot<'a> {
    pub phase: Phase,
    /// `Switcher::view()` (rows after filtering, selection, query).
    pub view: &'a ViewModel,
    pub selected_id: Option<WindowId>,
    /// Windows in the cache (before filtering).
    pub window_count: usize,
    /// A JSON value with keyboard-hook statistics from `hook.rs`
    /// (installed, events, swallowed, ...), or `"null"` if not available.
    pub hook_json: &'a str,
    /// Installed-app index state (`Empty`, `Scanning`, `Ready`) and its size.
    pub apps_state: &'a str,
    pub apps_count: usize,
}

/// Process counters for the current process.
pub struct ProcessCounters {
    pub private_bytes: usize,
    pub working_set: usize,
    pub peak_working_set: usize,
    pub gdi: u32,
    pub user: u32,
    pub handles: u32,
}

pub fn process_counters() -> ProcessCounters {
    let mut mc = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    let mut handles = 0u32;
    // SAFETY: GetCurrentProcess is a pseudo-handle that needs no closing; mc is a
    // correctly sized PROCESS_MEMORY_COUNTERS_EX with cb set; handles is a valid out pointer.
    unsafe {
        let me = GetCurrentProcess();
        let _ = K32GetProcessMemoryInfo(me, &mut mc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, mc.cb);
        let _ = GetProcessHandleCount(me, &mut handles);
        ProcessCounters {
            private_bytes: mc.PrivateUsage,
            working_set: mc.WorkingSetSize,
            peak_working_set: mc.PeakWorkingSetSize,
            gdi: GetGuiResources(me, GR_GDIOBJECTS),
            user: GetGuiResources(me, GR_USEROBJECTS),
            handles,
        }
    }
}

/// The `state` reply. Call on the UI thread.
pub fn state_json(s: &StateSnapshot) -> String {
    let mut rows = String::new();
    for (i, r) in s.view.rows.iter().enumerate() {
        if i > 0 {
            rows.push(',');
        }
        let (id, kind, minimized, parsing) = match &r.kind {
            RowKind::Window { id, minimized } => (id.0.to_string(), "window", *minimized, "null".to_owned()),
            RowKind::App { parsing_name } => ("null".to_owned(), "app", false, json_str(parsing_name)),
        };
        rows.push_str(&format!(
            "{{\"id\":{id},\"kind\":\"{kind}\",\"title\":{},\"app\":{},\"app_key\":{},\"minimized\":{minimized},\"parsing_name\":{parsing}}}",
            json_str(&r.title),
            json_str(&r.app_name),
            json_str(&r.app_key),
        ));
    }
    let c = process_counters();
    // SAFETY: no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    format!(
        "{{\"ok\":true,\"pid\":{pid},\"phase\":\"{}\",\"selected\":{},\"selected_id\":{},\"query\":{},\"scroll\":{},\
\"total\":{},\"window_count\":{},\"apps\":{{\"state\":\"{}\",\"count\":{}}},\"rows\":[{rows}],\"hook\":{},\
\"memory\":{{\"private_bytes\":{},\"working_set\":{},\"peak_working_set\":{}}},\
\"handles\":{{\"gdi\":{},\"user\":{},\"kernel\":{}}},\"probe\":{}}}",
        phase_name(s.phase),
        s.view.selected.map_or("null".into(), |v| v.to_string()),
        s.selected_id.map_or("null".into(), |v| v.0.to_string()),
        json_str(&s.view.query),
        s.view.scroll,
        s.view.total,
        s.window_count,
        s.apps_state,
        s.apps_count,
        if s.hook_json.trim().is_empty() { "null" } else { s.hook_json },
        c.private_bytes,
        c.working_set,
        c.peak_working_set,
        c.gdi,
        c.user,
        c.handles,
        probe::stats_json(),
    )
}

// ---------------------------------------------------------------- server

/// Where the single in-flight UI request is. Exactly one request is in
/// flight at a time because the pipe serves one client at a time.
#[derive(Debug)]
enum Slot {
    /// Nothing waiting for the UI thread.
    Empty,
    /// Posted to the UI thread, not picked up yet.
    Queued { id: u64, req: CtlRequest },
    /// The UI thread took it and owes a reply.
    Taken { id: u64 },
}

struct Shared {
    slot: Mutex<Slot>,
}

/// A raw handle that may cross threads (kernel handles are process-wide).
#[derive(Clone, Copy)]
struct SendHandle(isize);
impl SendHandle {
    fn get(self) -> HANDLE {
        HANDLE(self.0 as *mut _)
    }
}

/// Pipe server thread. Owned by the UI thread.
pub struct CtlServer {
    shared: Arc<Shared>,
    reply_tx: mpsc::Sender<(u64, String)>,
    stop_event: SendHandle,
    join: Option<std::thread::JoinHandle<()>>,
}

impl CtlServer {
    /// Starts serving `instance`; requests are announced with `WM_WHISK_CTL` on `router`.
    /// Fails if another process already serves this instance's pipe.
    pub fn start(instance: &str, router: HWND) -> windows::core::Result<CtlServer> {
        let pipe = create_pipe(instance)?;
        // SAFETY: plain manual-reset event, owned by CtlServer and closed in stop().
        let stop = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: closing the pipe handle we just created.
                let _ = unsafe { CloseHandle(pipe) };
                return Err(e);
            }
        };
        let shared = Arc::new(Shared { slot: Mutex::new(Slot::Empty) });
        let (reply_tx, reply_rx) = mpsc::channel();
        let (pipe_h, stop_h, router_h) = (SendHandle(pipe.0 as isize), SendHandle(stop.0 as isize), router.0 as isize);
        let thread_shared = shared.clone();
        let join = std::thread::Builder::new()
            .name("whisk-ctl".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let server = PipeThread {
                    pipe: pipe_h.get(),
                    stop: stop_h.get(),
                    router: HWND(router_h as *mut _),
                    shared: thread_shared,
                    replies: reply_rx,
                    next_id: 1,
                };
                server.run();
            })
            .map_err(|_| windows::core::Error::from_thread())?;
        Ok(CtlServer { shared, reply_tx, stop_event: stop_h, join: Some(join) })
    }

    /// Takes the next pending request (UI thread, on `WM_WHISK_CTL`).
    /// Returns `None` if the request already timed out or was taken.
    pub fn take_request(&self) -> Option<CtlRequest> {
        let mut slot = self.shared.slot.lock().unwrap_or_else(|p| p.into_inner());
        match *slot {
            Slot::Queued { id, req } => {
                *slot = Slot::Taken { id };
                Some(req)
            }
            Slot::Empty | Slot::Taken { .. } => None,
        }
    }

    /// Sends the JSON response for the request taken last. Never blocks.
    pub fn respond(&self, json: &str) {
        let mut slot = self.shared.slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Slot::Taken { id } = *slot {
            *slot = Slot::Empty;
            let _ = self.reply_tx.send((id, json.to_owned()));
        }
    }

    /// Stops the pipe thread and joins it. A reply already handed to
    /// [`respond`](Self::respond) (for example the `quit` acknowledgement) is
    /// still delivered first; this waits at most about 1.5 s for that.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            // SAFETY: the event handle is valid until we close it below.
            let _ = unsafe { SetEvent(self.stop_event.get()) };
            let _ = join.join();
            // SAFETY: the pipe thread has exited, nothing else uses the event.
            let _ = unsafe { CloseHandle(self.stop_event.get()) };
        }
    }
}

impl Drop for CtlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn pipe_name(instance: &str) -> String {
    format!(r"\\.\pipe\whisk-{instance}")
}

/// SDDL granting full access to the current user and SYSTEM only.
fn user_only_sddl() -> Option<String> {
    // SAFETY: token handle is closed on every path; the TOKEN_USER buffer is
    // sized by the first call and u64-aligned; the SID string is LocalFree'd.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let r = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len);
        let _ = CloseHandle(token);
        r.ok()?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut s).ok()?;
        let sid = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        Some(format!("D:P(A;;GA;;;{})(A;;GA;;;SY)", sid?))
    }
}

fn create_pipe(instance: &str) -> windows::core::Result<HANDLE> {
    let name = wide(&pipe_name(instance));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let have_sd = user_only_sddl().is_some_and(|sddl| {
        let w = wide(&sddl);
        // SAFETY: w is NUL-terminated; sd receives a LocalAlloc'd descriptor freed below.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None) }
            .is_ok()
    });
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    // SAFETY: name is NUL-terminated; sa (and the descriptor it points to) is
    // alive for the call; the descriptor is freed right after.
    let h = unsafe {
        let h = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            if have_sd { Some(&sa) } else { None },
        );
        if have_sd {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        h
    };
    if h == INVALID_HANDLE_VALUE || h.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(h)
}

/// How one overlapped operation ended.
enum Io {
    Done(u32),
    TimedOut,
    Stopped,
    Failed(windows::core::Error),
}

/// Waits for an overlapped operation started on `h` with `ov`. On timeout or
/// stop the operation is cancelled and waited out, so the buffer it uses may
/// be dropped safely afterwards.
fn finish_io(h: HANDLE, ov: &OVERLAPPED, started: windows::core::Result<()>, timeout_ms: u32, stop: Option<HANDLE>) -> Io {
    if let Err(e) = started {
        if e.code() != ERROR_IO_PENDING.to_hresult() {
            return Io::Failed(e);
        }
        let mut handles = vec![ov.hEvent];
        handles.extend(stop);
        // SAFETY: both handles are valid events for the duration of the wait.
        let w = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
        if w != WAIT_OBJECT_0 {
            // SAFETY: cancel then wait for the cancelled operation to retire, so
            // the kernel no longer references `ov` or its buffer.
            unsafe {
                let _ = CancelIoEx(h, Some(ov));
                let mut n = 0;
                let _ = GetOverlappedResult(h, ov, &mut n, true);
            }
            return if w == WAIT_TIMEOUT { Io::TimedOut } else { Io::Stopped };
        }
    }
    let mut n = 0u32;
    // SAFETY: the operation has completed; ov is the same OVERLAPPED.
    match unsafe { GetOverlappedResult(h, ov, &mut n, false) } {
        Ok(()) => Io::Done(n),
        Err(e) => Io::Failed(e),
    }
}

struct Event(HANDLE);
impl Event {
    fn new() -> windows::core::Result<Event> {
        // SAFETY: plain manual-reset event, closed on drop.
        Ok(Event(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?))
    }
    fn overlapped(&self) -> OVERLAPPED {
        OVERLAPPED { hEvent: self.0, ..Default::default() }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: we own the event.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn read_line(h: HANDLE, ev: &Event, timeout_ms: u32, stop: Option<HANDLE>, max_len: usize) -> Result<String, String> {
    let mut line = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let mut ov = ev.overlapped();
        // SAFETY: buf and ov outlive the operation (finish_io waits it out).
        let started = unsafe { ReadFile(h, Some(&mut buf), None, Some(&mut ov)) };
        match finish_io(h, &ov, started, timeout_ms, stop) {
            Io::Done(0) => break,
            Io::Done(n) => {
                line.extend_from_slice(&buf[..n as usize]);
                if line.contains(&b'\n') {
                    break;
                }
                if line.len() > max_len {
                    return Err("line too long".into());
                }
            }
            Io::TimedOut => return Err("timed out".into()),
            Io::Stopped => return Err("stopped".into()),
            Io::Failed(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => break,
            Io::Failed(e) => return Err(e.to_string()),
        }
    }
    let s = String::from_utf8(line).map_err(|_| "not UTF-8".to_owned())?;
    Ok(s.lines().next().unwrap_or("").trim().to_owned())
}

fn write_all(h: HANDLE, ev: &Event, data: &[u8], timeout_ms: u32) -> Result<(), String> {
    let mut off = 0;
    while off < data.len() {
        let mut ov = ev.overlapped();
        // SAFETY: data and ov outlive the operation (finish_io waits it out).
        let started = unsafe { WriteFile(h, Some(&data[off..]), None, Some(&mut ov)) };
        match finish_io(h, &ov, started, timeout_ms, None) {
            Io::Done(n) if n > 0 => off += n as usize,
            Io::Done(_) => return Err("wrote 0 bytes".into()),
            Io::TimedOut => return Err("write timed out".into()),
            Io::Stopped => return Err("stopped".into()),
            Io::Failed(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

struct PipeThread {
    pipe: HANDLE,
    stop: HANDLE,
    router: HWND,
    shared: Arc<Shared>,
    replies: mpsc::Receiver<(u64, String)>,
    next_id: u64,
}

/// What the pipe thread does next (its loop is a state machine over these).
enum Step {
    AwaitClient,
    Serve,
    Shutdown,
}

impl PipeThread {
    fn run(mut self) {
        let Ok(ev) = Event::new() else {
            // SAFETY: closing our own pipe handle.
            let _ = unsafe { CloseHandle(self.pipe) };
            return;
        };
        let mut step = Step::AwaitClient;
        loop {
            step = match step {
                Step::AwaitClient => self.await_client(&ev),
                Step::Serve => {
                    self.serve_one(&ev);
                    // SAFETY: our pipe handle; drops the finished client.
                    let _ = unsafe { DisconnectNamedPipe(self.pipe) };
                    if self.stop_requested() { Step::Shutdown } else { Step::AwaitClient }
                }
                Step::Shutdown => break,
            };
        }
        // SAFETY: the thread owns the pipe handle; nothing else uses it.
        let _ = unsafe { CloseHandle(self.pipe) };
    }

    fn stop_requested(&self) -> bool {
        // SAFETY: valid event handle.
        (unsafe { WaitForMultipleObjects(&[self.stop], false, 0) }) == WAIT_OBJECT_0
    }

    fn await_client(&self, ev: &Event) -> Step {
        let mut ov = ev.overlapped();
        // SAFETY: ov outlives the operation (finish_io waits it out).
        let started = unsafe { ConnectNamedPipe(self.pipe, Some(&mut ov)) };
        if let Err(e) = &started
            && e.code() == ERROR_PIPE_CONNECTED.to_hresult()
        {
            return Step::Serve;
        }
        match finish_io(self.pipe, &ov, started, INFINITE, Some(self.stop)) {
            Io::Done(_) => Step::Serve,
            Io::Stopped => Step::Shutdown,
            Io::TimedOut => Step::AwaitClient,
            Io::Failed(_) => {
                // A client that connected and vanished; reset and keep serving.
                // SAFETY: our pipe handle.
                let _ = unsafe { DisconnectNamedPipe(self.pipe) };
                std::thread::sleep(Duration::from_millis(10));
                if self.stop_requested() { Step::Shutdown } else { Step::AwaitClient }
            }
        }
    }

    fn serve_one(&mut self, ev: &Event) {
        let reply = match read_line(self.pipe, ev, REQUEST_TIMEOUT_MS, Some(self.stop), MAX_LINE) {
            Ok(line) => match parse_wire(&line) {
                Wire::Ui(req) => self.ask_ui(req),
                Wire::Ping => format!("{{\"ok\":true,\"pong\":true,\"pid\":{}}}", std::process::id()),
                Wire::Probe(args) => probe::handle_wire(&args),
                Wire::Invalid(e) => error_json(&e),
            },
            Err(_) => return,
        };
        let mut data = reply.into_bytes();
        data.push(b'\n');
        if write_all(self.pipe, ev, &data, 1000).is_err() {
            return;
        }
        // Wait (bounded) for the client to read and hang up, so disconnecting
        // cannot discard a reply that is still in the pipe buffer.
        let _ = read_line(self.pipe, ev, 500, None, MAX_LINE);
    }

    fn ask_ui(&mut self, req: CtlRequest) -> String {
        let id = self.next_id;
        self.next_id += 1;
        // Drop replies to earlier requests that timed out.
        while self.replies.try_recv().is_ok() {}
        *self.shared.slot.lock().unwrap_or_else(|p| p.into_inner()) = Slot::Queued { id, req };
        // SAFETY: posting to the router window; a dead window just fails.
        if unsafe { PostMessageW(Some(self.router), WM_WHISK_CTL, WPARAM(0), LPARAM(0)) }.is_err() {
            *self.shared.slot.lock().unwrap_or_else(|p| p.into_inner()) = Slot::Empty;
            return error_json("UI thread is not accepting messages");
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(UI_TIMEOUT_MS as u64);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.replies.recv_timeout(left) {
                Ok((rid, json)) if rid == id => return json,
                Ok(_) => continue,
                Err(_) => {
                    *self.shared.slot.lock().unwrap_or_else(|p| p.into_inner()) = Slot::Empty;
                    return error_json(&format!("UI thread did not answer within {UI_TIMEOUT_MS} ms"));
                }
            }
        }
    }
}

// ---------------------------------------------------------------- client

/// Why a client request failed.
#[derive(Debug)]
pub enum ClientError {
    /// No pipe with that name: the instance is not running.
    NotRunning,
    Io(String),
}

/// Sends one request line to `instance` and returns the JSON reply line.
pub fn request(instance: &str, line: &str) -> Result<String, ClientError> {
    let name = wide(&pipe_name(instance));
    let deadline = std::time::Instant::now() + Duration::from_millis(CLIENT_TIMEOUT_MS as u64);
    let h = loop {
        // SAFETY: name is NUL-terminated; the handle is closed below.
        let r = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        match r {
            Ok(h) => break h,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Err(ClientError::NotRunning),
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && std::time::Instant::now() < deadline => {
                // SAFETY: name is NUL-terminated.
                let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 250) };
            }
            Err(e) => return Err(ClientError::Io(format!("connect: {e}"))),
        }
    };
    let result = (|| {
        let ev = Event::new().map_err(|e| ClientError::Io(e.to_string()))?;
        let mut data = line.trim().as_bytes().to_vec();
        data.push(b'\n');
        write_all(h, &ev, &data, 1000).map_err(ClientError::Io)?;
        let reply = read_line(h, &ev, CLIENT_TIMEOUT_MS, None, MAX_REPLY).map_err(ClientError::Io)?;
        if reply.is_empty() { Err(ClientError::Io("empty reply".into())) } else { Ok(reply) }
    })();
    // SAFETY: our client handle.
    let _ = unsafe { CloseHandle(h) };
    result
}

/// `whisk.exe ctl <verb>`: connect, send, print the response, exit 0 on success,
/// 1 if the instance answered with an error, 3 if it is not running.
pub fn run_client(instance: &str, verb: CtlVerb) -> std::process::ExitCode {
    match request(instance, verb_name(verb)) {
        Ok(reply) => {
            println!("{reply}");
            if reply.starts_with("{\"ok\":true") { std::process::ExitCode::SUCCESS } else { std::process::ExitCode::from(1) }
        }
        Err(ClientError::NotRunning) => {
            println!("{}", error_json(&format!("instance '{instance}' is not running")));
            std::process::ExitCode::from(3)
        }
        Err(ClientError::Io(e)) => {
            println!("{}", error_json(&e));
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_parsing() {
        assert_eq!(parse_wire("show\n"), Wire::Ui(CtlRequest::Command(Command::Open { reverse: false })));
        assert_eq!(parse_wire("state"), Wire::Ui(CtlRequest::State));
        assert_eq!(parse_wire("quit"), Wire::Ui(CtlRequest::Quit));
        assert_eq!(parse_wire("cmd char:a"), Wire::Ui(CtlRequest::Command(Command::Char('a'))));
        assert_eq!(parse_wire("cmd close"), Wire::Ui(CtlRequest::Command(Command::CloseSelected)));
        assert_eq!(parse_wire("cmd click:3"), Wire::Ui(CtlRequest::Command(Command::Click(3))));
        assert_eq!(parse_wire("ping"), Wire::Ping);
        assert_eq!(parse_wire("probe arm"), Wire::Probe("arm".into()));
        assert!(matches!(parse_wire("cmd char:ab"), Wire::Invalid(_)));
        assert!(matches!(parse_wire("bogus"), Wire::Invalid(_)));
        for v in [CtlVerb::Show, CtlVerb::Next, CtlVerb::Prev, CtlVerb::Commit, CtlVerb::Cancel, CtlVerb::Quit, CtlVerb::State] {
            assert_eq!(CtlVerb::parse(verb_name(v)), Some(v));
        }
    }

    #[test]
    fn json_escaping() {
        assert_eq!(json_str("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }

    /// Full round trip through a real pipe with a fake UI thread that owns a
    /// message-only router window, exactly like the app. Windows only.
    #[test]
    fn pipe_round_trip_with_fake_ui() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let instance = format!("selftest-{}", std::process::id());
        let (ready_tx, ready_rx) = mpsc::channel();
        let inst = instance.clone();
        let ui = std::thread::spawn(move || {
            // SAFETY: a message-only STATIC window on this thread, pumped below and destroyed at the end.
            unsafe {
                let router = CreateWindowExW(
                    Default::default(),
                    windows::core::w!("STATIC"),
                    PCWSTR::null(),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
                .unwrap();
                let server = CtlServer::start(&inst, router).unwrap();
                ready_tx.send(()).unwrap();
                let mut phase = Phase::Hidden;
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_WHISK_CTL
                        && let Some(req) = server.take_request()
                    {
                        {
                            match req {
                                CtlRequest::Command(Command::Open { .. }) => {
                                    phase = Phase::Visible;
                                    server.respond(&ack_json(phase));
                                }
                                CtlRequest::Command(Command::Cancel) => {
                                    phase = Phase::Hidden;
                                    server.respond(&ack_json(phase));
                                }
                                CtlRequest::Command(Command::Char('z')) => {
                                    // Simulate a hung UI thread: never answer.
                                }
                                CtlRequest::Command(_) => server.respond(&ack_json(phase)),
                                CtlRequest::State => {
                                    let view = ViewModel::default();
                                    server.respond(&state_json(&StateSnapshot {
                                        phase,
                                        view: &view,
                                        selected_id: None,
                                        window_count: 0,
                                        hook_json: "null",
                                    }))
                                }
                                CtlRequest::Quit => {
                                    server.respond(&ack_json(phase));
                                    server.stop();
                                    let _ = DestroyWindow(router);
                                    return;
                                }
                            }
                        }
                    }
                    DispatchMessageW(&msg);
                }
            }
        });
        ready_rx.recv().unwrap();
        // A second server for the same instance must be refused.
        assert!(create_pipe(&instance).is_err(), "pipe name squatting must fail");

        assert_eq!(request(&instance, "show").unwrap(), "{\"ok\":true,\"phase\":\"visible\"}");
        let st = request(&instance, "state").unwrap();
        assert!(st.starts_with("{\"ok\":true") && st.contains("\"phase\":\"visible\"") && st.contains("\"private_bytes\":"), "{st}");
        assert_eq!(request(&instance, "cancel").unwrap(), "{\"ok\":true,\"phase\":\"hidden\"}");
        assert!(request(&instance, "ping").unwrap().contains("\"pong\":true"));
        assert!(request(&instance, "bogus").unwrap().starts_with("{\"ok\":false"));
        let t0 = std::time::Instant::now();
        let hung = request(&instance, "cmd char:z").unwrap();
        assert!(hung.contains("did not answer"), "{hung}");
        assert!(t0.elapsed() < Duration::from_millis(UI_TIMEOUT_MS as u64 + 1000));
        // The channel recovers after a timeout.
        assert_eq!(request(&instance, "cmd next").unwrap(), "{\"ok\":true,\"phase\":\"hidden\"}");
        // Many sequential requests (no leaks, no wedging).
        for _ in 0..200 {
            assert!(request(&instance, "ping").is_ok());
        }
        assert_eq!(request(&instance, "quit").unwrap(), "{\"ok\":true,\"phase\":\"hidden\"}");
        ui.join().unwrap();
        assert!(matches!(request(&instance, "ping"), Err(ClientError::NotRunning)));
    }
}
