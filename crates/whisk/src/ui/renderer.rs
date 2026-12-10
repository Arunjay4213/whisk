//! Direct2D + DirectWrite drawing of the list, search field, icons and highlight. Owner: ui.
//!
//! Rendering path (chosen by measurement, numbers in docs/ARCHITECTURE.md): a
//! software `ID2D1DCRenderTarget` (32-bit premultiplied) draws one horizontal
//! band at a time into a small DIB section (the [`BandBuffer`], at most
//! [`BAND_BYTES`]), and each band is `BitBlt`-ed to the window. The window keeps
//! no full-size pixel buffer of its own: DWM's redirection surface already holds
//! the last frame, so only damaged rectangles are drawn. Binding the render
//! target to the window DC directly was measured and rejected: it reads the
//! redirection surface back on every bind and was 2-3x slower. No Direct3D
//! device is created, so there is no device to lose and no tens of MB of driver
//! memory. DWM adds the blur behind the glass and the live thumbnail in its own
//! process; everything else (tint, sheen, edge highlight, nested surfaces,
//! anti-aliased panel corners) is our own premultiplied pixels.

use std::collections::HashMap;

use whisk_core::layout::{Layout, Rect, dip};
use whisk_core::view::{Row, RowText, ViewModel, row_text};
use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, ID2D1LinearGradientBrush,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, HBITMAP, HDC, HGDIOBJ, SRCCOPY, SelectObject,
};
use windows::core::{PCWSTR, w};

use super::IconLookup;
use super::backdrop::{Color, Palette};

/// Fixed design metrics of the drawing, in DIPs (layout owns the rectangles).
///
/// Corner radii follow one scale, outer to inner: the panel (DWM's rounded
/// corners, `DWMWCP_ROUND`, which also clip the blur behind it), the nested
/// glass surfaces (list column, preview card), then controls (search field,
/// selection pill, and the live preview, which DWM rounds with
/// `DWMWCP_ROUNDSMALL`). A larger panel radius was tried with a window region
/// and measured: the accent blur ignores the region and fills the full window
/// rectangle, so the corners showed square patches of blur (docs/ARCHITECTURE.md).
pub mod m {
    pub const PANEL_R: f32 = 8.0;
    pub const SURFACE_R: f32 = 6.0;
    pub const CONTROL_R: f32 = 4.0;
    pub const ICON_R_FRACTION: f32 = 0.22;
    pub const ROW_INSET_Y: f32 = 2.0;
    pub const MARK_W: f32 = 3.0;
    pub const MARK_H: f32 = 16.0;
    pub const ICON_X: f32 = 10.0;
    pub const ICON: f32 = 24.0;
    pub const TEXT_X: f32 = ICON_X + ICON + 12.0;
    pub const TEXT_RIGHT: f32 = 12.0;
    pub const TITLE: f32 = 14.0;
    pub const APP: f32 = 12.0;
    pub const TITLE_BOX: f32 = 20.0;
    pub const APP_BOX: f32 = 16.0;
    pub const BADGE: f32 = 13.0;
    pub const MINIMIZED_ICON_OPACITY: f32 = 0.45;
    pub const CAPTION_ICON: f32 = 20.0;
    pub const CARD_ICON: f32 = 48.0;
    pub const CARD_TITLE: f32 = 18.0;
    pub const SCROLL_W: f32 = 3.0;
    pub const SCROLL_MIN_H: f32 = 24.0;
    pub const EMPTY_GLYPH: f32 = 28.0;
}

/// Size of the icons the renderer wants from the icon cache, in DIPs. List icons
/// are drawn at half this size (an exact 2:1 downscale stays crisp), the
/// minimised-window card at full size.
pub const ICON_REQUEST_DIP: f32 = m::CARD_ICON;

/// Upper bound of one band's pixels (the DC render target's internal buffer).
pub const BAND_BYTES: i32 = 1 << 20;

const FONT_TEXT: PCWSTR = w!("Segoe UI Variable Text");
const FONT_DISPLAY: PCWSTR = w!("Segoe UI Variable Display");
const FONT_SMALL: PCWSTR = w!("Segoe UI Variable Small");
const FONT_ICONS: PCWSTR = w!("Segoe Fluent Icons");
const GLYPH_SEARCH: &str = "\u{E721}";
const GLYPH_MINIMIZED: &str = "\u{E921}";
const GLYPH_WINDOWS: &str = "\u{E737}";
const SEPARATOR: &str = " \u{00B7} ";
const KEY_HINTS: &str = "Tab next \u{00B7} Shift+Tab back \u{00B7} Del close \u{00B7} Type to filter";

/// A small top-down 32-bit DIB section selected into a memory DC: the scratch
/// buffer one band is rasterised into before it is copied to the window.
pub struct BandBuffer {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

impl BandBuffer {
    fn new(w: i32, h: i32) -> windows::core::Result<BandBuffer> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: plain GDI object creation; `info` and `bits` are live locals. On
        // failure everything created so far is released before returning.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(e);
                }
            };
            let old = SelectObject(dc, bitmap.into());
            Ok(BandBuffer { dc, bitmap, old, w, h })
        }
    }
}

impl Drop for BandBuffer {
    fn drop(&mut self) {
        // SAFETY: restores the DC's original bitmap, then deletes the objects this
        // struct created, exactly once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// What the preview column shows besides the DWM thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewContent {
    /// Nothing selected (empty list).
    Nothing,
    /// A live DWM thumbnail sits on top of this rectangle: draw its card and shadow.
    Live(Rect),
    /// The window is minimised: draw the icon-and-title card.
    Minimized,
    /// No live content could be registered (protected or vanished window).
    Unavailable,
}

/// Everything one frame depends on.
pub struct Scene<'a, I: IconLookup + ?Sized> {
    pub view: &'a ViewModel,
    pub layout: &'a Layout,
    pub palette: &'a Palette,
    pub scale: f32,
    /// Scale for font sizes: `scale` times the configured text factor.
    pub text_scale: f32,
    pub icons: &'a I,
    pub preview: PreviewContent,
    /// Corner radius of the panel's own anti-aliased shape, physical px.
    pub panel_radius: f32,
}

struct Formats {
    scale: f32,
    text_scale: f32,
    title: IDWriteTextFormat,
    title_center: IDWriteTextFormat,
    app: IDWriteTextFormat,
    search: IDWriteTextFormat,
    count: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    badge: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    caption_app: IDWriteTextFormat,
    card_title: IDWriteTextFormat,
    card_note: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    empty_glyph: IDWriteTextFormat,
}

/// The render target and the resources bound to it.
struct Dev {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    match_brush: ID2D1SolidColorBrush,
    /// Panel edge highlight (palette `edge` to `edge_end`); rebuilt with the palette.
    edge_brush: ID2D1LinearGradientBrush,
    /// White to transparent; used with `SetOpacity` for sheens and top edges.
    fade_brush: ID2D1LinearGradientBrush,
    /// Palette colours `edge_brush` was built from.
    edge_colors: (Color, Color),
}

fn gradient(target: &ID2D1DCRenderTarget, a: Color, b: Color) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: a }, D2D1_GRADIENT_STOP { position: 1.0, color: b }];
    // SAFETY: COM calls on a live render target; `stops` outlives the call.
    unsafe {
        let coll = target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { x: 0.0, y: 0.0 }, endPoint: Vector2 { x: 0.0, y: 1.0 } };
        target.CreateLinearGradientBrush(&props, None, &coll)
    }
}

impl Dev {
    fn new(d2d: &ID2D1Factory, palette: &Palette) -> windows::core::Result<Dev> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            // 96 DPI: one D2D unit is one physical pixel; layout is already physical.
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: COM calls on a live factory with live local arguments.
        unsafe {
            let target = d2d.CreateDCRenderTarget(&props)?;
            // ClearType needs an opaque background; we draw over a translucent backdrop.
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let white = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            let clear_white = Color { a: 0.0, ..white };
            let brush = target.CreateSolidColorBrush(&white, None)?;
            let match_brush = target.CreateSolidColorBrush(&white, None)?;
            let edge_brush = gradient(&target, palette.edge, palette.edge_end)?;
            let fade_brush = gradient(&target, white, clear_white)?;
            Ok(Dev { target, brush, match_brush, edge_brush, fade_brush, edge_colors: (palette.edge, palette.edge_end) })
        }
    }
}

/// Owner of all Direct2D / DirectWrite objects. UI thread only.
pub struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    /// Render target and its resources; created on the first draw and kept
    /// until the renderer is released by the cool-down timer.
    dev: Option<Dev>,
    formats: Option<Formats>,
    /// Scratch buffer for one band.
    band: Option<BandBuffer>,
    /// Device bitmaps of icons, keyed by app key; the pointer identifies the
    /// icon-cache pixels they were made from, so a re-rendered icon is noticed.
    icon_bitmaps: HashMap<String, (usize, ID2D1Bitmap)>,
}

fn rf(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x as f32, top: r.y as f32, right: r.right() as f32, bottom: r.bottom() as f32 }
}

fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn inset(r: D2D_RECT_F, dx: f32, dy: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left + dx, top: r.top + dy, right: r.right - dx, bottom: r.bottom - dy }
}

fn rounded(r: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }
}

fn with_alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

pub fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// UTF-16 text plus a map from UTF-8 byte offsets to UTF-16 offsets.
fn utf16_with_map(s: &str) -> (Vec<u16>, Vec<u32>) {
    let mut out = Vec::with_capacity(s.len());
    let mut map = vec![0u32; s.len() + 1];
    for (i, c) in s.char_indices() {
        map[i] = out.len() as u32;
        let mut buf = [0u16; 2];
        out.extend_from_slice(c.encode_utf16(&mut buf));
    }
    map[s.len()] = out.len() as u32;
    (out, map)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

impl Renderer {
    pub fn new() -> windows::core::Result<Renderer> {
        // SAFETY: factory creation has no preconditions; the property structs are
        // live locals for the duration of the calls.
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            // The shared factory reuses the system font cache service (less private memory).
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Renderer { d2d, dwrite, dev: None, formats: None, band: None, icon_bitmaps: HashMap::new() })
        }
    }

    fn d(&self) -> &Dev {
        self.dev.as_ref().expect("render target exists while drawing")
    }

    fn format(&self, family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32, align: DWRITE_TEXT_ALIGNMENT, wrap: bool)
    -> windows::core::Result<IDWriteTextFormat> {
        // SAFETY: COM calls on live factory/format objects with live arguments.
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )?;
            f.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(align)?;
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&f)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            f.SetTrimming(&trimming, &sign)?;
            Ok(f)
        }
    }

    /// (Re)creates the text formats. `scale` sizes the icon-font glyphs, which
    /// belong to the layout; `text_scale` sizes the words. Cheap; only on change.
    pub fn set_scale(&mut self, scale: f32, text_scale: f32) -> windows::core::Result<()> {
        if self.formats.as_ref().is_some_and(|f| f.scale == scale && f.text_scale == text_scale) {
            return Ok(());
        }
        let (s, t) = (scale, text_scale);
        let (lead, center, trail) = (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING);
        let (reg, semi) = (DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD);
        self.formats = Some(Formats {
            scale,
            text_scale,
            title: self.format(FONT_TEXT, reg, m::TITLE * t, lead, false)?,
            title_center: self.format(FONT_TEXT, reg, m::TITLE * t, center, false)?,
            app: self.format(FONT_SMALL, reg, m::APP * t, lead, false)?,
            search: self.format(FONT_TEXT, reg, 14.0 * t, lead, false)?,
            count: self.format(FONT_SMALL, reg, 12.0 * t, trail, false)?,
            glyph: self.format(FONT_ICONS, reg, 14.0 * s, center, false)?,
            badge: self.format(FONT_ICONS, reg, 8.0 * s, center, false)?,
            caption: self.format(FONT_TEXT, semi, 14.0 * t, lead, false)?,
            caption_app: self.format(FONT_SMALL, reg, 12.0 * t, trail, false)?,
            card_title: self.format(FONT_DISPLAY, semi, m::CARD_TITLE * t, center, true)?,
            card_note: self.format(FONT_SMALL, reg, 12.0 * t, center, false)?,
            hint: self.format(FONT_SMALL, reg, 12.0 * t, lead, false)?,
            empty_glyph: self.format(FONT_ICONS, reg, m::EMPTY_GLYPH * s, center, false)?,
        });
        Ok(())
    }

    /// Draws `damage` (client rectangles) of the scene onto `hdc` (the window's DC).
    pub fn draw<I: IconLookup + ?Sized>(&mut self, hdc: HDC, scene: &Scene<'_, I>, damage: &[Rect]) -> windows::core::Result<()> {
        self.set_scale(scene.scale, scene.text_scale)?;
        if self.dev.as_ref().is_some_and(|d| d.edge_colors != (scene.palette.edge, scene.palette.edge_end)) {
            // Palette changed: the gradient stops are baked into the brush.
            self.dev = None;
            self.icon_bitmaps.clear();
        }
        if self.dev.is_none() {
            self.dev = Some(Dev::new(&self.d2d, scene.palette)?);
        }
        let max_w = damage.iter().map(|d| d.w).max().unwrap_or(0);
        if max_w <= 0 {
            return Ok(());
        }
        let band_h = (BAND_BYTES / (max_w * 4)).max(16);
        if self.band.as_ref().is_none_or(|b| b.w < max_w || b.h < band_h.min(scene.layout.window.h.max(1))) {
            self.band = None; // free the old one first
            self.band = Some(BandBuffer::new(max_w, band_h.min(scene.layout.window.h.max(1)))?);
        }
        let (bw, bh) = self.band.as_ref().map(|b| (b.w, b.h)).unwrap_or_default();
        for &d in damage {
            if d.w <= 0 || d.h <= 0 {
                continue;
            }
            let mut y = d.y;
            while y < d.bottom() {
                let band = Rect::new(d.x, y, d.w.min(bw), bh.min(d.bottom() - y));
                self.draw_band(hdc, scene, band)?;
                y = band.bottom();
            }
        }
        Ok(())
    }

    fn draw_band<I: IconLookup + ?Sized>(&mut self, hdc: HDC, scene: &Scene<'_, I>, band: Rect) -> windows::core::Result<()> {
        let Some(buf_dc) = self.band.as_ref().map(|b| b.dc) else { return Ok(()) };
        let bound = RECT { left: 0, top: 0, right: band.w, bottom: band.h };
        // SAFETY: both DCs are live for the duration of the draw; every pointer
        // passed to Direct2D and GDI is a live local.
        unsafe {
            self.d().target.BindDC(buf_dc, &bound)?;
            self.d().target.BeginDraw();
            // Client coordinates in, band-relative pixels out.
            self.d().target.SetTransform(&Matrix3x2::translation(-band.x as f32, -band.y as f32));
            // Fully transparent first: outside the panel's rounded shape the
            // pixels stay clear (glass: the blur shows; solid: the desktop).
            self.d().target.Clear(Some(&Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let drawn = self.draw_clip(scene, band);
            self.d().target.EndDraw(None, None)?;
            drawn?;
            BitBlt(hdc, band.x, band.y, band.w, band.h, Some(buf_dc), 0, 0, SRCCOPY)
        }
    }

    fn draw_clip<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>, clip: Rect) -> windows::core::Result<()> {
        let l = sc.layout;
        self.draw_panel(sc);
        if intersects(clip, l.search) {
            self.draw_search(sc)?;
        }
        if sc.view.rows.is_empty() && intersects(clip, l.rows_area) {
            self.draw_empty_list(sc)?;
        }
        for (i, r) in l.rows.iter().enumerate() {
            let index = l.visible.start + i;
            if let Some(row) = sc.view.rows.get(index)
                && intersects(clip, *r)
            {
                self.draw_row(sc, row, *r, sc.view.selected == Some(index))?;
            }
        }
        if intersects(clip, l.rows_area) {
            self.draw_scroll_thumb(sc);
        }
        if intersects(clip, l.footer) {
            let f = self.formats.as_ref().expect("formats").hint.clone();
            let r = rf(l.footer);
            self.text(sc, KEY_HINTS, &f, rect_f(r.left + m::ICON_X * sc.scale, r.top, r.right - r.left - 2.0 * m::ICON_X * sc.scale, r.bottom - r.top), sc.palette.text3);
        }
        if intersects(clip, l.preview_area) {
            self.draw_preview(sc)?;
        }
        Ok(())
    }

    /// The panel itself: tint in its rounded shape, the top sheen, the list
    /// column's nested surface and the bright edge highlight. Drawn in every
    /// band (cheap: four shapes, clipped by the band).
    fn draw_panel<I: IconLookup + ?Sized>(&self, sc: &Scene<'_, I>) {
        let (p, s) = (sc.palette, sc.scale);
        let (w, h) = (sc.layout.window.w as f32, sc.layout.window.h as f32);
        let panel = rect_f(0.0, 0.0, w, h);
        let r = sc.panel_radius;
        self.fill_round(panel, r, p.tint);
        if p.sheen.a > 0.0 {
            // Specular sheen: strongest at the top edge, gone by 40 % of the height.
            self.fill_round_gradient(panel, r, &self.d().fade_brush, (0.0, 0.0), (0.0, h * 0.4), p.sheen.a);
        }
        self.fill_round(rf(sc.layout.list), m::SURFACE_R * s, p.surface);
        // Nested surface's own soft top edge.
        self.stroke_round_gradient(inset(rf(sc.layout.list), 0.5, 0.5), m::SURFACE_R * s, &self.d().fade_brush, (0.0, sc.layout.list.y as f32), (0.0, sc.layout.list.y as f32 + 40.0 * s), p.edge.a * 0.35);
        // Outer outline, then the edge highlight just inside it: 1 px, brightest
        // at the top-left, fading toward the bottom-right.
        self.stroke_round(inset(panel, 0.5, 0.5), (r - 0.5).max(0.0), p.outline, 1.0);
        // SAFETY: live brush; plain value arguments.
        unsafe {
            let b = &self.d().edge_brush;
            b.SetStartPoint(Vector2 { x: 0.0, y: 0.0 });
            b.SetEndPoint(Vector2 { x: w * 0.45, y: h });
            b.SetOpacity(1.0);
            self.d().target.DrawRoundedRectangle(&rounded(inset(panel, 1.5, 1.5), (r - 1.5).max(0.0)), b, 1.0, None);
        }
    }

    fn fill(&self, r: D2D_RECT_F, c: Color) {
        // SAFETY: live brush and target; plain value arguments.
        unsafe {
            self.d().brush.SetColor(&c);
            self.d().target.FillRectangle(&r, &self.d().brush);
        }
    }

    fn fill_round(&self, r: D2D_RECT_F, radius: f32, c: Color) {
        // SAFETY: as above.
        unsafe {
            self.d().brush.SetColor(&c);
            if radius <= 0.0 {
                self.d().target.FillRectangle(&r, &self.d().brush);
            } else {
                self.d().target.FillRoundedRectangle(&rounded(r, radius), &self.d().brush);
            }
        }
    }

    fn stroke_round(&self, r: D2D_RECT_F, radius: f32, c: Color, width: f32) {
        // SAFETY: as above.
        unsafe {
            self.d().brush.SetColor(&c);
            self.d().target.DrawRoundedRectangle(&rounded(r, radius), &self.d().brush, width, None);
        }
    }

    fn fill_round_gradient(&self, r: D2D_RECT_F, radius: f32, b: &ID2D1LinearGradientBrush, from: (f32, f32), to: (f32, f32), opacity: f32) {
        // SAFETY: live brush and target; plain value arguments.
        unsafe {
            b.SetStartPoint(Vector2 { x: from.0, y: from.1 });
            b.SetEndPoint(Vector2 { x: to.0, y: to.1 });
            b.SetOpacity(opacity);
            self.d().target.FillRoundedRectangle(&rounded(r, radius), b);
        }
    }

    fn stroke_round_gradient(&self, r: D2D_RECT_F, radius: f32, b: &ID2D1LinearGradientBrush, from: (f32, f32), to: (f32, f32), opacity: f32) {
        // SAFETY: live brush and target; plain value arguments.
        unsafe {
            b.SetStartPoint(Vector2 { x: from.0, y: from.1 });
            b.SetEndPoint(Vector2 { x: to.0, y: to.1 });
            b.SetOpacity(opacity);
            self.d().target.DrawRoundedRectangle(&rounded(r, radius), b, 1.0, None);
        }
    }

    /// Soft shadow under a rounded shape: a few expanding low-alpha layers, offset down.
    fn soft_shadow(&self, r: D2D_RECT_F, radius: f32, c: Color, s: f32, layers: u32) {
        for k in 1..=layers {
            let e = k as f32 * s;
            let sh = D2D_RECT_F { left: r.left - e, top: r.top - e + 1.5 * s, right: r.right + e, bottom: r.bottom + e + 1.5 * s };
            self.fill_round(sh, radius + e, with_alpha(c, 1.0 / layers as f32));
        }
    }

    /// Text, with a subtle 1 px shadow on glass so it stays legible over any backdrop.
    fn text<I: IconLookup + ?Sized>(&self, sc: &Scene<'_, I>, s: &str, format: &IDWriteTextFormat, r: D2D_RECT_F, c: Color) {
        let u = utf16(s);
        let shadow = sc.palette.text_shadow;
        // SAFETY: live objects; `u` and `r` outlive the calls.
        unsafe {
            if shadow.a > 0.0 {
                let o = sc.scale.max(1.0).round();
                self.d().brush.SetColor(&with_alpha(shadow, c.a));
                self.d().target.DrawText(&u, format, &rect_f(r.left, r.top + o, r.right - r.left, r.bottom - r.top), &self.d().brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            }
            self.d().brush.SetColor(&c);
            self.d().target.DrawText(&u, format, &r, &self.d().brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Text with matched ranges drawn semibold in the match colour. Returns the
    /// drawn width.
    #[allow(clippy::too_many_arguments)]
    fn text_highlighted<I: IconLookup + ?Sized>(&self, sc: &Scene<'_, I>, s: &str, ranges: &[std::ops::Range<usize>], format: &IDWriteTextFormat, r: D2D_RECT_F, c: Color, hl: Color)
    -> windows::core::Result<f32> {
        let (u, map) = utf16_with_map(s);
        let shadow = sc.palette.text_shadow;
        // SAFETY: live objects; `u` outlives the layout creation call, ranges are
        // clamped to the string.
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&u, format, (r.right - r.left).max(0.0), (r.bottom - r.top).max(0.0))?;
            for rg in ranges {
                let (a, b) = (map[rg.start.min(s.len())], map[rg.end.min(s.len())]);
                if b > a {
                    layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_RANGE { startPosition: a, length: b - a })?;
                }
            }
            if shadow.a > 0.0 {
                let o = sc.scale.max(1.0).round();
                self.d().brush.SetColor(&with_alpha(shadow, c.a));
                self.d().target.DrawTextLayout(Vector2 { x: r.left, y: r.top + o }, &layout, &self.d().brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            }
            self.d().match_brush.SetColor(&hl);
            for rg in ranges {
                let (a, b) = (map[rg.start.min(s.len())], map[rg.end.min(s.len())]);
                if b > a {
                    layout.SetDrawingEffect(&self.d().match_brush, DWRITE_TEXT_RANGE { startPosition: a, length: b - a })?;
                }
            }
            self.d().brush.SetColor(&c);
            self.d().target.DrawTextLayout(Vector2 { x: r.left, y: r.top }, &layout, &self.d().brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok(metrics.width.min(r.right - r.left))
        }
    }

    fn text_width(&self, s: &str, format: &IDWriteTextFormat) -> f32 {
        let u = utf16(s);
        // SAFETY: live objects; `u` and `metrics` outlive the calls.
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&u, format, 1.0e6, 1.0e4) else { return 0.0 };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut metrics).is_err() {
                return 0.0;
            }
            metrics.widthIncludingTrailingWhitespace
        }
    }

    /// The app's icon. While it is still loading nothing is drawn (the icon
    /// cache always ends with a real or stock icon, never a letter tile).
    fn draw_icon<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>, app_key: &str, r: D2D_RECT_F, opacity: f32) -> windows::core::Result<()> {
        if let Some(bmp) = self.icon_bitmap(sc.icons, app_key)? {
            // SAFETY: live bitmap and target; `r` outlives the call.
            unsafe {
                self.d().target.DrawBitmap(&bmp, Some(&r), opacity, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
        }
        Ok(())
    }

    /// Small round badge with the minimise glyph on an icon's bottom-right corner.
    fn draw_min_badge<I: IconLookup + ?Sized>(&self, sc: &Scene<'_, I>, icon: D2D_RECT_F) {
        let (s, p) = (sc.scale, sc.palette);
        let d = (m::BADGE * s).round();
        let b = rect_f(icon.right - d * 0.70, icon.bottom - d * 0.70, d, d);
        let solid = if p.dark { super::backdrop::rgba(0x3a, 0x3a, 0x40, 1.0) } else { super::backdrop::rgba(0xfb, 0xfb, 0xfd, 1.0) };
        self.fill_round(b, d / 2.0, solid);
        self.stroke_round(inset(b, 0.5, 0.5), d / 2.0 - 0.5, p.stroke, 1.0);
        let f = &self.formats.as_ref().expect("formats").badge;
        // The minimise glyph is a dash at the glyph's baseline area; nudge it up to centre.
        self.text(sc, GLYPH_MINIMIZED, f, rect_f(b.left, b.top - 0.5 * s, d, d), p.text1);
    }

    fn icon_bitmap<I: IconLookup + ?Sized>(&mut self, icons: &I, app_key: &str) -> windows::core::Result<Option<ID2D1Bitmap>> {
        let Some(icon) = icons.icon(app_key) else { return Ok(None) };
        let id = icon.pixels.as_ptr() as usize;
        if let Some((cached_id, bmp)) = self.icon_bitmaps.get(app_key)
            && *cached_id == id
        {
            return Ok(Some(bmp.clone()));
        }
        if icon.size == 0 || icon.pixels.len() < (icon.size * icon.size * 4) as usize {
            return Ok(None);
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        // SAFETY: the pixel buffer holds size*size*4 bytes (checked above) and
        // outlives the call; Direct2D copies it.
        let bmp = unsafe {
            self.d().target.CreateBitmap(
                D2D_SIZE_U { width: icon.size, height: icon.size },
                Some(icon.pixels.as_ptr() as _),
                icon.size * 4,
                &props,
            )?
        };
        self.icon_bitmaps.insert(app_key.to_owned(), (id, bmp.clone()));
        Ok(Some(bmp))
    }

    fn draw_search<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>) -> windows::core::Result<()> {
        let (s, p, r) = (sc.scale, sc.palette, sc.layout.search);
        let f = self.formats.as_ref().expect("formats");
        let (search_f, count_f, glyph_f) = (f.search.clone(), f.count.clone(), f.glyph.clone());
        let typing = !sc.view.query.is_empty();
        let field = inset(rf(r), 0.0, 3.0 * s);
        let radius = m::CONTROL_R * s;
        self.fill_round(field, radius, p.field);
        self.stroke_round_gradient(inset(field, 0.5, 0.5), radius, &self.d().fade_brush, (0.0, field.top), (0.0, field.bottom), p.selection_edge.a * 0.6);
        if typing {
            // Accent underline, like a focused Windows 11 text box, kept inside
            // the field's straight bottom edge (inset by the full corner radius).
            let ul = rect_f(field.left + radius, field.bottom - 2.0 * s, field.right - field.left - 2.0 * radius, 2.0 * s);
            self.fill_round(ul, s, p.accent);
        }
        let mid = (field.top + field.bottom) / 2.0;
        let x = r.x as f32;
        let glyph = rect_f(x + m::ICON_X * s, mid - 10.0 * s, m::ICON * s, 20.0 * s);
        self.text(sc, GLYPH_SEARCH, &glyph_f, glyph, if typing { p.accent } else { p.text2 });
        let count_text = if typing {
            format!("{} of {}", sc.view.rows.len(), sc.view.total)
        } else if sc.view.total == 1 {
            "1 window".to_owned()
        } else {
            format!("{} windows", sc.view.total)
        };
        let count_w = 96.0 * s;
        let right = field.right - 12.0 * s;
        self.text(sc, &count_text, &count_f, rect_f(right - count_w, mid - 10.0 * s, count_w, 20.0 * s), p.text3);
        let text_x = x + m::TEXT_X * s;
        let text_w = (right - count_w - 8.0 * s - text_x).max(0.0);
        let text_r = rect_f(text_x, mid - 10.0 * s, text_w, 20.0 * s);
        if typing {
            self.text(sc, &sc.view.query, &search_f, text_r, p.text1);
            let caret_x = (text_x + self.text_width(&sc.view.query, &search_f) + 1.0 * s).min(text_x + text_w);
            self.fill(rect_f(caret_x.round(), mid - 8.0 * s, (1.0 * s).max(1.0).round(), 16.0 * s), p.accent);
        } else {
            self.text(sc, "Type to search", &search_f, text_r, p.text3);
        }
        Ok(())
    }

    /// Designed empty state in the rows area: glyph, message, what to do next.
    fn draw_empty_list<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>) -> windows::core::Result<()> {
        let (s, p) = (sc.scale, sc.palette);
        let area = rf(sc.layout.rows_area);
        let f = self.formats.as_ref().expect("formats");
        let (gf, tf, nf) = (f.empty_glyph.clone(), f.title_center.clone(), f.card_note.clone());
        let (glyph, title, note) = if sc.view.query.is_empty() {
            (GLYPH_WINDOWS, "No windows open".to_owned(), "Esc to close")
        } else {
            (GLYPH_SEARCH, format!("No windows match \u{201C}{}\u{201D}", sc.view.query), "Backspace to edit \u{00B7} Esc to close")
        };
        let block = (m::EMPTY_GLYPH + 12.0 + 22.0 + 4.0 + 18.0) * s;
        let top = (area.top + area.bottom - block) / 2.0;
        let (x, w) = (area.left + 8.0 * s, area.right - area.left - 16.0 * s);
        self.text(sc, glyph, &gf, rect_f(x, top, w, m::EMPTY_GLYPH * s), p.text3);
        let ty = top + (m::EMPTY_GLYPH + 12.0) * s;
        self.text(sc, &title, &tf, rect_f(x, ty, w, 22.0 * s), p.text1);
        self.text(sc, note, &nf, rect_f(x, ty + 26.0 * s, w, 18.0 * s), p.text3);
        Ok(())
    }

    /// Scroll position: a thin rounded thumb in the gutter right of the rows,
    /// only when rows are hidden above or below.
    fn draw_scroll_thumb<I: IconLookup + ?Sized>(&self, sc: &Scene<'_, I>) {
        let (s, p, l) = (sc.scale, sc.palette, sc.layout);
        let total = sc.view.rows.len();
        let visible = l.rows.len();
        if total <= visible || visible == 0 {
            return;
        }
        let track_top = l.rows.first().map_or(l.rows_area.y, |r| r.y) as f32 + 2.0 * s;
        let track_bottom = l.rows.last().map_or(l.rows_area.bottom(), |r| r.bottom()) as f32 - 2.0 * s;
        let track_h = (track_bottom - track_top).max(0.0);
        let thumb_h = (track_h * visible as f32 / total as f32).max(m::SCROLL_MIN_H * s).min(track_h);
        let first = l.visible.start as f32;
        let max_first = (total - visible) as f32;
        let y = track_top + (track_h - thumb_h) * (first / max_first).clamp(0.0, 1.0);
        let w = m::SCROLL_W * s;
        let x = l.list.right() as f32 - (dip::LIST_INSET * s + w) / 2.0;
        self.fill_round(rect_f(x, y, w, thumb_h), w / 2.0, with_alpha(p.text3, 0.75));
    }

    fn draw_row<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>, row: &Row, r: Rect, selected: bool) -> windows::core::Result<()> {
        let (s, p) = (sc.scale, sc.palette);
        let (x, y, w, h) = (r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        if selected {
            let pill = rect_f(x, y + m::ROW_INSET_Y * s, w, h - 2.0 * m::ROW_INSET_Y * s);
            let radius = m::CONTROL_R * s;
            self.soft_shadow(pill, radius, p.shadow, s, 3);
            self.fill_round(pill, radius, p.selection);
            // Bright top edge, fading down the pill's sides.
            self.stroke_round_gradient(inset(pill, 0.5, 0.5), radius, &self.d().fade_brush, (0.0, pill.top), (0.0, pill.top + (pill.bottom - pill.top) * 0.7), p.selection_edge.a);
            let mark_h = (m::MARK_H * s).min(h - 12.0 * s);
            let mark = rect_f(pill.left + 4.0 * s, y + (h - mark_h) / 2.0, m::MARK_W * s, mark_h);
            self.fill_round(mark, m::MARK_W * s / 2.0, p.accent);
        }
        let icon_size = (m::ICON * s).round();
        let icon = rect_f((x + m::ICON_X * s).round(), (y + (h - icon_size) / 2.0).round(), icon_size, icon_size);
        let opacity = if row.minimized { m::MINIMIZED_ICON_OPACITY } else { 1.0 };
        self.draw_icon(sc, &row.app_key, icon, opacity)?;
        if row.minimized {
            self.draw_min_badge(sc, icon);
        }

        let text_x = x + m::TEXT_X * s;
        let text_w = (x + w - m::TEXT_RIGHT * s - text_x).max(0.0);
        let title_c = if row.minimized && !selected { p.text2 } else { p.text1 };
        let f = self.formats.as_ref().expect("formats");
        let (title_fmt, app_fmt) = (f.title.clone(), f.app.clone());
        match row_text(&row.title, &row.app_name) {
            RowText::AppOnly if !row.minimized => {
                // One line, vertically centred; it carries the app-name matches.
                let r1 = rect_f(text_x, y + (h - m::TITLE_BOX * s) / 2.0, text_w, m::TITLE_BOX * s);
                self.text_highlighted(sc, &row.app_name, &row.app_matches, &title_fmt, r1, title_c, p.match_text)?;
            }
            text => {
                let block = (m::TITLE_BOX + m::APP_BOX) * s;
                let top = y + (h - block) / 2.0;
                let (line1, ranges1): (&str, &[std::ops::Range<usize>]) = match text {
                    RowText::TwoLines { title } => (title, &row.title_matches),
                    RowText::AppOnly => (&row.app_name, &row.app_matches),
                };
                self.text_highlighted(sc, line1, ranges1, &title_fmt, rect_f(text_x, top, text_w, m::TITLE_BOX * s), title_c, p.match_text)?;
                let line2 = rect_f(text_x, top + m::TITLE_BOX * s, text_w, m::APP_BOX * s);
                let app_shown = matches!(text, RowText::TwoLines { .. });
                let mut used = 0.0;
                if app_shown {
                    used = self.text_highlighted(sc, &row.app_name, &row.app_matches, &app_fmt, line2, p.text2, p.match_text)?;
                }
                if row.minimized {
                    let note = if app_shown { format!("{SEPARATOR}Minimized") } else { "Minimized".to_owned() };
                    let nx = line2.left + used;
                    if nx < line2.right {
                        self.text(sc, &note, &app_fmt, rect_f(nx, line2.top, line2.right - nx, line2.bottom - line2.top), p.text3);
                    }
                }
            }
        }
        Ok(())
    }

    fn draw_preview<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>) -> windows::core::Result<()> {
        let (s, p, l) = (sc.scale, sc.palette, sc.layout);
        let card = rf(l.card);
        let radius = m::SURFACE_R * s;
        if !matches!(sc.preview, PreviewContent::Live(_)) || l.preview.is_none() {
            // Placeholder card (minimised, unavailable, nothing selected): the
            // full column, so the right side keeps its structure.
            let card = rf(l.preview_area);
            self.fill_round(card, radius, p.surface);
            self.stroke_round_gradient(inset(card, 0.5, 0.5), radius, &self.d().fade_brush, (0.0, card.top), (0.0, card.top + 60.0 * s), p.edge.a * 0.35);
            let Some(sel) = sc.view.selected.and_then(|i| sc.view.rows.get(i)) else { return Ok(()) };
            let icon = (m::CARD_ICON * s).round();
            let mid_x = (card.left + card.right) / 2.0;
            let mid_y = (card.top + card.bottom) / 2.0;
            let top = mid_y - (icon + 12.0 * s + 52.0 * s + 20.0 * s) / 2.0;
            let ir = rect_f((mid_x - icon / 2.0).round(), top.round(), icon, icon);
            self.draw_icon(sc, &sel.app_key, ir, 1.0)?;
            let tw = ((card.right - card.left) * 0.8).min(560.0 * s);
            let f = self.formats.as_ref().expect("formats");
            let (card_title, card_note) = (f.card_title.clone(), f.card_note.clone());
            let title = if sel.title.is_empty() { &sel.app_name } else { &sel.title };
            self.text(sc, title, &card_title, rect_f(mid_x - tw / 2.0, top + icon + 12.0 * s, tw, 52.0 * s), p.text1);
            let note = match sc.preview {
                PreviewContent::Minimized => format!("{}{SEPARATOR}Minimized", sel.app_name),
                _ => format!("{}{SEPARATOR}No live preview", sel.app_name),
            };
            self.text(sc, &note, &card_note, rect_f(mid_x - tw / 2.0, top + icon + 64.0 * s, tw, 20.0 * s), p.text2);
            return Ok(());
        }
        let Some(sel) = sc.view.selected.and_then(|i| sc.view.rows.get(i)) else { return Ok(()) };
        // The card: a nested glass surface holding the caption and the thumbnail.
        self.fill_round(card, radius, p.surface);
        self.stroke_round_gradient(inset(card, 0.5, 0.5), radius, &self.d().fade_brush, (0.0, card.top), (0.0, card.top + 60.0 * s), p.edge.a * 0.35);
        if let PreviewContent::Live(t) = sc.preview {
            // Soft shadow under the live preview (the thumbnail itself is drawn
            // by DWM in the rounded preview host window above this one).
            self.soft_shadow(rf(t), m::CONTROL_R * s, p.shadow, s, 4);
        }
        // Caption strip: icon, title, app name.
        let cap = rf(l.caption);
        let pad = dip::PREVIEW_INSET * s + 4.0 * s;
        let ci = (m::CAPTION_ICON * s).round();
        let cy = cap.top + (cap.bottom - cap.top - ci) / 2.0;
        let cx = cap.left + pad;
        self.draw_icon(sc, &sel.app_key, rect_f(cx.round(), cy.round(), ci, ci), 1.0)?;
        let f = self.formats.as_ref().expect("formats");
        let (caption, caption_app) = (f.caption.clone(), f.caption_app.clone());
        let right = cap.right - pad;
        let app_w = (self.text_width(&sel.app_name, &caption_app) + 2.0 * s).min((right - cx) * 0.4);
        let title_x = cx + ci + 10.0 * s;
        let title_w = (right - app_w - 16.0 * s - title_x).max(0.0);
        let row_r = |x: f32, w: f32| rect_f(x, cap.top, w, cap.bottom - cap.top);
        let title = match row_text(&sel.title, &sel.app_name) {
            RowText::TwoLines { title } => title,
            RowText::AppOnly => &sel.app_name,
        };
        self.text(sc, title, &caption, row_r(title_x, title_w), p.text1);
        self.text(sc, &sel.app_name, &caption_app, row_r(right - app_w, app_w), p.text2);
        Ok(())
    }

    /// Exposed for the measurement harness: the factory, to build the rejected
    /// alternative path with the same objects.
    pub fn factory(&self) -> &ID2D1Factory {
        &self.d2d
    }
}

