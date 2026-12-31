//! Installed apps are bundles in a few known folders.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const ALIASES: &[(&str, &str)] = &[
    ("chrome", "google chrome"),
    ("edge", "microsoft edge"),
    ("brave", "brave browser"),
    ("vscode", "visual studio code"),
    ("vs code", "visual studio code"),
    ("code", "visual studio code"),
    ("files", "finder"),
    ("file explorer", "finder"),
    ("explorer", "finder"),
    ("notepad", "textedit"),
    ("text editor", "textedit"),
    ("calc", "calculator"),
    ("settings", "system settings"),
    ("system preferences", "system settings"),
    ("task manager", "activity monitor"),
    ("command prompt", "terminal"),
    ("cmd", "terminal"),
    ("word", "microsoft word"),
    ("excel", "microsoft excel"),
    ("powerpoint", "microsoft powerpoint"),
];

pub const BUILT_IN: &[(&str, &str)] = &[
    ("finder", "/System/Library/CoreServices/Finder.app"),
    ("downloads", "~/Downloads"),
    ("documents", "~/Documents"),
    ("pictures", "~/Pictures"),
    ("videos", "~/Movies"),
    ("trash", "~/.Trash"),
];

/// (lower-case display name, id for `launch`)
pub fn scan() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    for dir in [
        PathBuf::from("/Applications"),
        "/System/Applications".into(),
        // Safari lives here on newer systems.
        "/System/Volumes/Preboot/Cryptexes/App/System/Applications".into(),
        home.join("Applications"),
    ] {
        walk(&dir, 2, &mut out);
    }
    out
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<(String, String)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "app") {
            let name = p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
            out.push((name, p.to_string_lossy().into()));
        } else if depth > 0 && p.is_dir() {
            walk(&p, depth - 1, out);
        }
    }
}

fn run(args: &[&str]) -> bool {
    Command::new("/usr/bin/open").args(args).status().is_ok_and(|s| s.success())
}

/// Only Windows has built-in programs that start without the app they stand for.
pub fn missing(_target: &str) -> bool {
    false
}

/// Only Windows answers a missing app with a window of its own.
pub fn asks_for_app(_process: &str) -> bool {
    false
}

pub fn launch(id: &str) -> bool {
    run(&[id])
}

/// Opens a program, folder or address the way a double-click would.
pub fn open(target: &str) -> bool {
    match target.strip_prefix('~') {
        Some(rest) => run(&[&format!("{}{rest}", std::env::var("HOME").unwrap_or_default())]),
        None => run(&[target]),
    }
}

pub fn open_in(browser: &str, url: &str) -> bool {
    run(&["-a", browser, url]) || open(url)
}
