//! Linux, through the X server. Wayland deliberately keeps apps from seeing or controlling
//! each other, so there SkyShot says what to do instead of half working.

pub mod apps;
pub mod capture;
pub mod eyes;
pub mod hooks;
pub mod input;
pub mod win;
mod x;

pub const NAME: &str = "Linux PC";
pub const SELECT_ALL: &str = "ctrl+a";
/// Example shortcut and app for the model's instructions.
pub const EXAMPLES: (&str, &str) = ("ctrl+s", "Files");
pub const KEY_STORE: &str = "your system keyring";

/// Whether the system lets SkyShot work. The error is shown to the user.
pub fn ready() -> Result<(), String> {
    if std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s == "wayland") {
        return Err("SkyShot can't control a Wayland session yet. Sign out, pick an X11 (Xorg) session at the sign-in screen, and try again.".into());
    }
    if x::x().is_none() {
        return Err("SkyShot couldn't reach the X server.".into());
    }
    Ok(())
}

/// Whether looking at the screen now is allowed and won't bring up a prompt.
pub fn permitted() -> bool {
    ready().is_ok()
}

/// For big files that can be fetched again.
pub fn data_dir() -> std::path::PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    var("XDG_DATA_HOME").unwrap_or_else(|| var("HOME").unwrap_or_default().join(".local/share")).join("skyshot")
}

pub fn settings_dir() -> std::path::PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    var("XDG_CONFIG_HOME").unwrap_or_else(|| var("HOME").unwrap_or_default().join(".config")).join("skyshot")
}
