//! Tiny file logger: `%LOCALAPPDATA%\Whisk\logs\<instance>.log`, size-capped,
//! never used on the hook thread. Owner: shell.

/// Opens the log for `instance`. Safe to call once at startup.
pub fn init(instance: &str) {
    unimplemented!("logging::init (owner: shell)")
}

/// Appends one line (timestamped). No-op before `init`.
pub fn log(line: &str) {
    unimplemented!("logging::log (owner: shell)")
}

/// `log!("fmt", args)` convenience.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::shell::logging::log(&format!($($t)*)) };
}
