//! Window class registration, creation (hidden WS_POPUP, WS_EX_TOOLWINDOW |
//! WS_EX_TOPMOST | WS_EX_NOACTIVATE), WndProc, mouse input and DPI messages. Owner: ui.
//!
//! The WndProc only touches [`Shared`]: the last layout (for hit testing), the
//! pixel surface (for `WM_PAINT`) and small explicit state enums. Every borrow of
//! a `RefCell` in here is short and never spans a call that can send messages,
//! and `SwitcherWindow` follows the same rule, so re-entrant messages (a
//! `WM_PAINT` sent by `UpdateWindow`, for example) can never hit a live borrow.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use whisk_core::Command;
use whisk_core::layout::Layout;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BLACKNESS, BeginPaint, BitBlt, EndPaint, PAINTSTRUCT, PatBlt, SRCCOPY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::hittest;
use super::renderer::Surface;
use crate::msg::WM_WHISK_COMMAND;

/// Timer that releases the pixel surface a while after the switcher hides.
pub const TIMER_RELEASE_SURFACE: usize = 1;
/// How long the surface is kept after hiding, so quick repeated Alt+Tabs reuse it.
pub const SURFACE_KEEP_MS: u32 = 4000;

const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;

/// Where the mouse is relative to the switcher, as far as hover is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// The switcher just appeared under a cursor that has not moved since; a
    /// synthetic `WM_MOUSEMOVE` here must not steal the keyboard selection.
    Parked { x: i32, y: i32 },
    /// The user moved the mouse over the switcher; `hovered` is the row last reported.
    Tracking { hovered: Option<usize> },
}

/// A left button press that may become a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Idle,
    /// Pressed on this view row; released on the same row = Click.
    OnRow(usize),
}

/// Whether the colour palette still matches the system settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteState {
    Current,
    /// Theme, accent or transparency changed; reload before the next paint.
    Stale,
}

/// State shared between `SwitcherWindow` and the WndProc. UI thread only.
pub struct Shared {
    pub router: HWND,
    pub layout: RefCell<Layout>,
    pub surface: RefCell<Surface>,
    pub pointer: Cell<Pointer>,
    pub press: Cell<Press>,
    pub wheel_carry: Cell<i32>,
    pub palette: Cell<PaletteState>,
}

impl Shared {
    pub fn new(router: HWND) -> Shared {
        Shared {
            router,
            layout: RefCell::new(Layout::default()),
            surface: RefCell::new(Surface::Released),
            pointer: Cell::new(Pointer::Tracking { hovered: None }),
            press: Cell::new(Press::Idle),
            wheel_carry: Cell::new(0),
            palette: Cell::new(PaletteState::Current),
        }
    }

    fn post(&self, cmd: Command) {
        let (wp, lp) = cmd.encode();
        // SAFETY: PostMessageW never blocks and accepts any HWND value.
        let _ = unsafe { PostMessageW(Some(self.router), WM_WHISK_COMMAND, WPARAM(wp), LPARAM(lp)) };
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        hittest::row_at(&self.layout.borrow(), x, y)
    }
}

const CLASS: PCWSTR = w!("WhiskSwitcher");

/// Creates the hidden switcher window and attaches `shared` to it.
pub fn create(shared: &Rc<Shared>) -> windows::core::Result<HWND> {
    // SAFETY: standard class registration and window creation; all pointers are
    // live locals or static strings. The Rc pointer stored in GWLP_USERDATA is
    // reclaimed exactly once in WM_NCDESTROY.
    unsafe {
        let hinstance = GetModuleHandleW(PCWSTR::null())?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        // Fails harmlessly with ERROR_CLASS_ALREADY_EXISTS if created twice.
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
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
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);
        Ok(hwnd)
    }
}

fn shared(hwnd: HWND) -> Option<&'static Shared> {
    // SAFETY: GWLP_USERDATA is either 0 or the Rc pointer set in `create`, which
    // stays valid until WM_NCDESTROY clears it. 'static is a lie bounded by that:
    // callers use the reference only within the current message.
    unsafe {
        let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        p.as_ref()
    }
}

fn client_xy(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xffff) as i16 as i32, ((lparam.0 >> 16) & 0xffff) as i16 as i32)
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: out-pointer to a live local.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Records where the cursor is when the switcher appears (see [`Pointer::Parked`]).
pub fn park_pointer(sh: &Shared) {
    let (x, y) = cursor();
    sh.pointer.set(Pointer::Parked { x, y });
    sh.press.set(Press::Idle);
    sh.wheel_carry.set(0);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(sh) = shared(hwnd) else {
        // SAFETY: forwarding with the arguments we were given.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint/EndPaint pair on our own window; the DIB's DC is
            // valid while the surface borrow is held, and nothing in between can
            // send messages.
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                let r = ps.rcPaint;
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                match &*sh.surface.borrow() {
                    Surface::Ready(dib) => {
                        let _ = BitBlt(hdc, r.left, r.top, w, h, Some(dib.dc()), r.left, r.top, SRCCOPY);
                    }
                    Surface::Released => {
                        let _ = PatBlt(hdc, r.left, r.top, w, h, BLACKNESS);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // Never take focus from the user's window: the keyboard hook feeds us.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // Draw as active so DWM keeps the acrylic backdrop instead of the
        // inactive fallback colour (we are never the active window).
        // SAFETY: forwarding with wParam forced to TRUE.
        WM_NCACTIVATE => unsafe { DefWindowProcW(hwnd, msg, WPARAM(1), lparam) },
        WM_MOUSEMOVE => {
            let (cx, cy) = cursor();
            if let Pointer::Parked { x, y } = sh.pointer.get()
                && (x, y) == (cx, cy)
            {
                return LRESULT(0);
            }
            let (x, y) = client_xy(lparam);
            let hit = sh.row_at(x, y);
            let before = match sh.pointer.get() {
                Pointer::Tracking { hovered } => hovered,
                Pointer::Parked { .. } => None,
            };
            sh.pointer.set(Pointer::Tracking { hovered: hit });
            if hit != before
                && let Some(i) = hit
            {
                sh.post(Command::Hover(i));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = client_xy(lparam);
            if let Some(i) = sh.row_at(x, y) {
                sh.press.set(Press::OnRow(i));
                sh.post(Command::Hover(i));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = client_xy(lparam);
            if let Press::OnRow(i) = sh.press.replace(Press::Idle)
                && sh.row_at(x, y) == Some(i)
            {
                sh.post(Command::Click(i));
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            let (x, y) = client_xy(lparam);
            if let Some(i) = sh.row_at(x, y) {
                sh.post(Command::Hover(i));
                sh.post(Command::CloseSelected);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
            let (rest, cmds) = hittest::wheel_steps(sh.wheel_carry.get(), delta);
            sh.wheel_carry.set(rest);
            for c in cmds {
                sh.post(c);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_RELEASE_SURFACE => {
            // SAFETY: killing our own timer.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_RELEASE_SURFACE) };
            // SAFETY: IsWindowVisible accepts our own HWND.
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                *sh.surface.borrow_mut() = Surface::Released;
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            sh.palette.set(PaletteState::Stale);
            // SAFETY: forwarding with the arguments we were given.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // We size and place ourselves for the target monitor's DPI on every show;
        // ignore the suggested rectangle.
        WM_DPICHANGED => LRESULT(0),
        WM_NCDESTROY => {
            // SAFETY: reclaims the Rc stored in `create`, exactly once, and clears
            // the slot so later messages see no state.
            unsafe {
                let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const Shared;
                if !p.is_null() {
                    drop(Rc::from_raw(p));
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        // SAFETY: forwarding unhandled messages with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
