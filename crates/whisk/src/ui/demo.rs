//! UI test harness: drives the real switcher window with real window data and
//! no keyboard hook. Owner: ui.
//!
//! It enumerates the desktop's windows itself (a simplified Alt+Tab filter),
//! loads their icons on a worker thread (so the "icons arrive later" path is
//! exercised), shows the switcher, and handles mouse commands with a minimal
//! stand-in for the real `Switcher`. It never closes, moves or activates any
//! window: Click and CloseSelected only change the demo's own list.
//!
//! Knobs (environment variables, all optional):
//! - `WHISK_DEMO_ROWS=N`     truncate or repeat the real list to exactly N rows
//! - `WHISK_DEMO_THEME=glass|auto|dark|light` (default glass)
//! - `WHISK_DEMO_TONE=light|dark` force the tone regardless of the Windows app mode
//! - `WHISK_DEMO_QUERY=text` start with this filter text
//! - `WHISK_DEMO_SELECT=k`   initially selected row (default 1)
//! - `WHISK_DEMO_LONG=1`     give row 2 a very long title (ellipsis check)
//! - `WHISK_DEMO_MINWIN=1`   add a minimised window of our own (placeholder card check)
//! - `WHISK_DEMO_CYCLE_MS=m` move the selection down every m ms (repaint timing)
//! - `WHISK_DEMO_IDLE=1`     at the end hide, wait for the renderer cool-down, measure idle memory
//! - `WHISK_DEMO_D3D=1`      also measure the rejected Direct3D 11 + Direct2D device path
//! - `WHISK_DEMO_REPORT=C:\path.json` write measurements as JSON
//! - `WHISK_DEMO_NO_ICONS=1` never deliver icons (placeholder tiles)

use std::cell::RefCell;
use std::collections::HashMap;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use whisk_core::config::Theme;
use whisk_core::search;
use whisk_core::view::{Row, RowKind, ViewModel};
use whisk_core::{Command, WindowId, WindowInfo};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use super::{IconLookup, SwitcherWindow, Visibility, icon_px_for_scale, layout::LayoutMetrics};
use crate::icons::IconBitmap;
use crate::msg::{WM_WHISK_COMMAND, WM_WHISK_ICON_READY};
use whisk_core::layout;

const TIMER_EXIT: usize = 10;
const TIMER_CYCLE: usize = 11;
const TIMER_IDLE_MEASURE: usize = 12;

#[derive(Default)]
struct DemoIcons {
    map: HashMap<String, IconBitmap>,
}

impl IconLookup for DemoIcons {
    fn icon(&self, app_key: &str) -> Option<&IconBitmap> {
        self.map.get(app_key)
    }
}

/// End-of-run phase of the demo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DemoPhase {
    Showing,
    /// Hidden, waiting a moment before measuring idle memory.
    MeasuringIdle,
}

struct Demo {
    ui: SwitcherWindow,
    windows: Vec<WindowInfo>,
    icons: DemoIcons,
    inbox: Arc<Mutex<Vec<(String, IconBitmap)>>>,
    query: String,
    selected: usize,
    scroll: usize,
    phase: DemoPhase,
    report: Vec<(String, String)>,
    icon_events: u32,
    own_minimized: Option<HWND>,
}

thread_local! {
    static DEMO: RefCell<Option<Demo>> = const { RefCell::new(None) };
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

use super::private_bytes;

impl Demo {
    fn view(&self) -> ViewModel {
        let matches = search::rank(&self.query, &self.windows);
        let rows: Vec<Row> = matches
            .iter()
            .map(|m| {
                let w = &self.windows[m.index];
                Row {
                    kind: RowKind::Window { id: w.id, minimized: w.minimized },
                    title: w.title.clone(),
                    app_name: w.app_name.clone(),
                    app_key: w.app_key.clone(),
                    title_matches: m.title_ranges.clone(),
                    app_matches: m.app_ranges.clone(),
                }
            })
            .collect();
        let selected = if rows.is_empty() { None } else { Some(self.selected.min(rows.len() - 1)) };
        let window_rows = rows.len();
        ViewModel { selected, rows, query: self.query.clone(), scroll: self.scroll, total: self.windows.len(), window_rows }
    }

    fn visible_rows(&self, view: &ViewModel) -> usize {
        self.ui.layout(view).rows.len().max(1)
    }

    fn apply(&mut self, cmd: Command) {
        let n = search::rank(&self.query, &self.windows).len();
        match cmd {
            Command::Next if n > 0 => self.selected = (self.selected + 1) % n,
            Command::Prev if n > 0 => self.selected = (self.selected + n - 1) % n,
            Command::First => self.selected = 0,
            Command::Last => self.selected = n.saturating_sub(1),
            Command::Hover(i) if i < n => self.selected = i,
            Command::Click(i) => {
                println!("demo: click on row {i} (the demo activates nothing)");
                self.selected = i;
            }
            Command::CloseSelected => {
                // Demo only: drop the row from our own list, never touch the window.
                let ms = search::rank(&self.query, &self.windows);
                if let Some(m) = ms.get(self.selected) {
                    self.windows.remove(m.index);
                }
            }
            Command::Char(c) => {
                self.query.push(c);
                self.selected = 0;
            }
            Command::Backspace => {
                self.query.pop();
            }
            _ => {}
        }
        let mut view = self.view();
        let vis = self.visible_rows(&view);
        if let Some(sel) = view.selected {
            self.scroll = layout::scroll_to_show(sel, self.scroll, vis, view.rows.len());
            view.scroll = self.scroll;
        }
        let target = view.selected.and_then(|i| view.rows[i].window_id());
        self.ui.set_preview(target);
        self.ui.redraw(&view, &self.icons);
    }

    fn note(&mut self, k: &str, v: impl ToString) {
        self.report.push((k.to_owned(), v.to_string()));
    }
}

fn percentile(v: &[u32], p: f32) -> u32 {
    if v.is_empty() {
        return 0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[((s.len() - 1) as f32 * p).round() as usize]
}

fn finish(d: &mut Demo) {
    // The rejected alternative is measured last so it cannot inflate the numbers above.
    if env("WHISK_DEMO_D3D").is_some() {
        let layout = d.ui.layout(&d.view());
        match d3d_probe::measure(layout.window.w as u32, layout.window.h as u32) {
            Ok((delta, create_ms, frame_ms)) => {
                d.note("d3d_private_bytes_delta", delta);
                d.note("d3d_device_create_ms", format!("{create_ms:.2}"));
                d.note("d3d_first_frame_ms", format!("{frame_ms:.2}"));
            }
            Err(e) => d.note("d3d_error", e),
        }
    }
    let perf = d.ui.perf().clone();
    d.note("show_us", format!("{:?}", perf.show_us));
    d.note("show_stages_us_layout_pos_render_host_uncloak", format!("{:?}", perf.show_stages_us));
    d.note("redraw_count", perf.redraw_us.len());
    d.note("redraw_us_p50", percentile(&perf.redraw_us, 0.5));
    d.note("redraw_us_p95", percentile(&perf.redraw_us, 0.95));
    d.note("redraw_us_max", perf.redraw_us.iter().max().copied().unwrap_or(0));
    d.note("show_private_bytes_steps", format!("{:?}", perf.show_private_bytes));
    d.note("render_us_p50", percentile(&perf.render_us, 0.5));
    d.note("render_us_p95", percentile(&perf.render_us, 0.95));
    d.note("last_damage_rects", perf.last_damage_rects);
    d.note("last_damage_fraction", format!("{:.3}", perf.last_damage_fraction));
    d.note("icon_events", d.icon_events);
    d.note("scale", d.ui.scale());
    let layout = d.ui.layout(&d.view());
    d.note("window_px", format!("{}x{}", layout.window.w, layout.window.h));
    if let Some(path) = env("WHISK_DEMO_REPORT") {
        let body: Vec<String> = d.report.iter().map(|(k, v)| format!("  \"{k}\": \"{}\"", v.replace('"', "'"))).collect();
        let _ = std::fs::write(path, format!("{{\n{}\n}}\n", body.join(",\n")));
    }
    for (k, v) in &d.report {
        println!("{k} = {v}");
    }
}

extern "system" fn router_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = DEMO.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(d) = guard.as_mut() else { return false };
        match msg {
            WM_WHISK_COMMAND => {
                if let Some(cmd) = Command::decode(wparam.0, lparam.0) {
                    d.apply(cmd);
                }
                true
            }
            WM_WHISK_ICON_READY => {
                let ready: Vec<_> = std::mem::take(&mut *d.inbox.lock().unwrap_or_else(|e| e.into_inner()));
                for (k, b) in ready {
                    d.icons.map.insert(k, b);
                }
                d.icon_events += 1;
                let view = {
                    let mut v = d.view();
                    v.scroll = d.scroll;
                    v
                };
                d.ui.redraw(&view, &d.icons);
                true
            }
            WM_TIMER if wparam.0 == TIMER_CYCLE => {
                d.apply(Command::Next);
                true
            }
            WM_TIMER if wparam.0 == TIMER_EXIT => {
                // SAFETY: killing our own timers.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_EXIT);
                    let _ = KillTimer(Some(hwnd), TIMER_CYCLE);
                }
                let pb = private_bytes();
                d.note("private_bytes_shown_end", pb);
                if env("WHISK_DEMO_IDLE").is_some() && d.phase == DemoPhase::Showing {
                    d.phase = DemoPhase::MeasuringIdle;
                    d.ui.set_preview(None);
                    d.ui.hide();
                    // SAFETY: arming our own timer.
                    unsafe { SetTimer(Some(hwnd), TIMER_IDLE_MEASURE, super::window::RENDERER_KEEP_MS + 700, None) };
                } else {
                    finish(d);
                    // SAFETY: no preconditions.
                    unsafe { PostQuitMessage(0) };
                }
                true
            }
            WM_TIMER if wparam.0 == TIMER_IDLE_MEASURE => {
                // SAFETY: killing our own timer.
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_IDLE_MEASURE) };
                d.note("private_bytes_idle_after_hide", private_bytes());
                finish(d);
                // SAFETY: no preconditions.
                unsafe { PostQuitMessage(0) };
                true
            }
            _ => false,
        }
    });
    if handled {
        LRESULT(0)
    } else {
        // SAFETY: forwarding unhandled messages with the arguments we were given.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

/// Simplified Alt+Tab filter over the real desktop (the real one lives in winlist.rs).
fn enumerate() -> Vec<WindowInfo> {
    let mut hwnds: Vec<HWND> = Vec::new();
    extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: l is the &mut Vec passed below, alive for the EnumWindows call.
        let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        v.push(h);
        BOOL::from(true)
    }
    // SAFETY: the callback only pushes into the Vec whose address we pass.
    let _ = unsafe { EnumWindows(Some(cb), LPARAM(&mut hwnds as *mut _ as isize)) };
    // SAFETY: no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    for h in hwnds {
        // SAFETY: read-only queries on window handles that may be stale; all
        // fail cleanly. Buffers are live locals of the sizes passed.
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                continue;
            }
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TOOLWINDOW.0 != 0 || ex & WS_EX_NOACTIVATE.0 != 0 {
                continue;
            }
            if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as _, 4);
            if cloaked != 0 {
                continue;
            }
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(h, &mut buf);
            if n <= 0 {
                continue;
            }
            let title = String::from_utf16_lossy(&buf[..n as usize]).trim().to_owned();
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == me {
                continue;
            }
            let path = exe_path(pid).unwrap_or_default();
            let stem = path.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").trim_end_matches(".EXE");
            let app_name = pretty_app(stem, &title);
            out.push(WindowInfo {
                id: WindowId(h.0 as usize as u64),
                title,
                app_name,
                app_key: if path.is_empty() { format!("hwnd:{:x}", h.0 as usize) } else { path.to_lowercase() },
                pid,
                minimized: IsIconic(h).as_bool(),
            });
        }
    }
    out
}

fn pretty_app(stem: &str, title: &str) -> String {
    let known = [
        ("msedge", "Microsoft Edge"),
        ("chrome", "Google Chrome"),
        ("firefox", "Firefox"),
        ("code", "Visual Studio Code"),
        ("windowsterminal", "Terminal"),
        ("wezterm-gui", "WezTerm"),
        ("explorer", "File Explorer"),
        ("notepad", "Notepad"),
        ("applicationframehost", "Windows app"),
        ("outlook", "Outlook"),
        ("olk", "Outlook"),
        ("ms-teams", "Microsoft Teams"),
        ("claude", "Claude"),
    ];
    let lower = stem.to_lowercase();
    if lower == "applicationframehost" {
        return title.to_owned();
    }
    for (k, v) in known {
        if lower == k {
            return v.to_owned();
        }
    }
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => "App".to_owned(),
    }
}

fn exe_path(pid: u32) -> Option<String> {
    // SAFETY: the handle is closed before returning; buffer is a live local.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Renders the best available icon of a window into premultiplied BGRA.
fn extract_icon(hwnd: HWND, exe: &str, size: u32) -> Option<IconBitmap> {
    // SAFETY: GDI/USER calls on objects created and destroyed in this function;
    // buffers are live locals. The window handle may be stale; calls fail cleanly.
    unsafe {
        let mut icon = HICON::default();
        let mut owned = false;
        if !exe.is_empty() && !exe.starts_with("hwnd:") {
            let wide: Vec<u16> = exe.encode_utf16().collect();
            let mut path = [0u16; 260];
            let n = wide.len().min(259);
            path[..n].copy_from_slice(&wide[..n]);
            let mut icons = [HICON::default(); 1];
            let got = PrivateExtractIconsW(&path, 0, size as i32, size as i32, Some(&mut icons), None, 0);
            if got > 0 && got != u32::MAX && !icons[0].is_invalid() {
                icon = icons[0];
                owned = true;
            }
        }
        if icon.is_invalid() {
            let mut res = 0usize;
            let _ = SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 100, Some(&mut res));
            if res == 0 {
                res = GetClassLongPtrW(hwnd, GCLP_HICON);
            }
            if res == 0 {
                return None;
            }
            icon = HICON(res as *mut _);
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old = SelectObject(dc, bmp.into());
        let _ = DrawIconEx(dc, 0, 0, icon, size as i32, size as i32, 0, None, DI_NORMAL);
        let len = (size * size * 4) as usize;
        let mut px = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        if owned {
            let _ = DestroyIcon(icon);
        }
        // Icons without an alpha channel come out with alpha 0: make them opaque.
        if px.chunks(4).all(|p| p[3] == 0) {
            for p in px.chunks_mut(4) {
                p[3] = 255;
            }
        }
        // Demo icons live outside the real cache: give them stamps from the top of the range.
        static NEXT_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 62);
        let stamp = NEXT_STAMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(IconBitmap { size, pixels: px.into_boxed_slice(), stamp })
    }
}

extern "system" fn plain_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: forwarding with the arguments we were given.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_minimized_window() -> Option<HWND> {
    // SAFETY: plain window creation with static strings; the window belongs to
    // this process and is destroyed before exit.
    unsafe {
        let hinstance = GetModuleHandleW(PCWSTR::null()).ok()?;
        let class = w!("WhiskDemoMinimized");
        let wc = WNDCLASSW { lpfnWndProc: Some(plain_proc), hInstance: hinstance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Quarterly planning notes - Whisk demo (minimized)"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            600,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .ok()?;
        let _ = ShowWindow(h, SW_SHOWMINNOACTIVE);
        Some(h)
    }
}

pub fn run(cli: &crate::Cli) -> ExitCode {
    // SAFETY: process-wide DPI awareness set before any window exists (the
    // manifest already sets it; this is a no-op then).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let pb_start = private_bytes();
    let theme = match env("WHISK_DEMO_THEME").as_deref() {
        Some("light") => Theme::Light,
        Some("dark") => Theme::Dark,
        Some("auto") => Theme::Auto,
        _ => Theme::Glass,
    };


    let mut windows = enumerate();
    let own_min = if env("WHISK_DEMO_MINWIN").is_some() { create_minimized_window() } else { None };
    if let Some(h) = own_min {
        windows.insert(
            1.min(windows.len()),
            WindowInfo {
                id: WindowId(h.0 as usize as u64),
                title: "Quarterly planning notes - Whisk demo (minimized)".into(),
                app_name: "Whisk demo".into(),
                app_key: "whisk-demo".into(),
                pid: 0,
                minimized: true,
            },
        );
    }
    if let Some(n) = env("WHISK_DEMO_ROWS").and_then(|v| v.parse::<usize>().ok()) {
        if n < windows.len() {
            windows.truncate(n);
        } else if !windows.is_empty() {
            let base = windows.clone();
            let mut k = 0;
            while windows.len() < n {
                let mut w = base[k % base.len()].clone();
                w.title = format!("{} ({})", w.title, k / base.len() + 2);
                windows.push(w);
                k += 1;
            }
        }
    }
    if env("WHISK_DEMO_LONG").is_some() && windows.len() > 2 {
        windows[2].title = "An extremely long window title that keeps going far past the width of the list column so it must end in an ellipsis - Project Whisk design review notes and follow-ups (final, really final v3).docx".into();
    }

    // Router: a message-only window like the real app's.
    // SAFETY: plain window creation with static strings.
    let router = unsafe {
        let hinstance = GetModuleHandleW(PCWSTR::null()).expect("module");
        let class = w!("WhiskDemoRouter");
        let wc = WNDCLASSW { lpfnWndProc: Some(router_proc), hInstance: hinstance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinstance.into()), None)
            .expect("router")
    };

    let pb_before_ui = private_bytes();
    let t0 = std::time::Instant::now();
    let ui = match SwitcherWindow::create(router, theme) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("whisk: switcher window: {e}");
            return ExitCode::FAILURE;
        }
    };
    let create_us = t0.elapsed().as_micros();
    let mut ui = ui;
    match env("WHISK_DEMO_TONE").as_deref() {
        Some("light") => ui.demo_force_tone(false),
        Some("dark") => ui.demo_force_tone(true),
        _ => {}
    }
    let pb_after_create = private_bytes();

    // Icon worker: extraction is slow (process and file access), so it never
    // runs on the UI thread; results arrive as WM_WHISK_ICON_READY.
    let inbox: Arc<Mutex<Vec<(String, IconBitmap)>>> = Arc::default();
    if env("WHISK_DEMO_NO_ICONS").is_none() {
        let size = icon_px_for_scale(ui.scale());
        let mut jobs: Vec<(String, usize)> = Vec::new();
        for w in &windows {
            if !jobs.iter().any(|(k, _)| *k == w.app_key) {
                jobs.push((w.app_key.clone(), w.id.0 as usize));
            }
        }
        let inbox = inbox.clone();
        let router_raw = router.0 as usize;
        std::thread::spawn(move || {
            for (key, h) in jobs {
                if let Some(b) = extract_icon(HWND(h as *mut _), &key, size) {
                    inbox.lock().unwrap_or_else(|e| e.into_inner()).push((key, b));
                    // SAFETY: PostMessageW never blocks; the router may already be gone, which fails cleanly.
                    let _ = unsafe { PostMessageW(Some(HWND(router_raw as *mut _)), WM_WHISK_ICON_READY, WPARAM(0), LPARAM(0)) };
                }
            }
        });
    }

    let selected = env("WHISK_DEMO_SELECT").and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut demo = Demo {
        ui,
        windows,
        icons: DemoIcons::default(),
        inbox,
        query: env("WHISK_DEMO_QUERY").unwrap_or_default(),
        selected,
        scroll: 0,
        phase: DemoPhase::Showing,
        report: Vec::new(),
        icon_events: 0,
        own_minimized: own_min,
    };
    demo.ui.set_options(super::UiOptions { metrics: LayoutMetrics { list_width: 360, row_height: 44, max_rows: 12 }, ..Default::default() });
    let mut view = demo.view();
    let vis = demo.visible_rows(&view);
    if let Some(sel) = view.selected {
        demo.scroll = layout::scroll_to_show(sel, 0, vis, view.rows.len());
        view.scroll = demo.scroll;
    }
    let pb_before_show = private_bytes();
    demo.ui.set_preview(view.selected.and_then(|i| view.rows[i].window_id()));
    demo.ui.show(&view, &demo.icons);
    let pb_after_show = private_bytes();
    demo.note("rows", view.rows.len());
    demo.note("private_bytes_process_start", pb_start);
    demo.note("private_bytes_before_ui", pb_before_ui);
    demo.note("private_bytes_after_create_hidden", pb_after_create);
    demo.note("private_bytes_before_show", pb_before_show);
    demo.note("private_bytes_after_first_show", pb_after_show);
    demo.note("create_us", create_us);
    assert_eq!(demo.ui.visibility(), Visibility::Shown);
    DEMO.with(|c| *c.borrow_mut() = Some(demo));

    // SAFETY: arming our own timers and pumping messages on this thread.
    unsafe {
        SetTimer(Some(router), TIMER_EXIT, cli.exit_after_ms.unwrap_or(4000), None);
        if let Some(ms) = env("WHISK_DEMO_CYCLE_MS").and_then(|v| v.parse().ok()) {
            SetTimer(Some(router), TIMER_CYCLE, ms, None);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let demo = DEMO.with(|c| c.borrow_mut().take());
    if let Some(d) = demo {
        if let Some(h) = d.own_minimized {
            // SAFETY: destroying the window this process created.
            let _ = unsafe { DestroyWindow(h) };
        }
        drop(d);
    }
    ExitCode::SUCCESS
}

/// Measures the alternative that was rejected: a hardware Direct3D 11 device
/// with a Direct2D device context drawing a frame of the same size.
mod d3d_probe {
    use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
        D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory1,
    };
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::core::Interface;

    /// (private bytes added, device creation ms, first frame ms). Objects stay
    /// alive until return so the delta includes them.
    pub fn measure(w: u32, h: u32) -> Result<(isize, f64, f64), String> {
        let before = crate::ui::private_bytes() as isize;
        let t0 = std::time::Instant::now();
        // SAFETY: standard device creation; every out-pointer is a live local.
        let r = unsafe {
            (|| -> windows::core::Result<(isize, f64, f64)> {
                let mut dev: Option<ID3D11Device> = None;
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)?;
                let dev = dev.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
                let dxgi: IDXGIDevice = dev.cast()?;
                let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let d2d_dev = factory.CreateDevice(&dxgi)?;
                let ctx = d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
                let created = t0.elapsed().as_secs_f64() * 1000.0;
                let t1 = std::time::Instant::now();
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let target = ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props)?;
                ctx.SetTarget(&target);
                ctx.BeginDraw();
                ctx.Clear(Some(&D2D1_COLOR_F { r: 0.1, g: 0.1, b: 0.1, a: 0.7 }));
                let brush = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.2 }, None)?;
                for i in 0..12 {
                    let y = 60.0 + i as f32 * 55.0;
                    let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 15.0, top: y, right: 450.0, bottom: y + 50.0 }, radiusX: 6.0, radiusY: 6.0 };
                    ctx.FillRoundedRectangle(&rr, &brush);
                }
                ctx.EndDraw(None, None)?;
                let frame = t1.elapsed().as_secs_f64() * 1000.0;
                let after = crate::ui::private_bytes() as isize;
                std::hint::black_box((&dev, &ctx, &target));
                Ok((after - before, created, frame))
            })()
        };
        r.map_err(|e| e.to_string())
    }
}
