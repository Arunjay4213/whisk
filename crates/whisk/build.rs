//! Embeds Win32 resources: the application manifest (per-monitor-v2 DPI
//! awareness, asInvoker so there is never a UAC prompt, UTF-8 code page).
//! Owner: shell (add the icon RT_GROUP_ICON/RT_ICON and RT_VERSION here).
//!
//! lld-link cannot embed a manifest with /MANIFEST:EMBED without mt.exe, but it
//! accepts compiled `.res` files and converts them itself. So we write the `.res`
//! format directly (it is tiny and documented) instead of needing rc.exe or
//! llvm-rc on the build machine.

use std::path::PathBuf;

const RT_MANIFEST: u16 = 24;
const CREATEPROCESS_MANIFEST_RESOURCE_ID: u16 = 1;
const LANG_EN_US: u16 = 0x0409;
/// MOVEABLE | PURE | DISCARDABLE, what rc.exe emits.
const MEMORY_FLAGS: u16 = 0x1030;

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
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rerun-if-changed=whisk.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    if !target.contains("windows-msvc") {
        return;
    }
    let manifest = std::fs::read(dir.join("whisk.manifest")).expect("read whisk.manifest");
    let mut res = Vec::new();
    push_resource(&mut res, 0, 0, 0, 0, &[]); // mandatory empty first entry
    push_resource(&mut res, RT_MANIFEST, CREATEPROCESS_MANIFEST_RESOURCE_ID, LANG_EN_US, MEMORY_FLAGS, &manifest);
    let res_path = out_dir.join("whisk.res");
    std::fs::write(&res_path, res).expect("write whisk.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
