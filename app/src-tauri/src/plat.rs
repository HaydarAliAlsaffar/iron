//! Small helpers that differ between macOS and Windows.

use std::ffi::OsString;

/// The user's home folder as the OS gives it: HOME on macOS, USERPROFILE on Windows.
pub fn home_os() -> Option<OsString> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME")
    }
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
    }
}

/// Is the system short of memory? macOS: the kernel's pressure level is warn or worse. Windows: 90%
/// or more of physical memory is in use.
pub fn memory_pressure() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::mac::memory_pressure()
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: a struct of the right size with its length set, as the call asks.
        unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() && m.dwMemoryLoad >= 90
    }
}
