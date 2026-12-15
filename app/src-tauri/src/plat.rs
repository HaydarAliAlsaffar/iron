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

/// A rectangle in physical pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Frame {
    fn overlap(&self, o: &Frame) -> i64 {
        let w = (self.x as i64 + self.w as i64).min(o.x as i64 + o.w as i64) - (self.x as i64).max(o.x as i64);
        let h = (self.y as i64 + self.h as i64).min(o.y as i64 + o.h as i64) - (self.y as i64).max(o.y as i64);
        if w > 0 && h > 0 { w * h } else { 0 }
    }
}

/// Put a saved frame on a screen that exists now: the screen it overlaps most (the first screen if it
/// overlaps none), shrunk to fit and moved inside. Returns the frame and the index of that screen.
/// `None` when there is no screen at all (the caller keeps its default size).
pub fn fit(f: Frame, screens: &[Frame], min: (u32, u32)) -> Option<(Frame, usize)> {
    let (i, s) = screens.iter().enumerate().filter(|(_, s)| s.w > 0 && s.h > 0).max_by_key(|(i, s)| (f.overlap(s), -(*i as i64)))?;
    let w = f.w.clamp(min.0.min(s.w), s.w);
    let h = f.h.clamp(min.1.min(s.h), s.h);
    let x = (f.x as i64).clamp(s.x as i64, s.x as i64 + (s.w - w) as i64) as i32;
    let y = (f.y as i64).clamp(s.y as i64, s.y as i64 + (s.h - h) as i64) as i32;
    Some((Frame { x, y, w, h }, i))
}
