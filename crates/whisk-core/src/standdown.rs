//! Which foreground windows keep Alt+Tab for themselves. Owner: integrator.
//!
//! A remote desktop or virtual machine window forwards Alt+Tab to the remote
//! machine when it has focus, and a full-screen Direct3D game should not be
//! minimised by a switcher. While such a window is in front, Whisk passes
//! Alt+Tab through untouched ("stands down").

/// Executables (file name, compared case-insensitively) that keep Alt+Tab.
pub const STAND_DOWN_EXES: [&str; 10] = [
    "mstsc.exe",         // Remote Desktop Connection
    "msrdc.exe",         // Remote Desktop client (Windows App, AVD)
    "vmconnect.exe",     // Hyper-V virtual machine connection
    "vmware.exe",        // VMware Workstation
    "vmplayer.exe",      // VMware Player
    "vmware-vmx.exe",    // VMware console window
    "virtualboxvm.exe",  // VirtualBox VM window
    "parsecd.exe",       // Parsec
    "vncviewer.exe",     // VNC viewers
    "windowsapp.exe",    // Windows App (cloud PC)
];

/// Window classes that keep Alt+Tab (whatever the executable is called).
pub const STAND_DOWN_CLASSES: [&str; 3] = ["TscShellContainerClass", "RAIL_WINDOW", "VMwareUnityHostWndClass"];

/// Whether Whisk should leave Alt+Tab to the foreground window.
/// `exe_path` is the full image path (or empty), `class` its window class,
/// `d3d_full_screen` whether the shell reports a full-screen Direct3D app.
pub fn stands_down(exe_path: &str, class: &str, d3d_full_screen: bool) -> bool {
    if d3d_full_screen {
        return true;
    }
    let file = exe_path.rsplit(['\\', '/']).next().unwrap_or(exe_path);
    STAND_DOWN_EXES.iter().any(|e| e.eq_ignore_ascii_case(file)) || STAND_DOWN_CLASSES.contains(&class)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_and_vm_windows_stand_down() {
        assert!(stands_down(r"C:\Windows\System32\mstsc.exe", "TscShellContainerClass", false));
        assert!(stands_down(r"C:\Windows\System32\MSTSC.EXE", "", false));
        assert!(stands_down("", "TscShellContainerClass", false));
        assert!(stands_down(r"C:\Program Files\Oracle\VirtualBox\VirtualBoxVM.exe", "Qt5QWindowIcon", false));
        assert!(stands_down(r"C:\x\game.exe", "UnityWndClass", true));
    }

    #[test]
    fn ordinary_windows_do_not() {
        assert!(!stands_down(r"C:\Windows\notepad.exe", "Notepad", false));
        assert!(!stands_down(r"C:\x\notmstsc.exe", "", false));
        assert!(!stands_down("", "", false));
    }
}
