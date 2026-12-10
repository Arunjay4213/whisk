//! Friendly application names from an executable's version resource. Owner: winlist.
//!
//! Executables describe themselves in two version-resource strings:
//! `FileDescription` (often a tagline such as "WezTerm - Wez's Terminal
//! Emulator") and `ProductName` ("WezTerm"). The switcher shows one short name
//! per app, so [`friendly_name`] picks the product name when the description is
//! a tagline around it, cuts other taglines at their separator, and falls back
//! to a cleaned-up file name when the resource is missing.

/// Separators that start a tagline after an app name.
const TAGLINE_SEPARATORS: [&str; 4] = [" - ", " \u{2013} ", " | ", ": "];

/// Suffixes of executable stems that are build or packaging details, not part
/// of the name (checked case-insensitively, longest first).
const INTERNAL_SUFFIXES: [&str; 6] = [".root", "-gui", "_x64", "_arm64", "64", ".app"];

/// The name to show for an app, from its version strings and image path.
pub fn friendly_name(description: Option<&str>, product: Option<&str>, exe_path: &str) -> String {
    let description = description.map(str::trim).filter(|s| !s.is_empty());
    let product = product.map(str::trim).filter(|s| !s.is_empty());
    if let Some(d) = description {
        let cut = cut_tagline(d);
        if let Some(p) = product {
            // "WezTerm - Wez's Terminal Emulator" with product "WezTerm".
            if cut.len() < d.len() && cut.eq_ignore_ascii_case(p) {
                return p.to_owned();
            }
            // "Visual Studio Code" with product "Microsoft Visual Studio Code": keep the description.
        }
        return cut.to_owned();
    }
    if let Some(p) = product {
        return cut_tagline(p).to_owned();
    }
    clean_stem(exe_path)
}

/// The part of `s` before its first tagline separator (all of it if none).
fn cut_tagline(s: &str) -> &str {
    let at = TAGLINE_SEPARATORS.iter().filter_map(|sep| s.find(sep)).min();
    match at {
        Some(i) if i > 0 => s[..i].trim_end(),
        _ => s,
    }
}

/// File name without directory, `.exe` and internal suffixes; an all-lowercase
/// stem gets a capital first letter ("wezterm-gui.exe" gives "Wezterm").
pub fn clean_stem(exe_path: &str) -> String {
    let file = exe_path.rsplit(['\\', '/']).next().unwrap_or(exe_path);
    let mut stem = file;
    if stem.len() > 4 && stem[stem.len() - 4..].eq_ignore_ascii_case(".exe") {
        stem = &stem[..stem.len() - 4];
    }
    for suffix in INTERNAL_SUFFIXES {
        if stem.len() > suffix.len() && stem.is_char_boundary(stem.len() - suffix.len()) {
            let (head, tail) = stem.split_at(stem.len() - suffix.len());
            if tail.eq_ignore_ascii_case(suffix) {
                stem = head;
                break;
            }
        }
    }
    if !stem.is_empty() && stem.chars().all(|c| !c.is_uppercase()) {
        let mut chars = stem.chars();
        let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
        return first + chars.as_str();
    }
    stem.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagline_descriptions_use_the_product_name() {
        assert_eq!(friendly_name(Some("WezTerm - Wez's Terminal Emulator"), Some("WezTerm"), r"C:\p\wezterm-gui.exe"), "WezTerm");
        assert_eq!(friendly_name(Some("Foo \u{2013} the editor"), Some("Foo"), ""), "Foo");
        assert_eq!(friendly_name(Some("Bar: fast notes"), None, ""), "Bar");
        assert_eq!(friendly_name(Some("Baz | tools"), Some("Other"), ""), "Baz");
    }

    #[test]
    fn plain_descriptions_are_kept() {
        assert_eq!(friendly_name(Some("Notepad"), Some("Microsoft\u{ae} Windows\u{ae} Operating System"), ""), "Notepad");
        assert_eq!(friendly_name(Some("Visual Studio Code"), Some("Microsoft Visual Studio Code"), ""), "Visual Studio Code");
        assert_eq!(friendly_name(Some("  Brave Browser "), Some("Brave"), ""), "Brave Browser");
        // A leading separator is not a tagline.
        assert_eq!(friendly_name(Some("- dash"), None, ""), "- dash");
    }

    #[test]
    fn product_only_and_stem_fallbacks() {
        assert_eq!(friendly_name(None, Some("Tool - helper"), ""), "Tool");
        assert_eq!(friendly_name(Some(""), Some(""), r"C:\Program Files\WindowsApps\x\WhatsApp.Root.exe"), "WhatsApp");
        assert_eq!(friendly_name(None, None, r"C:\x\wezterm-gui.exe"), "Wezterm");
        assert_eq!(friendly_name(None, None, r"C:\x\whisk-testwin.exe"), "Whisk-testwin");
        assert_eq!(friendly_name(None, None, r"C:\x\Foo64.EXE"), "Foo");
        assert_eq!(friendly_name(None, None, r"C:\x\MyApp.exe"), "MyApp");
        assert_eq!(friendly_name(None, None, ""), "");
    }
}
