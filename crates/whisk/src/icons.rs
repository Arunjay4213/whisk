//! App icons, loaded on a worker thread and cached by app key. Owner: icons.
//!
//! Sources in order: packaged app logo (AppUserModelID / package manifest,
//! correct scale and theme-plated variant), `WM_GETICON`/class icon,
//! `SHGetFileInfo`/`IShellItemImageFactory` on the exe. Icons are converted
//! once to premultiplied BGRA at the size the renderer asks for and stored as
//! pixels (not HICONs), so GDI handle count stays flat. The cache is bounded
//! and evicts icons of apps with no open windows.

use whisk_core::WindowId;
use windows::Win32::Foundation::HWND;

/// Premultiplied BGRA pixels, `size` x `size`.
pub struct IconBitmap {
    pub size: u32,
    pub pixels: Box<[u8]>,
}

/// Owner of the worker thread and the cache. Lives on the UI thread.
pub struct IconCache {
    router: HWND,
}

impl IconCache {
    /// Starts the worker. Results arrive as `WM_WHISK_ICON_READY` on `router`.
    pub fn new(router: HWND, size_px: u32) -> Self {
        unimplemented!("IconCache::new (owner: icons)")
    }

    /// Queues extraction if `app_key` is not cached or in flight. Never blocks.
    pub fn request(&mut self, app_key: &str, window: WindowId, pid: u32) {
        unimplemented!("IconCache::request (owner: icons)")
    }

    /// Cached icon, if ready.
    pub fn get(&self, app_key: &str) -> Option<&IconBitmap> {
        unimplemented!("IconCache::get (owner: icons)")
    }

    /// Moves finished results from the worker into the cache (call on `WM_WHISK_ICON_READY`).
    pub fn collect_ready(&mut self) -> bool {
        unimplemented!("IconCache::collect_ready (owner: icons)")
    }

    /// DPI or theme changed: drop cached bitmaps and re-render at `size_px`.
    pub fn set_size(&mut self, size_px: u32) {
        unimplemented!("IconCache::set_size (owner: icons)")
    }

    /// Drops icons for app keys not in `live`.
    pub fn retain(&mut self, live: &mut dyn Iterator<Item = &str>) {
        unimplemented!("IconCache::retain (owner: icons)")
    }
}
