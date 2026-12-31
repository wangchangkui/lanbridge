//! Everything that differs between Windows, macOS and Linux. Each folder offers the same
//! functions, so the rest of the engine never asks which system it is on.

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod system;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod system;

pub use system::*;

/// Year, month, day and day of the week (0 is Sunday), where the user is.
#[cfg(windows)]
pub fn today() -> (i32, u32, u32, u32) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (t.wYear.into(), t.wMonth.into(), t.wDay.into(), t.wDayOfWeek.into())
}

/// Year, month, day and day of the week (0 is Sunday), where the user is.
#[cfg(unix)]
pub fn today() -> (i32, u32, u32, u32) {
    let t = unsafe {
        let (now, mut t) = (libc::time(std::ptr::null_mut()), std::mem::zeroed::<libc::tm>());
        libc::localtime_r(&now, &mut t);
        t
    };
    (t.tm_year + 1900, t.tm_mon as u32 + 1, t.tm_mday as u32, t.tm_wday as u32)
}
