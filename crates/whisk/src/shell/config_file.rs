//! Loads `%APPDATA%\Whisk\config.toml` (written with defaults on first run)
//! and watches it for changes. Parsing is `whisk_core::config::parse`. Owner: shell.

use whisk_core::config::{Config, ConfigWarning};

/// Path of the config file.
pub fn path() -> std::path::PathBuf {
    unimplemented!("config_file::path (owner: shell)")
}

/// Reads (creating the default file if missing) and parses. Never fails:
/// I/O errors become warnings and defaults are used.
pub fn load() -> (Config, Vec<ConfigWarning>) {
    unimplemented!("config_file::load (owner: shell)")
}
