//! Latency benchmark. Owner: testkit.
//!
//! Two halves:
//!
//! - [`probe`] lives inside the running instance. The hook thread and the UI
//!   thread stamp `QueryPerformanceCounter` at fixed points; when a frame of
//!   the switcher has been presented the UI thread calls `DwmFlush` (only while
//!   the probe is armed) and publishes the sample. Disarmed, every probe call
//!   is one relaxed atomic load.
//! - [`run`] (`whisk.exe --bench --instance NAME`) is the driver. It talks to a
//!   running instance over the control pipe, arms the probe, and measures:
//!   1. `open_to_present`: `Command::Open` arriving on the UI thread (sent with
//!      `ctl show`) to the first switcher frame presented and flushed;
//!   2. `select_to_present`: a selection change (`ctl next`) to its frame;
//!   3. with injected Alt+Tab (only when a `WhiskTestWin` window is in the
//!      foreground, so nothing of the user's is touched): `hook_to_present`
//!      from the hook callback seeing the Tab key-down, and
//!      `inject_to_present` from just before `SendInput`.
//!
//!   It prints one JSON object with n, mean, p50, p95, p99 and max in ms.
//!   Defaults: 200 iterations per phase (`WHISK_BENCH_ITERATIONS` overrides,
//!   `WHISK_BENCH_KEYS=0` skips the injected-key phase).

use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_ESCAPE, VK_MENU, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};

use crate::Cli;
use crate::ctl::{self, ClientError, json_str};

/// QueryPerformanceCounter now (system-wide, comparable across processes).
pub fn qpc_now() -> i64 {
    let mut t = 0i64;
    // SAFETY: valid out pointer; QPC never fails on Windows XP and later.
    let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t
}

/// QueryPerformanceFrequency (ticks per second).
pub fn qpc_freq() -> i64 {
    let mut f = 0i64;
    // SAFETY: valid out pointer.
    let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
    f.max(1)
}

/// In-process latency probe. All entry points are cheap no-ops unless armed
/// (`probe arm` over the control pipe).
pub mod probe {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

    use whisk_core::Command;
    use whisk_core::switcher::Phase;

    use super::{qpc_freq, qpc_now};

    static ARMED: AtomicBool = AtomicBool::new(false);
    /// QPC of the hook callback that produced the last `Open`, 0 if none.
    static HOOK_OPEN_QPC: AtomicI64 = AtomicI64::new(0);

    /// A published sample, written by the UI thread only (seqlock: `seq` is
    /// odd while the fields are being written).
    struct Sample {
        seq: AtomicU64,
        count: AtomicU64,
        start_qpc: AtomicI64,
        hook_qpc: AtomicI64,
        present_qpc: AtomicI64,
    }
    impl Sample {
        const fn new() -> Sample {
            Sample {
                seq: AtomicU64::new(0),
                count: AtomicU64::new(0),
                start_qpc: AtomicI64::new(0),
                hook_qpc: AtomicI64::new(0),
                present_qpc: AtomicI64::new(0),
            }
        }
        fn publish(&self, start: i64, hook: i64, present: i64) {
            let s = self.seq.load(Ordering::Relaxed);
            self.seq.store(s + 1, Ordering::Release);
            self.start_qpc.store(start, Ordering::Release);
            self.hook_qpc.store(hook, Ordering::Release);
            self.present_qpc.store(present, Ordering::Release);
            self.count.fetch_add(1, Ordering::Release);
            self.seq.store(s + 2, Ordering::Release);
        }
        /// (count, start, hook, present), consistent.
        fn read(&self) -> (u64, i64, i64, i64) {
            loop {
                let s1 = self.seq.load(Ordering::Acquire);
                if s1 % 2 == 1 {
                    std::hint::spin_loop();
                    continue;
                }
                let v = (
                    self.count.load(Ordering::Acquire),
                    self.start_qpc.load(Ordering::Acquire),
                    self.hook_qpc.load(Ordering::Acquire),
                    self.present_qpc.load(Ordering::Acquire),
                );
                if self.seq.load(Ordering::Acquire) == s1 {
                    return v;
                }
            }
        }
    }

    static SHOW: Sample = Sample::new();
    static SELECT: Sample = Sample::new();

    /// What the UI thread is waiting to see presented.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Awaiting {
        Nothing,
        ShowFrame { start: i64, hook: i64 },
        SelectionFrame { start: i64 },
    }

    thread_local! {
        static AWAITING: Cell<Awaiting> = const { Cell::new(Awaiting::Nothing) };
    }

    pub fn is_armed() -> bool {
        ARMED.load(Ordering::Relaxed)
    }

    /// HOOK THREAD: call from the hook callback when the key filter's verdict
    /// carries `Command::Open` (before posting it). No allocation, no locks.
    #[inline]
    pub fn hook_open_key() {
        if ARMED.load(Ordering::Relaxed) {
            HOOK_OPEN_QPC.store(qpc_now(), Ordering::Release);
        }
    }

    /// UI THREAD: call for every command (hook, ctl, mouse) right before
    /// `Switcher::handle`, with the phase before handling it.
    #[inline]
    pub fn command_received(cmd: Command, phase_before: Phase) {
        if !ARMED.load(Ordering::Relaxed) {
            return;
        }
        let now = qpc_now();
        let next = match (cmd, phase_before) {
            (Command::Open { .. }, Phase::Hidden) => {
                let hook = HOOK_OPEN_QPC.swap(0, Ordering::AcqRel);
                // A hook stamp older than one second belongs to something else.
                let fresh = hook != 0 && now - hook < qpc_freq() && hook <= now;
                Awaiting::ShowFrame { start: now, hook: if fresh { hook } else { 0 } }
            }
            (
                Command::Next
                | Command::Prev
                | Command::First
                | Command::Last
                | Command::SameAppNext
                | Command::Char(_)
                | Command::Backspace
                | Command::Open { .. },
                Phase::Visible,
            ) => Awaiting::SelectionFrame { start: now },
            _ => return,
        };
        AWAITING.with(|a| {
            // A pending Show measurement is not replaced by a selection change
            // that arrives before the first frame.
            if !matches!((a.get(), next), (Awaiting::ShowFrame { .. }, Awaiting::SelectionFrame { .. })) {
                a.set(next);
            }
        });
    }

    /// UI THREAD: call right after a frame of the switcher window has been
    /// presented (after the Present / Commit / EndPaint that makes it
    /// visible). When armed and a measurement is pending this blocks in
    /// `DwmFlush` until the compositor has shown the frame, then publishes.
    pub fn frame_presented() {
        if !ARMED.load(Ordering::Relaxed) {
            return;
        }
        let pending = AWAITING.with(|a| a.replace(Awaiting::Nothing));
        if pending == Awaiting::Nothing {
            return;
        }
        // SAFETY: no preconditions; failure (composition paused) is reported by the timestamps anyway.
        let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
        let now = qpc_now();
        match pending {
            Awaiting::ShowFrame { start, hook } => SHOW.publish(start, hook, now),
            Awaiting::SelectionFrame { start } => SELECT.publish(start, 0, now),
            Awaiting::Nothing => {}
        }
    }

    /// UI THREAD: call when the session ends without a frame (quick tap,
    /// cancel before showing) so a stale measurement is not attributed to the next frame.
    pub fn session_ended() {
        AWAITING.with(|a| a.set(Awaiting::Nothing));
    }

    fn sample_json(name: &str, s: &Sample) -> String {
        let (count, start, hook, present) = s.read();
        format!(
            "\"{name}\":{{\"count\":{count},\"start_qpc\":{start},\"hook_qpc\":{hook},\"present_qpc\":{present}}}"
        )
    }

    /// The probe part of `ctl state` and of `probe` replies.
    pub fn stats_json() -> String {
        format!(
            "{{\"armed\":{},\"qpf\":{},{},{}}}",
            is_armed(),
            qpc_freq(),
            sample_json("show", &SHOW),
            sample_json("select", &SELECT)
        )
    }

    /// PIPE THREAD: `probe arm|disarm|stats|wait show|select AFTER_COUNT TIMEOUT_MS`.
    pub fn handle_wire(args: &str) -> String {
        let parts: Vec<&str> = args.split_whitespace().collect();
        match parts.as_slice() {
            ["arm"] => {
                HOOK_OPEN_QPC.store(0, Ordering::Release);
                ARMED.store(true, Ordering::Release);
                format!("{{\"ok\":true,\"probe\":{}}}", stats_json())
            }
            ["disarm"] => {
                ARMED.store(false, Ordering::Release);
                format!("{{\"ok\":true,\"probe\":{}}}", stats_json())
            }
            ["stats"] => format!("{{\"ok\":true,\"probe\":{}}}", stats_json()),
            ["wait", which, after, timeout] => {
                let s = match *which {
                    "show" => &SHOW,
                    "select" => &SELECT,
                    _ => return crate::ctl::error_json("wait needs show or select"),
                };
                let (Ok(after), Ok(timeout)) = (after.parse::<u64>(), timeout.parse::<u64>()) else {
                    return crate::ctl::error_json("wait needs AFTER_COUNT TIMEOUT_MS");
                };
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout.min(10_000));
                loop {
                    let (count, start, hook, present) = s.read();
                    if count > after {
                        return format!(
                            "{{\"ok\":true,\"count\":{count},\"start_qpc\":{start},\"hook_qpc\":{hook},\"present_qpc\":{present},\"qpf\":{}}}",
                            qpc_freq()
                        );
                    }
                    if std::time::Instant::now() >= deadline {
                        return format!("{{\"ok\":false,\"error\":\"timeout\",\"count\":{count}}}");
                    }
                    std::thread::sleep(std::time::Duration::from_micros(500));
                }
            }
            _ => crate::ctl::error_json("probe needs arm, disarm, stats or wait"),
        }
    }
}

// ---------------------------------------------------------------- driver

/// Pulls a number field out of one of our own flat JSON replies.
fn field_i64(json: &str, key: &str) -> Option<i64> {
    let pat = format!("\"{key}\":");
    let start = json.find(&pat)? + pat.len();
    let rest = &json[start..];
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '-')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn field_str<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\":\"");
    let start = json.find(&pat)? + pat.len();
    let end = json[start..].find('"')?;
    Some(&json[start..start + end])
}

/// Summary statistics over latency samples in milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub n: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// Nearest-rank percentiles.
pub fn stats(samples: &[f64]) -> Option<Stats> {
    if samples.is_empty() {
        return None;
    }
    let mut v = samples.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let rank = |p: f64| v[((p / 100.0 * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1];
    Some(Stats {
        n: v.len(),
        mean: v.iter().sum::<f64>() / v.len() as f64,
        p50: rank(50.0),
        p95: rank(95.0),
        p99: rank(99.0),
        max: v[v.len() - 1],
    })
}

fn stats_json(samples: &[f64]) -> String {
    match stats(samples) {
        None => "null".into(),
        Some(s) => format!(
            "{{\"n\":{},\"mean_ms\":{:.3},\"p50_ms\":{:.3},\"p95_ms\":{:.3},\"p99_ms\":{:.3},\"max_ms\":{:.3}}}",
            s.n, s.mean, s.p50, s.p95, s.p99, s.max
        ),
    }
}

struct Driver<'a> {
    instance: &'a str,
    qpf: f64,
}

impl Driver<'_> {
    fn req(&self, line: &str) -> Result<String, String> {
        match ctl::request(self.instance, line) {
            Ok(r) if r.starts_with("{\"ok\":true") => Ok(r),
            Ok(r) => Err(format!("'{line}' -> {r}")),
            Err(ClientError::NotRunning) => Err(format!("instance '{}' is not running", self.instance)),
            Err(ClientError::Io(e)) => Err(format!("'{line}': {e}")),
        }
    }

    fn count(&self, which: &str) -> Result<i64, String> {
        let st = self.req("probe stats")?;
        let at = st.find(&format!("\"{which}\":")).ok_or("no probe stats")?;
        field_i64(&st[at..], "count").ok_or_else(|| "no count".into())
    }

    fn wait(&self, which: &str, after: i64) -> Result<String, String> {
        self.req(&format!("probe wait {which} {after} 2000"))
    }

    fn ms(&self, from: i64, to: i64) -> f64 {
        (to - from) as f64 * 1000.0 / self.qpf
    }

    fn wait_hidden(&self) -> Result<(), String> {
        let t = Instant::now();
        loop {
            let st = self.req("state")?;
            if field_str(&st, "phase") == Some("hidden") {
                return Ok(());
            }
            if t.elapsed() > Duration::from_secs(2) {
                return Err("switcher did not return to hidden".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                // Deliberately NOT OWN_INJECTION_TAG: these must go through the key filter.
                dwExtraInfo: 0,
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    // SAFETY: fully initialised INPUT structs with their correct size.
    unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
}

/// Releases Alt on drop, so no failure path can leave it logically held.
struct AltHeld;
impl AltHeld {
    fn press() -> AltHeld {
        send(&[key_input(VK_MENU, false)]);
        AltHeld
    }
}
impl Drop for AltHeld {
    fn drop(&mut self) {
        send(&[key_input(VK_MENU, true)]);
    }
}

fn foreground_is_test_window() -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: valid buffer; GetForegroundWindow has no preconditions.
    let n = unsafe { GetClassNameW(GetForegroundWindow(), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize]) == "WhiskTestWin"
}

fn iterations() -> usize {
    std::env::var("WHISK_BENCH_ITERATIONS").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(200)
}

fn run_ctl_phase(d: &Driver, n: usize, open: &mut Vec<f64>, select: &mut Vec<f64>) -> Result<(), String> {
    for _ in 0..n {
        let c = d.count("show")?;
        d.req("show")?;
        let s = d.wait("show", c)?;
        open.push(d.ms(field_i64(&s, "start_qpc").unwrap_or(0), field_i64(&s, "present_qpc").unwrap_or(0)));
        let c = d.count("select")?;
        d.req("next")?;
        let s = d.wait("select", c)?;
        select.push(d.ms(field_i64(&s, "start_qpc").unwrap_or(0), field_i64(&s, "present_qpc").unwrap_or(0)));
        d.req("cancel")?;
        d.wait_hidden()?;
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

fn run_key_phase(d: &Driver, n: usize, hook: &mut Vec<f64>, inject: &mut Vec<f64>, open: &mut Vec<f64>) -> Result<(), String> {
    for i in 0..n {
        if !foreground_is_test_window() {
            return Err(format!("foreground is no longer a WhiskTestWin window (iteration {i}); stopped"));
        }
        let c = d.count("show")?;
        let alt = AltHeld::press();
        std::thread::sleep(Duration::from_millis(5));
        let t0 = crate::bench::qpc_now();
        send(&[key_input(VK_TAB, false), key_input(VK_TAB, true)]);
        let r = d.wait("show", c);
        // Always end the session with Esc while Alt is held, then release Alt.
        send(&[key_input(VK_ESCAPE, false), key_input(VK_ESCAPE, true)]);
        std::thread::sleep(Duration::from_millis(5));
        drop(alt);
        let s = r.map_err(|e| format!("injected Alt+Tab produced no frame (is the hook installed?): {e}"))?;
        let (start, h, present) = (
            field_i64(&s, "start_qpc").unwrap_or(0),
            field_i64(&s, "hook_qpc").unwrap_or(0),
            field_i64(&s, "present_qpc").unwrap_or(0),
        );
        inject.push(d.ms(t0, present));
        open.push(d.ms(start, present));
        if h != 0 {
            hook.push(d.ms(h, present));
        }
        d.wait_hidden()?;
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

pub fn run(cli: &Cli) -> std::process::ExitCode {
    let d = Driver { instance: &cli.instance, qpf: qpc_freq() as f64 };
    let before = match d.req("state") {
        Ok(s) => s,
        Err(e) => {
            println!("{}", ctl::error_json(&format!("{e}; start `whisk.exe --instance {}` first", cli.instance)));
            return std::process::ExitCode::from(3);
        }
    };
    if field_str(&before, "phase") != Some("hidden") {
        println!("{}", ctl::error_json("switcher must be hidden before benchmarking"));
        return std::process::ExitCode::from(1);
    }
    let n = iterations();
    let (mut open, mut select, mut hook, mut inject, mut key_open) = (vec![], vec![], vec![], vec![], vec![]);
    let mut errors: Vec<String> = Vec::new();
    let t = Instant::now();
    if let Err(e) = d.req("probe arm") {
        errors.push(e);
    } else {
        if let Err(e) = run_ctl_phase(&d, n, &mut open, &mut select) {
            let _ = d.req("cancel");
            errors.push(format!("ctl phase: {e}"));
        }
        let keys_wanted = std::env::var("WHISK_BENCH_KEYS").map_or(true, |v| v != "0");
        if !keys_wanted {
            errors.push("keys phase skipped (WHISK_BENCH_KEYS=0)".into());
        } else if !foreground_is_test_window() {
            errors.push("keys phase skipped: the foreground window is not a WhiskTestWin window".into());
        } else if let Err(e) = run_key_phase(&d, n, &mut hook, &mut inject, &mut key_open) {
            let _ = d.req("cancel");
            errors.push(format!("keys phase: {e}"));
        }
        let _ = d.req("probe disarm");
    }
    let after = d.req("state").unwrap_or_default();
    let mem = |s: &str, k: &str| field_i64(s, k).map_or("null".into(), |v| v.to_string());
    let complete = open.len() == n && select.len() == n;
    println!(
        "{{\"ok\":{complete},\"instance\":{},\"iterations\":{n},\"elapsed_s\":{:.1},\
\"open_to_present\":{},\"select_to_present\":{},\"keys_open_to_present\":{},\"hook_to_present\":{},\"inject_to_present\":{},\
\"process\":{{\"private_bytes\":{},\"working_set\":{},\"gdi\":{},\"user\":{},\"kernel\":{}}},\
\"process_before\":{{\"private_bytes\":{},\"gdi\":{},\"user\":{},\"kernel\":{}}},\"notes\":[{}]}}",
        json_str(&cli.instance),
        t.elapsed().as_secs_f64(),
        stats_json(&open),
        stats_json(&select),
        stats_json(&key_open),
        stats_json(&hook),
        stats_json(&inject),
        mem(&after, "private_bytes"),
        mem(&after, "working_set"),
        mem(&after, "gdi"),
        mem(&after, "user"),
        mem(&after, "kernel"),
        mem(&before, "private_bytes"),
        mem(&before, "gdi"),
        mem(&before, "user"),
        mem(&before, "kernel"),
        errors.iter().map(|e| json_str(e)).collect::<Vec<_>>().join(","),
    );
    if complete { std::process::ExitCode::SUCCESS } else { std::process::ExitCode::from(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_nearest_rank() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        let s = stats(&v).unwrap();
        assert_eq!((s.p50, s.p95, s.p99, s.max, s.n), (50.0, 95.0, 99.0, 100.0, 100));
        assert_eq!(stats(&[7.0]).unwrap().p99, 7.0);
        assert!(stats(&[]).is_none());
    }

    #[test]
    fn json_fields() {
        let j = r#"{"ok":true,"phase":"hidden","show":{"count":3,"start_qpc":-5}}"#;
        assert_eq!(field_str(j, "phase"), Some("hidden"));
        assert_eq!(field_i64(j, "count"), Some(3));
        assert_eq!(field_i64(j, "start_qpc"), Some(-5));
    }

    #[test]
    fn probe_measures_show_and_selection() {
        use whisk_core::Command;
        use whisk_core::switcher::Phase;
        assert!(probe::handle_wire("arm").starts_with("{\"ok\":true"));
        probe::hook_open_key();
        probe::command_received(Command::Open { reverse: false }, Phase::Hidden);
        std::thread::sleep(Duration::from_millis(2));
        probe::frame_presented();
        let s = probe::handle_wire("wait show 0 100");
        assert!(s.contains("\"count\":1"), "{s}");
        assert!(field_i64(&s, "hook_qpc").unwrap() > 0);
        assert!(field_i64(&s, "present_qpc").unwrap() > field_i64(&s, "start_qpc").unwrap());
        probe::command_received(Command::Next, Phase::Visible);
        probe::frame_presented();
        assert!(probe::handle_wire("wait select 0 100").contains("\"count\":1"));
        // Frames without a pending measurement publish nothing.
        probe::frame_presented();
        assert!(probe::handle_wire("wait select 1 10").contains("timeout"));
        probe::handle_wire("disarm");
    }
}
