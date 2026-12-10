//! The switcher window and everything drawn in it. Owner: ui.
//!
//! One borderless popup created at startup and kept hidden. Showing it is: pick
//! the monitor, compute the layout, paint one frame into the software surface,
//! then `SetWindowPos(SWP_SHOWWINDOW | SWP_NOACTIVATE)` while DWM-cloaked so the
//! very first composed frame is the new one. The window never takes focus; the
//! keyboard hook feeds it. The glass blur comes from the composition accent
//! and the rounded corners from DWM (`backdrop.rs`), the list is Direct2D + DirectWrite on a
//! software render target (`renderer.rs`), the live preview is a DWM thumbnail
//! on a rounded host window (`preview.rs`). Per-monitor-v2 DPI aware: every show
//! uses the target monitor's DPI.
//!
//! Repaints are damage-based: a selection change repaints the two affected rows
//! and the preview column, an icon arriving repaints its row.
//!
//! All methods run on the UI thread.

pub mod animation;
pub mod backdrop;
pub mod demo;
pub mod hittest;
pub mod preview;
pub mod renderer;
pub mod window;

use std::rc::Rc;

use whisk_core::config::{Config, MonitorChoice, Theme};
use whisk_core::layout::{self, Layout, LayoutInput, LayoutMetrics, Rect};
use whisk_core::view::ViewModel;
use whisk_core::WindowId;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GdiFlush, GetDC, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow, ReleaseDC, ValidateRect,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetCursorPos, GetForegroundWindow, HWND_TOPMOST, KillTimer, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetTimer, SetWindowPos, ShowWindow,
};
use windows::core::BOOL;

use crate::icons::{IconBitmap, IconCache};
use backdrop::{Material, Palette};
use preview::{Host, HostState, Preview};
use renderer::{PreviewContent, Renderer, Scene};
use window::{FrameState, PaletteState, RendererSlot, Shared};

/// Read access to app icons. Implemented by the real [`IconCache`]; the demo
/// harness has its own.
pub trait IconLookup {
    fn icon(&self, app_key: &str) -> Option<&IconBitmap>;
}

impl IconLookup for IconCache {
    fn icon(&self, app_key: &str) -> Option<&IconBitmap> {
        self.get(app_key)
    }
}

/// Icon edge length, in physical pixels, the renderer wants for a DPI scale.
/// Create the [`IconCache`] with this (and call `set_size` when
/// [`SwitcherWindow::scale`] changes) so icons are drawn crisp.
pub fn icon_px_for_scale(scale: f32) -> u32 {
    (renderer::ICON_REQUEST_DIP * scale).round().max(16.0) as u32
}

/// Options taken from the config file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiOptions {
    pub monitor: MonitorChoice,
    pub metrics: LayoutMetrics,
    /// Overall size factor from `size_percent`; multiplies the DPI scale.
    pub size_factor: f32,
    /// Font size factor from `text_percent`; layout and icons are unaffected.
    pub text_factor: f32,
}

impl UiOptions {
    pub fn from_config(c: &Config) -> UiOptions {
        UiOptions { monitor: c.monitor, metrics: c.layout_metrics(), size_factor: c.size_factor(), text_factor: c.text_factor() }
    }
}

impl Default for UiOptions {
    fn default() -> Self {
        // The brief asks for the monitor of the foreground window.
        UiOptions { monitor: MonitorChoice::Foreground, metrics: Config::default().layout_metrics(), size_factor: 1.0, text_factor: 1.0 }
    }
}

/// Whether the switcher window is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Hidden,
    Shown,
}

/// Timing of the paint paths, for `--bench` and the demo report.
#[derive(Clone, Debug, Default)]
pub struct PerfStats {
    /// Microseconds from `show()` entry to the frame being on the window (blitted, uncloaked).
    pub show_us: Vec<u32>,
    /// Microseconds per `redraw()` (render damage + blit).
    pub redraw_us: Vec<u32>,
    /// Microseconds spent in Direct2D + BitBlt per redraw (part of `redraw_us`).
    pub render_us: Vec<u32>,
    /// Number of damage rectangles of the last redraw.
    pub last_damage_rects: usize,
    /// Private bytes at the steps of the last show: entry, after SetWindowPos, after render.
    pub show_private_bytes: [usize; 3],
    /// Damaged area of the last redraw as a share of the window, 0..1.
    pub last_damage_fraction: f32,
    /// Microseconds per stage of the last show: layout, SetWindowPos,
    /// render (Direct2D + blit), preview host placement, uncloak.
    pub show_stages_us: [u32; 5],
}

const PERF_KEEP: usize = 512;

fn push_sample(v: &mut Vec<u32>, us: u32) {
    if v.len() == PERF_KEEP {
        v.remove(0);
    }
    v.push(us);
}

/// What was last painted, to compute damage for the next frame.
struct Drawn {
    view: ViewModel,
    layout: Layout,
    preview: PreviewContent,
    /// Icon identity per visible row (0 = placeholder drawn), and for the selection.
    icons: Vec<usize>,
    sel_icon: usize,
}

/// The switcher window. Lives on the UI thread.
pub struct SwitcherWindow {
    hwnd: HWND,
    shared: Rc<Shared>,
    theme: Theme,
    palette: Palette,
    /// Owned popup that carries the rounded live thumbnail.
    host: Host,
    options: UiOptions,
    preview: Preview,
    visibility: Visibility,
    /// Monitor geometry chosen at the last show.
    work_area: Rect,
    scale: f32,
    drawn: Option<Drawn>,
    perf: PerfStats,
    qpc_freq: i64,
}

fn now_qpc() -> i64 {
    let mut t = 0i64;
    // SAFETY: out-pointer to a live local.
    let _ = unsafe { QueryPerformanceCounter(&mut t) };
    t
}

/// Private (committed) bytes of this process, for measurements.
pub fn private_bytes() -> usize {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: `c` is a live PROCESS_MEMORY_COUNTERS_EX whose size is passed; the
    // EX struct starts with the base struct.
    let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    c.PrivateUsage
}

fn icon_id<I: IconLookup + ?Sized>(icons: &I, key: &str) -> usize {
    icons.icon(key).map_or(0, |i| i.pixels.as_ptr() as usize)
}

impl SwitcherWindow {
    /// Creates the (hidden) window and all device resources. Called once at startup.
    /// Mouse input on it is reported to `router` as `WM_WHISK_COMMAND` (Hover/Click).
    pub fn create(router: HWND, theme: Theme) -> windows::core::Result<Self> {
        let shared = Rc::new(Shared::new(router));
        let hwnd = window::create(&shared)?;
        let palette = apply_look(hwnd, Palette::load(theme));
        let mut host = Host::create(hwnd)?;
        host.set_border(palette.preview_border);
        let mut freq = 0i64;
        // SAFETY: out-pointer to a live local.
        let _ = unsafe { QueryPerformanceFrequency(&mut freq) };
        let mut w = SwitcherWindow {
            hwnd,
            shared,
            theme,
            palette,
            host,
            options: UiOptions::default(),
            preview: Preview::Empty,
            visibility: Visibility::Hidden,
            work_area: Rect::default(),
            scale: 1.0,
            drawn: None,
            perf: PerfStats::default(),
            qpc_freq: freq.max(1),
        };
        // Direct2D stays unloaded until the first show (idle memory first).
        let (wa, scale) = w.target_monitor();
        w.work_area = wa;
        w.scale = scale;
        Ok(w)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn set_options(&mut self, options: UiOptions) {
        if options != self.options {
            // Sizes may have changed: the cached frame no longer matches.
            self.drawn = None;
        }
        self.options = options;
    }

    /// DPI scale used for the last show (or at creation).
    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn visibility(&self) -> Visibility {
        self.visibility
    }

    pub fn perf(&self) -> &PerfStats {
        &self.perf
    }

    fn us_since(&self, t0: i64) -> u32 {
        ((now_qpc() - t0) as i128 * 1_000_000 / self.qpc_freq as i128) as u32
    }

    /// Work area and scale of the monitor the switcher should appear on. The
    /// scale is the monitor's DPI scale times the configured size factor, so
    /// layout, text and icons all follow `size_percent` together.
    fn target_monitor(&self) -> (Rect, f32) {
        // SAFETY: monitor queries with live out-pointers; all accept any HWND/point.
        unsafe {
            let mon: HMONITOR = match self.options.monitor {
                MonitorChoice::Cursor => {
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)
                }
                MonitorChoice::Foreground => MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY),
                MonitorChoice::Primary => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
            };
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let wa = if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let r = mi.rcWork;
                Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
            } else {
                Rect::new(0, 0, 1280, 720)
            };
            let (mut dx, mut dy) = (96u32, 96u32);
            let scale = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() { dx as f32 / 96.0 } else { 1.0 };
            (wa, scale * self.options.size_factor)
        }
    }

    fn compute(&self, view: &ViewModel, work_area: Rect, scale: f32) -> Layout {
        layout::compute(&LayoutInput {
            work_area,
            scale,
            row_count: view.rows.len(),
            size_rows: view.total,
            scroll: view.scroll,
            preview_source: self.preview.source_size(),
            metrics: self.options.metrics,
        })
    }

    /// Computes the layout for the target monitor (see `config.monitor`) and the view.
    /// Use `layout.rows.len()` for `Switcher::set_visible_rows`.
    pub fn layout(&self, view: &ViewModel) -> Layout {
        let (wa, scale) = self.target_monitor();
        self.compute(view, wa, scale)
    }

    fn refresh_palette(&mut self) {
        if self.shared.palette.get() == PaletteState::Stale {
            self.shared.palette.set(PaletteState::Current);
            let p = Palette::load(self.theme);
            if p != self.palette {
                self.palette = apply_look(self.hwnd, p);
                self.host.set_border(self.palette.preview_border);
                self.drawn = None;
            }
        }
    }

    /// Paints `damage` of the scene onto the window and remembers what was drawn.
    fn render<I: IconLookup + ?Sized>(&mut self, view: &ViewModel, layout: &Layout, icons: &I, damage: &[Rect]) {
        let content = self.preview.content(layout.preview);
        // DWM clips the window (and the blur) to this radius; our edge follows it.
        let panel_radius = renderer::m::PANEL_R * self.scale;
        let scene = Scene { view, layout, palette: &self.palette, scale: self.scale, text_scale: self.scale * self.options.text_factor, icons, preview: content, panel_radius };
        let mut slot = self.shared.renderer.borrow_mut();
        if matches!(*slot, RendererSlot::Cold) {
            match Renderer::new() {
                Ok(r) => *slot = RendererSlot::Warm(Box::new(r)),
                Err(_) => return,
            }
        }
        let RendererSlot::Warm(renderer) = &mut *slot else { return };
        // SAFETY: GetDC/ReleaseDC pair on our own window around the draw; Direct2D
        // only uses the DC inside `draw`. Nothing here sends messages to our
        // window, so the renderer borrow cannot be re-entered.
        let ok = unsafe {
            let hdc = GetDC(Some(self.hwnd));
            let r = renderer.draw(hdc, &scene, damage);
            ReleaseDC(Some(self.hwnd), hdc);
            // Hand the GDI batch to DWM now rather than at the next GDI call.
            let _ = GdiFlush();
            r.is_ok()
        };
        drop(slot);
        if !ok {
            // A software target has no device to lose; a failure is transient.
            // Paint everything next time.
            self.drawn = None;
            return;
        }
        self.shared.frame.set(FrameState::Valid);
        let first = layout.visible.start;
        self.drawn = Some(Drawn {
            view: view.clone(),
            layout: layout.clone(),
            preview: content,
            icons: (0..layout.rows.len()).map(|i| view.rows.get(first + i).map_or(0, |r| icon_id(icons, &r.app_key))).collect(),
            sel_icon: view.selected.and_then(|i| view.rows.get(i)).map_or(0, |r| icon_id(icons, &r.app_key)),
        });
    }

    fn set_cloak(&self, on: bool) {
        let v = BOOL::from(on);
        // SAFETY: our own window; pointer to a live BOOL of the size passed.
        let _ = unsafe { DwmSetWindowAttribute(self.hwnd, DWMWA_CLOAK, &v as *const BOOL as _, 4) };
    }

    /// Positions, paints and shows the window (topmost, no activation). Must be fast:
    /// no enumeration, no icon loading, no allocation-heavy work.
    pub fn show<I: IconLookup + ?Sized>(&mut self, view: &ViewModel, icons: &I) {
        let t0 = now_qpc();
        self.perf.show_private_bytes[0] = private_bytes();
        self.refresh_palette();
        let (wa, scale) = self.target_monitor();
        self.work_area = wa;
        self.scale = scale;
        // SAFETY: cancelling our own cool-down timer (no-op if not armed).
        let _ = unsafe { KillTimer(Some(self.hwnd), window::TIMER_COOL_DOWN) };
        let layout = self.compute(view, wa, scale);
        let t_layout = now_qpc();
        let win = layout.window;
        let full = [Rect::new(0, 0, win.w, win.h)];
        *self.shared.layout.borrow_mut() = layout.clone();
        window::park_pointer(&self.shared);
        // Cloaked while it is resized and painted, so DWM never composes a stale
        // or half-drawn frame; the first frame anyone sees is complete.
        self.set_cloak(true);
        self.host.set_cloak(true);
        // SAFETY: our own window; plain value arguments.
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), win.x, win.y, win.w, win.h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        let t_pos = now_qpc();
        self.perf.show_private_bytes[1] = private_bytes();
        self.render(view, &layout, icons, &full);
        self.perf.show_private_bytes[2] = private_bytes();
        // SAFETY: our own window. Everything was just drawn; no WM_PAINT needed.
        let _ = unsafe { ValidateRect(Some(self.hwnd), None) };
        let t_render = now_qpc();
        self.visibility = Visibility::Shown;
        self.place_host(&layout);
        let t_host = now_qpc();
        self.set_cloak(false);
        self.host.set_cloak(false);
        let t_end = now_qpc();
        let us = |a: i64, b: i64| ((b - a) as i128 * 1_000_000 / self.qpc_freq as i128) as u32;
        self.perf.show_stages_us = [us(t0, t_layout), us(t_layout, t_pos), us(t_pos, t_render), us(t_render, t_host), us(t_host, t_end)];
        let us = self.us_since(t0);
        push_sample(&mut self.perf.show_us, us);
        self.perf.last_damage_fraction = 1.0;
    }

    /// Repaints with a new view (selection, filter, list change, icon arrived).
    /// Only the parts that changed are painted.
    pub fn redraw<I: IconLookup + ?Sized>(&mut self, view: &ViewModel, icons: &I) {
        if self.visibility == Visibility::Hidden {
            return;
        }
        let t0 = now_qpc();
        self.refresh_palette();
        let layout = self.compute(view, self.work_area, self.scale);
        let resized = self.drawn.as_ref().is_none_or(|d| d.layout.window != layout.window);
        let damage = self.damage(view, &layout, icons);
        if damage.is_empty() {
            return;
        }
        let win = layout.window;
        if resized {
            // SAFETY: our own window; plain value arguments.
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), win.x, win.y, win.w, win.h, SWP_NOACTIVATE);
            }
        }
        *self.shared.layout.borrow_mut() = layout.clone();
        let tr = now_qpc();
        self.render(view, &layout, icons, &damage);
        self.place_host(&layout);
        let rus = self.us_since(tr);
        push_sample(&mut self.perf.render_us, rus);
        self.perf.last_damage_rects = damage.len();
        if resized {
            // SAFETY: our own window.
            let _ = unsafe { ValidateRect(Some(self.hwnd), None) };
        }
        let area: i64 = damage.iter().map(|r| r.w as i64 * r.h as i64).sum();
        self.perf.last_damage_fraction = area as f32 / (win.w as f32 * win.h as f32).max(1.0);
        let us = self.us_since(t0);
        push_sample(&mut self.perf.redraw_us, us);
    }

    /// Rectangles that differ between what was drawn and what `view` needs.
    fn damage<I: IconLookup + ?Sized>(&self, view: &ViewModel, layout: &Layout, icons: &I) -> Vec<Rect> {
        let full = vec![Rect::new(0, 0, layout.window.w, layout.window.h)];
        let Some(d) = &self.drawn else { return full };
        if self.shared.frame.get() == FrameState::Lost {
            return full;
        }
        if d.layout.window.w != layout.window.w
            || d.layout.window.h != layout.window.h
            || d.layout.visible != layout.visible
            || d.layout.list != layout.list
            || d.layout.preview_area != layout.preview_area
        {
            return full;
        }
        let mut out = Vec::new();
        let (old, new) = (&d.view, view);
        if old.query != new.query || old.total != new.total || old.rows.len() != new.rows.len() {
            out.push(layout.search);
        }
        if old.rows.is_empty() != new.rows.is_empty() {
            return full;
        }
        let first = layout.visible.start;
        for (i, r) in layout.rows.iter().enumerate() {
            let k = first + i;
            let changed = old.rows.get(k) != new.rows.get(k)
                || (old.selected == Some(k)) != (new.selected == Some(k))
                || d.icons.get(i).copied().unwrap_or(0) != new.rows.get(k).map_or(0, |row| icon_id(icons, &row.app_key));
            if changed {
                out.push(*r);
            }
        }
        let old_sel = old.selected.and_then(|i| old.rows.get(i));
        let new_sel = new.selected.and_then(|i| new.rows.get(i));
        let sel_icon = new_sel.map_or(0, |r| icon_id(icons, &r.app_key));
        let content = self.preview.content(layout.preview);
        if old_sel != new_sel || d.preview != content || d.layout.preview != layout.preview || d.sel_icon != sel_icon {
            match (d.preview, content) {
                // Live to live with the same card: only the caption changes (the
                // thumbnail sits in its own window above us).
                (PreviewContent::Live(_), PreviewContent::Live(_)) if d.layout.card == layout.card => {
                    out.push(layout.caption);
                }
                // Live to live with a different aspect: the card moved; repaint
                // the old and the new card, which cover the caption and shadow.
                (PreviewContent::Live(_), PreviewContent::Live(_)) => {
                    let ring = (6.0 * self.scale).ceil() as i32;
                    out.push(clamp_to(grow(d.layout.card, ring), layout.preview_area));
                    out.push(clamp_to(grow(layout.card, ring), layout.preview_area));
                }
                _ => out.push(layout.preview_area),
            }
        }
        merge_stacked(out)
    }

    /// Hides the window. The renderer (render target, band buffer, icon
    /// bitmaps) and the window's size stay as they are for
    /// [`window::RENDERER_KEEP_MS`], so an Alt+Tab inside that time repaints
    /// without recreating anything; the cool-down timer then releases Direct2D
    /// and shrinks the window to 1x1 (see `window.rs`).
    pub fn hide(&mut self) {
        self.host.set(HostState::Hidden);
        // SAFETY: our own window; plain value arguments.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.visibility = Visibility::Hidden;
        self.drawn = None;
        // SAFETY: arming a one-shot timer on our own window.
        unsafe { SetTimer(Some(self.hwnd), window::TIMER_COOL_DOWN, window::RENDERER_KEEP_MS, None) };
    }

    /// Shows the rounded preview host over the thumbnail rectangle, or hides it.
    fn place_host(&mut self, layout: &Layout) {
        let want = match (&self.preview, layout.preview, self.visibility) {
            (Preview::Live(_), Some(t), Visibility::Shown) if t.w > 0 && t.h > 0 => {
                HostState::Shown(Rect::new(layout.window.x + t.x, layout.window.y + t.y, t.w, t.h))
            }
            _ => HostState::Hidden,
        };
        self.preview.place(layout.preview);
        self.host.set(want);
    }


    /// Points the live DWM thumbnail at `target`, or removes it.
    pub fn set_preview(&mut self, target: Option<WindowId>) {
        self.preview.set(self.host.hwnd(), target);
        if self.visibility == Visibility::Shown {
            // Place it now; the Redraw that follows repaints the card around it.
            let mut l = self.shared.layout.borrow().clone();
            let placed = layout::place_preview(l.preview_area, self.scale, self.preview.source_size());
            l.preview = placed.thumb;
            self.place_host(&l);
        }
    }

    /// Demo harness only: shows the given tone (light or dark) regardless of the
    /// Windows app mode, to check both glass tints on one machine.
    pub fn demo_force_tone(&mut self, dark: bool) {
        let p = self.palette;
        self.palette = apply_look(self.hwnd, Palette::build(dark, p.material, p.accents));
        self.host.set_border(self.palette.preview_border);
        self.drawn = None;
    }

    /// Theme or system colours changed.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.shared.palette.set(PaletteState::Stale);
        self.refresh_palette();
    }
}

/// Merges rectangles of the same column that touch or overlap vertically (two
/// neighbouring rows become one band), so each frame needs fewer draw passes.
fn merge_stacked(mut v: Vec<Rect>) -> Vec<Rect> {
    v.sort_by_key(|r| (r.x, r.w, r.y));
    let mut out: Vec<Rect> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(l) if l.x == r.x && l.w == r.w && r.y <= l.bottom() => {
                let bottom = l.bottom().max(r.bottom());
                l.h = bottom - l.y;
            }
            _ => out.push(r),
        }
    }
    out
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect::new(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by)
}

fn clamp_to(r: Rect, to: Rect) -> Rect {
    let (x, y) = (r.x.max(to.x), r.y.max(to.y));
    Rect::new(x, y, (r.right().min(to.right()) - x).max(0), (r.bottom().min(to.bottom()) - y).max(0))
}

/// Applies the material to the window; if glass could not be enabled,
/// returns the solid palette for the same tone instead.
fn apply_look(hwnd: HWND, palette: Palette) -> Palette {
    match backdrop::apply(hwnd, &palette) {
        Material::Solid if palette.material == Material::Glass => palette.with_material(Material::Solid),
        _ => palette,
    }
}

impl Drop for SwitcherWindow {
    fn drop(&mut self) {
        self.preview = Preview::Empty;
        self.host.set(HostState::Hidden);
        // SAFETY: destroying our own window on its own thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}
