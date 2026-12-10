//! Embeds Win32 resources. Owner: shell.
//!
//! - `RT_MANIFEST` 1: `whisk.manifest` (per-monitor-v2 DPI awareness, Windows
//!   10/11 supportedOS, common controls v6, asInvoker so there is never a UAC
//!   prompt, UTF-8 code page). `@VERSION@` is replaced with the crate version.
//! - `RT_GROUP_ICON` 1: the app icon (`res/whisk.ico`; Explorer shows the first
//!   group). `RT_GROUP_ICON` 2: the paused tray icon (`res/whisk-paused.ico`).
//!   Both are drawn by `tools/make_icon.py` and committed.
//! - `RT_VERSION` 1: version info; FileDescription "Whisk" is the name Task
//!   Manager shows.
//!
//! lld-link cannot embed a manifest with /MANIFEST:EMBED without mt.exe, but it
//! accepts compiled `.res` files and converts them itself. So we write the `.res`
//! format directly (it is tiny and documented) instead of needing rc.exe or
//! llvm-rc on the build machine.

use std::path::{Path, PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
const CREATEPROCESS_MANIFEST_RESOURCE_ID: u16 = 1;
const LANG_EN_US: u16 = 0x0409;
/// MOVEABLE | PURE | DISCARDABLE, what rc.exe emits.
const MEMORY_FLAGS: u16 = 0x1030;
/// MOVEABLE | DISCARDABLE, what rc.exe emits for RT_ICON.
const ICON_FLAGS: u16 = 0x1010;

/// Icon group resource ids; `shell::tray` loads them by these numbers.
const ICON_APP: u16 = 1;
const ICON_PAUSED: u16 = 2;

/// Appends one resource entry with a numeric type and numeric name.
fn push_resource(out: &mut Vec<u8>, ty: u16, name: u16, lang: u16, flags: u16, data: &[u8]) {
    let header_size: u32 = 32;
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&header_size.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // TYPE: ordinal
    out.extend_from_slice(&ty.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // NAME: ordinal
    out.extend_from_slice(&name.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&lang.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    pad4(out);
}

fn pad4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Splits an .ico file into RT_ICON images (ids from `*next_id`) and one
/// RT_GROUP_ICON directory that refers to them by id.
fn push_icon_group(res: &mut Vec<u8>, ico_path: &Path, group_id: u16, next_id: &mut u16) {
    let ico = std::fs::read(ico_path).unwrap_or_else(|e| panic!("read {}: {e}", ico_path.display()));
    assert!(ico.len() >= 6 && u16_at(&ico, 0) == 0 && u16_at(&ico, 2) == 1, "{} is not an .ico", ico_path.display());
    let count = u16_at(&ico, 4) as usize;
    let mut group = Vec::with_capacity(6 + 14 * count);
    group.extend_from_slice(&ico[0..6]); // reserved, type 1, count
    for i in 0..count {
        let e = 6 + 16 * i;
        let size = u32_at(&ico, e + 8) as usize;
        let offset = u32_at(&ico, e + 12) as usize;
        let id = *next_id;
        *next_id += 1;
        push_resource(res, RT_ICON, id, LANG_EN_US, ICON_FLAGS, &ico[offset..offset + size]);
        group.extend_from_slice(&ico[e..e + 12]); // width..bytesInRes, identical layout
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_resource(res, RT_GROUP_ICON, group_id, LANG_EN_US, MEMORY_FLAGS, &group);
}

/// One VS_VERSIONINFO-style node: header, key, value, children, each 4-aligned.
enum Value<'a> {
    None,
    Binary(&'a [u8]),
    Text(&'a str),
}

fn version_node(key: &str, value: Value, children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0u8; 6];
    for c in key.encode_utf16().chain([0]) {
        out.extend_from_slice(&c.to_le_bytes());
    }
    pad4(&mut out);
    let (value_len, ty) = match value {
        Value::None => (0u16, 0u16),
        Value::Binary(b) => {
            out.extend_from_slice(b);
            (b.len() as u16, 0)
        }
        Value::Text(t) => {
            let mut n = 0u16;
            for c in t.encode_utf16().chain([0]) {
                out.extend_from_slice(&c.to_le_bytes());
                n += 1;
            }
            (n, 1)
        }
    };
    for child in children {
        pad4(&mut out);
        out.extend_from_slice(child);
    }
    let len = out.len() as u16;
    out[0..2].copy_from_slice(&len.to_le_bytes());
    out[2..4].copy_from_slice(&value_len.to_le_bytes());
    out[4..6].copy_from_slice(&ty.to_le_bytes());
    out
}

/// (major, minor, patch) of a semver string; pre-release tags are dropped.
fn numeric_version(version: &str) -> (u16, u16, u16) {
    let mut parts = version.split(['.', '-', '+']).map(|p| p.parse::<u16>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

fn version_resource(version: &str) -> Vec<u8> {
    let (major, minor, patch) = numeric_version(version);
    let ms = (u32::from(major) << 16) | u32::from(minor);
    let ls = u32::from(patch) << 16;
    let mut fixed = Vec::with_capacity(52);
    for v in [
        0xFEEF_04BDu32, // dwSignature
        0x0001_0000,    // dwStrucVersion
        ms,             // dwFileVersionMS
        ls,             // dwFileVersionLS
        ms,             // dwProductVersionMS
        ls,             // dwProductVersionLS
        0x3F,           // dwFileFlagsMask
        0,              // dwFileFlags
        0x0004_0004,    // dwFileOS: VOS_NT_WINDOWS32
        1,              // dwFileType: VFT_APP
        0,              // dwFileSubtype
        0,              // dwFileDateMS
        0,              // dwFileDateLS
    ] {
        fixed.extend_from_slice(&v.to_le_bytes());
    }
    let dotted = format!("{major}.{minor}.{patch}.0");
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "Whisk"),
        ("FileDescription", "Whisk"),
        ("FileVersion", dotted.as_str()),
        ("InternalName", "whisk"),
        ("LegalCopyright", "MIT License"),
        ("OriginalFilename", "whisk.exe"),
        ("ProductName", "Whisk"),
        ("ProductVersion", version),
        ("Comments", "Fast Alt+Tab replacement for Windows 11"),
    ]
    .iter()
    .map(|(k, v)| version_node(k, Value::Text(v), &[]))
    .collect();
    let table = version_node("040904B0", Value::None, &strings);
    let string_info = version_node("StringFileInfo", Value::None, &[table]);
    let translation = [0x09u8, 0x04, 0xB0, 0x04]; // en-US, Unicode code page 1200
    let var = version_node("Translation", Value::Binary(&translation), &[]);
    let var_info = version_node("VarFileInfo", Value::None, &[var]);
    version_node("VS_VERSION_INFO", Value::Binary(&fixed), &[string_info, var_info])
}

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let target = std::env::var("TARGET").unwrap_or_default();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    println!("cargo:rerun-if-changed=whisk.manifest");
    println!("cargo:rerun-if-changed=res/whisk.ico");
    println!("cargo:rerun-if-changed=res/whisk-paused.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if !target.contains("windows-msvc") {
        return;
    }
    let manifest = std::fs::read_to_string(dir.join("whisk.manifest")).expect("read whisk.manifest");
    let (major, minor, patch) = numeric_version(&version);
    let manifest = manifest.replace("@VERSION@", &format!("{major}.{minor}.{patch}.0"));
    let mut res = Vec::new();
    push_resource(&mut res, 0, 0, 0, 0, &[]); // mandatory empty first entry
    push_resource(
        &mut res,
        RT_MANIFEST,
        CREATEPROCESS_MANIFEST_RESOURCE_ID,
        LANG_EN_US,
        MEMORY_FLAGS,
        manifest.as_bytes(),
    );
    let mut next_icon_id = 1;
    push_icon_group(&mut res, &dir.join("res/whisk.ico"), ICON_APP, &mut next_icon_id);
    push_icon_group(&mut res, &dir.join("res/whisk-paused.ico"), ICON_PAUSED, &mut next_icon_id);
    push_resource(&mut res, RT_VERSION, 1, LANG_EN_US, MEMORY_FLAGS, &version_resource(&version));
    let res_path = out_dir.join("whisk.res");
    std::fs::write(&res_path, res).expect("write whisk.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
