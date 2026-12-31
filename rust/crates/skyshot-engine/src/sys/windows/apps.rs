//! Installed apps, from the same list the Start menu shows. It asks Windows directly:
//! starting a hidden PowerShell for this is what antivirus tools flag.

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_ANY};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem, ShellExecuteW, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const ALIASES: &[(&str, &str)] = &[
    ("chrome", "google chrome"),
    ("edge", "microsoft edge"),
    ("vscode", "visual studio code"),
    ("vs code", "visual studio code"),
    ("code", "visual studio code"),
    ("files", "file explorer"),
    ("explorer", "file explorer"),
    ("my files", "file explorer"),
    ("calc", "calculator"),
    ("cmd", "command prompt"),
    ("word", "microsoft word"),
    ("excel", "microsoft excel"),
    ("powerpoint", "microsoft powerpoint"),
];

pub const BUILT_IN: &[(&str, &str)] = &[
    ("notepad", "notepad.exe"),
    ("calculator", "calc.exe"),
    ("paint", "mspaint.exe"),
    ("file explorer", "explorer.exe"),
    ("settings", "ms-settings:"),
    ("task manager", "taskmgr.exe"),
    ("command prompt", "cmd.exe"),
    ("terminal", "wt.exe"),
    ("downloads", "shell:Downloads"),
    ("documents", "shell:Personal"),
    ("pictures", "shell:My Pictures"),
    ("videos", "shell:My Video"),
    ("recycle bin", "shell:RecycleBinFolder"),
];

/// (lower-case display name, id for `launch`)
pub fn scan() -> Vec<(String, String)> {
    // Its own thread, because COM wants to be set up once per thread.
    std::thread::spawn(|| unsafe { list() }.unwrap_or_default()).join().unwrap_or_default()
}

unsafe fn list() -> windows::core::Result<Vec<(String, String)>> {
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
    let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
    let text = |i: &IShellItem, kind| {
        let p = i.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    };
    let mut out = Vec::new();
    loop {
        let mut one = [None];
        if items.Next(&mut one, None).is_err() {
            break;
        }
        let Some(item) = one[0].take() else { break };
        if let (Some(n), Some(id)) = (text(&item, SIGDN_NORMALDISPLAY), text(&item, SIGDN_PARENTRELATIVEPARSING)) {
            let n = n.trim().to_lowercase();
            if !n.is_empty() && !id.starts_with("http") {
                out.push((n, id));
            }
        }
    }
    Ok(out)
}

fn shell_open(target: &str, args: Option<&str>) -> bool {
    let t = HSTRING::from(target);
    let a = args.map(HSTRING::from);
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &t,
            a.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr())),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    r.0 as isize > 32
}

pub fn launch(id: &str) -> bool {
    shell_open(&format!("shell:AppsFolder\\{id}"), None)
}

/// `calc.exe` only passes on to the Calculator app. Without that app it still starts happily,
/// and Windows then asks for something that opens "ms-calculator" links.
pub fn missing(target: &str) -> bool {
    target == "calc.exe" && !handles("ms-calculator")
}

fn handles(scheme: &str) -> bool {
    unsafe { RegGetValueW(HKEY_CLASSES_ROOT, &HSTRING::from(scheme), w!("URL Protocol"), RRF_RT_ANY, None, None, None) }.is_ok()
}

/// Windows asking which app to use, or offering the Store: nothing was opened.
pub fn asks_for_app(process: &str) -> bool {
    process == "openwith"
}

/// Opens a program, folder or address the way a double-click would.
pub fn open(target: &str) -> bool {
    shell_open(target, None)
}

pub fn open_in(browser: &str, url: &str) -> bool {
    shell_open(browser, Some(&format!("\"{url}\"")))
}
