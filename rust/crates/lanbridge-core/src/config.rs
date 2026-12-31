use std::path::{Path, PathBuf};

pub const APP_VERSION: &str = "v2.3.2";
pub const DEFAULT_SERVER_PORT: u16 = 8787;
pub const MAX_CLIPBOARD_ITEMS: usize = 100;
pub const DEFAULT_CHUNK_SIZE: usize = 4 * 1024 * 1024;
pub const MIN_CHUNK_SIZE: usize = 256 * 1024;
pub const MAX_CHUNK_SIZE: usize = 64 * 1024 * 1024;

pub fn resolve_data_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("LANBRIDGE_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = home_dir() {
            let support = home.join("Library/Application Support/LanBridge/data");
            let _ = std::fs::create_dir_all(&support);
            return support;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        return cwd.join("data");
    }
    PathBuf::from("data")
}

pub fn resolve_default_save_dir(data_dir: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var("LANBRIDGE_SAVE_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(home) = home_dir() {
        if home.is_dir() {
            let candidate = home.join("Downloads").join("LanBridge");
            if std::fs::create_dir_all(&candidate).is_ok() {
                return candidate;
            }
        }
    }
    data_dir.join("files")
}

pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub fn host_platform_id() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

pub fn host_source_label() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

/// Returns true when the current process is running elevated (Windows Administrator token).
pub fn is_process_elevated() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}
