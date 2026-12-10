//! Direct2D + DirectWrite drawing of the list, search field, icons and highlight. Owner: ui.
//!
//! Rendering path (chosen by measurement, numbers in docs/ARCHITECTURE.md): a
//! software `ID2D1DCRenderTarget` (32-bit premultiplied) draws one horizontal
//! band at a time into a small DIB section (the [`BandBuffer`], at most
//! [`BAND_BYTES`]), and each band is `BitBlt`-ed to the window. The window keeps
//! no full-size pixel buffer of its own: DWM's redirection surface already holds
//! the last frame, so only damaged rectangles are drawn. Binding the render
//! target to the window DC directly was measured and rejected: it reads the
//! redirection surface back on every bind and was 2-3x slower. No Direct3D device is created, so there is no device to lose
//! and no tens of MB of driver memory. DWM adds the acrylic blur, the shadow,
//! the rounded corners and the live thumbnail in its own process.

use std::collections::HashMap;

use whisk_core::layout::{Layout, Rect, dip, preview_box};
use whisk_core::view::{Row, ViewModel};
use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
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
mod m {
    pub const ROW_INSET_X: f32 = 4.0;
    pub const ROW_INSET_Y: f32 = 2.0;
    pub const ROW_RADIUS: f32 = 5.0;
    pub const PILL_W: f32 = 3.0;
    pub const PILL_H: f32 = 18.0;
    pub const ICON_X: f32 = 14.0;
    pub const ICON: f32 = 24.0;
    pub const TEXT_X: f32 = ICON_X + ICON + 12.0;
    pub const TEXT_RIGHT: f32 = 14.0;
    pub const TITLE: f32 = 14.0;
    pub const APP: f32 = 12.0;
    pub const TITLE_BOX: f32 = 20.0;
    pub const APP_BOX: f32 = 16.0;
    pub const MIN_MARK: f32 = 20.0;
    pub const CAPTION_ICON: f32 = 20.0;
    pub const CARD_ICON: f32 = 48.0;
    pub const CARD_TITLE: f32 = 18.0;
    pub const PREVIEW_RADIUS: f32 = 8.0;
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
    /// A live DWM thumbnail sits on top of this rectangle: draw its frame and shadow.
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
    pub icons: &'a I,
    pub preview: PreviewContent,
}

struct Formats {
    scale: f32,
    title: IDWriteTextFormat,
    title_sel: IDWriteTextFormat,
    app: IDWriteTextFormat,
    search: IDWriteTextFormat,
    count: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    caption_app: IDWriteTextFormat,
    card_title: IDWriteTextFormat,
    card_note: IDWriteTextFormat,
    letter: IDWriteTextFormat,
    big_letter: IDWriteTextFormat,
}

/// The render target and the resources bound to it.
struct Dev {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    match_brush: ID2D1SolidColorBrush,
}

impl Dev {
    fn new(d2d: &ID2D1Factory) -> windows::core::Result<Dev> {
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
            let brush = target.CreateSolidColorBrush(&white, None)?;
            let match_brush = target.CreateSolidColorBrush(&white, None)?;
            Ok(Dev { target, brush, match_brush })
        }
    }
}

/// Owner of all Direct2D / DirectWrite objects. UI thread only.
pub struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    /// Render target and its resources; created on the first draw of a session
    /// and dropped on hide (see [`Renderer::trim`]).
    dev: Option<Dev>,
    formats: Option<Formats>,
    /// Scratch buffer for one band; dropped while hidden.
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

fn rounded(r: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }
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

    /// Drops per-session memory (render target, band buffer, icon bitmaps);
    /// called on hide. Measured: the software rasteriser behind the render target
    /// holds about 8 MB once it has drawn, and releasing it gives that back.
    pub fn trim(&mut self) {
        self.dev = None;
        self.band = None;
        self.icon_bitmaps.clear();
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

    /// (Re)creates the text formats for a DPI scale. Cheap; only on scale change.
    pub fn set_scale(&mut self, scale: f32) -> windows::core::Result<()> {
        if self.formats.as_ref().is_some_and(|f| f.scale == scale) {
            return Ok(());
        }
        let s = scale;
        let (lead, center, trail) = (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING);
        let (reg, semi) = (DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD);
        self.formats = Some(Formats {
            scale,
            title: self.format(FONT_TEXT, reg, m::TITLE * s, lead, false)?,
            title_sel: self.format(FONT_TEXT, semi, m::TITLE * s, lead, false)?,
            app: self.format(FONT_SMALL, reg, m::APP * s, lead, false)?,
            search: self.format(FONT_TEXT, reg, 14.0 * s, lead, false)?,
            count: self.format(FONT_SMALL, reg, 12.0 * s, trail, false)?,
            glyph: self.format(FONT_ICONS, reg, 14.0 * s, center, false)?,
            caption: self.format(FONT_TEXT, semi, 14.0 * s, lead, false)?,
            caption_app: self.format(FONT_SMALL, reg, 12.0 * s, trail, false)?,
            card_title: self.format(FONT_DISPLAY, semi, m::CARD_TITLE * s, center, true)?,
            card_note: self.format(FONT_SMALL, reg, 12.0 * s, center, false)?,
            letter: self.format(FONT_TEXT, semi, 12.0 * s, center, false)?,
            big_letter: self.format(FONT_DISPLAY, semi, 24.0 * s, center, false)?,
        });
        Ok(())
    }

    /// Draws `damage` (client rectangles) of the scene onto `hdc` (the window's DC).
    pub fn draw<I: IconLookup + ?Sized>(&mut self, hdc: HDC, scene: &Scene<'_, I>, damage: &[Rect]) -> windows::core::Result<()> {
        self.set_scale(scene.scale)?;
        if self.dev.is_none() {
            self.dev = Some(Dev::new(&self.d2d)?);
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
            self.d().target.Clear(Some(&scene.palette.tint));
            let drawn = self.draw_clip(scene, band);
            self.d().target.EndDraw(None, None)?;
            drawn?;
            BitBlt(hdc, band.x, band.y, band.w, band.h, Some(buf_dc), 0, 0, SRCCOPY)
        }
    }

    fn draw_clip<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>, clip: Rect) -> windows::core::Result<()> {
        let l = sc.layout;
        if intersects(clip, l.search) {
            self.draw_search(sc)?;
        }
        if sc.view.rows.is_empty() && intersects(clip, l.list) {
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
        if intersects(clip, l.preview_area) {
            self.draw_preview(sc)?;
        }
        Ok(())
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
            self.d().target.FillRoundedRectangle(&rounded(r, radius), &self.d().brush);
        }
    }

    fn stroke_round(&self, r: D2D_RECT_F, radius: f32, c: Color, width: f32) {
        // SAFETY: as above.
        unsafe {
            self.d().brush.SetColor(&c);
            self.d().target.DrawRoundedRectangle(&rounded(r, radius), &self.d().brush, width, None);
        }
    }

    fn text(&self, s: &str, format: &IDWriteTextFormat, r: D2D_RECT_F, c: Color) {
        let s = utf16(s);
        // SAFETY: live objects; `s` and `r` outlive the call.
        unsafe {
            self.d().brush.SetColor(&c);
            self.d().target.DrawText(&s, format, &r, &self.d().brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Text with matched ranges drawn semibold in the match colour.
    fn text_highlighted(&self, s: &str, ranges: &[std::ops::Range<usize>], format: &IDWriteTextFormat, r: D2D_RECT_F, c: Color, hl: Color)
    -> windows::core::Result<()> {
        if ranges.is_empty() {
            self.text(s, format, r, c);
            return Ok(());
        }
        let (u, map) = utf16_with_map(s);
        // SAFETY: live objects; `u` outlives the layout creation call, ranges are
        // clamped to the string.
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&u, format, (r.right - r.left).max(0.0), (r.bottom - r.top).max(0.0))?;
            self.d().match_brush.SetColor(&hl);
            for rg in ranges {
                let (a, b) = (map[rg.start.min(s.len())], map[rg.end.min(s.len())]);
                if b > a {
                    let tr = DWRITE_TEXT_RANGE { startPosition: a, length: b - a };
                    layout.SetDrawingEffect(&self.d().match_brush, tr)?;
                    layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, tr)?;
                }
            }
            self.d().brush.SetColor(&c);
            self.d().target.DrawTextLayout(Vector2 { x: r.left, y: r.top }, &layout, &self.d().brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        }
        Ok(())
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

    /// App icon (or a quiet placeholder tile with the app's initial until the icon arrives).
    fn draw_icon<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>, app_key: &str, app_name: &str, r: D2D_RECT_F, big: bool)
    -> windows::core::Result<()> {
        if let Some(bmp) = self.icon_bitmap(sc.icons, app_key)? {
            // SAFETY: live bitmap and target; `r` outlives the call.
            unsafe {
                self.d().target.DrawBitmap(&bmp, Some(&r), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
            return Ok(());
        }
        let size = r.right - r.left;
        self.fill_round(r, size * 0.22, sc.palette.card);
        self.stroke_round(r, size * 0.22, sc.palette.stroke, 1.0);
        let letter: String = app_name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
        let f = self.formats.as_ref().expect("formats");
        let fmt = if big { &f.big_letter } else { &f.letter };
        self.text(&letter, fmt, r, sc.palette.text2);
        Ok(())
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
        let x = r.x as f32;
        let (top, h) = (r.y as f32, r.h as f32);
        let typing = !sc.view.query.is_empty();
        // Field background, inset like the rows so edges line up.
        let field = rect_f(x + m::ROW_INSET_X * s, top + 2.0 * s, r.w as f32 - 2.0 * m::ROW_INSET_X * s, h - 6.0 * s);
        self.fill_round(field, m::ROW_RADIUS * s, p.card);
        self.stroke_round(field, m::ROW_RADIUS * s, p.stroke, 1.0);
        if typing {
            // Accent underline, like a focused Windows 11 text box.
            let ul = rect_f(field.left + m::ROW_RADIUS * s * 0.5, field.bottom - 2.0 * s, field.right - field.left - m::ROW_RADIUS * s, 2.0 * s);
            self.fill_round(ul, s, p.accent);
        }
        let mid = (field.top + field.bottom) / 2.0;
        let glyph = rect_f(x + m::ICON_X * s, mid - 10.0 * s, m::ICON * s, 20.0 * s);
        self.text(GLYPH_SEARCH, &f.glyph, glyph, if typing { p.accent } else { p.text3 });
        let count_text = if typing {
            format!("{} of {}", sc.view.rows.len(), sc.view.total)
        } else if sc.view.total == 1 {
            "1 window".to_owned()
        } else {
            format!("{} windows", sc.view.total)
        };
        let count_w = 96.0 * s;
        let right = field.right - 10.0 * s;
        self.text(&count_text, &f.count, rect_f(right - count_w, mid - 10.0 * s, count_w, 20.0 * s), p.text3);
        let text_x = x + m::TEXT_X * s;
        let text_w = (right - count_w - 8.0 * s - text_x).max(0.0);
        let text_r = rect_f(text_x, mid - 10.0 * s, text_w, 20.0 * s);
        if typing {
            self.text(&sc.view.query, &f.search, text_r, p.text1);
            let caret_x = (text_x + self.text_width(&sc.view.query, &self.formats.as_ref().expect("formats").search) + 1.0 * s).min(text_x + text_w);
            self.fill(rect_f(caret_x.round(), mid - 8.0 * s, (1.0 * s).max(1.0).round(), 16.0 * s), p.accent);
        } else {
            self.text("Type to search", &f.search, text_r, p.text3);
        }
        Ok(())
    }

    fn draw_empty_list<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>) -> windows::core::Result<()> {
        let s = sc.scale;
        let l = sc.layout;
        let f = self.formats.as_ref().expect("formats");
        let top = l.search.bottom() as f32 + 12.0 * s;
        let msg = if sc.view.query.is_empty() { "No windows open" } else { "No matching windows" };
        self.text(msg, &f.card_note, rect_f(l.list.x as f32, top, l.list.w as f32, 24.0 * s), sc.palette.text2);
        Ok(())
    }

    fn draw_row<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>, row: &Row, r: Rect, selected: bool) -> windows::core::Result<()> {
        let (s, p) = (sc.scale, sc.palette);
        let (x, y, w, h) = (r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        if selected {
            let bg = rect_f(x + m::ROW_INSET_X * s, y + m::ROW_INSET_Y * s, w - 2.0 * m::ROW_INSET_X * s, h - 2.0 * m::ROW_INSET_Y * s);
            self.fill_round(bg, m::ROW_RADIUS * s, p.selection);
            let pill_h = (m::PILL_H * s).min(h - 8.0 * s);
            let pill = rect_f(bg.left, y + (h - pill_h) / 2.0, m::PILL_W * s, pill_h);
            self.fill_round(pill, m::PILL_W * s / 2.0, p.accent);
        }
        let icon_size = (m::ICON * s).round();
        let icon = rect_f((x + m::ICON_X * s).round(), (y + (h - icon_size) / 2.0).round(), icon_size, icon_size);
        self.draw_icon(sc, &row.app_key, &row.app_name, icon, false)?;

        let text_x = x + m::TEXT_X * s;
        let mark_w = if row.minimized { m::MIN_MARK * s } else { 0.0 };
        let text_w = (x + w - m::TEXT_RIGHT * s - mark_w - text_x).max(0.0);
        let block = (m::TITLE_BOX + m::APP_BOX) * s;
        let top = y + (h - block) / 2.0;
        let title_c = if row.minimized && !selected { p.text2 } else { p.text1 };
        let f = self.formats.as_ref().expect("formats");
        let title_fmt = if selected { f.title_sel.clone() } else { f.title.clone() };
        let app_fmt = f.app.clone();
        let title = if row.title.is_empty() { &row.app_name } else { &row.title };
        self.text_highlighted(title, &row.title_matches, &title_fmt, rect_f(text_x, top, text_w, m::TITLE_BOX * s), title_c, p.match_text)?;
        self.text_highlighted(&row.app_name, &row.app_matches, &app_fmt, rect_f(text_x, top + m::TITLE_BOX * s, text_w, m::APP_BOX * s), p.text2, p.match_text)?;
        if row.minimized {
            let f = self.formats.as_ref().expect("formats");
            let mr = rect_f(x + w - m::TEXT_RIGHT * s - mark_w, y + (h - 20.0 * s) / 2.0, mark_w, 20.0 * s);
            self.text(GLYPH_MINIMIZED, &f.glyph, mr, p.text3);
        }
        Ok(())
    }

    fn draw_preview<I: IconLookup + ?Sized>(&mut self, sc: &Scene<'_, I>) -> windows::core::Result<()> {
        let (s, p) = (sc.scale, sc.palette);
        let area = sc.layout.preview_area;
        let Some(sel) = sc.view.selected.and_then(|i| sc.view.rows.get(i)) else { return Ok(()) };

        // Caption strip: icon, title, app name.
        let inset = dip::PREVIEW_INSET * s;
        let cap_h = dip::CAPTION_H * s;
        let ci = (m::CAPTION_ICON * s).round();
        let cy = area.y as f32 + (cap_h - ci) / 2.0;
        let cx = area.x as f32 + inset;
        self.draw_icon(sc, &sel.app_key, &sel.app_name, rect_f(cx.round(), cy.round(), ci, ci), false)?;
        let f = self.formats.as_ref().expect("formats");
        let (caption, caption_app) = (f.caption.clone(), f.caption_app.clone());
        let right = area.right() as f32 - inset;
        let app_w = (self.text_width(&sel.app_name, &caption_app) + 2.0 * s).min((right - cx) * 0.4);
        let title_x = cx + ci + 10.0 * s;
        let title_w = (right - app_w - 16.0 * s - title_x).max(0.0);
        let row_r = |x: f32, w: f32| rect_f(x, area.y as f32, w, cap_h);
        let title = if sel.title.is_empty() { &sel.app_name } else { &sel.title };
        self.text(title, &caption, row_r(title_x, title_w), p.text1);
        self.text(&sel.app_name, &caption_app, row_r(right - app_w, app_w), p.text2);

        let bx = preview_box(area, s);
        match sc.preview {
            PreviewContent::Nothing => {}
            PreviewContent::Live(t) => {
                // Soft shadow: a few expanding low-alpha rounded rects, then a hairline frame.
                let radius = m::PREVIEW_RADIUS * s;
                for k in 1..=4 {
                    let e = k as f32 * s;
                    let r = D2D_RECT_F { left: t.x as f32 - e, top: t.y as f32 - e + s, right: t.right() as f32 + e, bottom: t.bottom() as f32 + e + s };
                    self.fill_round(r, radius + e, p.shadow);
                }
                let fr = D2D_RECT_F { left: t.x as f32 - 0.5, top: t.y as f32 - 0.5, right: t.right() as f32 + 0.5, bottom: t.bottom() as f32 + 0.5 };
                self.fill_round(fr, 2.0 * s, p.tint);
                self.stroke_round(fr, 2.0 * s, p.stroke, 1.0);
            }
            PreviewContent::Minimized | PreviewContent::Unavailable => {
                let card = rf(bx);
                let radius = m::PREVIEW_RADIUS * s;
                self.fill_round(card, radius, p.card);
                self.stroke_round(card, radius, p.stroke, 1.0);
                let icon = (m::CARD_ICON * s).round();
                let mid_x = (card.left + card.right) / 2.0;
                let mid_y = (card.top + card.bottom) / 2.0;
                let top = mid_y - (icon + 12.0 * s + 52.0 * s + 20.0 * s) / 2.0;
                self.draw_icon(sc, &sel.app_key, &sel.app_name, rect_f((mid_x - icon / 2.0).round(), top.round(), icon, icon), true)?;
                let tw = ((card.right - card.left) * 0.8).min(560.0 * s);
                let f = self.formats.as_ref().expect("formats");
                let (card_title, card_note) = (f.card_title.clone(), f.card_note.clone());
                self.text(title, &card_title, rect_f(mid_x - tw / 2.0, top + icon + 12.0 * s, tw, 52.0 * s), p.text1);
                let note = if sc.preview == PreviewContent::Minimized { "Minimized" } else { "No live preview" };
                self.text(note, &card_note, rect_f(mid_x - tw / 2.0, top + icon + 64.0 * s, tw, 20.0 * s), p.text2);
            }
        }
        Ok(())
    }

    /// Exposed for the measurement harness: the factory, to build the rejected
    /// alternative path with the same objects.
    pub fn factory(&self) -> &ID2D1Factory {
        &self.d2d
    }
}
