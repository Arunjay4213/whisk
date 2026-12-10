//! Panic handling: panic = "abort" in release, so the hook writes the message
//! and location to the log before the process dies; the OS removes the hooks
//! with the process, so the keyboard is never left captured. Owner: shell.

/// Installs the panic hook. Call first thing in `main` for long-running modes.
pub fn install() {
    unimplemented!("panic::install (owner: shell)")
}
