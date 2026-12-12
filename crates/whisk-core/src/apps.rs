//! Installed apps that can be started from the switcher. Owner: core.
//!
//! The Windows side enumerates the shell's Apps folder (`shell:AppsFolder`),
//! which lists classic Start menu shortcuts and Store/MSIX apps together, and
//! hands the result to [`AppIndex::scan_finished`]. While the user types, the
//! switcher lists matching apps that have no open window after the matching
//! windows ([`crate::search::rank_apps`], [`is_running`]).
//!
//! The index keeps only names and parsing names (no icons; those are loaded
//! for the rows on screen), so it costs tens of KB for a few hundred apps.
//!
//! # Index life cycle
//!
//! | From     | Step                     | To                                     |
//! |----------|--------------------------|----------------------------------------|
//! | Empty    | `begin_scan`             | Scanning (serves an empty list)        |
//! | Ready    | `begin_scan`             | Scanning (keeps serving the old list)  |
//! | Scanning | `begin_scan`             | Scanning, then rescan once it finishes |
//! | Scanning | `scan_finished`          | Ready, or Scanning again if a rescan was asked for |
//!
//! [`AppIndex::needs_refresh`] says when a Ready index is old enough that
//! opening the switcher should start a background rescan.

use std::sync::Arc;

use crate::model::WindowInfo;

/// Prefix of the shell path that names an item of the Apps folder. The
/// switcher's icon key for an app row is this plus the parsing name, which is
/// also what the shell launches.
pub const APPS_FOLDER_PREFIX: &str = "shell:AppsFolder\\";

/// Most launch rows listed for one query (the best scoring ones).
pub const MAX_LAUNCH_ROWS: usize = 6;

/// One installed app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Display name as the Start menu shows it.
    pub name: String,
    /// The item's parsing name in the Apps folder: the AppUserModelID of a
    /// packaged app (`Family_hash!App`), the explicit AUMID of a shortcut, or a
    /// path (`{known-folder-guid}\tool.exe`) for a plain shortcut.
    pub parsing_name: String,
    /// Lower-cased full path of the executable a shortcut points to, when known.
    /// Used to hide apps that already have a window whose app key is that path.
    pub exe_path: Option<String>,
}

impl AppEntry {
    /// `shell:AppsFolder\<parsing name>`: the icon cache key of the row and the
    /// path the shell starts.
    pub fn shell_path(&self) -> String {
        format!("{APPS_FOLDER_PREFIX}{}", self.parsing_name)
    }
}

/// True for an icon key made by [`AppEntry::shell_path`].
pub fn is_app_key(key: &str) -> bool {
    key.starts_with(APPS_FOLDER_PREFIX)
}

/// Whether an Apps folder item should be offered. Uninstallers, help files,
/// web links and documents are listed in the Start menu too, but nobody
/// switches to them.
pub fn is_launchable(name: &str, parsing_name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || parsing_name.trim().is_empty() {
        return false;
    }
    let lower = name.to_lowercase();
    if lower.starts_with("uninstall") || lower.contains(" uninstall") {
        return false;
    }
    let p = parsing_name.to_ascii_lowercase();
    // A web address or a document, not an app.
    if p.starts_with("http:") || p.starts_with("https:") {
        return false;
    }
    const DOCS: [&str; 9] = [".txt", ".chm", ".pdf", ".htm", ".html", ".url", ".rtf", ".md", ".hlp"];
    if DOCS.iter().any(|ext| p.ends_with(ext)) {
        return false;
    }
    // A plain file path (a pinned folder, zip or document) is only an app if it is a program.
    let is_path = p.len() > 2 && p.as_bytes()[1] == b':';
    !is_path || [".exe", ".msc", ".lnk"].iter().any(|ext| p.ends_with(ext))
}

/// Whether `app` already has a window in `windows`: its parsing name equals a
/// window's app key (an AUMID), or its executable path equals a window's app
/// key (a lower-cased exe path). Case-insensitive.
pub fn is_running(app: &AppEntry, windows: &[WindowInfo]) -> bool {
    windows.iter().any(|w| {
        w.app_key.eq_ignore_ascii_case(&app.parsing_name)
            || app.exe_path.as_deref().is_some_and(|p| w.app_key.eq_ignore_ascii_case(p))
    })
}

/// Sorts by name (case-insensitive) and drops entries with the same name and
/// parsing name, so search ties come out in a stable, readable order.
pub fn normalize(mut apps: Vec<AppEntry>) -> Vec<AppEntry> {
    apps.retain(|a| is_launchable(&a.name, &a.parsing_name));
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.parsing_name.cmp(&b.parsing_name)));
    apps.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name) && a.parsing_name.eq_ignore_ascii_case(&b.parsing_name));
    apps
}

/// What happens when a scan finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterScan {
    /// Nothing changed since the scan started: become Ready.
    Done,
    /// A refresh was asked for while scanning: scan again.
    Rescan,
}

/// The installed-app index, as the UI thread sees it.
#[derive(Clone, Debug)]
pub enum AppIndex {
    /// No scan has run yet.
    Empty,
    /// A background scan is running. `serving` is the list from the previous
    /// scan (empty for the first one), still used for searches meanwhile.
    Scanning { serving: Arc<[AppEntry]>, then: AfterScan },
    /// The last scan finished at `scanned_at_ms` (the app's millisecond clock).
    Ready { apps: Arc<[AppEntry]>, scanned_at_ms: u64 },
}

/// What [`AppIndex::begin_scan`] asks the caller to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanRequest {
    /// Start a background scan now.
    Start,
    /// A scan is already running; it will be repeated when it finishes.
    Queued,
}

impl AppIndex {
    /// The apps to search right now (possibly empty).
    pub fn apps(&self) -> Arc<[AppEntry]> {
        match self {
            AppIndex::Empty => Arc::from(Vec::new()),
            AppIndex::Scanning { serving, .. } => Arc::clone(serving),
            AppIndex::Ready { apps, .. } => Arc::clone(apps),
        }
    }

    /// Empty/Ready -> Scanning. While Scanning, asks for one more scan after this one.
    pub fn begin_scan(&mut self) -> ScanRequest {
        let next = match std::mem::replace(self, AppIndex::Empty) {
            AppIndex::Empty => (AppIndex::Scanning { serving: Arc::from(Vec::new()), then: AfterScan::Done }, ScanRequest::Start),
            AppIndex::Ready { apps, .. } => (AppIndex::Scanning { serving: apps, then: AfterScan::Done }, ScanRequest::Start),
            AppIndex::Scanning { serving, .. } => (AppIndex::Scanning { serving, then: AfterScan::Rescan }, ScanRequest::Queued),
        };
        *self = next.0;
        next.1
    }

    /// Scanning -> Ready with the new list, or -> Scanning again (returns
    /// `ScanRequest::Start`) when a rescan was queued. A result that arrives
    /// in any other state is ignored.
    pub fn scan_finished(&mut self, apps: Vec<AppEntry>, now_ms: u64) -> Option<ScanRequest> {
        let AppIndex::Scanning { then, .. } = self else { return None };
        let then = *then;
        let apps: Arc<[AppEntry]> = Arc::from(normalize(apps));
        match then {
            AfterScan::Done => {
                *self = AppIndex::Ready { apps, scanned_at_ms: now_ms };
                None
            }
            AfterScan::Rescan => {
                *self = AppIndex::Scanning { serving: apps, then: AfterScan::Done };
                Some(ScanRequest::Start)
            }
        }
    }

    /// True when a Ready index is older than `max_age_ms`, or no scan ever ran.
    pub fn needs_refresh(&self, now_ms: u64, max_age_ms: u64) -> bool {
        match self {
            AppIndex::Empty => true,
            AppIndex::Scanning { .. } => false,
            AppIndex::Ready { scanned_at_ms, .. } => now_ms.saturating_sub(*scanned_at_ms) >= max_age_ms,
        }
    }

    /// Short name of the state, for logs.
    pub fn state_name(&self) -> &'static str {
        match self {
            AppIndex::Empty => "Empty",
            AppIndex::Scanning { .. } => "Scanning",
            AppIndex::Ready { .. } => "Ready",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WindowId;

    fn app(name: &str, parsing: &str, exe: Option<&str>) -> AppEntry {
        AppEntry { name: name.into(), parsing_name: parsing.into(), exe_path: exe.map(Into::into) }
    }
    fn win(key: &str) -> WindowInfo {
        WindowInfo { id: WindowId(1), title: "t".into(), app_name: "a".into(), app_key: key.into(), pid: 1, minimized: false }
    }

    #[test]
    fn running_by_aumid_or_exe_path() {
        let calc = app("Calculator", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", None);
        let charmap = app("Character Map", "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\charmap.exe", Some("c:\\windows\\system32\\charmap.exe"));
        let ws = [win("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), win("c:\\windows\\system32\\charmap.exe")];
        assert!(is_running(&calc, &ws));
        assert!(is_running(&charmap, &ws));
        assert!(!is_running(&calc, &ws[1..]));
        assert!(!is_running(&charmap, &ws[..1]));
        // Case does not matter.
        assert!(is_running(&calc, &[win("microsoft.windowscalculator_8wekyb3d8bbwe!app")]));
    }

    #[test]
    fn launchable_filters_uninstallers_and_documents() {
        assert!(is_launchable("Character Map", "{GUID}\\charmap.exe"));
        assert!(is_launchable("Calculator", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!is_launchable("Uninstall Foo", "{GUID}\\Foo\\uninst.exe"));
        assert!(!is_launchable("Foo Help", "{GUID}\\Foo\\help.chm"));
        assert!(!is_launchable("Foo website", "https://foo.example"));
        assert!(!is_launchable("Readme", "{GUID}\\Foo\\readme.txt"));
        assert!(!is_launchable("  ", "x"));
        assert!(!is_launchable("notes", "C:\\Users\\me\\Downloads\\notes.zip"));
        assert!(is_launchable("Tool", "C:\\Tools\\tool.exe"));
        // A pinned folder (its parsing name is the folder path) is not an app.
        assert!(!is_launchable("oeis_alphabet_transformations (2)", "C:\\Users\\me\\Downloads\\oeis_alphabet_transformations"));
        assert!(!is_launchable("Projects", "D:\\Projects"));
    }

    #[test]
    fn normalize_sorts_and_dedups() {
        let v = normalize(vec![app("b", "2", None), app("A", "1", None), app("a", "1", None), app("Uninstall b", "3", None)]);
        let names: Vec<&str> = v.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["A", "b"]);
    }

    #[test]
    fn index_life_cycle() {
        let mut ix = AppIndex::Empty;
        assert!(ix.needs_refresh(0, 1000));
        assert!(ix.apps().is_empty());
        assert_eq!(ix.begin_scan(), ScanRequest::Start);
        assert_eq!(ix.state_name(), "Scanning");
        assert!(!ix.needs_refresh(10_000, 1000));
        assert_eq!(ix.scan_finished(vec![app("A", "1", None)], 100), None);
        assert_eq!(ix.state_name(), "Ready");
        assert_eq!(ix.apps().len(), 1);
        assert!(!ix.needs_refresh(500, 1000));
        assert!(ix.needs_refresh(1100, 1000));
        // A refresh keeps serving the old list until the new one arrives.
        assert_eq!(ix.begin_scan(), ScanRequest::Start);
        assert_eq!(ix.apps().len(), 1);
        // A second request while scanning queues one rescan.
        assert_eq!(ix.begin_scan(), ScanRequest::Queued);
        assert_eq!(ix.scan_finished(vec![app("A", "1", None), app("B", "2", None)], 200), Some(ScanRequest::Start));
        assert_eq!(ix.state_name(), "Scanning");
        assert_eq!(ix.apps().len(), 2);
        assert_eq!(ix.scan_finished(vec![app("B", "2", None)], 300), None);
        assert_eq!(ix.apps().len(), 1);
        // A stray result outside Scanning is ignored.
        assert_eq!(ix.scan_finished(vec![], 400), None);
        assert_eq!(ix.apps().len(), 1);
    }
}
