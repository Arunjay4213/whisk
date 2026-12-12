//! App icons, loaded on a worker thread and cached by app key. Owner: icons.
//!
//! Each app gets two square icons rendered at exact physical sizes: `Small`
//! for list rows (32 logical px, 40 px at 125 %) and `Large` (48 logical px,
//! 60 px at 125 %) for the preview pane placeholder of windows with no live preview.
//!
//! Sources, best first (see [`extract`]):
//! 1. Packaged apps (Store, MSIX, UWP hosted in ApplicationFrameHost): the
//!    shell item `shell:AppsFolder\<AUMID>` rendered by `IShellItemImageFactory`
//!    at the exact size. The shell picks the `targetsize-N` / unplated /
//!    theme-specific logo asset, which is what the taskbar shows.
//! 2. The window's own icon: `WM_GETICON` through `SendMessageTimeoutW` with
//!    `SMTO_ABORTIFHUNG` and a 100 ms budget (a hung app cannot stall the
//!    worker), then the class icon.
//! 3. The executable's icon, read straight from its resources with
//!    `PrivateExtractIconsW` at the exact size. No COM and no shell: measured
//!    on the target laptop, `IShellItemImageFactory` on an exe path pulled in
//!    windows.storage, Windows.UI.Xaml and a dozen more shell DLLs and about
//!    6 MB of private memory that stays for the life of the process.
//! 4. The stock application icon (imageres.dll, the icon Explorer shows for
//!    an exe without one), so every row ends with a real picture and never a
//!    letter tile. An app on the stock icon is retried a few times, because a
//!    window that was just created often has no icon set yet.
//!
//! When the window icon is smaller than the target (it usually is 32 px), the
//! executable's exact-size icon is used instead if the two are the same
//! picture (compared at 16x16), so classic apps are sharp, while apps whose
//! window icon differs from their exe (hosts such as python, javaw, explorer
//! folders) keep the window's icon.
//!
//! Icons are stored as premultiplied BGRA pixels (not HICONs), so the GDI and
//! USER handle counts stay flat: every HICON copy and HBITMAP created during
//! extraction is destroyed before the worker moves on.
//!
//! Threading: [`IconCache`] lives on the UI thread. Requests go to the worker
//! over a channel (never blocks). Results come back over a second channel and
//! the worker posts `WM_WHISK_ICON_READY` to the router window, coalesced so a
//! burst of results costs one message. The UI thread calls
//! [`IconCache::collect_ready`] on that message and redraws if it returns true.

mod pixels;

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use whisk_core::WindowId;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, PROPERTYKEY, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::StructuredStorage::PropVariantToBSTR;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetIconInfo, GetWindowThreadProcessId, HICON, ICON_BIG,
    ICON_SMALL, ICON_SMALL2, ICONINFO, IsWindow, PostMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
    WM_GETICON,
};
use windows::core::{GUID, PCWSTR, PWSTR, w};

use crate::msg::WM_WHISK_ICON_READY;

/// Logical (96 DPI) edge of the list-row icon.
pub const SMALL_LOGICAL: u32 = 32;
/// Logical (96 DPI) edge of the large icon.
pub const LARGE_LOGICAL: u32 = 48;

/// Most apps kept at once. With 40 + 60 px icons one entry is about 21 KB, so
/// the cap bounds icon memory to about 1.3 MB even if `retain` is never called.
const MAX_ENTRIES: usize = 64;
/// An app whose icon could not be found is retried this many times in total
/// (a window that was just created often has no icon set yet).
const MAX_ATTEMPTS: u8 = 3;
/// Budget for `WM_GETICON` per call; `SMTO_ABORTIFHUNG` returns at once for hung apps.
const GETICON_TIMEOUT_MS: u32 = 100;
/// Mean per-channel difference (0..255, at 16x16) under which a window icon and
/// an exe icon count as the same picture.
const SAME_PICTURE_MAX_DIFF: f32 = 24.0;

/// Physical edge for a logical size at `dpi` (96 = 100 %), rounded.
pub fn physical(logical: u32, dpi: u32) -> u32 {
    (logical * dpi + 48) / 96
}

/// Which of the two icon sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconSize {
    /// List rows: 32 logical px.
    Small,
    /// Preview placeholder: 48 logical px.
    Large,
}

/// Premultiplied BGRA pixels, `size` x `size`, rows top-down, no padding.
/// Ready for `ID2D1RenderTarget::CreateBitmap` with
/// `DXGI_FORMAT_B8G8R8A8_UNORM` + `D2D1_ALPHA_MODE_PREMULTIPLIED`, pitch `size * 4`.
pub struct IconBitmap {
    pub size: u32,
    pub pixels: Box<[u8]>,
    /// Unique per bitmap for the life of the process: a renderer that caches
    /// GPU bitmaps can key them by `stamp` and rebuild when it changes.
    pub stamp: u64,
}

/// Where an icon came from (logged and shown by the dump).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconSource {
    Package,
    Window,
    Executable,
    /// No icon of its own was found: the stock application icon.
    Stock,
}

/// The two rendered sizes of one app's icon.
struct IconPair {
    small: IconBitmap,
    large: IconBitmap,
    source: IconSource,
}

/// Life cycle of one app key in the cache.
enum EntryState {
    /// Sent to the worker as request `request`; no result yet.
    Loading { request: u64, attempt: u8 },
    /// The app's own icon.
    Ready(IconPair),
    /// Only the stock icon was found after `attempts` tries; it is shown, and
    /// the next `request` tries again until `MAX_ATTEMPTS`.
    Stock { pair: IconPair, attempts: u8 },
    /// Showing the stock icon while request `request` (try `attempt`) looks
    /// for the app's own icon again.
    Upgrading { pair: IconPair, request: u64, attempt: u8 },
    /// The worker is unavailable (could not start): nothing to show.
    Missing,
}

struct Entry {
    state: EntryState,
    /// Value of the cache clock when this entry was last read or written (LRU).
    last_used: Cell<u64>,
}

/// What the UI thread asks the worker to do.
struct Request {
    id: u64,
    generation: u64,
    app_key: String,
    hwnd: usize,
    pid: u32,
    small: u32,
    large: u32,
}

/// What the worker sends back.
struct Outcome {
    id: u64,
    generation: u64,
    app_key: String,
    result: Extracted,
}

/// Successfully extracted pixels (premultiplied) for both sizes.
struct Extracted {
    small: Vec<u8>,
    large: Vec<u8>,
    source: IconSource,
}

/// State shared between the UI thread and the worker.
struct Shared {
    /// Bumped by `set_size`; the worker skips requests of older generations.
    generation: AtomicU64,
    /// A `WM_WHISK_ICON_READY` is posted and not yet handled (coalescing).
    notify_posted: AtomicBool,
}

/// Whether the worker thread is available.
enum WorkerLink {
    Running { requests: Sender<Request>, results: Receiver<Outcome> },
    /// Thread could not be started: every app shows the placeholder.
    Unavailable,
}

/// Owner of the worker thread and the cache. Lives on the UI thread.
pub struct IconCache {
    router: HWND,
    small: u32,
    large: u32,
    entries: HashMap<String, Entry>,
    clock: Cell<u64>,
    next_request: u64,
    next_stamp: u64,
    shared: Arc<Shared>,
    link: WorkerLink,
    placeholder_small: IconBitmap,
    placeholder_large: IconBitmap,
}

impl IconCache {
    /// Starts the worker. `size_px` is the physical edge of the row icon
    /// (`physical(SMALL_LOGICAL, dpi)`); the large icon is 1.5 times that.
    /// Results arrive as `WM_WHISK_ICON_READY` on `router`.
    pub fn new(router: HWND, size_px: u32) -> Self {
        let shared = Arc::new(Shared { generation: AtomicU64::new(0), notify_posted: AtomicBool::new(false) });
        let (req_tx, req_rx) = channel::<Request>();
        let (out_tx, out_rx) = channel::<Outcome>();
        let worker_shared = Arc::clone(&shared);
        let router_raw = router.0 as usize;
        let link = match std::thread::Builder::new()
            .name("whisk-icons".into())
            .spawn(move || worker_main(req_rx, out_tx, worker_shared, router_raw))
        {
            Ok(_) => WorkerLink::Running { requests: req_tx, results: out_rx },
            Err(_) => WorkerLink::Unavailable,
        };
        let (small, large) = sizes_for(size_px);
        let mut cache = IconCache {
            router,
            small,
            large,
            entries: HashMap::new(),
            clock: Cell::new(0),
            next_request: 1,
            next_stamp: 1,
            shared,
            link,
            placeholder_small: IconBitmap { size: 0, pixels: Box::new([]), stamp: 0 },
            placeholder_large: IconBitmap { size: 0, pixels: Box::new([]), stamp: 0 },
        };
        cache.rebuild_placeholders();
        cache
    }

    /// Queues extraction if `app_key` is not cached or in flight. Never blocks.
    /// `window` is any window of the app (its icon is a fallback source) and
    /// `pid` its process. Cheap to call for every row on every list change.
    pub fn request(&mut self, app_key: &str, window: WindowId, pid: u32) {
        let attempt = match self.entries.get(app_key).map(|e| &e.state) {
            Some(EntryState::Ready(_) | EntryState::Loading { .. } | EntryState::Upgrading { .. } | EntryState::Missing) => return,
            Some(EntryState::Stock { attempts, .. }) if *attempts >= MAX_ATTEMPTS => return,
            Some(EntryState::Stock { attempts, .. }) => attempts + 1,
            None => 1,
        };
        let WorkerLink::Running { requests, .. } = &self.link else {
            self.insert(app_key, EntryState::Missing);
            return;
        };
        let id = self.next_request;
        self.next_request += 1;
        let req = Request {
            id,
            generation: self.shared.generation.load(Ordering::SeqCst),
            app_key: app_key.to_owned(),
            hwnd: window.0 as usize,
            pid,
            small: self.small,
            large: self.large,
        };
        if requests.send(req).is_ok() {
            let state = match self.entries.remove(app_key).map(|e| e.state) {
                Some(EntryState::Stock { pair, .. }) => EntryState::Upgrading { pair, request: id, attempt },
                _ => EntryState::Loading { request: id, attempt },
            };
            self.insert(app_key, state);
        } else {
            self.link = WorkerLink::Unavailable;
            self.insert(app_key, EntryState::Missing);
        }
    }

    /// Cached row icon, if ready.
    pub fn get(&self, app_key: &str) -> Option<&IconBitmap> {
        self.get_sized(app_key, IconSize::Small)
    }

    /// Cached icon of the given size, if ready.
    pub fn get_sized(&self, app_key: &str, size: IconSize) -> Option<&IconBitmap> {
        let entry = self.entries.get(app_key)?;
        let pair = match &entry.state {
            EntryState::Ready(pair) | EntryState::Stock { pair, .. } | EntryState::Upgrading { pair, .. } => pair,
            EntryState::Loading { .. } | EntryState::Missing => return None,
        };
        entry.last_used.set(self.tick());
        Some(match size {
            IconSize::Small => &pair.small,
            IconSize::Large => &pair.large,
        })
    }

    /// The icon if ready, otherwise the neutral placeholder of the same size.
    pub fn get_or_placeholder(&self, app_key: &str, size: IconSize) -> &IconBitmap {
        self.get_sized(app_key, size).unwrap_or_else(|| self.placeholder(size))
    }

    /// Neutral placeholder (grey tile with a window glyph).
    pub fn placeholder(&self, size: IconSize) -> &IconBitmap {
        match size {
            IconSize::Small => &self.placeholder_small,
            IconSize::Large => &self.placeholder_large,
        }
    }

    /// Current physical edges `(small, large)`.
    pub fn sizes(&self) -> (u32, u32) {
        (self.small, self.large)
    }

    /// Moves finished results from the worker into the cache (call on
    /// `WM_WHISK_ICON_READY`). Returns true if any visible icon changed.
    pub fn collect_ready(&mut self) -> bool {
        // Clear before draining: a result sent after this point posts a new message.
        self.shared.notify_posted.store(false, Ordering::SeqCst);
        let outcomes: Vec<Outcome> = match &self.link {
            WorkerLink::Running { results, .. } => results.try_iter().collect(),
            WorkerLink::Unavailable => return false,
        };
        let generation = self.shared.generation.load(Ordering::SeqCst);
        let mut changed = false;
        for out in outcomes {
            if out.generation != generation {
                continue;
            }
            // Only accept the result of the request currently recorded for this key.
            let attempt = match self.entries.get(&out.app_key).map(|e| &e.state) {
                Some(EntryState::Loading { request, attempt } | EntryState::Upgrading { request, attempt, .. }) if *request == out.id => {
                    *attempt
                }
                _ => continue,
            };
            let upgrading = matches!(self.entries.get(&out.app_key).map(|e| &e.state), Some(EntryState::Upgrading { .. }));
            let small = self.bitmap(self.small, out.result.small);
            let large = self.bitmap(self.large, out.result.large);
            let pair = IconPair { small, large, source: out.result.source };
            let state = match pair.source {
                IconSource::Stock => EntryState::Stock { pair, attempts: attempt },
                _ => EntryState::Ready(pair),
            };
            // An upgrade that found the stock icon again changes nothing on screen.
            changed |= !(upgrading && matches!(state, EntryState::Stock { .. }));
            self.insert(&out.app_key, state);
        }
        changed
    }

    /// DPI or theme changed: drop cached bitmaps and re-render at `size_px`
    /// (the row size; large follows). Calling it with the same size re-renders
    /// too, which is what a light/dark theme switch needs. Callers must
    /// `request` the live apps again afterwards.
    pub fn set_size(&mut self, size_px: u32) {
        let (small, large) = sizes_for(size_px);
        self.small = small;
        self.large = large;
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        self.entries.clear();
        self.rebuild_placeholders();
    }

    /// Drops icons for app keys not in `live`.
    pub fn retain(&mut self, live: &mut dyn Iterator<Item = &str>) {
        let live: std::collections::HashSet<&str> = live.collect();
        self.entries.retain(|k, _| live.contains(k.as_str()));
    }

    /// Every cached app key.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Source of a ready icon (diagnostics).
    pub fn source(&self, app_key: &str) -> Option<IconSource> {
        match &self.entries.get(app_key)?.state {
            EntryState::Ready(pair) | EntryState::Stock { pair, .. } | EntryState::Upgrading { pair, .. } => Some(pair.source),
            EntryState::Loading { .. } | EntryState::Missing => None,
        }
    }

    /// Number of cached entries (diagnostics, tests).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn tick(&self) -> u64 {
        let t = self.clock.get() + 1;
        self.clock.set(t);
        t
    }

    fn bitmap(&mut self, size: u32, pixels: Vec<u8>) -> IconBitmap {
        let stamp = self.next_stamp;
        self.next_stamp += 1;
        IconBitmap { size, pixels: pixels.into_boxed_slice(), stamp }
    }

    fn rebuild_placeholders(&mut self) {
        self.placeholder_small = self.bitmap(self.small, pixels::placeholder(self.small as usize));
        self.placeholder_large = self.bitmap(self.large, pixels::placeholder(self.large as usize));
    }

    /// Inserts or replaces an entry, evicting the least recently used finished
    /// entry when the cache is full. Loading entries are never evicted.
    fn insert(&mut self, app_key: &str, state: EntryState) {
        let now = self.tick();
        if let Some(e) = self.entries.get_mut(app_key) {
            e.state = state;
            e.last_used.set(now);
            return;
        }
        if self.entries.len() >= MAX_ENTRIES {
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| !matches!(e.state, EntryState::Loading { .. } | EntryState::Upgrading { .. }))
                .min_by_key(|(_, e)| e.last_used.get())
                .map(|(k, _)| k.clone());
            if let Some(k) = victim {
                self.entries.remove(&k);
            }
        }
        self.entries.insert(app_key.to_owned(), Entry { state, last_used: Cell::new(now) });
    }
}

fn sizes_for(small: u32) -> (u32, u32) {
    let small = small.clamp(8, 256);
    (small, (small * LARGE_LOGICAL + SMALL_LOGICAL / 2) / SMALL_LOGICAL)
}

// ---------------------------------------------------------------------------
// Worker thread
// ---------------------------------------------------------------------------

fn worker_main(requests: Receiver<Request>, results: Sender<Outcome>, shared: Arc<Shared>, router: usize) {
    // SAFETY: called once at the start of this thread; the apartment lives as
    // long as the thread. The shell image factory needs an STA.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // SAFETY: pseudo-handle of the current thread; lowering our own priority is always valid.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    let mut ctx = Extractor::new();
    while let Ok(req) = requests.recv() {
        if req.generation != shared.generation.load(Ordering::SeqCst) {
            continue; // stale after set_size; the UI dropped the entry already
        }
        let result = extract(&mut ctx, &req.app_key, req.hwnd, req.pid, req.small, req.large);
        let out = Outcome { id: req.id, generation: req.generation, app_key: req.app_key, result };
        if results.send(out).is_err() {
            break; // IconCache dropped
        }
        if !shared.notify_posted.swap(true, Ordering::SeqCst) {
            // SAFETY: plain post to a window handle; if the router is gone the call just fails.
            let posted =
                unsafe { PostMessageW(Some(HWND(router as *mut _)), WM_WHISK_ICON_READY, WPARAM(req.id as usize), LPARAM(0)) };
            if posted.is_err() {
                shared.notify_posted.store(false, Ordering::SeqCst);
            }
        }
    }
    // Thread exits; COM is torn down with it (no CoUninitialize needed for process lifetime).
}

/// Per-thread reusable state for extraction.
pub(crate) struct Extractor {
    /// Memory DC used only as the `GetDIBits` context.
    dc: windows::Win32::Graphics::Gdi::HDC,
    /// The stock application icon, rendered once per size pair.
    stock: Option<(u32, u32, Vec<u8>, Vec<u8>)>,
}

impl Extractor {
    pub(crate) fn new() -> Self {
        // SAFETY: creates a memory DC compatible with the screen; deleted in Drop.
        let dc = unsafe { CreateCompatibleDC(None) };
        Extractor { dc, stock: None }
    }

    /// The stock application icon at both sizes (cached).
    fn stock(&mut self, small: u32, large: u32) -> Extracted {
        if !matches!(&self.stock, Some((s, l, _, _)) if *s == small && *l == large) {
            let sys = system_dir();
            let imageres = format!("{sys}\\imageres.dll");
            // Resource id 15 of imageres.dll is the shell's "application" icon.
            let from_file = |ctx: &mut Extractor, size: u32| file_icon(ctx, &imageres, -15, size);
            let s = from_file(self, small).or_else(|| system_app_icon(self, small)).unwrap_or_else(|| pixels::placeholder(small as usize));
            let l = from_file(self, large).or_else(|| system_app_icon(self, large)).unwrap_or_else(|| pixels::placeholder(large as usize));
            self.stock = Some((small, large, s, l));
        }
        let (_, _, s, l) = self.stock.as_ref().expect("just set");
        Extracted { small: s.clone(), large: l.clone(), source: IconSource::Stock }
    }
}

/// `%SystemRoot%\System32`.
fn system_dir() -> String {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    // SAFETY: buffer of the length passed.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() { "C:\\Windows\\System32".to_owned() } else { String::from_utf16_lossy(&buf[..n]) }
}

/// Icon `index` (negative: resource id) of a PE file, rendered by the system
/// at exactly `size` px, premultiplied. No COM, no shell.
fn file_icon(ctx: &mut Extractor, path: &str, index: i32, size: u32) -> Option<Vec<u8>> {
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, PrivateExtractIconsW};
    let w: Vec<u16> = path.encode_utf16().collect();
    if w.len() >= 260 {
        return None;
    }
    let mut buf = [0u16; 260];
    buf[..w.len()].copy_from_slice(&w);
    let mut icons = [HICON::default(); 1];
    // SAFETY: `buf` is a NUL-terminated MAX_PATH buffer and `icons` has room
    // for the one icon requested; we own and destroy the returned HICON.
    let got = unsafe { PrivateExtractIconsW(&buf, index, size as i32, size as i32, Some(&mut icons), None, 0) };
    if got == 0 || got == u32::MAX || icons[0].is_invalid() {
        return None;
    }
    let img = icon_image(ctx, icons[0]);
    // SAFETY: the icon was created for us by PrivateExtractIconsW.
    let _ = unsafe { DestroyIcon(icons[0]) };
    Some(img?.fit(size as usize))
}

/// Last resort: the shared system IDI_APPLICATION icon, scaled.
fn system_app_icon(ctx: &mut Extractor, size: u32) -> Option<Vec<u8>> {
    use windows::Win32::UI::WindowsAndMessaging::{IDI_APPLICATION, LoadIconW};
    // SAFETY: a shared system icon; it is never destroyed.
    let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }.ok()?;
    Some(icon_image(ctx, icon)?.fit(size as usize))
}

impl Drop for Extractor {
    fn drop(&mut self) {
        if !self.dc.is_invalid() {
            // SAFETY: we created this DC and nothing else holds it.
            let _ = unsafe { DeleteDC(self.dc) };
        }
    }
}

/// Finds the best icon for an app and renders it at both sizes; ends with the
/// stock icon, so it always returns a picture. Runs on the worker (or the
/// dump) thread; COM must be initialised (packaged apps only).
fn extract(ctx: &mut Extractor, app_key: &str, hwnd: usize, pid: u32, small: u32, large: u32) -> Extracted {
    find_icon(ctx, app_key, hwnd, pid, small, large).unwrap_or_else(|| ctx.stock(small, large))
}

fn find_icon(ctx: &mut Extractor, app_key: &str, hwnd: usize, pid: u32, small: u32, large: u32) -> Option<Extracted> {
    let hwnd = HWND(hwnd as *mut _);
    // 0. An installed app without a window (a launch row): its key is the shell
    //    item itself, `shell:AppsFolder\<parsing name>`.
    if whisk_core::apps::is_app_key(app_key) {
        let (s, l) = (shell_image(ctx, app_key, small)?, shell_image(ctx, app_key, large)?);
        return Some(Extracted { small: s, large: l, source: IconSource::Package });
    }
    // 1. Packaged app: the shell renders its logo at the exact size and theme.
    if let Some(aumid) = resolve_aumid(app_key, hwnd, pid) {
        let path = format!("shell:AppsFolder\\{aumid}");
        if let (Some(s), Some(l)) = (shell_image(ctx, &path, small), shell_image(ctx, &path, large)) {
            return Some(Extracted { small: s, large: l, source: IconSource::Package });
        }
    }
    // 2./3. Window icon and executable icon.
    let window = window_icon(ctx, hwnd);
    let exe = exe_path(app_key, pid).and_then(|p| {
        let s = file_icon(ctx, &p, 0, small)?;
        let l = file_icon(ctx, &p, 0, large)?;
        Some((s, l))
    });
    match (window, exe) {
        (Some(w), Some((es, el))) => {
            // A window icon at least as large as the big target is sharp after downscaling.
            let use_window = w.width >= large as usize
                || pixels::difference(&w.pixels, w.width, w.height, &el, large as usize, large as usize)
                    > SAME_PICTURE_MAX_DIFF;
            if use_window {
                Some(w.render(small, large, IconSource::Window))
            } else {
                Some(Extracted { small: es, large: el, source: IconSource::Executable })
            }
        }
        (Some(w), None) => Some(w.render(small, large, IconSource::Window)),
        (None, Some((s, l))) => Some(Extracted { small: s, large: l, source: IconSource::Executable }),
        (None, None) => None,
    }
}

/// Premultiplied pixels at the image's native size.
struct Image {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
}

impl Image {
    fn render(&self, small: u32, large: u32, source: IconSource) -> Extracted {
        Extracted { small: self.fit(small as usize), large: self.fit(large as usize), source }
    }

    /// Scales into a `size` x `size` square, keeping the aspect ratio, centred.
    fn fit(&self, size: usize) -> Vec<u8> {
        if self.width == size && self.height == size {
            return self.pixels.clone();
        }
        let scale = size as f32 / self.width.max(self.height) as f32;
        let w = ((self.width as f32 * scale).round() as usize).clamp(1, size);
        let h = ((self.height as f32 * scale).round() as usize).clamp(1, size);
        let scaled = pixels::resize(&self.pixels, self.width, self.height, w, h);
        if w == size && h == size {
            return scaled;
        }
        let mut out = vec![0u8; size * size * 4];
        pixels::blit_over(&mut out, size, &scaled, w, h, (size - w) / 2, (size - h) / 2, 1);
        out
    }
}

/// True for strings shaped like an AppUserModelID of a packaged app
/// (`Family_publisherhash!AppId`) rather than a file path.
fn looks_like_aumid(key: &str) -> bool {
    key.contains('!') && !key.contains('\\') && !key.contains('/')
}

fn resolve_aumid(app_key: &str, hwnd: HWND, pid: u32) -> Option<String> {
    if looks_like_aumid(app_key) {
        return Some(app_key.to_owned());
    }
    if let Some(id) = process_aumid(pid) {
        return Some(id);
    }
    // UWP apps live in an ApplicationFrameHost frame: ask the frame, then its CoreWindow child.
    let exe = exe_path(app_key, pid).unwrap_or_default().to_ascii_lowercase();
    if exe.ends_with("\\applicationframehost.exe") {
        if let Some(id) = window_aumid(hwnd).filter(|s| looks_like_aumid(s)) {
            return Some(id);
        }
        // SAFETY: read-only window lookups; a stale HWND just yields None / 0.
        let core = unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) };
        if let Ok(core) = core {
            let mut child_pid = 0u32;
            // SAFETY: valid out pointer.
            unsafe { GetWindowThreadProcessId(core, Some(&mut child_pid)) };
            if child_pid != 0 {
                return process_aumid(child_pid);
            }
        }
    }
    None
}

/// Opens `pid` for limited query; the handle is closed on drop.
struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        // SAFETY: plain kernel call; the handle is owned by the returned guard.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok().map(ProcessHandle)
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: we own this handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// AUMID of a packaged process, or None for unpackaged ones.
fn process_aumid(pid: u32) -> Option<String> {
    let p = ProcessHandle::open(pid)?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: buffer and length describe a valid writable array.
    let err = unsafe { GetApplicationUserModelId(p.0, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if err.0 != 0 || len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
}

/// `PKEY_AppUserModel_ID` set on a window, if any.
fn window_aumid(hwnd: HWND) -> Option<String> {
    const PKEY_APPUSERMODEL_ID: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
    // SAFETY: COM call on this thread's apartment; the store is released on drop.
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd) }.ok()?;
    // SAFETY: key is a valid PROPERTYKEY; the PROPVARIANT is freed by its Drop.
    let value = unsafe { store.GetValue(&PKEY_APPUSERMODEL_ID) }.ok()?;
    // SAFETY: value is a valid, initialised PROPVARIANT.
    let b = unsafe { PropVariantToBSTR(&value) }.ok()?;
    let s = String::from_utf16_lossy(&b);
    (!s.is_empty()).then_some(s)
}

/// Executable path for an app: the key itself if it is a path, else the process image.
fn exe_path(app_key: &str, pid: u32) -> Option<String> {
    if app_key.contains('\\') && app_key.to_ascii_lowercase().ends_with(".exe") {
        return Some(app_key.to_owned());
    }
    let p = ProcessHandle::open(pid)?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buffer and length describe a valid writable array.
    unsafe { QueryFullProcessImageNameW(p.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Renders a shell item's icon at exactly `size` px (no thumbnails), premultiplied.
fn shell_image(ctx: &mut Extractor, path: &str, size: u32) -> Option<Vec<u8>> {
    let w = wide(path);
    // SAFETY: `w` is NUL-terminated and outlives the call.
    let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.ok()?;
    let sz = SIZE { cx: size as i32, cy: size as i32 };
    // SAFETY: COM call; the returned HBITMAP is owned by us and deleted below.
    let hbm = unsafe { factory.GetImage(sz, SIIGBF_ICONONLY) }.ok()?;
    let img = read_bitmap(ctx, hbm);
    // SAFETY: we own the bitmap and it is not selected into any DC.
    let _ = unsafe { DeleteObject(HGDIOBJ(hbm.0)) };
    let mut img = img?;
    pixels::normalize_to_premultiplied(&mut img.pixels, None);
    if pixels::is_blank(&img.pixels) {
        return None;
    }
    Some(img.fit(size as usize))
}

/// Copies a bitmap's pixels as top-down 32-bit BGRA (alpha as stored, not normalised).
fn read_bitmap(ctx: &mut Extractor, hbm: HBITMAP) -> Option<Image> {
    let mut bm = BITMAP::default();
    // SAFETY: out pointer to a BITMAP of the size we pass.
    let n = unsafe { GetObjectW(HGDIOBJ(hbm.0), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) };
    if n == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 || bm.bmWidth > 1024 || bm.bmHeight.abs() > 2048 {
        return None;
    }
    let (w, h) = (bm.bmWidth as usize, bm.bmHeight.unsigned_abs() as usize);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; w * h * 4];
    // SAFETY: `px` holds exactly w*h 32-bit pixels as described by `bmi`; the bitmap is not selected into `ctx.dc`.
    let lines = unsafe { GetDIBits(ctx.dc, hbm, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS) };
    (lines == h as i32).then_some(Image { pixels: px, width: w, height: h })
}

/// Converts an HICON (not owned: it belongs to the window or class) to
/// premultiplied pixels. The bitmaps `GetIconInfo` creates are deleted here.
fn icon_image(ctx: &mut Extractor, icon: HICON) -> Option<Image> {
    let mut ii = ICONINFO::default();
    // SAFETY: valid out pointer; on success we own ii.hbmColor and ii.hbmMask.
    unsafe { GetIconInfo(icon, &mut ii) }.ok()?;
    let color = (!ii.hbmColor.is_invalid()).then(|| read_bitmap(ctx, ii.hbmColor)).flatten();
    let mask = (!ii.hbmMask.is_invalid()).then(|| read_bitmap(ctx, ii.hbmMask)).flatten();
    for hbm in [ii.hbmColor, ii.hbmMask] {
        if !hbm.is_invalid() {
            // SAFETY: GetIconInfo created these copies for us; not selected into any DC.
            let _ = unsafe { DeleteObject(HGDIOBJ(hbm.0)) };
        }
    }
    // Monochrome icons (no colour bitmap) are not worth supporting in 2026.
    let mut img = color?;
    let mask = mask.filter(|m| m.width == img.width && m.height == img.height);
    pixels::normalize_to_premultiplied(&mut img.pixels, mask.as_ref().map(|m| m.pixels.as_slice()));
    (!pixels::is_blank(&img.pixels)).then_some(img)
}

/// The window's own icon, largest available: `WM_GETICON` (hang-safe), then the class icon.
fn window_icon(ctx: &mut Extractor, hwnd: HWND) -> Option<Image> {
    // SAFETY: IsWindow accepts any value.
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let get = |kind: u32| -> HICON {
        let mut result = 0usize;
        // SAFETY: WM_GETICON has no pointer parameters; SMTO_ABORTIFHUNG|SMTO_BLOCK and
        // a short timeout bound the wait if the target is hung.
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                GETICON_TIMEOUT_MS,
                Some(&mut result),
            )
        };
        if ok.0 == 0 { HICON::default() } else { HICON(result as *mut _) }
    };
    // SAFETY: reads a class field of a (possibly foreign) window; returns 0 if unset.
    let class = |idx| HICON(unsafe { GetClassLongPtrW(hwnd, idx) } as *mut _);
    let mut best: Option<Image> = None;
    for icon in [get(ICON_BIG), class(GCLP_HICON), get(ICON_SMALL2), get(ICON_SMALL), class(GCLP_HICONSM)] {
        if icon.is_invalid() {
            continue;
        }
        if let Some(img) = icon_image(ctx, icon) {
            if best.as_ref().is_none_or(|b| img.width > b.width) {
                best = Some(img);
            }
            if best.as_ref().is_some_and(|b| b.width >= 48) {
                break;
            }
        }
    }
    best
}

// ---------------------------------------------------------------------------
// Verification dump
// ---------------------------------------------------------------------------

/// Diagnostic: extracts the icon of every app with a visible top-level window
/// (synchronously, on the calling thread), writes `<n>-<small|large>.png` per
/// app plus `sheet.png` (each row: small on dark, large on dark, large on
/// light, large zoomed 3x on dark) and `index.txt` into `dir`. `passes` > 1
/// repeats the extraction to measure handle growth. Returns the index text.
///
/// Meant for `whisk.exe --dump-icons DIR` (wired by the integrator).
pub fn dump_open_windows(dir: &std::path::Path, dpi: u32, passes: u32) -> std::io::Result<String> {
    use std::fmt::Write as _;
    use windows::Win32::Foundation::TRUE;
    use windows::core::BOOL;
    use windows::Win32::System::Threading::{GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowTextLengthW, IsWindowVisible, WS_EX_TOOLWINDOW,
    };

    // SAFETY: initialise COM on this thread (idempotent if already done).
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    std::fs::create_dir_all(dir)?;

    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed to EnumWindows below, alive for the call.
        let list = unsafe { &mut *(lp.0 as *mut Vec<usize>) };
        // SAFETY: read-only queries on an enumerated window.
        let ok = unsafe {
            IsWindowVisible(hwnd).as_bool()
                && GetWindowTextLengthW(hwnd) > 0
                && (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
        };
        if ok {
            list.push(hwnd.0 as usize);
        }
        TRUE
    }
    let mut hwnds: Vec<usize> = Vec::new();
    // SAFETY: callback only touches `hwnds` through the LPARAM during the call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&raw mut hwnds) as isize)) };

    // Group by app key the way winlist does: AUMID if any, else lower-cased exe path.
    let mut apps: Vec<(String, usize, u32)> = Vec::new();
    for &h in &hwnds {
        let mut pid = 0u32;
        // SAFETY: valid out pointer.
        unsafe { GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut pid)) };
        let key = resolve_aumid("", HWND(h as *mut _), pid)
            .or_else(|| exe_path("", pid).map(|p| p.to_ascii_lowercase()))
            .unwrap_or_else(|| format!("pid:{pid}"));
        if !apps.iter().any(|(k, _, _)| *k == key) {
            apps.push((key, h, pid));
        }
    }

    let small = physical(SMALL_LOGICAL, dpi);
    let large = physical(LARGE_LOGICAL, dpi);
    // SAFETY: pseudo-handle of this process.
    let gui = || unsafe {
        (GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS), GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS))
    };
    let mut ctx = Extractor::new();
    let before = gui();
    let mut index = String::new();
    let mut results = Vec::new();
    let mut first_pass_ms = 0.0;
    let mut gui_after_first = before;
    for pass in 0..passes.max(1) {
        let t = std::time::Instant::now();
        results.clear();
        for (key, h, pid) in &apps {
            let t1 = std::time::Instant::now();
            let r = Some(extract(&mut ctx, key, *h, *pid, small, large));
            results.push((key.clone(), r, t1.elapsed().as_secs_f64() * 1000.0));
        }
        if pass == 0 {
            first_pass_ms = t.elapsed().as_secs_f64() * 1000.0;
            gui_after_first = gui();
        }
    }
    let after = gui();
    let _ = writeln!(
        index,
        "dpi={dpi} small={small} large={large} apps={} first_pass_ms={first_pass_ms:.1} passes={passes}",
        apps.len()
    );
    let _ = writeln!(
        index,
        "gdi/user handles: before={:?} after_first_pass={:?} after_all_passes={:?}",
        before, gui_after_first, after
    );

    let zoom = 3usize;
    let (s, l) = (small as usize, large as usize);
    let cell = l * zoom + 8;
    let row_h = cell;
    let width = 8 + (s + 8) + (l + 8) * 2 + cell;
    let mut sheet = vec![0u8; width * row_h * results.len().max(1) * 4];
    let place = placeholder_pair(small, large);
    for (i, (key, r, ms)) in results.iter().enumerate() {
        let (sp, lp, src) = match r {
            Some(ex) => (&ex.small, &ex.large, format!("{:?}", ex.source)),
            None => (&place.0, &place.1, "MISSING (placeholder)".to_owned()),
        };
        std::fs::write(dir.join(format!("{i:02}-small.png")), pixels::encode_png(sp, s, s))?;
        std::fs::write(dir.join(format!("{i:02}-large.png")), pixels::encode_png(lp, l, l))?;
        let _ = writeln!(index, "{i:02} {src:<10} {ms:6.1} ms  {key}");
        // Backgrounds: dark (#202020) except the light (#f3f3f3) third column.
        let y0 = i * row_h;
        let dark_end = 8 + (s + 8) + (l + 8);
        for y in y0..y0 + row_h {
            for x in 0..width {
                let light = x >= dark_end && x < dark_end + l + 8;
                let v = if light { 0xf3 } else { 0x20 };
                sheet[(y * width + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        pixels::blit_over(&mut sheet, width, sp, s, s, 8, y0 + 4, 1);
        pixels::blit_over(&mut sheet, width, lp, l, l, 8 + s + 8, y0 + 4, 1);
        pixels::blit_over(&mut sheet, width, lp, l, l, dark_end + 4, y0 + 4, 1);
        pixels::blit_over(&mut sheet, width, lp, l, l, dark_end + l + 8 + 4, y0 + 4, zoom);
    }
    std::fs::write(dir.join("sheet.png"), pixels::encode_png(&sheet, width, row_h * results.len().max(1)))?;
    let p = placeholder_pair(small, large);
    std::fs::write(dir.join("placeholder-large.png"), pixels::encode_png(&p.1, l, l))?;
    std::fs::write(dir.join("index.txt"), &index)?;
    drop(ctx);
    Ok(index)
}

fn placeholder_pair(small: u32, large: u32) -> (Vec<u8>, Vec<u8>) {
    (pixels::placeholder(small as usize), pixels::placeholder(large as usize))
}
