//! User configuration. Types FROZEN; owner: shell (core added `switcher_config`).
//!
//! Read from `%APPDATA%\Whisk\config.toml`. The file format is a flat TOML
//! subset (`key = value` lines, `#` comments, strings, integers, booleans).
//! Parsing is tolerant: a bad or unknown entry produces a [`ConfigWarning`]
//! and keeps the default, so a typo never stops Whisk from starting.
//! No external TOML crate: the subset parser lives here to keep the exe small.

use crate::keyfilter::{self, KeyFilterConfig};
use crate::layout::LayoutMetrics;
use crate::switcher::SwitcherConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    /// Translucent frosted glass over a strong blur of the desktop (default).
    /// Its tint follows the Windows app theme; it falls back to the solid
    /// panel when transparency effects are off or high contrast is on.
    Glass,
    /// Solid panel that follows the Windows app theme (`AppsUseLightTheme`).
    Auto,
    Dark,
    Light,
}

/// Which monitor the switcher appears on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorChoice {
    /// Monitor containing the mouse cursor.
    Cursor,
    /// Monitor of the foreground window.
    Foreground,
    /// Primary monitor.
    Primary,
}

/// Extra close key (Delete always closes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseKey {
    /// `close_key = "q"` (default).
    Q,
    /// `close_key = "delete"`: only Delete closes, Q types into the filter.
    DeleteOnly,
}

/// Key that cycles windows of the selected app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameAppKey {
    /// `same_app_key = "backtick"` (default; VK_OEM_3).
    Backtick,
    /// `same_app_key = "vk:0xNN"` for non-US layouts.
    Vk(u16),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Delay between Alt+Tab and the switcher becoming visible. 0 = instant.
    /// A quick tap inside the delay still switches (see switcher).
    pub show_delay_ms: u32,
    pub theme: Theme,
    pub monitor: MonitorChoice,
    /// Width of the list column, DIPs.
    pub list_width: u32,
    /// Height of one row, DIPs.
    pub row_height: u32,
    /// Rows shown before scrolling.
    pub max_rows: u32,
    /// Overall size of the switcher (text, icons, rows, preview), percent.
    /// Multiplies the monitor's DPI scale; 100 = the normal size.
    pub size_percent: u32,
    /// Text size relative to the rest of the switcher, percent. 100 = normal.
    pub text_percent: u32,
    /// Fade/slide animations.
    pub animation: bool,
    pub close_key: CloseKey,
    pub same_app_key: SameAppKey,
    /// While typing, also list installed apps that have no open window, after
    /// the matching windows; Enter or a click starts the app.
    pub launch_apps: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            show_delay_ms: 0,
            theme: Theme::Glass,
            monitor: MonitorChoice::Foreground,
            list_width: 360,
            row_height: 44,
            max_rows: 12,
            size_percent: 100,
            text_percent: 100,
            animation: true,
            close_key: CloseKey::Q,
            same_app_key: SameAppKey::Backtick,
            launch_apps: true,
        }
    }
}

/// A problem found while parsing; the affected key keeps its default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigWarning {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

/// Parses config text. Never fails; problems become warnings.
///
/// Same as [`parse_onto`] with [`Config::default`] as the fallback.
pub fn parse(text: &str) -> (Config, Vec<ConfigWarning>) {
    parse_onto(text, &Config::default())
}

/// Parses config text for a reload.
///
/// The file is the whole truth: a key that is absent gets its default.
/// A key whose value is invalid keeps its value from `last_good` instead, so a
/// typo made while editing a running Whisk never silently resets a setting.
/// `ConfigWarning::line` is 1-based; line 0 means the whole file.
pub fn parse_onto(text: &str, last_good: &Config) -> (Config, Vec<ConfigWarning>) {
    let mut cfg = Config::default();
    let mut warnings = Vec::new();
    let mut seen: [usize; KEYS.len()] = [0; KEYS.len()];
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (idx, raw) in text.lines().enumerate() {
        let line = idx + 1;
        let mut warn = |message: String| warnings.push(ConfigWarning { line, message });
        let content = strip_comment(raw).trim();
        if content.is_empty() {
            continue;
        }
        if content.starts_with('[') {
            warn(format!("sections like {content} are not used by Whisk; the line is ignored"));
            continue;
        }
        let Some((key, value)) = content.split_once('=') else {
            warn(format!("expected `key = value`, found `{content}`; the line is ignored"));
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let Some(k) = KEYS.iter().position(|k| *k == key) else {
            let hint = match suggest(key) {
                Some(s) => format!(" (did you mean `{s}`?)"),
                None => String::new(),
            };
            warn(format!("unknown setting `{key}`{hint}; the line is ignored"));
            continue;
        };
        if seen[k] != 0 {
            warn(format!("`{key}` is also set on line {}; this later line wins", seen[k]));
        }
        seen[k] = line;
        if let Err(problem) = apply(&mut cfg, key, value) {
            copy_field(&mut cfg, last_good, key);
            let kept = describe_field(last_good, key);
            warn(format!("`{key}`: {problem}; keeping {kept}"));
        }
    }
    (cfg, warnings)
}

/// Every accepted key, in file order.
pub const KEYS: [&str; 12] = [
    "show_delay_ms",
    "theme",
    "monitor",
    "list_width",
    "row_height",
    "max_rows",
    "size_percent",
    "text_percent",
    "animation",
    "close_key",
    "same_app_key",
    "launch_apps",
];

/// Inclusive ranges for the numeric settings.
pub const SHOW_DELAY_RANGE: (u32, u32) = (0, 2000);
pub const LIST_WIDTH_RANGE: (u32, u32) = (200, 1000);
pub const ROW_HEIGHT_RANGE: (u32, u32) = (28, 96);
pub const MAX_ROWS_RANGE: (u32, u32) = (3, 40);
pub const SIZE_PERCENT_RANGE: (u32, u32) = (50, 200);
pub const TEXT_PERCENT_RANGE: (u32, u32) = (60, 160);

/// Removes a trailing `# comment` that is not inside a quoted string.
fn strip_comment(line: &str) -> &str {
    let mut in_string: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (in_string, c) {
            (None, '#') => return &line[..i],
            (None, '"' | '\'') => in_string = Some(c),
            (Some(q), c) if c == q => in_string = None,
            _ => {}
        }
    }
    line
}

/// Closest known key within edit distance 2.
fn suggest(key: &str) -> Option<&'static str> {
    let key = key.to_ascii_lowercase();
    KEYS.iter().map(|k| (edit_distance(&key, k), *k)).filter(|(d, _)| *d <= 2).min_by_key(|(d, _)| *d).map(|(_, k)| k)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != *cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// A word value: `"dark"`, `'dark'` or bare `dark`, lowercased.
fn word(value: &str) -> Result<String, String> {
    let inner = match value.as_bytes() {
        [b'"', .., b'"'] | [b'\'', .., b'\''] if value.len() >= 2 => &value[1..value.len() - 1],
        _ if value.contains(['"', '\'']) => return Err(format!("unbalanced quotes in {value}")),
        _ => value,
    };
    if inner.trim().is_empty() {
        return Err("the value is empty".into());
    }
    Ok(inner.trim().to_ascii_lowercase())
}

fn integer(value: &str, (lo, hi): (u32, u32)) -> Result<u32, String> {
    let digits: String = value.chars().filter(|c| *c != '_').collect();
    let n: u32 = digits.parse().map_err(|_| format!("`{value}` is not a whole number"))?;
    if n < lo || n > hi {
        return Err(format!("{n} is outside {lo}..={hi}"));
    }
    Ok(n)
}

fn boolean(value: &str) -> Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("`{value}` is not true or false")),
    }
}

fn choice<T: Copy>(value: &str, options: &[(&str, T)]) -> Result<T, String> {
    let w = word(value)?;
    options.iter().find(|(name, _)| *name == w).map(|(_, v)| *v).ok_or_else(|| {
        let names: Vec<String> = options.iter().map(|(n, _)| format!("\"{n}\"")).collect();
        format!("`{w}` is not one of {}", names.join(", "))
    })
}

/// Keys that cannot cycle same-app windows because the switcher or the OS needs them.
fn reserved_vk(v: u16) -> bool {
    use keyfilter::vk;
    matches!(
        v,
        vk::BACK | vk::TAB | vk::RETURN | vk::ESCAPE | vk::SPACE | vk::DELETE | vk::SHIFT | vk::CONTROL | vk::MENU
            | vk::LWIN | vk::RWIN | vk::LSHIFT..=vk::RMENU | vk::END..=vk::DOWN
    )
}

fn same_app(value: &str) -> Result<SameAppKey, String> {
    let w = word(value)?;
    if w == "backtick" {
        return Ok(SameAppKey::Backtick);
    }
    let Some(hex) = w.strip_prefix("vk:") else {
        return Err(format!("`{w}` is not \"backtick\" or \"vk:0xNN\""));
    };
    let hex = hex.strip_prefix("0x").ok_or_else(|| format!("`{w}`: write the key code as hex, like \"vk:0xC0\""))?;
    let v = u16::from_str_radix(hex, 16).map_err(|_| format!("`{w}` is not a hex key code"))?;
    if !(0x01..=0xFE).contains(&v) {
        return Err(format!("0x{v:02X} is not a virtual-key code (0x01..=0xFE)"));
    }
    if reserved_vk(v) {
        return Err(format!("0x{v:02X} is a modifier or a key the switcher already uses"));
    }
    Ok(SameAppKey::Vk(v))
}

fn apply(cfg: &mut Config, key: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("the value is missing".into());
    }
    match key {
        "show_delay_ms" => cfg.show_delay_ms = integer(value, SHOW_DELAY_RANGE)?,
        "theme" => cfg.theme = choice(value, &[("glass", Theme::Glass), ("auto", Theme::Auto), ("dark", Theme::Dark), ("light", Theme::Light)])?,
        "monitor" => {
            cfg.monitor = choice(
                value,
                &[
                    ("cursor", MonitorChoice::Cursor),
                    ("foreground", MonitorChoice::Foreground),
                    ("primary", MonitorChoice::Primary),
                ],
            )?
        }
        "list_width" => cfg.list_width = integer(value, LIST_WIDTH_RANGE)?,
        "row_height" => cfg.row_height = integer(value, ROW_HEIGHT_RANGE)?,
        "max_rows" => cfg.max_rows = integer(value, MAX_ROWS_RANGE)?,
        "size_percent" => cfg.size_percent = integer(value, SIZE_PERCENT_RANGE)?,
        "text_percent" => cfg.text_percent = integer(value, TEXT_PERCENT_RANGE)?,
        "animation" => cfg.animation = boolean(value)?,
        "close_key" => cfg.close_key = choice(value, &[("q", CloseKey::Q), ("delete", CloseKey::DeleteOnly)])?,
        "same_app_key" => cfg.same_app_key = same_app(value)?,
        "launch_apps" => cfg.launch_apps = boolean(value)?,
        _ => unreachable!("apply is only called with keys from KEYS"),
    }
    Ok(())
}

fn copy_field(cfg: &mut Config, from: &Config, key: &str) {
    match key {
        "show_delay_ms" => cfg.show_delay_ms = from.show_delay_ms,
        "theme" => cfg.theme = from.theme,
        "monitor" => cfg.monitor = from.monitor,
        "list_width" => cfg.list_width = from.list_width,
        "row_height" => cfg.row_height = from.row_height,
        "max_rows" => cfg.max_rows = from.max_rows,
        "size_percent" => cfg.size_percent = from.size_percent,
        "text_percent" => cfg.text_percent = from.text_percent,
        "animation" => cfg.animation = from.animation,
        "close_key" => cfg.close_key = from.close_key,
        "same_app_key" => cfg.same_app_key = from.same_app_key,
        "launch_apps" => cfg.launch_apps = from.launch_apps,
        _ => unreachable!("copy_field is only called with keys from KEYS"),
    }
}

/// The value of `key` written the way the config file spells it.
pub fn describe_field(cfg: &Config, key: &str) -> String {
    match key {
        "show_delay_ms" => cfg.show_delay_ms.to_string(),
        "theme" => match cfg.theme {
            Theme::Glass => "\"glass\"",
            Theme::Auto => "\"auto\"",
            Theme::Dark => "\"dark\"",
            Theme::Light => "\"light\"",
        }
        .into(),
        "monitor" => match cfg.monitor {
            MonitorChoice::Cursor => "\"cursor\"",
            MonitorChoice::Foreground => "\"foreground\"",
            MonitorChoice::Primary => "\"primary\"",
        }
        .into(),
        "list_width" => cfg.list_width.to_string(),
        "row_height" => cfg.row_height.to_string(),
        "max_rows" => cfg.max_rows.to_string(),
        "size_percent" => cfg.size_percent.to_string(),
        "text_percent" => cfg.text_percent.to_string(),
        "animation" => cfg.animation.to_string(),
        "close_key" => match cfg.close_key {
            CloseKey::Q => "\"q\"",
            CloseKey::DeleteOnly => "\"delete\"",
        }
        .into(),
        "same_app_key" => match cfg.same_app_key {
            SameAppKey::Backtick => "\"backtick\"".into(),
            SameAppKey::Vk(v) => format!("\"vk:0x{v:02X}\""),
        },
        "launch_apps" => cfg.launch_apps.to_string(),
        _ => String::from("?"),
    }
}

/// The commented default file written on first run.
///
/// Every setting is present but commented out, so a future Whisk can change a
/// default and users who never touched it get the new one.
pub fn default_file_text() -> &'static str {
    DEFAULT_FILE
}

const DEFAULT_FILE: &str = r##"# Whisk configuration
#
# Whisk reloads this file as soon as you save it; no restart needed.
# Every setting below shows its default. Remove the leading "# " to change one.
# A mistake never stops Whisk: the bad line is reported in a tray notification
# and that setting keeps its previous value.

# Delay in milliseconds between pressing Alt+Tab and the switcher appearing.
# A quick Alt+Tab tap inside the delay still switches to the previous window.
# 0 shows it at once. Range 0..=2000.
# show_delay_ms = 0

# Look: "glass" (translucent frosted glass, tint follows the Windows app mode),
# "auto" (solid, follows the app mode), "dark" or "light" (solid).
# theme = "glass"

# Where the switcher appears: "cursor" (monitor under the mouse),
# "foreground" (monitor of the active window) or "primary".
# monitor = "foreground"

# Width of the window list in pixels at 100% scale. Range 200..=1000.
# list_width = 360

# Height of one row in the list, in pixels at 100% scale. Range 28..=96.
# row_height = 44

# Rows shown before the list scrolls. Range 3..=40.
# max_rows = 12

# Overall size of the switcher in percent: text, icons, rows and preview all
# grow or shrink together. 100 is the normal size. Range 50..=200.
# size_percent = 100

# Text size in percent, relative to the rest of the switcher. Rows, icons and
# the preview keep their size. 100 is the normal size. Range 60..=160.
# text_percent = 100

# Fade and slide animations: true or false.
# animation = true

# Key that closes the selected window while the switcher is open.
# Delete always closes. "q" also closes with Q (so Q cannot be typed into the
# search); "delete" leaves Q free for typing.
# close_key = "q"

# Key that steps through windows of the selected app.
# "backtick" is the key above Tab on a US keyboard. For other layouts give a
# Windows virtual-key code, for example "vk:0xDC".
# same_app_key = "backtick"

# While you type, also list installed apps that are not running, after the
# matching windows. Enter or a click starts the app. true or false.
# launch_apps = true
"##;

impl Config {
    pub fn key_filter_config(&self) -> KeyFilterConfig {
        KeyFilterConfig {
            close_vk: match self.close_key {
                CloseKey::Q => Some(keyfilter::vk::KEY_Q),
                CloseKey::DeleteOnly => None,
            },
            same_app_vk: match self.same_app_key {
                SameAppKey::Backtick => keyfilter::vk::OEM_3,
                SameAppKey::Vk(v) => v,
            },
            ..KeyFilterConfig::default()
        }
    }

    pub fn layout_metrics(&self) -> LayoutMetrics {
        LayoutMetrics { list_width: self.list_width, row_height: self.row_height, max_rows: self.max_rows }
    }

    /// Factor applied to font sizes only (`text_percent` as a ratio).
    pub fn text_factor(&self) -> f32 {
        self.text_percent.clamp(TEXT_PERCENT_RANGE.0, TEXT_PERCENT_RANGE.1) as f32 / 100.0
    }

    /// Factor applied to the monitor's DPI scale (`size_percent` as a ratio).
    pub fn size_factor(&self) -> f32 {
        self.size_percent.clamp(SIZE_PERCENT_RANGE.0, SIZE_PERCENT_RANGE.1) as f32 / 100.0
    }

    pub fn switcher_config(&self) -> SwitcherConfig {
        SwitcherConfig { show_delay_ms: self.show_delay_ms, launch_apps: self.launch_apps }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uncommented_defaults() -> String {
        default_file_text()
            .lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(rest) if rest.split_once(" = ").is_some_and(|(k, _)| KEYS.contains(&k)) => rest,
                _ => l,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn default_file_parses_to_defaults_without_warnings() {
        assert_eq!(parse(default_file_text()), (Config::default(), vec![]));
    }

    #[test]
    fn default_file_documents_every_key_with_its_default() {
        let text = uncommented_defaults();
        for k in KEYS {
            assert!(text.lines().any(|l| l.starts_with(&format!("{k} = "))), "{k} missing from default file");
        }
        assert_eq!(parse(&text), (Config::default(), vec![]));
    }

    #[test]
    fn empty_and_comment_only_text_gives_defaults() {
        assert_eq!(parse(""), (Config::default(), vec![]));
        assert_eq!(parse("\n  # hi\n\t\n"), (Config::default(), vec![]));
    }

    #[test]
    fn every_key_parses() {
        let text = "show_delay_ms = 150\ntheme = \"light\"\nmonitor = 'primary'\nlist_width = 1_000\n\
                    row_height = 28\nmax_rows = 40\nsize_percent = 125\ntext_percent = 90\nanimation = false\nclose_key = \"delete\"\nsame_app_key = \"vk:0xDC\"\n";
        let (cfg, w) = parse(text);
        assert_eq!(w, vec![]);
        assert_eq!(
            cfg,
            Config {
                show_delay_ms: 150,
                theme: Theme::Light,
                monitor: MonitorChoice::Primary,
                list_width: 1000,
                row_height: 28,
                max_rows: 40,
                size_percent: 125,
                text_percent: 90,
                animation: false,
                close_key: CloseKey::DeleteOnly,
                same_app_key: SameAppKey::Vk(0xDC),
            launch_apps: true,
            }
        );
    }

    #[test]
    fn values_are_lenient_about_case_quotes_spacing_crlf_and_bom() {
        let (cfg, w) = parse("\u{feff}theme=DARK\r\n  monitor   =   \"Foreground\"   # trailing\r\nsame_app_key = \"BACKTICK\"");
        assert_eq!(w, vec![]);
        assert_eq!(cfg.theme, Theme::Dark);
        assert_eq!(cfg.monitor, MonitorChoice::Foreground);
        assert_eq!(cfg.same_app_key, SameAppKey::Backtick);
    }

    #[test]
    fn hash_inside_a_string_is_not_a_comment() {
        let (_, w) = parse("theme = \"da#rk\"");
        assert_eq!(w.len(), 1);
        assert!(w[0].message.contains("da#rk"), "{}", w[0].message);
    }

    #[test]
    fn bad_value_keeps_default_and_warns_with_line() {
        let (cfg, w) = parse("\n\nlist_width = 5000\n");
        assert_eq!(cfg.list_width, 360);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].line, 3);
        assert!(w[0].message.contains("outside 200..=1000"), "{}", w[0].message);
        assert!(w[0].message.contains("keeping 360"), "{}", w[0].message);
    }

    #[test]
    fn bad_value_on_reload_keeps_last_good_but_absent_keys_reset() {
        let last = Config { theme: Theme::Light, max_rows: 20, ..Config::default() };
        let (cfg, w) = parse_onto("theme = \"purple\"\n", &last);
        assert_eq!(cfg.theme, Theme::Light, "invalid value keeps last good");
        assert_eq!(cfg.max_rows, 12, "absent key resets to its default");
        assert_eq!(w.len(), 1);
        assert!(w[0].message.contains("keeping \"light\""), "{}", w[0].message);
    }

    #[test]
    fn unknown_key_suggests_close_match() {
        let (cfg, w) = parse("thme = \"dark\"\nfoo = 1");
        assert_eq!(cfg, Config::default());
        assert_eq!(w.len(), 2);
        assert!(w[0].message.contains("did you mean `theme`"), "{}", w[0].message);
        assert!(!w[1].message.contains("did you mean"), "{}", w[1].message);
    }

    #[test]
    fn malformed_lines_warn_and_are_ignored() {
        let (cfg, w) = parse("[general]\njust words\ntheme =\nanimation = yes\nshow_delay_ms = -5\nclose_key = \"q");
        assert_eq!(cfg, Config::default());
        assert_eq!(w.iter().map(|w| w.line).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn duplicate_key_warns_and_last_wins() {
        let (cfg, w) = parse("max_rows = 5\nmax_rows = 7");
        assert_eq!(cfg.max_rows, 7);
        assert_eq!(w.len(), 1);
        assert!(w[0].message.contains("line 1"), "{}", w[0].message);
    }

    #[test]
    fn same_app_key_rejects_bad_codes() {
        for bad in ["\"vk:DC\"", "\"vk:0xZZ\"", "\"vk:0x00\"", "\"vk:0x1FF\"", "\"vk:0x09\"", "\"vk:0xA4\"", "\"tilde\""] {
            let (cfg, w) = parse(&format!("same_app_key = {bad}"));
            assert_eq!(cfg.same_app_key, SameAppKey::Backtick, "{bad}");
            assert_eq!(w.len(), 1, "{bad}");
        }
    }

    #[test]
    fn config_maps_into_key_filter_and_layout() {
        let (cfg, _) = parse("close_key = \"delete\"\nsame_app_key = \"vk:0xDC\"\nrow_height = 50");
        let kf = cfg.key_filter_config();
        assert_eq!(kf.close_vk, None);
        assert_eq!(kf.same_app_vk, 0xDC);
        assert_eq!(cfg.layout_metrics().row_height, 50);
    }

    #[test]
    fn describe_field_round_trips_through_parse() {
        let cfg = Config {
            show_delay_ms: 80,
            theme: Theme::Dark,
            monitor: MonitorChoice::Foreground,
            list_width: 420,
            row_height: 50,
            max_rows: 9,
            size_percent: 115,
            text_percent: 90,
            animation: false,
            close_key: CloseKey::DeleteOnly,
            same_app_key: SameAppKey::Vk(0xDC),
            launch_apps: true,
        };
        let text: String = KEYS.iter().map(|k| format!("{k} = {}\n", describe_field(&cfg, k))).collect();
        assert_eq!(parse(&text), (cfg, vec![]));
    }
}
