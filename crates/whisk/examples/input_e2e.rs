//! End-to-end test helper for the keyboard hook and window activation. Owner: input.
//!
//! Builds the real `hook.rs` and `activate.rs` (via `#[path]`) into a small
//! stand-alone exe, so they can be tested on the desktop before the app is
//! wired. Only windows this helper creates are ever activated or closed.
//!
//! ```text
//! input_e2e.exe run [--cycles N] [--no-mask]   full e2e (spawns test windows + host), prints a JSON summary
//! input_e2e.exe send <keys...>                 inject a key sequence with SendInput (untagged)
//! input_e2e.exe testwin <title>                one test window (menu bar + multiline edit)
//! input_e2e.exe host <hwnd>...                 hook + mini switcher over the given windows (MRU order)
//! ```
//!
//! Key syntax for `send`: `tab` = down+up, `alt_` = down, `alt^` = up.
//! Names: alt lalt ralt shift ctrl win tab esc enter back del space up down left right home end f4,
//! `0xNN`, or one character a-z 0-9 (sent as its VK). `sleep:MS` waits.
//!
//! `run` spawns three test windows and a separate `host` process (so the
//! process that activates windows is not the one that injects input, exactly
//! like real use), then drives Alt+Tab sequences and checks the real
//! foreground window after each one.
#![allow(dead_code)]

#[path = "../src/activate.rs"]
mod activate;
#[path = "../src/hook.rs"]
mod hook;
#[allow(unused_imports)] // msg.rs re-exports shell ids this harness does not use
#[path = "../src/msg.rs"]
mod msg;

/// Stand-ins for the app modules `hook.rs` and `msg.rs` reach into; this
/// harness has no tray, no panic handler and no latency probe.
mod bench {
    pub mod probe {
        pub fn hook_open_key() {}
    }
}
mod shell {
    pub const WM_WHISK_SHELL: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x20;
    pub mod panic {
        pub fn register_keyboard_hook(_hook: Option<windows::Win32::UI::WindowsAndMessaging::HHOOK>) {}
    }
}

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command as Proc, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use whisk_core::keyfilter::KeyFilterConfig;
use whisk_core::{Command, WindowId};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("testwin") => testwin(args.get(1).map(String::as_str).unwrap_or("whisk-input-e2e")),
        Some("host") => host(&args[1..]),
        Some("send") => match parse_keys(&args[1..]) {
            Ok(seq) => {
                send(&seq);
                0
            }
            Err(e) => {
                eprintln!("{e}");
                2
            }
        },
        Some("run") => run(&args[1..]),
        _ => {
            eprintln!("usage: input_e2e.exe run [--cycles N] [--no-mask] | send <keys...> | testwin <title> | host <hwnd>...");
            2
        }
    };
    std::process::exit(code);
}

// ---------------------------------------------------------------------------
// Key injection.

#[derive(Clone, Copy, Debug)]
enum Step {
    Key { vk: u16, up: bool },
    Sleep(u32),
}

fn vk_of(name: &str) -> Option<u16> {
    Some(match name {
        "alt" | "lalt" => 0xA4,
        "ralt" => 0xA5,
        "shift" => 0xA0,
        "ctrl" => 0xA2,
        "win" => 0x5B,
        "tab" => 0x09,
        "esc" => 0x1B,
        "enter" => 0x0D,
        "back" => 0x08,
        "del" => 0x2E,
        "space" => 0x20,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "home" => 0x24,
        "end" => 0x23,
        "f4" => 0x73,
        s if s.starts_with("0x") => u16::from_str_radix(&s[2..], 16).ok()?,
        s if s.len() == 1 => {
            let c = s.as_bytes()[0];
            match c {
                b'a'..=b'z' => (c - b'a' + 0x41) as u16,
                b'0'..=b'9' => c as u16,
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn parse_keys(tokens: &[String]) -> Result<Vec<Step>, String> {
    let mut out = Vec::new();
    for t in tokens {
        if let Some(ms) = t.strip_prefix("sleep:") {
            out.push(Step::Sleep(ms.parse().map_err(|_| format!("bad sleep '{t}'"))?));
        } else if let Some(n) = t.strip_suffix('_') {
            out.push(Step::Key { vk: vk_of(n).ok_or(format!("unknown key '{t}'"))?, up: false });
        } else if let Some(n) = t.strip_suffix('^') {
            out.push(Step::Key { vk: vk_of(n).ok_or(format!("unknown key '{t}'"))?, up: true });
        } else {
            let vk = vk_of(t).ok_or(format!("unknown key '{t}'"))?;
            out.push(Step::Key { vk, up: false });
            out.push(Step::Key { vk, up: true });
        }
    }
    Ok(out)
}

fn key_input(vk: u16, up: bool) -> INPUT {
    // SAFETY: MapVirtualKeyW has no preconditions.
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Sends each key as its own SendInput call with a short gap, like a fast typist.
fn send(seq: &[Step]) {
    for s in seq {
        match *s {
            Step::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms as u64)),
            Step::Key { vk, up } => {
                // SAFETY: one initialised INPUT of the right size.
                unsafe { SendInput(&[key_input(vk, up)], size_of::<INPUT>() as i32) };
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    }
}

fn keys(s: &str) -> Vec<Step> {
    let t: Vec<String> = s.split_whitespace().map(str::to_owned).collect();
    parse_keys(&t).expect("valid key script")
}

// ---------------------------------------------------------------------------
// Test window.

const ID_EDIT: usize = 100;

unsafe extern "system" fn testwin_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            // SAFETY: resizing our own child edit control.
            unsafe {
                if let Ok(edit) = GetDlgItem(Some(hwnd), ID_EDIT as i32) {
                    let (w, h) = ((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                    let _ = MoveWindow(edit, 0, 0, w, h, true);
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            // SAFETY: focusing our own child.
            unsafe {
                if let Ok(edit) = GetDlgItem(Some(hwnd), ID_EDIT as i32) {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn testwin(title: &str) -> i32 {
    let title_w = wide(title);
    // SAFETY: creating and pumping our own windows; all pointers live for the calls.
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).unwrap();
        let class = w!("WhiskInputE2ETestWin");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(testwin_proc),
            hInstance: module.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH((5 + 1) as usize as *mut _),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let menu = CreateMenu().unwrap();
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("&File"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("&Edit"));
        // Spread the three windows a little so a human watching can tell them apart.
        let slot = title.bytes().last().unwrap_or(b'A').wrapping_sub(b'A') as i32 % 4;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            160 + slot * 90,
            160 + slot * 70,
            520,
            300,
            None,
            Some(menu),
            Some(module.into()),
            None,
        )
        .unwrap();
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32),
            0,
            0,
            100,
            100,
            Some(hwnd),
            Some(HMENU(ID_EDIT as *mut _)),
            Some(module.into()),
            None,
        );
        let mut rc = windows::Win32::Foundation::RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        SendMessageW(hwnd, WM_SIZE, None, Some(LPARAM(((rc.bottom as isize) << 16) | rc.right as isize)));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    0
}

// ---------------------------------------------------------------------------
// Host: the hook + a mini switcher over the given windows only.

struct Mini {
    mru: Vec<HWND>,
    session: Option<usize>,
}

static mut MINI: Option<Mini> = None;

fn mini() -> &'static mut Mini {
    // SAFETY: only the host's UI thread (the one running the router wndproc) touches MINI.
    #[allow(static_mut_refs)]
    unsafe {
        MINI.as_mut().unwrap()
    }
}

fn out(line: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{line}");
    let _ = o.flush();
}

unsafe extern "system" fn router_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        msg::WM_WHISK_HOOK_COMMAND => {
            let decoded = hook::unpack_hook_command(wp.0, lp.0);
            if let Some((_, seq, _)) = decoded {
                hook::ack_hook_command(seq);
            }
            let m = mini();
            let n = m.mru.len();
            match decoded.map(|d| d.0) {
                Some(Command::Open { reverse }) => {
                    m.session = Some(if n < 2 { 0 } else if reverse { n - 1 } else { 1 });
                    out("open");
                }
                Some(Command::Next) => m.session = m.session.map(|s| (s + 1) % n),
                Some(Command::Prev) => m.session = m.session.map(|s| (s + n - 1) % n),
                Some(Command::Cancel) => {
                    m.session = None;
                    out("cancel");
                }
                Some(Command::Commit) => {
                    if let Some(sel) = m.session.take() {
                        let target = m.mru[sel];
                        let t0 = Instant::now();
                        let r = activate::activate_window(WindowId(target.0 as usize as u64));
                        let us = t0.elapsed().as_micros();
                        let (outcome, strategy, attempts) = match r {
                            activate::Activation::Activated { strategy, attempts } => ("activated", strategy.name(), attempts),
                            activate::Activation::Gone => ("gone", "-", 0),
                            activate::Activation::Elevated => ("elevated", "-", 0),
                            activate::Activation::Refused => ("refused", "-", 0),
                        };
                        if outcome == "activated" {
                            m.mru.remove(sel);
                            m.mru.insert(0, target);
                        }
                        out(&format!("act {} {outcome} {strategy} {attempts} {us}", target.0 as usize));
                    }
                }
                Some(Command::Char(c)) => out(&format!("char {c}")),
                Some(other) => out(&format!("cmd {other:?}")),
                None => {}
            }
            LRESULT(0)
        }
        msg::WM_WHISK_HOOK_STATUS => {
            out(&format!("hook_status {}", wp.0));
            LRESULT(0)
        }
        msg::WM_WHISK_QUIT => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn host(args: &[String]) -> i32 {
    let mut no_mask = false;
    let mut mru = Vec::new();
    for a in args {
        if a == "--no-mask" {
            no_mask = true;
        } else if let Ok(v) = a.parse::<usize>() {
            mru.push(HWND(v as *mut _));
        }
    }
    // SAFETY: single-threaded init before the router exists.
    unsafe { MINI = Some(Mini { mru, session: None }) };
    // SAFETY: creating our own message-only window on this thread.
    let router = unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).unwrap();
        let class = w!("WhiskInputE2ERouter");
        let wc = WNDCLASSW { lpfnWndProc: Some(router_proc), hInstance: module.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(WINDOW_EX_STYLE(0), class, PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(module.into()), None)
            .unwrap()
    };
    let mask = if no_mask { hook::MenuMask::Off } else { hook::MenuMask::On };
    let t0 = Instant::now();
    let hook_thread = match hook::spawn_with(router, KeyFilterConfig::default(), mask) {
        Ok(h) => h,
        Err(e) => {
            out(&format!("error hook {e}"));
            return 1;
        }
    };
    out(&format!("ready {}", t0.elapsed().as_micros()));
    // Quit when stdin says so or closes (driver died): the hook must never outlive the test.
    let router_raw = router.0 as usize;
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        while stdin.lock().read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
            if line.trim() == "quit" {
                break;
            }
            line.clear();
        }
        // SAFETY: non-blocking post to the router.
        let _ = unsafe { PostMessageW(Some(HWND(router_raw as *mut _)), msg::WM_WHISK_QUIT, WPARAM(0), LPARAM(0)) };
    });
    // SAFETY: standard message loop on this thread.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    hook_thread.stop();
    out(&format!("stats {}", hook::stats().to_json()));
    0
}

// ---------------------------------------------------------------------------
// Driver.

struct Host {
    child: Child,
    lines: Receiver<String>,
}

impl Host {
    fn expect(&self, prefix: &str, timeout: Duration) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) if l.starts_with(prefix) => return Ok(l),
                Ok(_) => continue,
                Err(_) => return Err(format!("timeout waiting for '{prefix}'")),
            }
        }
    }
    fn drain(&self) {
        while self.lines.try_recv().is_ok() {}
    }
}

fn find_window(title: &str, timeout: Duration) -> Option<HWND> {
    let t = wide(title);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        // SAFETY: valid null-terminated title.
        if let Ok(h) = unsafe { FindWindowW(w!("WhiskInputE2ETestWin"), PCWSTR(t.as_ptr())) } {
            return Some(h);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn foreground() -> HWND {
    // SAFETY: no preconditions.
    unsafe { GetForegroundWindow() }
}

fn root(h: HWND) -> HWND {
    // SAFETY: tolerant of any handle.
    unsafe { GetAncestor(h, GA_ROOTOWNER) }
}

fn edit_text(win: HWND) -> String {
    // SAFETY: cross-process WM_GETTEXT via SendMessageTimeout on our own test window; buffer outlives the call.
    unsafe {
        let Ok(edit) = GetDlgItem(Some(win), ID_EDIT as i32) else { return String::new() };
        let mut buf = vec![0u16; 4096];
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(edit, WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize), SMTO_ABORTIFHUNG, 1000, Some(&mut res));
        String::from_utf16_lossy(&buf[..res.min(buf.len())])
    }
}

fn clear_edit(win: HWND) {
    // SAFETY: as above.
    unsafe {
        if let Ok(edit) = GetDlgItem(Some(win), ID_EDIT as i32) {
            let empty = [0u16];
            let _ = SendMessageTimeoutW(edit, WM_SETTEXT, WPARAM(0), LPARAM(empty.as_ptr() as isize), SMTO_ABORTIFHUNG, 1000, None);
        }
    }
}

fn in_menu_mode(win: HWND) -> bool {
    // SAFETY: valid out-struct with cbSize set.
    unsafe {
        let tid = GetWindowThreadProcessId(win, None);
        let mut gti = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(tid, &mut gti).is_ok() && (gti.flags.0 & GUI_INMENUMODE.0) != 0
    }
}

fn iconic(h: HWND) -> bool {
    // SAFETY: tolerant of any handle.
    unsafe { IsIconic(h) }.as_bool()
}

fn run(args: &[String]) -> i32 {
    let mut cycles = 200usize;
    let mut no_mask = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--cycles" => cycles = it.next().and_then(|v| v.parse().ok()).unwrap_or(200),
            "--no-mask" => no_mask = true,
            _ => {}
        }
    }
    let exe = std::env::current_exe().unwrap();
    let original_fg = foreground();
    let tag = std::process::id();
    let names: Vec<String> = ["A", "B", "C"].iter().map(|s| format!("whisk-input-e2e {tag} {s}")).collect();
    let mut wins_procs: Vec<Child> = Vec::new();
    let mut wins: Vec<HWND> = Vec::new();
    for n in &names {
        wins_procs.push(Proc::new(&exe).args(["testwin", n]).stdin(Stdio::null()).spawn().expect("spawn testwin"));
    }
    for n in &names {
        match find_window(n, Duration::from_secs(5)) {
            Some(h) => wins.push(h),
            None => {
                eprintln!("test window '{n}' did not appear");
                for c in &mut wins_procs {
                    let _ = c.kill();
                }
                return 1;
            }
        }
    }
    // Establish a known MRU order: activate A, B, C -> MRU = [C, B, A].
    for &h in &wins {
        let r = activate::activate_window(WindowId(h.0 as usize as u64));
        std::thread::sleep(Duration::from_millis(60));
        if !matches!(r, activate::Activation::Activated { .. }) {
            eprintln!("setup activation failed: {r:?}");
        }
    }
    let mru: Vec<HWND> = wins.iter().rev().copied().collect();

    let mut host_cmd = Proc::new(&exe);
    host_cmd.arg("host").args(mru.iter().map(|h| (h.0 as usize).to_string()));
    if no_mask {
        host_cmd.arg("--no-mask");
    }
    let mut child = host_cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("spawn host");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    let host = Host { child, lines: rx };
    let mut report = Vec::<String>::new();
    let mut failures = 0usize;

    let result = (|| -> Result<(), String> {
        let ready = host.expect("ready", Duration::from_secs(5))?;
        report.push(format!("\"hook_install_us\":{}", ready.split_whitespace().nth(1).unwrap_or("0")));

        // --- 1. Switch cycles.
        let mut mru = mru.clone();
        let mut latencies: Vec<u128> = Vec::new();
        let mut strategies = std::collections::BTreeMap::<String, usize>::new();
        let mut minimized_restored = 0usize;
        for i in 0..cycles {
            let n = mru.len();
            let (script, idx) = match i % 4 {
                0 => ("alt_ tab alt^", 1),
                1 => ("alt_ tab tab alt^", 2 % n),
                2 => ("alt_ shift_ tab shift^ alt^", n - 1),
                _ => ("alt_ tab alt^", 1),
            };
            let expected = mru[idx];
            if i % 4 == 3 {
                // Minimise the target first (our own test window; it is not the foreground one).
                // SAFETY: our own test window.
                unsafe {
                    let _ = ShowWindowAsync(expected, SW_SHOWMINNOACTIVE);
                }
                let t = Instant::now();
                while !iconic(expected) && t.elapsed() < Duration::from_millis(500) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            host.drain();
            let t0 = Instant::now();
            send(&keys(script));
            let line = host.expect("act", Duration::from_secs(3)).map_err(|e| format!("cycle {i}: {e}"))?;
            // act <hwnd> <outcome> <strategy> <attempts> <us>
            let parts: Vec<&str> = line.split_whitespace().collect();
            let ok_outcome = parts.get(2) == Some(&"activated");
            // Wait for restore to finish for minimised targets.
            let t = Instant::now();
            while (iconic(expected) || root(foreground()) != root(expected)) && t.elapsed() < Duration::from_millis(500) {
                std::thread::sleep(Duration::from_millis(2));
            }
            let fg_ok = root(foreground()) == root(expected);
            let restored = !iconic(expected);
            if ok_outcome && fg_ok && restored {
                latencies.push(t0.elapsed().as_micros());
                *strategies.entry(parts.get(3).unwrap_or(&"?").to_string()).or_default() += 1;
                if i % 4 == 3 {
                    minimized_restored += 1;
                }
                mru.remove(idx);
                mru.insert(0, expected);
            } else {
                failures += 1;
                eprintln!("cycle {i} FAILED: {line} fg_ok={fg_ok} restored={restored}");
                // Resync our MRU model with whatever the host believes.
                if parts.get(2) == Some(&"activated") {
                    mru.retain(|h| *h != expected);
                    mru.insert(0, expected);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        latencies.sort_unstable();
        let pct = |p: usize| latencies.get((latencies.len().saturating_sub(1)) * p / 100).copied().unwrap_or(0);
        report.push(format!(
            "\"switch\":{{\"cycles\":{cycles},\"failures\":{failures},\"minimized_restored\":{minimized_restored},\"keys_to_foreground_us\":{{\"p50\":{},\"p95\":{},\"max\":{}}},\"strategies\":{{{}}}}}",
            pct(50),
            pct(95),
            latencies.last().copied().unwrap_or(0),
            strategies.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect::<Vec<_>>().join(",")
        ));

        // --- 2. Typing passes through unchanged.
        let target = mru[0];
        clear_edit(target);
        std::thread::sleep(Duration::from_millis(50));
        let typed = "the quick brown fox jumps over the lazy dog 0123456789 tab\tq`[]\\;',./-= QWERTY";
        let script = "t h e space q u i c k space b r o w n space f o x space j u m p s space o v e r space t h e space l a z y space d o g space 0 1 2 3 4 5 6 7 8 9 space t a b tab q 0xC0 0xDB 0xDD 0xDC 0xBA 0xDE 0xBC 0xBE 0xBF 0xBD 0xBB space shift_ q w e r t y shift^";
        let t0 = Instant::now();
        send(&keys(script));
        std::thread::sleep(Duration::from_millis(150));
        let got = edit_text(target).replace("\r\n", "\n");
        let typing_ok = got == typed;
        if !typing_ok {
            failures += 1;
            eprintln!("typing mismatch:\n want {typed:?}\n got  {got:?}");
        }
        report.push(format!("\"typing\":{{\"ok\":{typing_ok},\"chars\":{},\"ms\":{}}}", typed.chars().count(), t0.elapsed().as_millis()));

        // --- 3. Keys typed during a session are swallowed (and become commands), Esc cancels.
        clear_edit(target);
        host.drain();
        send(&keys("alt_ tab x y esc alt^"));
        host.expect("cancel", Duration::from_secs(2))?;
        std::thread::sleep(Duration::from_millis(100));
        let leaked = edit_text(target);
        let fg_kept = root(foreground()) == root(target);
        let session_ok = leaked.is_empty() && fg_kept;
        if !session_ok {
            failures += 1;
            eprintln!("session keys leaked {leaked:?} fg_kept={fg_kept}");
        }
        report.push(format!("\"session_swallow\":{{\"ok\":{session_ok}}}"));

        // --- 4. Menu bar: a lone Alt opens it (control), a cancelled Alt+Tab must not.
        send(&keys("alt"));
        std::thread::sleep(Duration::from_millis(120));
        let control = in_menu_mode(target);
        send(&keys("esc"));
        std::thread::sleep(Duration::from_millis(80));
        let mut menu_after_cancel = Vec::new();
        for _ in 0..10 {
            host.drain();
            send(&keys("alt_ tab esc alt^"));
            host.expect("cancel", Duration::from_secs(2))?;
            std::thread::sleep(Duration::from_millis(120));
            let m = in_menu_mode(target);
            menu_after_cancel.push(m);
            if m {
                send(&keys("esc"));
                std::thread::sleep(Duration::from_millis(60));
            }
        }
        let opened = menu_after_cancel.iter().filter(|m| **m).count();
        let mask_ok = control && opened == 0;
        if !no_mask && !mask_ok {
            failures += 1;
        }
        report.push(format!("\"menu_mask\":{{\"control_lone_alt_opens_menu\":{control},\"menu_opened_after_cancel\":{opened},\"of\":10,\"mask\":{}}}", !no_mask));
        Ok(())
    })();
    if let Err(e) = &result {
        failures += 1;
        eprintln!("ERROR: {e}");
    }

    // Stop the host (unhook) and collect its stats.
    let mut host = host;
    if let Some(stdin) = host.child.stdin.as_mut() {
        let _ = writeln!(stdin, "quit");
    }
    let stats = host.expect("stats", Duration::from_secs(5)).unwrap_or_default();
    let _ = host.child.wait();
    report.push(format!("\"hook\":{}", stats.strip_prefix("stats ").unwrap_or("null")));

    // Restore the user's foreground window, then close our test windows.
    if !original_fg.0.is_null() {
        let r = activate::activate_window(WindowId(original_fg.0 as usize as u64));
        report.push(format!("\"restored_original_foreground\":{}", matches!(r, activate::Activation::Activated { .. })));
    }
    let mut closed = 0;
    for &h in &wins {
        if activate::close(WindowId(h.0 as usize as u64)) {
            closed += 1;
        }
    }
    for c in &mut wins_procs {
        let t = Instant::now();
        loop {
            if let Ok(Some(_)) = c.try_wait() {
                break;
            }
            if t.elapsed() > Duration::from_secs(3) {
                let _ = c.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    report.push(format!("\"test_windows_closed_via_wm_close\":{closed}"));
    report.push(format!("\"failures\":{failures}"));
    println!("{{{}}}", report.join(","));
    if failures == 0 { 0 } else { 1 }
}
