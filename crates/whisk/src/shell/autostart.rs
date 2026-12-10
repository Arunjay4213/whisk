//! Start with Windows via the HKCU Run value named "Whisk". Owner: shell.

/// Whether the HKCU Run value points at this exe.
pub fn is_enabled() -> bool {
    unimplemented!("autostart::is_enabled (owner: shell)")
}

/// Adds or removes the HKCU Run value. Never touches HKLM.
pub fn set_enabled(enabled: bool) -> windows::core::Result<()> {
    unimplemented!("autostart::set_enabled (owner: shell)")
}
