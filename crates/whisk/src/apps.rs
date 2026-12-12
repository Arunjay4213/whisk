//! Installed apps: the background scan of the shell's Apps folder and starting
//! an app. Owner: integrator. The index state and the search rules live in
//! `whisk_core::apps`.
//!
//! **Scan.** [`spawn_scan`] runs on its own short-lived thread (COM STA),
//! enumerates `FOLDERID_AppsFolder` (`shell:AppsFolder`) through
//! `IShellItem` / `IEnumShellItems`, which lists classic Start menu shortcuts
//! and Store/MSIX apps in one list, sends the names and parsing names back over
//! a channel and posts `WM_WHISK_APPS_READY` to the router. Nothing runs on the
//! keyboard hook path, and opening the switcher never scans: the UI thread only
//! swaps in the finished list.
//!
//! **Launch.** [`launch`] starts `shell:AppsFolder\<parsing name>` with
//! `ShellExecuteExW` (default verb, no elevation requested) on another
//! short-lived thread, so a slow shell never stalls the UI thread. It works for
//! packaged apps and shortcuts alike. Whisk first injects an empty, tagged mouse
//! input (as activation does) and calls `AllowSetForegroundWindow`, so the new
//! app may take the foreground.

use std::sync::mpsc::Sender;
use std::time::Instant;

use whisk_core::apps::{APPS_FOLDER_PREFIX, AppEntry};
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHGetKnownFolderItem, SHGetKnownFolderPath, SIGDN, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, PostMessageW, SW_SHOWNORMAL};
use windows::core::{GUID, Interface, PCWSTR, PWSTR};

use crate::msg::WM_WHISK_APPS_READY;
use crate::shell::logging;

/// `PKEY_Link_TargetParsingPath`: the target of a shortcut item.
const PKEY_LINK_TARGET_PARSING_PATH: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };

/// One finished scan.
pub struct ScanResult {
    pub apps: Vec<AppEntry>,
    pub ms: u32,
}

/// Starts a background scan. The result goes to `tx`, then `WM_WHISK_APPS_READY`
/// is posted to `router`. Returns false if the thread could not be started.
pub fn spawn_scan(router: HWND, tx: Sender<ScanResult>) -> bool {
    let router = router.0 as usize;
    std::thread::Builder::new()
        .name("whisk-apps".into())
        .spawn(move || {
            let t = Instant::now();
            let apps = scan();
            let ms = t.elapsed().as_millis() as u32;
            if tx.send(ScanResult { apps, ms }).is_ok() {
                // SAFETY: plain post to a window handle; if the router is gone it fails harmlessly.
                let _ = unsafe { PostMessageW(Some(HWND(router as *mut _)), WM_WHISK_APPS_READY, WPARAM(0), LPARAM(0)) };
            }
        })
        .is_ok()
}

/// Enumerates the Apps folder. Runs on the scan thread.
fn scan() -> Vec<AppEntry> {
    // SAFETY: initialises COM for this (new) thread; balanced by CoUninitialize below.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let apps = enumerate().unwrap_or_else(|e| {
        logging::log(&format!("apps: scan failed: {e}"));
        Vec::new()
    });
    if init.is_ok() {
        // SAFETY: matches the successful CoInitializeEx on this thread; every COM
        // object of the scan was dropped inside `enumerate`.
        unsafe { CoUninitialize() };
    }
    apps
}

fn enumerate() -> windows::core::Result<Vec<AppEntry>> {
    // SAFETY: COM calls on this thread's apartment; interfaces are released on drop.
    let folder: IShellItem = unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)? };
    // SAFETY: as above; BHID_EnumItems yields an IEnumShellItems.
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems)? };
    let mut out = Vec::new();
    loop {
        let mut batch: [Option<IShellItem>; 16] = Default::default();
        let mut fetched = 0u32;
        // SAFETY: `batch` has room for the requested count; `fetched` is a live out-pointer.
        let hr = unsafe { items.Next(&mut batch, Some(&mut fetched)) };
        for item in batch.iter().take(fetched as usize).flatten() {
            let (Some(name), Some(parsing_name)) =
                (display_name(item, SIGDN_NORMALDISPLAY), display_name(item, SIGDN_PARENTRELATIVEPARSING))
            else {
                continue;
            };
            let exe_path = target_path(item, &parsing_name).map(|p| p.to_lowercase());
            out.push(AppEntry { name, parsing_name, exe_path });
        }
        if hr.is_err() || (fetched as usize) < batch.len() {
            break; // fewer than asked for (S_FALSE): the end of the list
        }
    }
    Ok(out)
}

/// Takes ownership of a CoTaskMem string.
fn take_pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the shell returned a valid NUL-terminated string we now own.
    let s = unsafe { p.to_string() }.ok();
    // SAFETY: allocated by the shell with CoTaskMemAlloc.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.filter(|s| !s.trim().is_empty())
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: COM call on a live item; the string is freed by take_pwstr.
    take_pwstr(unsafe { item.GetDisplayName(kind) }.ok()?)
}

/// Full path of the executable behind an item, when it is a plain shortcut:
/// the shortcut's target property, else the parsing name with its leading
/// `{known-folder-guid}` expanded, else the parsing name if it is a path.
fn target_path(item: &IShellItem, parsing_name: &str) -> Option<String> {
    if let Ok(item2) = item.cast::<IShellItem2>() {
        // SAFETY: COM call on a live item with a valid property key.
        if let Some(p) = unsafe { item2.GetString(&PKEY_LINK_TARGET_PARSING_PATH) }.ok().and_then(take_pwstr)
            && p.to_ascii_lowercase().ends_with(".exe")
        {
            return Some(p);
        }
    }
    if let Some(rest) = parsing_name.strip_prefix('{')
        && let Some((guid, tail)) = rest.split_once("}\\")
        && let Ok(id) = GUID::try_from(guid)
    {
        // SAFETY: plain shell call; the returned string is freed by take_pwstr.
        let base = unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None) }.ok().and_then(take_pwstr)?;
        return Some(format!("{base}\\{tail}"));
    }
    (parsing_name.len() > 3 && parsing_name.as_bytes()[1] == b':' && parsing_name.to_ascii_lowercase().ends_with(".exe"))
        .then(|| parsing_name.to_owned())
}

/// Starts the app with this Apps folder parsing name, without waiting for it.
/// Call on the UI thread right after the switcher hid.
pub fn launch(parsing_name: &str) {
    // Make Whisk the process with the last input so it may hand the foreground on.
    crate::activate::inject_empty_mouse();
    // SAFETY: no pointer arguments; failure only means the app may open behind.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let path = format!("{APPS_FOLDER_PREFIX}{parsing_name}");
    let spawned = std::thread::Builder::new().name("whisk-launch".into()).spawn(move || {
        // SAFETY: COM for this new thread (ShellExecuteEx may use it); balanced below.
        let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let t = Instant::now();
        let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: `info` is fully initialised and `file` outlives the call.
        let r = unsafe { ShellExecuteExW(&mut info) };
        logging::log(&format!(
            "launch {path}: {} in {} ms",
            match &r {
                Ok(()) => "started".to_owned(),
                Err(e) => format!("failed ({e})"),
            },
            t.elapsed().as_millis()
        ));
        if init.is_ok() {
            // SAFETY: matches the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    });
    if spawned.is_err() {
        logging::log("launch: could not start the launch thread");
    }
}
