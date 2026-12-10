//! User configuration. Types FROZEN; owner: core.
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
    /// Follow the Windows app theme (`AppsUseLightTheme`).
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
    /// Fade/slide animations.
    pub animation: bool,
    pub close_key: CloseKey,
    pub same_app_key: SameAppKey,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            show_delay_ms: 0,
            theme: Theme::Auto,
            monitor: MonitorChoice::Cursor,
            list_width: 360,
            row_height: 44,
            max_rows: 12,
            animation: true,
            close_key: CloseKey::Q,
            same_app_key: SameAppKey::Backtick,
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

/// Accepted ranges for the numeric keys (inclusive). Out-of-range values warn
/// and keep the default.
pub const SHOW_DELAY_RANGE: (u32, u32) = (0, 2000);
pub const LIST_WIDTH_RANGE: (u32, u32) = (200, 1200);
pub const ROW_HEIGHT_RANGE: (u32, u32) = (24, 120);
pub const MAX_ROWS_RANGE: (u32, u32) = (1, 40);

/// A parsed right-hand side.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
}

impl Value {
    fn kind(&self) -> &'static str {
        match self {
            Value::Str(_) => "a string",
            Value::Int(_) => "an integer",
            Value::Bool(_) => "a boolean",
        }
    }
}

/// Every key Whisk understands, in file order.
const KEYS: [&str; 9] =
    ["show_delay_ms", "theme", "monitor", "list_width", "row_height", "max_rows", "animation", "close_key", "same_app_key"];

/// Parses config text. Never fails; problems become warnings.
///
/// Format: one `key = value` per line; `#` starts a comment (outside
/// strings); values are `"strings"` (escapes `\" \\ \n \t \uXXXX`),
/// `'literal strings'`, integers (decimal or `0x` hex, `_` separators allowed)
/// or `true`/`false`. A `[section]` header is ignored with a warning. A
/// repeated key warns and the later value wins. A leading UTF-8 BOM is
/// skipped. Unknown keys, wrong types and out-of-range values warn and keep
/// the default.
pub fn parse(text: &str) -> (Config, Vec<ConfigWarning>) {
    let mut cfg = Config::default();
    let mut warnings = Vec::new();
    let mut seen = [0usize; KEYS.len()];
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        let mut warn = |message: String| warnings.push(ConfigWarning { line, message });
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            warn(format!("sections are not supported, `{t}` ignored (keys are read as if it were absent)"));
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            warn(format!("expected `key = value`, found `{t}`"));
            continue;
        };
        let key = k.trim();
        let Some(slot) = KEYS.iter().position(|&x| x == key) else {
            warn(format!("unknown key `{key}`"));
            continue;
        };
        if seen[slot] != 0 {
            warn(format!("`{key}` is also set on line {}; this later value is used", seen[slot]));
        }
        seen[slot] = line;
        match parse_value(v) {
            Ok(value) => {
                if let Err(message) = apply(&mut cfg, key, value) {
                    warn(message);
                }
            }
            Err(message) => warn(format!("`{key}`: {message}")),
        }
    }
    // Cross-key check: the same-app key must not shadow the close key.
    if cfg.close_key == CloseKey::Q && cfg.same_app_key == SameAppKey::Vk(keyfilter::vk::KEY_Q) {
        let line = seen[KEYS.iter().position(|&x| x == "same_app_key").unwrap_or(0)];
        warnings.push(ConfigWarning { line, message: "`same_app_key` is Q, which is the close key; using the default (backtick)".into() });
        cfg.same_app_key = SameAppKey::Backtick;
    }
    (cfg, warnings)
}

fn parse_value(v: &str) -> Result<Value, String> {
    let v = v.trim_start();
    let (value, rest) = if let Some(body) = v.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = body.char_indices();
        let end = loop {
            let Some((i, c)) = chars.next() else { return Err("unterminated string".into()) };
            match c {
                '"' => break i + 1,
                '\\' => match chars.next() {
                    Some((_, '"')) => out.push('"'),
                    Some((_, '\\')) => out.push('\\'),
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'u')) => {
                        let hex: String = chars.by_ref().take(4).map(|(_, c)| c).collect();
                        let c = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
                        out.push(c.ok_or_else(|| format!("bad escape `\\u{hex}`"))?);
                    }
                    Some((_, c)) => return Err(format!("unknown escape `\\{c}`")),
                    None => return Err("unterminated string".into()),
                },
                c => out.push(c),
            }
        };
        (Value::Str(out), &body[end..])
    } else if let Some(body) = v.strip_prefix('\'') {
        let Some(end) = body.find('\'') else { return Err("unterminated string".into()) };
        (Value::Str(body[..end].to_string()), &body[end + 1..])
    } else {
        let bare = v.split('#').next().unwrap_or("").trim();
        let value = match bare {
            "" => return Err("missing value".into()),
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::Int(parse_int(bare).ok_or_else(|| format!("`{bare}` is not a string, integer or boolean (strings need quotes)"))?),
        };
        (value, "")
    };
    let rest = rest.trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(format!("unexpected `{rest}` after the value"));
    }
    Ok(value)
}

fn parse_int(s: &str) -> Option<i64> {
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if s.starts_with('_') || s.ends_with('_') {
        return None;
    }
    let digits: String = s.chars().filter(|&c| c != '_').collect();
    let n = match digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        Some(h) => i64::from_str_radix(h, 16).ok()?,
        None if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => digits.parse().ok()?,
        None => return None,
    };
    Some(if neg { -n } else { n })
}

fn apply(cfg: &mut Config, key: &str, value: Value) -> Result<(), String> {
    let wrong = |want: &str, v: &Value| format!("`{key}` must be {want}, found {}", v.kind());
    let ranged = |v: &Value, (lo, hi): (u32, u32)| -> Result<u32, String> {
        match v {
            Value::Int(n) if (lo as i64..=hi as i64).contains(n) => Ok(*n as u32),
            Value::Int(n) => Err(format!("`{key}` = {n} is out of range {lo}..={hi}; using the default")),
            other => Err(wrong("an integer", other)),
        }
    };
    let choice = |v: &Value, options: &[&str]| -> Result<usize, String> {
        match v {
            Value::Str(s) => {
                let s = s.trim().to_ascii_lowercase();
                options.iter().position(|o| *o == s).ok_or_else(|| {
                    format!("`{key}` must be one of {}, found \"{s}\"", options.iter().map(|o| format!("\"{o}\"")).collect::<Vec<_>>().join(", "))
                })
            }
            other => Err(wrong("a string", other)),
        }
    };
    match key {
        "show_delay_ms" => cfg.show_delay_ms = ranged(&value, SHOW_DELAY_RANGE)?,
        "list_width" => cfg.list_width = ranged(&value, LIST_WIDTH_RANGE)?,
        "row_height" => cfg.row_height = ranged(&value, ROW_HEIGHT_RANGE)?,
        "max_rows" => cfg.max_rows = ranged(&value, MAX_ROWS_RANGE)?,
        "animation" => match value {
            Value::Bool(b) => cfg.animation = b,
            other => return Err(wrong("true or false", &other)),
        },
        "theme" => cfg.theme = [Theme::Auto, Theme::Dark, Theme::Light][choice(&value, &["auto", "dark", "light"])?],
        "monitor" => {
            cfg.monitor =
                [MonitorChoice::Cursor, MonitorChoice::Foreground, MonitorChoice::Primary][choice(&value, &["cursor", "foreground", "primary"])?]
        }
        "close_key" => cfg.close_key = [CloseKey::Q, CloseKey::DeleteOnly][choice(&value, &["q", "delete"])?],
        "same_app_key" => cfg.same_app_key = parse_same_app_key(key, &value)?,
        _ => return Err(format!("unknown key `{key}`")),
    }
    Ok(())
}

/// Keys that already have a meaning in a session (or are modifiers) and so
/// cannot be the same-app key.
fn is_reserved_vk(v: u16) -> bool {
    use keyfilter::vk::*;
    matches!(
        v,
        BACK | TAB | RETURN | SHIFT | CONTROL | MENU | ESCAPE | SPACE | END | HOME | LEFT | UP | RIGHT | DOWN | DELETE
            | LWIN | RWIN | LSHIFT | RSHIFT | LCONTROL | RCONTROL | LMENU | RMENU
    )
}

fn parse_same_app_key(key: &str, value: &Value) -> Result<SameAppKey, String> {
    let Value::Str(s) = value else { return Err(format!("`{key}` must be a string, found {}", value.kind())) };
    let s = s.trim().to_ascii_lowercase();
    if s == "backtick" {
        return Ok(SameAppKey::Backtick);
    }
    let bad = || format!("`{key}` must be \"backtick\" or \"vk:0xNN\" (a virtual-key code), found \"{s}\"");
    let code = s.strip_prefix("vk:").ok_or_else(bad)?;
    let n = parse_int(code.trim()).ok_or_else(bad)?;
    if !(1..=0xFE).contains(&n) {
        return Err(format!("`{key}`: virtual-key code {n:#x} is out of range 0x01..=0xFE"));
    }
    let v = n as u16;
    if is_reserved_vk(v) {
        return Err(format!("`{key}`: virtual-key code {v:#04x} is a modifier or switcher key; using the default"));
    }
    Ok(if v == keyfilter::vk::OEM_3 { SameAppKey::Backtick } else { SameAppKey::Vk(v) })
}

/// The commented default file written on first run. Every setting is
/// commented out so future default changes reach users who never edited it.
pub fn default_file_text() -> &'static str {
    DEFAULT_FILE
}

const DEFAULT_FILE: &str = r##"# Whisk configuration.
# Remove the leading "# " from a line to change that setting.
# Whisk reloads this file when it changes. Mistakes are reported in the log
# and the setting keeps its default; Whisk never refuses to start.

# Milliseconds between Alt+Tab and the switcher appearing (0 to 2000).
# A quick Alt+Tab tap inside the delay still switches to the previous window.
# show_delay_ms = 0

# "auto" follows the Windows app theme; or "dark" / "light".
# theme = "auto"

# Where the switcher appears: "cursor" (monitor with the mouse),
# "foreground" (monitor of the active window) or "primary".
# monitor = "cursor"

# Width of the window list in DIPs (200 to 1200).
# list_width = 360

# Height of one row in DIPs (24 to 120).
# row_height = 44

# Rows shown before the list scrolls (1 to 40).
# max_rows = 12

# Fade and slide animations.
# animation = true

# Extra key that closes the selected window ("q"), or "delete" so only the
# Delete key closes and Q can be typed into the filter.
# close_key = "q"

# Key that jumps to the next window of the same app: "backtick", or a
# virtual-key code such as "vk:0xDC" for keyboard layouts without backtick.
# same_app_key = "backtick"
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

    pub fn switcher_config(&self) -> SwitcherConfig {
        SwitcherConfig { show_delay_ms: self.show_delay_ms }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn warn_lines(w: &[ConfigWarning]) -> Vec<usize> {
        w.iter().map(|w| w.line).collect()
    }

    #[test]
    fn empty_and_default_file_give_defaults_without_warnings() {
        assert_eq!(parse(""), (Config::default(), vec![]));
        assert_eq!(parse(default_file_text()), (Config::default(), vec![]));
    }

    #[test]
    fn documented_defaults_are_valid_and_match() {
        // Uncomment every setting in the default file: same config, no warnings.
        let uncommented: String = default_file_text()
            .lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(rest) if rest.contains(" = ") && KEYS.iter().any(|k| rest.starts_with(k)) => rest.to_string(),
                _ => l.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let (cfg, w) = parse(&uncommented);
        assert_eq!(w, vec![]);
        assert_eq!(cfg, Config::default());
        assert_eq!(uncommented.lines().filter(|l| l.contains(" = ") && !l.starts_with('#')).count(), KEYS.len());
    }

    #[test]
    fn all_keys_parse() {
        let text = "\u{feff}show_delay_ms = 150\ntheme = \"Light\"  # comment\nmonitor = 'primary'\nlist_width = 400\nrow_height = 0x30\nmax_rows = 1_0\nanimation = false\nclose_key = \"delete\"\nsame_app_key = \"vk:0xDC\"\n";
        let (c, w) = parse(text);
        assert_eq!(w, vec![]);
        assert_eq!(
            c,
            Config {
                show_delay_ms: 150,
                theme: Theme::Light,
                monitor: MonitorChoice::Primary,
                list_width: 400,
                row_height: 48,
                max_rows: 10,
                animation: false,
                close_key: CloseKey::DeleteOnly,
                same_app_key: SameAppKey::Vk(0xDC),
            }
        );
        assert_eq!(c.key_filter_config().close_vk, None);
        assert_eq!(c.key_filter_config().same_app_vk, 0xDC);
        assert_eq!(c.switcher_config().show_delay_ms, 150);
        assert_eq!(c.layout_metrics().row_height, 48);
    }

    #[test]
    fn bad_entries_warn_and_keep_defaults() {
        let text = "\
nonsense
unknown = 1
show_delay_ms = 99999
show_delay_ms = -1
theme = 5
theme = \"purple\"
animation = \"yes\"
list_width = abc
row_height =
max_rows = \"12\"
close_key = \"x
same_app_key = \"vk:0x09\"
same_app_key = \"vk:0x1FF\"
same_app_key = \"tab\"
monitor = \"cursor\" trailing
[whisk]
";
        let (c, w) = parse(text);
        assert_eq!(c, Config::default());
        assert_eq!(warn_lines(&w), (1..=16).flat_map(|l| if l == 4 || l == 6 || l == 13 || l == 14 { vec![l, l] } else { vec![l] }).collect::<Vec<_>>(), "{w:#?}");
    }

    #[test]
    fn duplicate_key_later_wins() {
        let (c, w) = parse("max_rows = 5\nmax_rows = 7\n");
        assert_eq!(c.max_rows, 7);
        assert_eq!(warn_lines(&w), vec![2]);
        assert!(w[0].message.contains("line 1"));
    }

    #[test]
    fn strings_with_escapes_and_hash() {
        assert_eq!(parse_value(" \"a#b\\\"c\\u0041\" # x"), Ok(Value::Str("a#b\"cA".into())));
        assert_eq!(parse_value("'C:\\path#1'"), Ok(Value::Str("C:\\path#1".into())));
        assert!(parse_value("\"\\q\"").is_err());
        assert!(parse_value("\"\\u12\"").is_err());
        assert_eq!(parse_value("-0x10"), Ok(Value::Int(-16)));
        assert!(parse_value("1_").is_err());
        assert!(parse_value("0x").is_err());
    }

    #[test]
    fn same_app_key_forms() {
        assert_eq!(parse("same_app_key = \"vk:192\"").0.same_app_key, SameAppKey::Backtick);
        assert_eq!(parse("same_app_key = \"VK:0xdc\"").0.same_app_key, SameAppKey::Vk(0xDC));
        // Q collides with the default close key.
        let (c, w) = parse("same_app_key = \"vk:0x51\"");
        assert_eq!(c.same_app_key, SameAppKey::Backtick);
        assert_eq!(warn_lines(&w), vec![1]);
        // ...but is fine when Delete is the only close key.
        let (c, w) = parse("close_key = \"delete\"\nsame_app_key = \"vk:0x51\"");
        assert_eq!(c.same_app_key, SameAppKey::Vk(0x51));
        assert!(w.is_empty());
    }

    #[test]
    fn never_panics_on_garbage() {
        let samples = ["=", "==", "\"", "a=\"", "show_delay_ms=\"\\", "theme='", "x=\u{0}", "same_app_key=\"vk:\"", "max_rows = 99999999999999999999999", "\u{feff}\u{feff}", "list_width = 0x", "row_height = -"];
        for s in samples {
            let _ = parse(s);
        }
        // Every byte prefix of a valid file (on char boundaries).
        let t = "theme = \"dark\" # ü\nsame_app_key = \"vk:0xDC\"\n";
        for i in 0..=t.len() {
            if t.is_char_boundary(i) {
                let _ = parse(&t[..i]);
            }
        }
    }
}
