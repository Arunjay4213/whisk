//! Mica / acrylic backdrop, dark/light frame colours and rounded corners via DWM
//! attributes, plus the colour palette derived from the system theme and accent
//! colour. Owner: ui.
//!
//! The window is a borderless popup whose whole client area is "sheet of glass"
//! (`DwmExtendFrameIntoClientArea(-1)`), so every pixel we paint with alpha < 1
//! lets the DWM system backdrop (acrylic, `DWMSBT_TRANSIENTWINDOW`) show through.
//! DWM does the blur in its own process; it costs this process nothing.

use whisk_core::config::Theme;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmGetColorizationColor, DwmSetWindowAttribute,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::MARGINS;
use windows::core::{BOOL, PCWSTR, w};

/// Straight (non-premultiplied) RGBA colour, 0..1.
pub type Color = D2D1_COLOR_F;

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

/// Whether the DWM backdrop is used, decided from the user's
/// "Transparency effects" setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
    /// Acrylic behind a translucent tint.
    Acrylic,
    /// Transparency effects are off: opaque tint, no backdrop.
    Solid,
}

/// Every colour the renderer uses, resolved for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub material: Material,
    /// Base fill painted over the backdrop.
    pub tint: Color,
    /// Selection fill (accent-tinted) and the accent itself (pill, caret, highlights).
    pub selection: Color,
    pub accent: Color,
    /// Text on the accent-tinted highlight of matched characters.
    pub match_text: Color,
    pub text1: Color,
    pub text2: Color,
    pub text3: Color,
    /// Hairlines: separators and frames.
    pub stroke: Color,
    /// Cards (minimised placeholder, icon placeholder, search field).
    pub card: Color,
    /// Shadow under the live preview.
    pub shadow: Color,
}

impl Palette {
    /// Reads the current system theme, accent colour and transparency setting.
    pub fn load(theme: Theme) -> Palette {
        let dark = match theme {
            Theme::Dark => true,
            Theme::Light => false,
            Theme::Auto => read_dword(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"), w!("AppsUseLightTheme")) == Some(0),
        };
        let transparency =
            read_dword(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"), w!("EnableTransparency")) != Some(0);
        let material = if transparency { Material::Acrylic } else { Material::Solid };
        let accents = accent_palette();
        Palette::build(dark, material, accents)
    }

    /// Pure palette construction (accent shades: [light3, light2, light1, base, dark1, dark2, dark3]).
    pub fn build(dark: bool, material: Material, accents: [(u8, u8, u8); 7]) -> Palette {
        let pick = |(r, g, b): (u8, u8, u8), a: f32| rgba(r, g, b, a);
        // Windows 11 uses the lighter shades on dark surfaces and the darker ones on light.
        let accent_rgb = if dark { accents[1] } else { accents[4] };
        let solid = material == Material::Solid;
        if dark {
            Palette {
                dark,
                material,
                tint: if solid { rgba(0x20, 0x20, 0x20, 1.0) } else { rgba(0x1c, 0x1c, 0x1c, 0.72) },
                selection: pick(accent_rgb, 0.20),
                accent: pick(accent_rgb, 1.0),
                match_text: pick(accents[0], 1.0),
                text1: rgba(0xff, 0xff, 0xff, 1.0),
                text2: rgba(0xff, 0xff, 0xff, 0.70),
                text3: rgba(0xff, 0xff, 0xff, 0.48),
                stroke: rgba(0xff, 0xff, 0xff, 0.09),
                card: rgba(0xff, 0xff, 0xff, 0.05),
                shadow: rgba(0, 0, 0, 0.10),
            }
        } else {
            Palette {
                dark,
                material,
                tint: if solid { rgba(0xf3, 0xf3, 0xf3, 1.0) } else { rgba(0xf6, 0xf6, 0xf6, 0.74) },
                selection: pick(accent_rgb, 0.14),
                accent: pick(accent_rgb, 1.0),
                match_text: pick(accents[5], 1.0),
                text1: rgba(0, 0, 0, 0.90),
                text2: rgba(0, 0, 0, 0.62),
                text3: rgba(0, 0, 0, 0.45),
                stroke: rgba(0, 0, 0, 0.08),
                card: rgba(0xff, 0xff, 0xff, 0.60),
                shadow: rgba(0, 0, 0, 0.06),
            }
        }
    }
}

/// Applies the DWM attributes once at creation and again when the theme changes.
pub fn apply(hwnd: HWND, palette: &Palette) {
    let dark = BOOL::from(palette.dark);
    let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    let backdrop: DWM_SYSTEMBACKDROP_TYPE = match palette.material {
        Material::Acrylic => DWMSBT_TRANSIENTWINDOW,
        Material::Solid => DWMSBT_NONE,
    };
    let no_transitions = BOOL::from(true);
    // The whole client area is glass, so alpha in our pixels reveals the backdrop.
    // Negative margins mean "the entire window".
    let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
    // SAFETY: hwnd is our own window; each attribute pointer refers to a local of
    // exactly the size passed, valid for the duration of the call. Failures (older
    // builds without the attribute) are harmless and ignored.
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &no_transitions as *const _ as _, 4);
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

fn read_dword(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut v: u32 = 0;
    let mut size = 4u32;
    // SAFETY: v and size are live locals; RegGetValueW writes at most `size` bytes.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, path, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as _), Some(&mut size))
    };
    r.is_ok().then_some(v)
}

/// Accent shades from `Explorer\Accent\AccentPalette` (8 RGBA entries, the 7 we
/// use are light3..dark3), falling back to the DWM colourisation colour.
fn accent_palette() -> [(u8, u8, u8); 7] {
    let mut buf = [0u8; 32];
    let mut size = 32u32;
    // SAFETY: buf/size are live locals; RegGetValueW writes at most `size` bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut size),
        )
    };
    if r.is_ok() && size >= 28 {
        let mut out = [(0, 0, 0); 7];
        for (i, o) in out.iter_mut().enumerate() {
            *o = (buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2]);
        }
        return out;
    }
    let mut argb = 0u32;
    let mut opaque = BOOL::default();
    // SAFETY: out-pointers to live locals.
    let base = if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.is_ok() {
        ((argb >> 16) as u8, (argb >> 8) as u8, argb as u8)
    } else {
        (0x00, 0x78, 0xd4) // Windows default blue
    };
    let mix = |c: (u8, u8, u8), t: (u8, u8, u8), f: f32| {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f).round() as u8;
        (m(c.0, t.0), m(c.1, t.1), m(c.2, t.2))
    };
    let white = (255, 255, 255);
    let black = (0, 0, 0);
    [
        mix(base, white, 0.75),
        mix(base, white, 0.5),
        mix(base, white, 0.25),
        base,
        mix(base, black, 0.2),
        mix(base, black, 0.4),
        mix(base, black, 0.6),
    ]
}
