//! The panel's material (frosted glass or solid), its rounded corners, and the
//! colour palette derived from the theme, the accent colour and the system's
//! transparency, high-contrast and battery-saver settings. Owner: ui.
//!
//! Glass: the switcher never activates (`WS_EX_NOACTIVATE`), and the DWM system
//! backdrops (`DWMWA_SYSTEMBACKDROP_TYPE`, acrylic or mica) are only composed for
//! the active window; an inactive window gets their solid fallback colour.
//! Measured on the target laptop: with `DWMSBT_TRANSIENTWINDOW` the panel was a
//! flat (43,43,43) over a white page and over a red window alike.
//! The composition accent (`SetWindowCompositionAttribute` with
//! `ACCENT_ENABLE_ACRYLICBLURBEHIND`) blurs whatever is behind the window
//! whether or not it is active, and it lets our own per-pixel alpha decide how
//! much of the blur shows. So the accent gets no tint of its own and
//! the renderer paints the tint itself: thin at the panel edge, denser behind
//! text. DWM does the blur in its own process; it costs this process nothing.
//! The accent API is undocumented but has been stable since Windows 10 1803 and
//! is what Windows' own shell surfaces use; if the call is missing or fails, the
//! palette falls back to the solid material.

use std::ffi::c_void;

use whisk_core::config::Theme;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_NONE, DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmGetColorizationColor, DwmSetWindowAttribute,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
use windows::core::{BOOL, PCWSTR, s, w};

/// Straight (non-premultiplied) RGBA colour, 0..1.
pub type Color = D2D1_COLOR_F;

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

/// How the panel's background is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
    /// Translucent: DWM blurs the desktop behind the window (accent acrylic)
    /// and our pixels add a light tint, edge highlight and sheen.
    Glass,
    /// Opaque panel: the dark and light themes, and the glass theme's fallback
    /// when transparency effects are off, high contrast is on or battery saver
    /// is active.
    Solid,
}

/// Why glass fell back to solid, for the log and the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolidReason {
    /// The theme asks for a solid panel.
    Theme,
    TransparencyOff,
    HighContrast,
    BatterySaver,
}

/// Every colour the renderer uses, resolved for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub material: Material,
    /// Base fill of the whole panel (over the blur when glass).
    pub tint: Color,
    /// Nested surfaces (the list column, the search field, the preview frame):
    /// painted over `tint`, a little denser so text stays legible.
    pub surface: Color,
    /// The search field, nested inside the list surface.
    pub field: Color,
    /// 1 px outline just outside the edge highlight, so the panel keeps a
    /// visible boundary over backdrops of its own tone (light glass on a white page).
    pub outline: Color,
    /// Panel edge highlight: brightest at the top-left, fading to `edge_end`.
    pub edge: Color,
    pub edge_end: Color,
    /// Specular sheen at the top of the panel (fades to transparent).
    pub sheen: Color,
    /// Selected row: a lighter glass pill, tinted by the accent colour.
    pub selection: Color,
    /// 1 px bright top edge of the selection pill.
    pub selection_edge: Color,
    /// Soft shadow under the selection pill and the preview.
    pub shadow: Color,
    /// The accent itself (caret, selection marker, focused field underline).
    pub accent: Color,
    /// Matched characters of a search.
    pub match_text: Color,
    pub text1: Color,
    pub text2: Color,
    pub text3: Color,
    /// Subtle shadow drawn under text on glass (transparent when solid).
    pub text_shadow: Color,
    /// Hairlines: separators and frames.
    pub stroke: Color,
    /// Cards (minimised placeholder, icon badge).
    pub card: Color,
    /// DWM border colour of the preview host window (a COLORREF, 0x00BBGGRR).
    pub preview_border: u32,
    /// The accent shades this palette was built from.
    pub accents: [(u8, u8, u8); 7],
}

/// The user's system settings that pick the material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemLook {
    pub apps_dark: bool,
    pub transparency: bool,
    pub high_contrast: bool,
    pub battery_saver: bool,
}

impl SystemLook {
    pub fn read() -> SystemLook {
        let personalize = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let apps_dark = read_dword(personalize, w!("AppsUseLightTheme")) == Some(0);
        let transparency = read_dword(personalize, w!("EnableTransparency")) != Some(0);
        let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
        // SAFETY: `hc` is a live HIGHCONTRASTW whose size is in cbSize, as SPI_GETHIGHCONTRAST requires.
        let high_contrast = unsafe {
            SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some(&mut hc as *mut _ as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
        }
        .is_ok()
            && (hc.dwFlags & HCF_HIGHCONTRASTON) == HCF_HIGHCONTRASTON;
        let mut ps = SYSTEM_POWER_STATUS::default();
        // SAFETY: out-pointer to a live local.
        let battery_saver = unsafe { GetSystemPowerStatus(&mut ps) }.is_ok() && ps.SystemStatusFlag & 1 == 1;
        SystemLook { apps_dark, transparency, high_contrast, battery_saver }
    }
}

/// Material and tone for a theme under the given system settings (pure).
pub fn resolve(theme: Theme, sys: SystemLook) -> (bool, Material, SolidReason) {
    let dark = match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::Glass | Theme::Auto => sys.apps_dark,
    };
    let (material, reason) = match theme {
        Theme::Glass if sys.high_contrast => (Material::Solid, SolidReason::HighContrast),
        Theme::Glass if !sys.transparency => (Material::Solid, SolidReason::TransparencyOff),
        Theme::Glass if sys.battery_saver => (Material::Solid, SolidReason::BatterySaver),
        Theme::Glass => (Material::Glass, SolidReason::Theme),
        _ => (Material::Solid, SolidReason::Theme),
    };
    (dark, material, reason)
}

impl Palette {
    /// Reads the current system theme, accent colour and transparency setting.
    pub fn load(theme: Theme) -> Palette {
        let (dark, material, _) = resolve(theme, SystemLook::read());
        Palette::build(dark, material, accent_palette())
    }

    /// The same tone and accent with another material (glass falls back to solid).
    pub fn with_material(&self, material: Material) -> Palette {
        Palette::build(self.dark, material, self.accents)
    }

    /// Pure palette construction (accent shades: [light3, light2, light1, base, dark1, dark2, dark3]).
    ///
    /// Glass values were chosen by measuring contrast in screenshots over a
    /// white page, a saturated red window, a dark window and a busy pattern
    /// (numbers in docs/ARCHITECTURE.md): the list surface ends up at about 60 %
    /// tint where the text sits, the panel edge at about 40 %.
    pub fn build(dark: bool, material: Material, accents: [(u8, u8, u8); 7]) -> Palette {
        let pick = |(r, g, b): (u8, u8, u8), a: f32| rgba(r, g, b, a);
        // Windows 11 uses the lighter shades on dark surfaces and the darker ones on light.
        let accent_rgb = if dark { accents[1] } else { accents[4] };
        let glass = material == Material::Glass;
        let clear = rgba(0, 0, 0, 0.0);
        match (dark, glass) {
            (true, true) => Palette {
                dark,
                material,
                tint: rgba(0x14, 0x16, 0x1c, 0.40),
                surface: rgba(0x0c, 0x0d, 0x12, 0.34),
                field: rgba(0xff, 0xff, 0xff, 0.07),
                outline: rgba(0, 0, 0, 0.28),
                edge: rgba(0xff, 0xff, 0xff, 0.55),
                edge_end: rgba(0xff, 0xff, 0xff, 0.10),
                sheen: rgba(0xff, 0xff, 0xff, 0.07),
                selection: pick(mix(accent_rgb, (0xff, 0xff, 0xff), 0.55), 0.20),
                selection_edge: rgba(0xff, 0xff, 0xff, 0.30),
                shadow: rgba(0, 0, 0, 0.16),
                accent: pick(accent_rgb, 1.0),
                match_text: pick(accents[1], 1.0),
                text1: rgba(0xff, 0xff, 0xff, 1.0),
                text2: rgba(0xff, 0xff, 0xff, 0.80),
                text3: rgba(0xff, 0xff, 0xff, 0.64),
                text_shadow: rgba(0, 0, 0, 0.35),
                stroke: rgba(0xff, 0xff, 0xff, 0.14),
                card: rgba(0xff, 0xff, 0xff, 0.08),
                preview_border: 0x0050_4c4a,
                accents,
            },
            (false, true) => Palette {
                dark,
                material,
                tint: rgba(0xf6, 0xf6, 0xf9, 0.50),
                surface: rgba(0xff, 0xff, 0xff, 0.46),
                field: rgba(0xff, 0xff, 0xff, 0.60),
                outline: rgba(0, 0, 0, 0.14),
                edge: rgba(0xff, 0xff, 0xff, 0.95),
                edge_end: rgba(0xff, 0xff, 0xff, 0.30),
                sheen: rgba(0xff, 0xff, 0xff, 0.22),
                selection: pick(mix(accent_rgb, (0xff, 0xff, 0xff), 0.80), 0.70),
                selection_edge: rgba(0xff, 0xff, 0xff, 0.95),
                shadow: rgba(0, 0, 0, 0.10),
                accent: pick(accent_rgb, 1.0),
                match_text: pick(accents[4], 1.0),
                text1: rgba(0, 0, 0, 0.92),
                text2: rgba(0, 0, 0, 0.70),
                text3: rgba(0, 0, 0, 0.56),
                text_shadow: rgba(0xff, 0xff, 0xff, 0.35),
                stroke: rgba(0, 0, 0, 0.10),
                card: rgba(0xff, 0xff, 0xff, 0.55),
                preview_border: 0x00d8_d4d2,
                accents,
            },
            (true, false) => Palette {
                dark,
                material,
                tint: rgba(0x20, 0x20, 0x20, 1.0),
                surface: rgba(0xff, 0xff, 0xff, 0.025),
                field: rgba(0xff, 0xff, 0xff, 0.06),
                outline: rgba(0, 0, 0, 0.30),
                edge: rgba(0xff, 0xff, 0xff, 0.16),
                edge_end: rgba(0xff, 0xff, 0xff, 0.05),
                sheen: clear,
                selection: pick(mix(accent_rgb, (0xff, 0xff, 0xff), 0.35), 0.16),
                selection_edge: rgba(0xff, 0xff, 0xff, 0.10),
                shadow: rgba(0, 0, 0, 0.14),
                accent: pick(accent_rgb, 1.0),
                match_text: pick(accents[1], 1.0),
                text1: rgba(0xff, 0xff, 0xff, 1.0),
                text2: rgba(0xff, 0xff, 0xff, 0.78),
                text3: rgba(0xff, 0xff, 0xff, 0.60),
                text_shadow: clear,
                stroke: rgba(0xff, 0xff, 0xff, 0.09),
                card: rgba(0xff, 0xff, 0xff, 0.05),
                preview_border: 0x0040_4040,
                accents,
            },
            (false, false) => Palette {
                dark,
                material,
                tint: rgba(0xf3, 0xf3, 0xf3, 1.0),
                surface: rgba(0xff, 0xff, 0xff, 0.45),
                field: rgba(0xff, 0xff, 0xff, 0.85),
                outline: rgba(0, 0, 0, 0.14),
                edge: rgba(0xff, 0xff, 0xff, 0.90),
                edge_end: rgba(0xff, 0xff, 0xff, 0.30),
                sheen: clear,
                selection: pick(mix(accent_rgb, (0xff, 0xff, 0xff), 0.75), 0.55),
                selection_edge: rgba(0xff, 0xff, 0xff, 0.80),
                shadow: rgba(0, 0, 0, 0.07),
                accent: pick(accent_rgb, 1.0),
                match_text: pick(accents[4], 1.0),
                text1: rgba(0, 0, 0, 0.90),
                text2: rgba(0, 0, 0, 0.66),
                text3: rgba(0, 0, 0, 0.54),
                text_shadow: clear,
                stroke: rgba(0, 0, 0, 0.08),
                card: rgba(0xff, 0xff, 0xff, 0.60),
                preview_border: 0x00dc_dcdc,
                accents,
            },
        }
    }
}

fn mix(c: (u8, u8, u8), t: (u8, u8, u8), f: f32) -> (u8, u8, u8) {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f).round() as u8;
    (m(c.0, t.0), m(c.1, t.1), m(c.2, t.2))
}

// Undocumented composition accent (user32!SetWindowCompositionAttribute).
const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    /// 0xAABBGGRR.
    gradient: u32,
    animation: u32,
}

#[repr(C)]
struct CompositionData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

type SetWca = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;

/// Turns the accent blur on (glass) or off (solid). Returns whether the call
/// succeeded.
fn set_accent(hwnd: HWND, material: Material) -> bool {
    let mut policy = match material {
        // No accent flags: the plain blur with no tint of its own. Measured on
        // the target laptop over a white page: with ACCENT_FLAG_GRADIENT (2) the
        // blur layer came out nearly black for every gradient alpha from 0x01 to
        // 0x30 ((26,27,30) behind a 40 % dark tint), while flags 0 showed the
        // blurred page as it is ((94,95,98) behind the same tint). Our pixels do
        // all the tinting, so the list column can be denser than the panel edge.
        Material::Glass => AccentPolicy { state: ACCENT_ENABLE_ACRYLICBLURBEHIND, flags: 0, gradient: 0, animation: 0 },
        Material::Solid => AccentPolicy { state: ACCENT_DISABLED, flags: 0, gradient: 0, animation: 0 },
    };
    let mut data = CompositionData { attribute: WCA_ACCENT_POLICY, data: &mut policy as *mut _ as *mut c_void, size: size_of::<AccentPolicy>() };
    // SAFETY: user32 is loaded in every GUI process; the export, when present,
    // has the signature above (stable since Windows 10). `data` and `policy`
    // are live locals for the duration of the call.
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return false };
        let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return false };
        let f: SetWca = std::mem::transmute(f);
        f(hwnd, &mut data).as_bool()
    }
}

/// Applies the DWM attributes once at creation and again when the theme
/// changes. Returns the material actually in effect (glass falls back to
/// solid if the accent call fails).
pub fn apply(hwnd: HWND, palette: &Palette) -> Material {
    let dark = BOOL::from(palette.dark);
    let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    // The DWM system backdrop is never used: it only works for active windows.
    let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_NONE;
    let no_transitions = BOOL::from(true);
    // DWM's 1 px window border would sit outside our own edge highlight; drop it.
    let border: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
    // The whole client area is glass, so alpha in our pixels reveals the blur.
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
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as _, 4);
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
    match palette.material {
        Material::Glass if set_accent(hwnd, Material::Glass) => Material::Glass,
        Material::Glass => Material::Solid,
        Material::Solid => {
            set_accent(hwnd, Material::Solid);
            Material::Solid
        }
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
