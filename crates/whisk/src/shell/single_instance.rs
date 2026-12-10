//! One running Whisk per instance name: a named mutex `Local\Whisk-<instance>`. Owner: shell.

/// Held for the life of the process.
pub struct InstanceGuard {
    handle: windows::Win32::Foundation::HANDLE,
}

/// Which way acquiring the instance went.
pub enum Acquire {
    /// This process is the instance.
    Acquired(InstanceGuard),
    /// Another process already runs this instance.
    AlreadyRunning,
}

pub fn acquire(instance: &str) -> windows::core::Result<Acquire> {
    unimplemented!("single_instance::acquire (owner: shell)")
}
