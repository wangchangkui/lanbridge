pub mod apps;
pub mod capture;
pub mod eyes;
pub mod hooks;
pub mod input;
pub mod win;

pub const NAME: &str = "Windows PC";
pub const SELECT_ALL: &str = "ctrl+a";
/// Example shortcut and app for the model's instructions.
pub const EXAMPLES: (&str, &str) = ("ctrl+s", "Notepad");
pub const KEY_STORE: &str = "Windows Credential Manager";

/// Whether the system lets SkyShot work. The error is shown to the user.
pub fn ready() -> Result<(), String> {
    Ok(())
}

/// Whether looking at the screen now is allowed and won't bring up a prompt.
pub fn permitted() -> bool {
    ready().is_ok()
}

/// For big files that can be fetched again. Not in the program's own folder, which updates replace.
pub fn data_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("SkyShot Data")
}

pub fn settings_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("SkyShot")
}
