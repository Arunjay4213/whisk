//! Startup, thread creation, message routing and Effect execution. Owner: integrator.
//!
//! The UI thread owns a message-only "router" window. Every other thread posts
//! to it (see `msg.rs`). The router's WndProc decodes the message, feeds the
//! `Switcher`, and executes the returned `Effect`s against `ui`, `activate`,
//! and the timers.

use std::process::ExitCode;

use windows::Win32::Foundation::HWND;

use crate::Cli;

/// Normal run: single instance, config, logging, window cache, WinEvent hooks,
/// switcher window, icon worker, tray, ctl server, then the keyboard hook last
/// (so the hook only goes live once the UI can respond). Returns on quit.
pub fn run(cli: &Cli) -> ExitCode {
    unimplemented!("app::run (owner: integrator)")
}

/// `--demo`: everything except the keyboard hook; opens the switcher at once.
///
/// FOUNDATION PLACEHOLDER: shows a small borderless dark window for
/// `--exit-after` ms (default 2000) and exits. It only proves the cross-build,
/// the exe and the window path work. The integrator replaces it.
pub fn run_demo(cli: &Cli) -> ExitCode {
    match foundation_demo::run(cli.exit_after_ms.unwrap_or(2000)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("whisk: demo failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The router window of the UI thread (target of all cross-thread posts).
pub fn router_hwnd() -> HWND {
    unimplemented!("app::router_hwnd (owner: integrator)")
}

mod foundation_demo {
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT, SetBkMode, SetTextColor,
        TRANSPARENT, DrawTextW, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    const TIMER_EXIT: usize = 1;

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: hwnd is our live window inside its own WM_PAINT; ps outlives the
                // BeginPaint/EndPaint pair and the brush is deleted after use.
                unsafe {
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let brush = CreateSolidBrush(COLORREF(0x0030_2a26));
                    FillRect(hdc, &ps.rcPaint, brush);
                    let _ = DeleteObject(brush.into());
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(0x00f0_f0f0));
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let mut text: Vec<u16> = "Whisk foundation demo".encode_utf16().collect();
                    DrawTextW(hdc, &mut text, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_EXIT => {
                // SAFETY: destroying our own window from its own thread.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: no preconditions.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: forwarding unhandled messages with the arguments we were given.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn run(exit_after_ms: u32) -> windows::core::Result<()> {
        // SAFETY: plain Win32 calls on this thread; every pointer passed (class
        // struct, attribute values, MSG) lives on the stack for the call's duration.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hinstance = GetModuleHandleW(PCWSTR::null())?;
            let class = w!("WhiskFoundationDemo");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class,
                w!("Whisk"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?;
            let scale = GetDpiForWindow(hwnd) as i32;
            let (w, h) = (420 * scale / 96, 120 * scale / 96);
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
            SetWindowPos(hwnd, Some(HWND_TOPMOST), (sw - w) / 2, (sh - h) / 2, w, h, SWP_SHOWWINDOW)?;
            SetTimer(Some(hwnd), TIMER_EXIT, exit_after_ms, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
