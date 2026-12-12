//! Core data model shared by every module. FROZEN.

/// Identity of a top-level window: the raw HWND value widened to u64.
///
/// HWNDs are recycled by Windows, so a `WindowId` is only meaningful together
/// with the current window list; never persist it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct WindowId(pub u64);

/// One switchable window as kept current by the window cache (`winlist.rs`).
///
/// The window list is always ordered most-recently-used first: index 0 is the
/// window that was in the foreground when the session started, index 1 is the
/// one a quick Alt+Tab tap switches to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: WindowId,
    /// Window title (`GetWindowTextW`), already trimmed.
    pub title: String,
    /// Human-readable application name (file description or package display name).
    pub app_name: String,
    /// Stable key that groups windows of one application: the AppUserModelID if
    /// the window or process has one, otherwise the lower-cased executable path.
    /// Also the icon cache key.
    pub app_key: String,
    /// Owning process id.
    pub pid: u32,
    /// Window is minimised (iconic). Reported for tools and tests only: the UI
    /// draws and previews a minimised window exactly like any other.
    pub minimized: bool,
}
