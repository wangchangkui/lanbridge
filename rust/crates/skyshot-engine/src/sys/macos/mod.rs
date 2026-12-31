pub mod apps;
pub mod capture;
pub mod eyes;
mod ffi;
pub mod hooks;
pub mod input;
pub mod win;

use ffi::*;

pub const NAME: &str = "Mac";
pub const SELECT_ALL: &str = "cmd+a";
/// Example shortcut and app for the model's instructions.
pub const EXAMPLES: (&str, &str) = ("cmd+s", "Notes");
pub const KEY_STORE: &str = "the macOS Keychain";

/// Whether both permissions are given, without asking for them.
pub fn permitted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 && CGPreflightScreenCaptureAccess() }
}

/// Whether the system lets SkyShot work. The error is shown to the user.
pub fn ready() -> Result<(), String> {
    unsafe {
        if AXIsProcessTrusted() == 0 {
            // Shows Apple's own prompt with a button that opens the right settings page.
            let (k, v) = ([kAXTrustedCheckOptionPrompt], [kCFBooleanTrue]);
            let ask = Cf(CFDictionaryCreate(
                std::ptr::null(),
                k.as_ptr(),
                v.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks as _,
                &raw const kCFTypeDictionaryValueCallBacks as _,
            ));
            AXIsProcessTrustedWithOptions(ask.0);
            return Err("Turn on SkyShot in System Settings, Privacy & Security, Accessibility. Then try again.".into());
        }
        if !CGPreflightScreenCaptureAccess() {
            CGRequestScreenCaptureAccess();
            return Err("Turn on SkyShot in System Settings, Privacy & Security, Screen Recording. Then quit and reopen SkyShot.".into());
        }
    }
    Ok(())
}

/// For big files that can be fetched again.
pub fn data_dir() -> std::path::PathBuf {
    settings_dir()
}

pub fn settings_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/Application Support/SkyShot")
}
