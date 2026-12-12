//! Live preview through DwmRegisterThumbnail / DwmUpdateThumbnailProperties.
//! Never captures or stores window images. Owner: ui.
//!
//! DWM draws the thumbnail on top of a window's content, in its own process,
//! so a live preview costs this process no pixel memory at all. The source is
//! cropped to the window's visible frame (`DWMWA_EXTENDED_FRAME_BOUNDS`) so the
//! invisible resize borders of Windows 11 windows do not show up as a gap.
//!
//! Rounded corners: a DWM thumbnail is a plain rectangle composed above the
//! destination window's own pixels, so nothing we paint can round it. Options
//! weighed (measurements in docs/ARCHITECTURE.md): corner masks painted by us
//! sit under the thumbnail and are invisible; a window region clips with hard,
//! aliased steps; a DirectComposition visual tree with a rounded clip needs the
//! undocumented shared-thumbnail visual and a composition device. Chosen: the
//! thumbnail is registered on a small owned popup, the *preview host*, that
//! covers exactly the thumbnail rectangle and asks DWM for rounded corners
//! (`DWMWCP_ROUNDSMALL`, matching the controls' radius). DWM clips the whole window, thumbnail included, with an
//! anti-aliased rounded rectangle and draws a 1 px hairline border in the
//! colour we choose. The host never paints and is never activated; it costs
//! one window and no pixel memory in this process.

use whisk_core::WindowId;
use whisk_core::layout::Rect;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_SOURCECLIENTAREAONLY,
    DWM_TNP_VISIBLE, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute, DwmQueryThumbnailSourceSize,
    DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, HTTRANSPARENT, HWND_TOPMOST, IsIconic, IsWindow,
    MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WM_ERASEBKGND,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use super::renderer::PreviewContent;

/// A registered thumbnail.
#[derive(Debug)]
pub struct Live {
    thumb: isize,
    target: WindowId,
    /// Visible part of the source window, in source-window coordinates.
    crop: RECT,
}

/// What the preview shows now.
#[derive(Debug)]
pub enum Preview {
    /// No window selected.
    Empty,
    /// A DWM thumbnail of `target`.
    Live(Live),
    /// The thumbnail could not be registered (window vanished or protected).
    Unavailable(WindowId),
}

fn hwnd(id: WindowId) -> HWND {
    HWND(id.0 as usize as *mut _)
}

impl Preview {
    pub fn target(&self) -> Option<WindowId> {
        match self {
            Preview::Empty => None,
            Preview::Live(l) => Some(l.target),
            Preview::Unavailable(t) => Some(*t),
        }
    }

    /// Points the preview at `target` (registering a thumbnail on `dest`), or clears it.
    /// Re-pointing at the same live target keeps the existing registration.
    pub fn set(&mut self, dest: HWND, target: Option<WindowId>) {
        let Some(t) = target else {
            *self = Preview::Empty;
            return;
        };
        let src = hwnd(t);
        if let Preview::Live(l) = self
            && l.target == t
        {
            return;
        }
        // SAFETY: IsWindow accepts any HWND value, including stale ones.
        let alive = unsafe { IsWindow(Some(src)) }.as_bool();
        *self = Preview::Empty; // drops (unregisters) any previous thumbnail first
        *self = if !alive {
            Preview::Unavailable(t)
        } else {
            // Minimised windows get a thumbnail like any other: DWM keeps showing
            // the frame the window had before it was minimised.
            // SAFETY: both HWNDs are plain values; DWM validates them and fails cleanly.
            match unsafe { DwmRegisterThumbnail(dest, src) } {
                Ok(thumb) => {
                    let live = Live { thumb, target: t, crop: visible_crop(src, thumb) };
                    // DWM has no picture of the window (for example it never drew one).
                    if live.crop.right - live.crop.left > 0 && live.crop.bottom - live.crop.top > 0 {
                        Preview::Live(live)
                    } else {
                        Preview::Unavailable(t) // dropping `live` unregisters it
                    }
                }
                Err(_) => Preview::Unavailable(t),
            }
        };
    }

    /// Size of the visible source area for layout's aspect fit.
    pub fn source_size(&self) -> Option<(i32, i32)> {
        match self {
            Preview::Live(l) => Some((l.crop.right - l.crop.left, l.crop.bottom - l.crop.top)),
            _ => None,
        }
    }

    /// Shows the thumbnail filling a host window of `dest`'s size, or hides it.
    pub fn place(&self, dest: Option<Rect>) {
        let Preview::Live(l) = self else { return };
        let props = match dest {
            Some(d) if d.w > 0 && d.h > 0 => DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT { left: 0, top: 0, right: d.w, bottom: d.h },
                rcSource: l.crop,
                opacity: 255,
                fVisible: BOOL::from(true),
                fSourceClientAreaOnly: BOOL::from(false),
            },
            _ => DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_VISIBLE, fVisible: BOOL::from(false), ..Default::default() },
        };
        // SAFETY: l.thumb is a live registration owned by self; props is a live local.
        let _ = unsafe { DwmUpdateThumbnailProperties(l.thumb, &props) };
    }

    /// What the renderer should draw for this preview, given the thumbnail rectangle.
    pub fn content(&self, thumb_rect: Option<Rect>) -> PreviewContent {
        match self {
            Preview::Empty => PreviewContent::Nothing,
            Preview::Live(_) => match thumb_rect {
                Some(r) if r.w > 0 && r.h > 0 => PreviewContent::Live(r),
                _ => PreviewContent::Unavailable,
            },
            Preview::Unavailable(_) => PreviewContent::Unavailable,
        }
    }
}

/// Where the preview host window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostState {
    Hidden,
    /// On screen at this rectangle (screen coordinates).
    Shown(Rect),
}

/// The owned popup that carries the thumbnail (see the module docs).
pub struct Host {
    hwnd: HWND,
    state: HostState,
    border: u32,
}

extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Mouse input falls through to the switcher below (wheel, clicks).
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // The thumbnail covers the whole client area; nothing to paint.
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint/EndPaint pair on our own window.
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        // SAFETY: forwarding with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Host {
    /// Creates the hidden host, owned by the switcher window `owner` (so it
    /// always stays directly above it).
    pub fn create(owner: HWND) -> windows::core::Result<Host> {
        const CLASS: PCWSTR = w!("WhiskPreviewHost");
        // SAFETY: standard class registration and window creation with static
        // strings; attribute pointers are live locals of the sizes passed.
        unsafe {
            let hinstance = GetModuleHandleW(PCWSTR::null())?;
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_proc),
                hInstance: hinstance.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(hinstance.into()),
                None,
            )?;
            let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUNDSMALL;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
            let no_transitions = BOOL::from(true);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &no_transitions as *const _ as _, 4);
            Ok(Host { hwnd, state: HostState::Hidden, border: 0 })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// The 1 px hairline DWM draws around the rounded preview (COLORREF).
    pub fn set_border(&mut self, colorref: u32) {
        if self.border != colorref {
            self.border = colorref;
            // SAFETY: our own window; pointer to a live u32 of the size passed.
            let _ = unsafe { DwmSetWindowAttribute(self.hwnd, DWMWA_BORDER_COLOR, &colorref as *const u32 as _, 4) };
        }
    }

    pub fn set_cloak(&self, on: bool) {
        let v = BOOL::from(on);
        // SAFETY: our own window; pointer to a live BOOL of the size passed.
        let _ = unsafe { DwmSetWindowAttribute(self.hwnd, DWMWA_CLOAK, &v as *const BOOL as _, 4) };
    }

    /// Moves the host to `want` (screen coordinates) or hides it.
    pub fn set(&mut self, want: HostState) {
        if want == self.state {
            return;
        }
        // SAFETY: our own window; plain value arguments.
        unsafe {
            match want {
                HostState::Shown(r) => {
                    let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                HostState::Hidden => {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }
        self.state = want;
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: destroying our own window on its own thread, exactly once.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // SAFETY: unregisters the registration this struct owns, exactly once.
        let _ = unsafe { DwmUnregisterThumbnail(self.thumb) };
    }
}

/// The visible frame of `src` relative to its window rectangle (drops the
/// invisible resize borders). Falls back to the full thumbnail source size.
fn visible_crop(src: HWND, thumb: isize) -> RECT {
    let mut wr = RECT::default();
    let mut fb = RECT::default();
    // SAFETY: out-pointers to live locals of the sizes passed.
    let ok = unsafe {
        GetWindowRect(src, &mut wr).is_ok()
            && DwmGetWindowAttribute(src, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fb as *mut RECT as _, size_of::<RECT>() as u32).is_ok()
    };
    // SAFETY: thumb is a live registration.
    let size = unsafe { DwmQueryThumbnailSourceSize(thumb) }.unwrap_or_default();
    let full = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
    // A minimised window's rectangle is the small parked one, not the frame DWM
    // still holds, so the border arithmetic below does not apply to it.
    // SAFETY: IsIconic accepts any HWND value.
    let minimized = unsafe { IsIconic(src) }.as_bool();
    if !ok || minimized || fb.right <= fb.left || fb.bottom <= fb.top {
        return full;
    }
    let crop = RECT {
        left: (fb.left - wr.left).max(0),
        top: (fb.top - wr.top).max(0),
        right: (fb.right - wr.left).min(size.cx.max(wr.right - wr.left)),
        bottom: (fb.bottom - wr.top).min(size.cy.max(wr.bottom - wr.top)),
    };
    if crop.right - crop.left < 8 || crop.bottom - crop.top < 8 { full } else { crop }
}
