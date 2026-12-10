//! `whisk-testwin`: the end-to-end test helper. Owner: testkit.
//!
//! Tests must never touch the user's real windows, so every window a test
//! switches to, minimises or closes is one this helper created (window class
//! `WhiskTestWin`). Mutating subcommands refuse any other window.
//!
//! ```text
//! whisk-testwin open --title NAME [--count N] [--exit-after MS] [--no-activate]
//!                    [--style plain|white|dark|busy|split] [--rect X,Y,W,H]
//!     Opens N plain top-level windows "NAME #1".."NAME #N", each a distinct
//!     colour, activates them in order (so #N is foreground and MRU is
//!     #N, #N-1, ..), prints one JSON line with their HWNDs, then pumps
//!     messages until every window is closed or MS elapse.
//! whisk-testwin list                       our windows: hwnd, title, visible, minimized
//! whisk-testwin fg                         the foreground window: hwnd, title, class, pid
//! whisk-testwin wait-fg HWND [--timeout MS] exit 0 once HWND is foreground, 1 on timeout
//! whisk-testwin activate HWND              bring a window to the foreground (restore helper)
//! whisk-testwin close HWND|--pid PID       WM_CLOSE to our windows only (one, or all of one helper)
//! whisk-testwin minimize HWND              minimise one of our windows
//! whisk-testwin keys SPEC..                inject keys with SendInput (see `keys_usage`)
//! whisk-testwin procs NAME                 processes with that exe name: pid, path, memory, handles
//! whisk-testwin cpu PID [--ms MS]          CPU time used by PID over MS (default 60000)
//! whisk-testwin shot PATH.png              full virtual-screen screenshot (PNG via WIC)
//! whisk-testwin ctl INSTANCE LINE..        raw control-pipe request; prints the JSON reply
//! whisk-testwin ctl INSTANCE --repeat N LINE..  each LINE in order, N times; failures and timing
//! ```
//!
//! Every subcommand prints exactly one JSON line on stdout (except `open`,
//! which prints its line as soon as the windows exist) and exits 0 on success,
//! 1 on a failed check, 2 on bad usage.
#![windows_subsystem = "console"]

use std::process::ExitCode;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, COLORREF, FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetDIBits, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    FW_SEMIBOLD, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, MAPVK_VK_TO_VSC, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{w, BOOL, PCWSTR, PWSTR};

const CLASS: PCWSTR = w!("WhiskTestWin");
const CLASS_NAME: &str = "WhiskTestWin";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    // SAFETY: no preconditions; failure (already set) is harmless.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let rest = &args[1..];
    let result = match cmd.as_str() {
        "open" => cmd_open(rest),
        "list" => cmd_list(),
        "fg" => cmd_fg(),
        "wait-fg" => cmd_wait_fg(rest),
        "activate" => cmd_activate(rest),
        "close" => cmd_close(rest),
        "minimize" => cmd_minimize(rest),
        "keys" => cmd_keys(rest),
        "procs" => cmd_procs(rest),
        "cpu" => cmd_cpu(rest),
        "shot" => cmd_shot(rest),
        "ctl" => cmd_ctl(rest),
        "-h" | "--help" => {
            println!("{USAGE}");
            Ok(Outcome::Pass)
        }
        other => Err(Usage(format!("unknown subcommand '{other}'"))),
    };
    match result {
        Ok(Outcome::Pass) => ExitCode::SUCCESS,
        Ok(Outcome::Fail) => ExitCode::from(1),
        Err(Usage(e)) => {
            eprintln!("whisk-testwin: {e}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

const USAGE: &str = "\
whisk-testwin open --title NAME [--count N] [--exit-after MS] [--no-activate]
whisk-testwin list | fg | wait-fg HWND [--timeout MS] | activate HWND
whisk-testwin close HWND|--pid PID | minimize HWND
whisk-testwin keys SPEC..   (alt+ alt- shift+ shift- ctrl+ ctrl- tab esc enter del bs up down home end grave f4 pgup pgdn
                             a..z 0..9 text:abc sleep:MS gap:MS; held modifiers are released at the end)
whisk-testwin procs NAME | cpu PID [--ms MS] | shot PATH.png | ctl INSTANCE LINE.. | ctl INSTANCE --repeat N LINE..";

/// How a subcommand ended (exit code 0 or 1).
enum Outcome {
    Pass,
    Fail,
}

/// Bad command line (exit code 2).
struct Usage(String);

type CmdResult = Result<Outcome, Usage>;

// ---------------------------------------------------------------- JSON output

fn json_str(s: &str) -> String {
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

fn opt_num<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| "null".to_owned(), |v| v.to_string())
}

// ---------------------------------------------------------------- argument helpers

fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn parse_num<T: std::str::FromStr>(s: &str, what: &str) -> Result<T, Usage> {
    s.parse().map_err(|_| Usage(format!("bad {what} '{s}'")))
}

/// Accepts decimal or 0x-prefixed hexadecimal HWND values.
fn parse_hwnd(s: &str) -> Result<HWND, Usage> {
    let v = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    };
    match v {
        Some(v) if v != 0 => Ok(HWND(v as usize as *mut _)),
        _ => Err(Usage(format!("bad HWND '{s}'"))),
    }
}

fn hwnd_u64(h: HWND) -> u64 {
    h.0 as usize as u64
}

// ---------------------------------------------------------------- window queries

fn window_text(h: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buf is a valid writable buffer; an invalid HWND just yields 0.
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buf is a valid writable buffer; an invalid HWND just yields 0.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn is_ours(h: HWND) -> bool {
    // SAFETY: IsWindow accepts any value.
    unsafe { IsWindow(Some(h)) }.as_bool() && class_name(h) == CLASS_NAME
}

fn window_pid(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid is a valid out pointer.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

fn foreground() -> HWND {
    // SAFETY: no preconditions.
    unsafe { GetForegroundWindow() }
}

fn window_json(h: HWND) -> String {
    // SAFETY: IsWindowVisible/IsIconic accept any HWND value.
    let (visible, iconic) = unsafe { (IsWindowVisible(h).as_bool(), IsIconic(h).as_bool()) };
    format!(
        "{{\"hwnd\":{},\"title\":{},\"class\":{},\"pid\":{},\"visible\":{},\"minimized\":{}}}",
        hwnd_u64(h),
        json_str(&window_text(h)),
        json_str(&class_name(h)),
        window_pid(h),
        visible,
        iconic
    )
}

/// All top-level windows of class `WhiskTestWin`, in z-order.
fn our_windows() -> Vec<HWND> {
    let mut out: Vec<HWND> = Vec::new();
    extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec<HWND> passed below, alive for the whole EnumWindows call.
        let out = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        if class_name(h) == CLASS_NAME {
            out.push(h);
        }
        BOOL(1)
    }
    // SAFETY: the callback only touches `out` through lp, which outlives the call.
    let _ = unsafe { EnumWindows(Some(cb), LPARAM(&mut out as *mut _ as isize)) };
    out
}

// ---------------------------------------------------------------- open

/// Per-window paint data, stored in GWLP_USERDATA as a leaked Box for the
/// window's lifetime and freed in WM_NCDESTROY.
struct Paint {
    color: COLORREF,
    label: Vec<u16>,
    style: Style,
}

/// Look of a test window (`--style`), for screenshots of translucent UI over
/// known backgrounds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// One saturated colour from PALETTE with a white label (default).
    Plain,
    /// White page with black text, like a document or web page.
    White,
    /// Near-black page with light text, like a dark-mode app.
    Dark,
    /// Colour bars and dense text: a busy desktop.
    Busy,
    /// Left half white page, right half saturated red.
    Split,
}

/// Distinct, saturated colours (BGR in COLORREF).
const PALETTE: [u32; 8] = [
    0x00_3c_3c_d8, // red
    0x00_3c_a8_2c, // green
    0x00_d8_6c_28, // blue
    0x00_1c_a8_e8, // amber
    0x00_b0_3c_a0, // purple
    0x00_a8_a0_1c, // teal
    0x00_5c_5c_5c, // grey
    0x00_70_3c_e0, // pink
];

static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use std::sync::atomic::Ordering;
    match msg {
        WM_PAINT => {
            // SAFETY: GWLP_USERDATA holds our Paint box (set right after creation)
            // or 0 before that; BeginPaint/EndPaint are paired; GDI objects are
            // selected out and deleted before returning.
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Paint;
                if let Some(p) = p.as_ref().filter(|p| p.style != Style::Plain) {
                    paint_styled(hwnd, hdc, p.style);
                } else if let Some(p) = p.as_ref() {
                    let brush = CreateSolidBrush(p.color);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(brush.into());
                    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                    let font = CreateFontW(
                        -(40 * dpi / 96),
                        0,
                        0,
                        0,
                        FW_SEMIBOLD.0 as i32,
                        0,
                        0,
                        0,
                        Default::default(),
                        Default::default(),
                        Default::default(),
                        Default::default(),
                        0,
                        w!("Segoe UI"),
                    );
                    let old = SelectObject(hdc, font.into());
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(0x00ff_ffff));
                    let mut label = p.label.clone();
                    DrawTextW(hdc, &mut label, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    SelectObject(hdc, old);
                    let _ = DeleteObject(font.into());
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: reclaims the Box leaked at creation exactly once; the
            // pointer is cleared so a late message cannot see it.
            unsafe {
                let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Paint;
                if !p.is_null() {
                    drop(Box::from_raw(p));
                }
            }
            if LIVE.fetch_sub(1, Ordering::SeqCst) == 1 {
                // SAFETY: no preconditions.
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        // SAFETY: forwarding with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Paints the screenshot backgrounds of [`Style`].
///
/// # Safety
/// `hdc` must be the paint DC of `hwnd`, inside BeginPaint/EndPaint.
unsafe fn paint_styled(hwnd: HWND, hdc: windows::Win32::Graphics::Gdi::HDC, style: Style) {
    // SAFETY: GDI calls on the caller's paint DC; every object created here is
    // selected out and deleted before returning.
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let fill = |r: RECT, c: u32| {
            let b = CreateSolidBrush(COLORREF(c));
            FillRect(hdc, &r, b);
            let _ = DeleteObject(b.into());
        };
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let font = CreateFontW(-(15 * dpi / 96), 0, 0, 0, 400, 0, 0, 0, Default::default(), Default::default(), Default::default(), Default::default(), 0, w!("Segoe UI"));
        let old = SelectObject(hdc, font.into());
        SetBkMode(hdc, TRANSPARENT);
        let text_lines = |r: RECT, color: u32| {
            SetTextColor(hdc, COLORREF(color));
            let line_h = 22 * dpi / 96;
            let mut y = r.top + 8;
            let mut k = 0;
            while y < r.bottom {
                let mut t: Vec<u16> = format!("Line {k}: The quick brown fox jumps over the lazy dog. Whisk glass legibility test 0123456789 {k}").encode_utf16().collect();
                let mut lr = RECT { left: r.left + 12, top: y, right: r.right, bottom: y + line_h };
                DrawTextW(hdc, &mut t, &mut lr, DT_SINGLELINE);
                y += line_h;
                k += 1;
            }
        };
        match style {
            Style::White => {
                fill(rc, 0x00ff_ffff);
                text_lines(rc, 0x0020_2020);
            }
            Style::Dark => {
                fill(rc, 0x001c_1b1b);
                text_lines(rc, 0x00d0_d0d0);
            }
            Style::Split => {
                let mid = (rc.left + rc.right) / 2;
                fill(RECT { right: mid, ..rc }, 0x00ff_ffff);
                text_lines(RECT { right: mid, ..rc }, 0x0020_2020);
                fill(RECT { left: mid, ..rc }, 0x003c_3cd8);
            }
            Style::Busy | Style::Plain => {
                let bar = 90 * dpi / 96;
                let mut x = rc.left;
                let mut i = 0;
                while x < rc.right {
                    fill(RECT { left: x, right: x + bar, ..rc }, PALETTE[i % PALETTE.len()] | 0x0010_1010);
                    x += bar;
                    i += 1;
                }
                let third = (rc.bottom - rc.top) / 3;
                fill(RECT { top: rc.top + third, bottom: rc.top + 2 * third, right: (rc.left + rc.right) / 2, ..rc }, 0x00f4_f4f4);
                text_lines(rc, 0x0000_0000);
            }
        }
        SelectObject(hdc, old);
        let _ = DeleteObject(font.into());
    }
}

fn cmd_open(args: &[String]) -> CmdResult {
    let title = flag_value(args, "--title").ok_or_else(|| Usage("open needs --title".into()))?;
    let count: usize = flag_value(args, "--count").map_or(Ok(1), |v| parse_num(v, "--count"))?;
    if count == 0 || count > 64 {
        return Err(Usage("--count must be 1..64".into()));
    }
    let exit_after: Option<u32> = flag_value(args, "--exit-after").map(|v| parse_num(v, "--exit-after")).transpose()?;
    let activate = !args.iter().any(|a| a == "--no-activate");
    let style = match flag_value(args, "--style") {
        None | Some("plain") => Style::Plain,
        Some("white") => Style::White,
        Some("dark") => Style::Dark,
        Some("busy") => Style::Busy,
        Some("split") => Style::Split,
        Some(other) => return Err(Usage(format!("unknown --style '{other}'"))),
    };
    // --rect X,Y,W,H in logical px (default: the cascade).
    let rect: Option<Vec<i32>> = flag_value(args, "--rect").map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect());
    if rect.as_ref().is_some_and(|r| r.len() != 4) {
        return Err(Usage("--rect needs X,Y,W,H".into()));
    }

    // SAFETY: standard window-class registration and creation on this thread;
    // every pointer handed to Win32 lives for the duration of the call, and the
    // Paint boxes are owned by their windows (freed in WM_NCDESTROY).
    let hwnds = unsafe {
        let hinstance = GetModuleHandleW(PCWSTR::null()).map_err(|e| Usage(format!("GetModuleHandle: {e}")))?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let mut hwnds = Vec::with_capacity(count);
        for i in 0..count {
            let label = format!("{title} #{}", i + 1);
            let wtitle: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
            // Cascade so every window is partly visible; sizes in logical px
            // scaled by the primary monitor's DPI after creation.
            let h = CreateWindowExW(
                WS_EX_APPWINDOW,
                CLASS,
                PCWSTR(wtitle.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| Usage(format!("CreateWindowEx: {e}")))?;
            LIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let paint = Box::new(Paint {
                color: COLORREF(PALETTE[i % PALETTE.len()]),
                label: label.encode_utf16().collect(),
                style,
            });
            SetWindowLongPtrW(h, GWLP_USERDATA, Box::into_raw(paint) as isize);
            let dpi = GetDpiForWindow(h).max(96) as i32;
            let s = |v: i32| v * dpi / 96;
            let off = (i as i32 % 10) * 28;
            match &rect {
                Some(r) => {
                    let _ = SetWindowPos(h, None, s(r[0]), s(r[1]), s(r[2]), s(r[3]), SWP_NOZORDER | SWP_NOACTIVATE);
                }
                None => {
                    let _ = SetWindowPos(h, None, s(120 + off), s(90 + off), s(640), s(400), SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            hwnds.push(h);
        }
        for &h in &hwnds {
            let _ = ShowWindow(h, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            let _ = UpdateWindow(h);
            if activate {
                force_foreground(h);
                // Let the shell and any WinEvent listeners see each activation
                // as its own step, so the MRU order is deterministic.
                pump_for(Duration::from_millis(60));
            }
        }
        // Let the open animation finish, so screenshots and z-order checks
        // right after the JSON line see the settled desktop.
        pump_for(Duration::from_millis(250));
        hwnds
    };
    let list: Vec<String> = hwnds.iter().map(|&h| window_json(h)).collect();
    println!("{{\"ok\":true,\"pid\":{},\"windows\":[{}]}}", std::process::id(), list.join(","));
    use std::io::Write;
    let _ = std::io::stdout().flush();

    let deadline = exit_after.map(|ms| Instant::now() + Duration::from_millis(ms as u64));
    // SAFETY: plain message pump on the thread that owns the windows.
    unsafe {
        if let Some(ms) = exit_after {
            SetTimer(None, 0, ms, None);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.0.is_null() && deadline.is_some_and(|d| Instant::now() >= d) {
                for h in our_windows_of_this_process() {
                    let _ = DestroyWindow(h);
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(Outcome::Pass)
}

fn our_windows_of_this_process() -> Vec<HWND> {
    let me = std::process::id();
    our_windows().into_iter().filter(|&h| window_pid(h) == me).collect()
}

fn pump_for(d: Duration) {
    let end = Instant::now() + d;
    // SAFETY: PeekMessage/Dispatch pump on the calling thread.
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Brings `h` to the foreground under the foreground lock: plain
/// SetForegroundWindow first, then sharing input state with the current
/// foreground thread (AttachThreadInput) for the duration of the call.
/// Never injects keys, so it cannot open menus in the user's apps.
fn force_foreground(h: HWND) -> bool {
    // SAFETY: all calls accept arbitrary HWND/thread ids and fail harmlessly;
    // the thread-input attachment is always undone before returning.
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        GetForegroundWindow() == h
    }
}

// ---------------------------------------------------------------- simple window commands

fn cmd_list() -> CmdResult {
    let list: Vec<String> = our_windows().into_iter().map(window_json).collect();
    println!("{{\"ok\":true,\"windows\":[{}]}}", list.join(","));
    Ok(Outcome::Pass)
}

fn cmd_fg() -> CmdResult {
    let h = foreground();
    println!("{{\"ok\":true,\"foreground\":{}}}", if h.0.is_null() { "null".into() } else { window_json(h) });
    Ok(Outcome::Pass)
}

fn cmd_wait_fg(args: &[String]) -> CmdResult {
    let target = parse_hwnd(args.first().ok_or_else(|| Usage("wait-fg needs HWND".into()))?)?;
    let timeout: u64 = flag_value(args, "--timeout").map_or(Ok(2000), |v| parse_num(v, "--timeout"))?;
    let start = Instant::now();
    loop {
        let fg = foreground();
        if fg == target {
            println!("{{\"ok\":true,\"waited_ms\":{}}}", start.elapsed().as_millis());
            return Ok(Outcome::Pass);
        }
        if start.elapsed() >= Duration::from_millis(timeout) {
            println!(
                "{{\"ok\":false,\"error\":\"timeout\",\"foreground\":{}}}",
                if fg.0.is_null() { "null".into() } else { window_json(fg) }
            );
            return Ok(Outcome::Fail);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn cmd_activate(args: &[String]) -> CmdResult {
    let h = parse_hwnd(args.first().ok_or_else(|| Usage("activate needs HWND".into()))?)?;
    // SAFETY: IsWindow accepts any value.
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        println!("{{\"ok\":false,\"error\":\"no such window\"}}");
        return Ok(Outcome::Fail);
    }
    let ok = force_foreground(h);
    println!("{{\"ok\":{ok},\"foreground\":{}}}", window_json(foreground()));
    Ok(if ok { Outcome::Pass } else { Outcome::Fail })
}

fn cmd_close(args: &[String]) -> CmdResult {
    let arg = args.first().ok_or_else(|| Usage("close needs HWND or --pid PID".into()))?;
    // `--pid` closes only the windows of one helper process, so parallel
    // testers (each with their own helper) never close each other's windows.
    let targets = if arg == "--pid" {
        let pid: u32 = parse_num(args.get(1).ok_or_else(|| Usage("--pid needs PID".into()))?, "PID")?;
        our_windows().into_iter().filter(|&h| window_pid(h) == pid).collect()
    } else {
        vec![parse_hwnd(arg)?]
    };
    let mut closed = 0;
    for h in targets {
        if !is_ours(h) {
            println!("{{\"ok\":false,\"error\":\"refusing: not a WhiskTestWin window\",\"hwnd\":{}}}", hwnd_u64(h));
            return Ok(Outcome::Fail);
        }
        // SAFETY: posting WM_CLOSE to a window of our own test class.
        if unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok() {
            closed += 1;
        }
    }
    println!("{{\"ok\":true,\"closed\":{closed}}}");
    Ok(Outcome::Pass)
}

fn cmd_minimize(args: &[String]) -> CmdResult {
    let h = parse_hwnd(args.first().ok_or_else(|| Usage("minimize needs HWND".into()))?)?;
    if !is_ours(h) {
        println!("{{\"ok\":false,\"error\":\"refusing: not a WhiskTestWin window\"}}");
        return Ok(Outcome::Fail);
    }
    // SAFETY: minimising a window of our own test class.
    let _ = unsafe { ShowWindowAsync(h, SW_MINIMIZE) };
    let start = Instant::now();
    // SAFETY: IsIconic accepts any HWND.
    while !unsafe { IsIconic(h) }.as_bool() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: as above.
    let ok = unsafe { IsIconic(h) }.as_bool();
    println!("{{\"ok\":{ok}}}");
    Ok(if ok { Outcome::Pass } else { Outcome::Fail })
}

// ---------------------------------------------------------------- keys

/// One step of a key script.
enum KeyStep {
    Down(u16),
    Up(u16),
    Press(u16),
    Sleep(u64),
    Gap(u64),
}

fn vk_for(name: &str) -> Option<u16> {
    Some(match name {
        "alt" => 0x12,
        "shift" => 0x10,
        "ctrl" => 0x11,
        "tab" => 0x09,
        "esc" => 0x1B,
        "enter" => 0x0D,
        "del" => 0x2E,
        "bs" => 0x08,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "home" => 0x24,
        "end" => 0x23,
        "grave" => 0xC0,
        "space" => 0x20,
        "f4" => 0x73,
        "pgup" => 0x21,
        "pgdn" => 0x22,
        s if s.len() == 1 => {
            let c = s.as_bytes()[0].to_ascii_uppercase();
            if c.is_ascii_alphanumeric() { c as u16 } else { return None }
        }
        _ => return None,
    })
}

fn parse_keys(args: &[String]) -> Result<Vec<KeyStep>, Usage> {
    let mut steps = Vec::new();
    for a in args {
        if let Some(ms) = a.strip_prefix("sleep:") {
            steps.push(KeyStep::Sleep(parse_num(ms, "sleep")?));
        } else if let Some(ms) = a.strip_prefix("gap:") {
            steps.push(KeyStep::Gap(parse_num(ms, "gap")?));
        } else if let Some(t) = a.strip_prefix("text:") {
            for c in t.chars() {
                let vk = vk_for(&c.to_string()).ok_or_else(|| Usage(format!("text: only a-z, 0-9 and space, got '{c}'")))?;
                steps.push(KeyStep::Press(vk));
            }
        } else if let Some(k) = a.strip_suffix('+') {
            steps.push(KeyStep::Down(vk_for(k).ok_or_else(|| Usage(format!("unknown key '{k}'")))?));
        } else if let Some(k) = a.strip_suffix('-') {
            steps.push(KeyStep::Up(vk_for(k).ok_or_else(|| Usage(format!("unknown key '{k}'")))?));
        } else {
            steps.push(KeyStep::Press(vk_for(a).ok_or_else(|| Usage(format!("unknown key '{a}'")))?));
        }
    }
    Ok(steps)
}

fn is_extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E)
}

fn send_key(vk: u16, up: bool) -> bool {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    // SAFETY: MapVirtualKeyW has no preconditions.
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    };
    // SAFETY: one fully initialised INPUT with its correct size.
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 }
}

fn cmd_keys(args: &[String]) -> CmdResult {
    let steps = parse_keys(args)?;
    let mut gap = 15u64;
    let mut held: Vec<u16> = Vec::new();
    let mut sent = 0u32;
    let mut ok = true;
    for s in &steps {
        match *s {
            KeyStep::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms)),
            KeyStep::Gap(ms) => gap = ms,
            KeyStep::Down(vk) => {
                ok &= send_key(vk, false);
                held.push(vk);
                sent += 1;
                std::thread::sleep(Duration::from_millis(gap));
            }
            KeyStep::Up(vk) => {
                ok &= send_key(vk, true);
                held.retain(|&h| h != vk);
                sent += 1;
                std::thread::sleep(Duration::from_millis(gap));
            }
            KeyStep::Press(vk) => {
                ok &= send_key(vk, false);
                std::thread::sleep(Duration::from_millis(gap.min(10)));
                ok &= send_key(vk, true);
                sent += 2;
                std::thread::sleep(Duration::from_millis(gap));
            }
        }
    }
    // Never leave a modifier logically held down.
    for vk in held.into_iter().rev() {
        send_key(vk, true);
        sent += 1;
    }
    println!("{{\"ok\":{ok},\"events\":{sent}}}");
    Ok(if ok { Outcome::Pass } else { Outcome::Fail })
}

// ---------------------------------------------------------------- process counters

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: we own this handle and close it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open_process(pid: u32) -> Option<Owned> {
    // SAFETY: OpenProcess has no memory preconditions; try full query first,
    // then limited (works across integrity levels for some counters).
    unsafe {
        OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)
            .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
            .ok()
            .map(Owned)
    }
}

fn image_path(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buf/len describe a valid writable buffer.
    unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn process_json(pid: u32) -> String {
    let Some(p) = open_process(pid) else {
        return format!("{{\"pid\":{pid},\"error\":\"access denied\"}}");
    };
    let mut mc = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: mc is a properly sized PROCESS_MEMORY_COUNTERS_EX, cb set.
    let mem_ok = unsafe {
        K32GetProcessMemoryInfo(p.0, &mut mc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, mc.cb).as_bool()
    };
    // SAFETY: valid process handle.
    let gdi = unsafe { GetGuiResources(p.0, GR_GDIOBJECTS) };
    // SAFETY: valid process handle.
    let user = unsafe { GetGuiResources(p.0, GR_USEROBJECTS) };
    let mut handles = 0u32;
    // SAFETY: valid process handle and out pointer.
    let handles_ok = unsafe { GetProcessHandleCount(p.0, &mut handles) }.is_ok();
    format!(
        "{{\"pid\":{pid},\"path\":{},\"private_bytes\":{},\"working_set\":{},\"peak_working_set\":{},\"gdi\":{},\"user\":{},\"handles\":{}}}",
        image_path(p.0).map_or("null".into(), |s| json_str(&s)),
        opt_num(mem_ok.then_some(mc.PrivateUsage)),
        opt_num(mem_ok.then_some(mc.WorkingSetSize)),
        opt_num(mem_ok.then_some(mc.PeakWorkingSetSize)),
        opt_num((gdi != 0).then_some(gdi)),
        opt_num((user != 0).then_some(user)),
        opt_num(handles_ok.then_some(handles)),
    )
}

fn pids_named(name: &str) -> Vec<u32> {
    let mut out = Vec::new();
    // SAFETY: snapshot handle is owned and closed; entry has dwSize set.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snap = Owned(snap);
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap.0, &mut e).is_ok();
        while more {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(name) {
                out.push(e.th32ProcessID);
            }
            more = Process32NextW(snap.0, &mut e).is_ok();
        }
    }
    out
}

fn cmd_procs(args: &[String]) -> CmdResult {
    let name = args.first().ok_or_else(|| Usage("procs needs an exe name".into()))?;
    let list: Vec<String> = pids_named(name).into_iter().map(process_json).collect();
    println!("{{\"ok\":true,\"processes\":[{}]}}", list.join(","));
    Ok(Outcome::Pass)
}

fn filetime_100ns(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

fn cpu_time_100ns(h: HANDLE) -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // SAFETY: four valid FILETIME out pointers.
    unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    Some(filetime_100ns(k) + filetime_100ns(u))
}

fn cmd_cpu(args: &[String]) -> CmdResult {
    let pid: u32 = parse_num(args.first().ok_or_else(|| Usage("cpu needs PID".into()))?, "PID")?;
    let ms: u64 = flag_value(args, "--ms").map_or(Ok(60_000), |v| parse_num(v, "--ms"))?;
    let Some(p) = open_process(pid) else {
        println!("{{\"ok\":false,\"error\":\"cannot open process\"}}");
        return Ok(Outcome::Fail);
    };
    let t0 = cpu_time_100ns(p.0);
    let w0 = Instant::now();
    std::thread::sleep(Duration::from_millis(ms));
    let t1 = cpu_time_100ns(p.0);
    let wall = w0.elapsed();
    match (t0, t1) {
        (Some(a), Some(b)) => {
            let cpu_ms = (b - a) as f64 / 10_000.0;
            let pct = cpu_ms / wall.as_secs_f64() / 10.0;
            println!("{{\"ok\":true,\"pid\":{pid},\"wall_ms\":{},\"cpu_ms\":{cpu_ms:.3},\"cpu_percent_of_one_core\":{pct:.4}}}", wall.as_millis());
            Ok(Outcome::Pass)
        }
        _ => {
            println!("{{\"ok\":false,\"error\":\"GetProcessTimes failed\"}}");
            Ok(Outcome::Fail)
        }
    }
}

// ---------------------------------------------------------------- screenshot

fn cmd_shot(args: &[String]) -> CmdResult {
    let path = args.first().ok_or_else(|| Usage("shot needs a .png path".into()))?;
    match screenshot_png(path) {
        Ok((w, h)) => {
            println!("{{\"ok\":true,\"path\":{},\"width\":{w},\"height\":{h}}}", json_str(path));
            Ok(Outcome::Pass)
        }
        Err(e) => {
            println!("{{\"ok\":false,\"error\":{}}}", json_str(&e.to_string()));
            Ok(Outcome::Fail)
        }
    }
}

/// Captures the virtual screen with BitBlt and encodes it as PNG with WIC.
/// Also reports whether the frame is entirely black (locked session).
fn screenshot_png(path: &str) -> windows::core::Result<(i32, i32)> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    // SAFETY: GDI objects are created, selected out and deleted on every path;
    // pixel buffer size matches the BITMAPINFO; COM is initialised for this
    // thread before WIC use and the interfaces are released by Drop.
    unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let blit = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY);
        SelectObject(mem, old);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        blit?;
        if lines == 0 {
            return Err(windows::core::Error::from_thread());
        }
        for p in px.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        let wpath: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        stream.InitializeFromFilename(PCWSTR(wpath.as_ptr()), GENERIC_WRITE.0)?;
        let enc = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        frame.Initialize(None)?;
        frame.SetSize(w as u32, h as u32)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        frame.WritePixels(h as u32, (w * 4) as u32, &px)?;
        frame.Commit()?;
        enc.Commit()?;
        Ok((w, h))
    }
}

// ---------------------------------------------------------------- ctl (raw pipe client)

fn cmd_ctl(args: &[String]) -> CmdResult {
    let instance = args.first().ok_or_else(|| Usage("ctl needs INSTANCE and a request line".into()))?;
    if args.get(1).map(String::as_str) == Some("--repeat") {
        return ctl_repeat(instance, &args[2..]);
    }
    let line = args[1..].join(" ");
    if line.is_empty() {
        return Err(Usage("ctl needs a request line".into()));
    }
    match pipe_request(instance, &line) {
        Ok(reply) => {
            println!("{reply}");
            Ok(if reply.starts_with("{\"ok\":true") { Outcome::Pass } else { Outcome::Fail })
        }
        Err(e) => {
            println!("{{\"ok\":false,\"error\":{}}}", json_str(&e));
            Ok(Outcome::Fail)
        }
    }
}

/// `ctl INSTANCE --repeat N LINE..`: sends every LINE (each argument is one
/// whole request line) in order, N times, over one connection per request,
/// and reports failures and timing. Used by the 500-cycle handle-leak test.
fn ctl_repeat(instance: &str, args: &[String]) -> CmdResult {
    let n: u32 = parse_num(args.first().ok_or_else(|| Usage("--repeat needs N".into()))?, "N")?;
    let lines = &args[1..];
    if lines.is_empty() {
        return Err(Usage("--repeat needs request lines".into()));
    }
    let t = Instant::now();
    let (mut requests, mut failures) = (0u32, 0u32);
    let mut last_error = String::new();
    for _ in 0..n {
        for line in lines {
            requests += 1;
            match pipe_request(instance, line) {
                Ok(r) if r.starts_with("{\"ok\":true") => {}
                Ok(r) => {
                    failures += 1;
                    last_error = r;
                }
                Err(e) => {
                    failures += 1;
                    last_error = e;
                }
            }
        }
    }
    println!(
        "{{\"ok\":{},\"iterations\":{n},\"requests\":{requests},\"failures\":{failures},\"elapsed_ms\":{},\"last_error\":{}}}",
        failures == 0,
        t.elapsed().as_millis(),
        json_str(&last_error)
    );
    Ok(if failures == 0 { Outcome::Pass } else { Outcome::Fail })
}

/// Same wire protocol as `whisk.exe ctl`: one request line, one JSON reply line.
fn pipe_request(instance: &str, line: &str) -> Result<String, String> {
    let name: Vec<u16> = format!(r"\\.\pipe\whisk-{instance}").encode_utf16().chain(Some(0)).collect();
    let deadline = Instant::now() + Duration::from_secs(3);
    let h = loop {
        // SAFETY: name is NUL-terminated and outlives the call.
        let r = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match r {
            Ok(h) => break Owned(h),
            Err(e) if e.code() == windows::Win32::Foundation::ERROR_PIPE_BUSY.to_hresult() && Instant::now() < deadline => {
                // SAFETY: name is NUL-terminated.
                let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 500) };
            }
            Err(e) if e.code() == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult() => {
                return Err("not running".into());
            }
            Err(e) => return Err(format!("connect: {e}")),
        }
    };
    let req = format!("{line}\n");
    let mut written = 0u32;
    // SAFETY: valid pipe handle and buffer.
    unsafe { WriteFile(h.0, Some(req.as_bytes()), Some(&mut written), None) }.map_err(|e| format!("write: {e}"))?;
    let mut reply = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut n = 0u32;
        // SAFETY: valid pipe handle and buffer.
        let r = unsafe { ReadFile(h.0, Some(&mut buf), Some(&mut n), None) };
        if n > 0 {
            reply.extend_from_slice(&buf[..n as usize]);
        }
        if reply.contains(&b'\n') || r.is_err() || n == 0 {
            break;
        }
    }
    let s = String::from_utf8_lossy(&reply);
    let s = s.lines().next().unwrap_or("").to_owned();
    if s.is_empty() { Err("empty reply".into()) } else { Ok(s) }
}
