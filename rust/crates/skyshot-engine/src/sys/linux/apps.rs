//! Installed apps are described by .desktop files.

use std::collections::HashSet;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const ALIASES: &[(&str, &str)] = &[
    ("chrome", "google chrome"),
    ("edge", "microsoft edge"),
    ("vscode", "visual studio code"),
    ("vs code", "visual studio code"),
    ("code", "visual studio code"),
    ("file explorer", "files"),
    ("explorer", "files"),
    ("file manager", "files"),
    ("notepad", "text editor"),
    ("calc", "calculator"),
    ("command prompt", "terminal"),
    ("cmd", "terminal"),
    ("task manager", "system monitor"),
];

pub const BUILT_IN: &[(&str, &str)] = &[
    ("files", "~"),
    ("downloads", "~/Downloads"),
    ("documents", "~/Documents"),
    ("pictures", "~/Pictures"),
    ("videos", "~/Videos"),
    ("trash", "trash:///"),
];

struct Entry {
    name: String,
    generic: String,
    exec: String,
}

fn parse(text: &str) -> Option<Entry> {
    let body = text.split("[Desktop Entry]").nth(1)?;
    let mut e = Entry { name: String::new(), generic: String::new(), exec: String::new() };
    let mut app = false;
    // Later sections describe extra actions, not the app.
    for l in body.lines().skip(1).take_while(|l| !l.starts_with('[')) {
        let Some((k, v)) = l.split_once('=') else { continue };
        match (k.trim(), v.trim()) {
            ("Name", v) => e.name = v.into(),
            ("GenericName", v) => e.generic = v.into(),
            ("Exec", v) => e.exec = v.into(),
            ("Type", v) => app = v == "Application",
            ("NoDisplay" | "Hidden", "true") => return None,
            _ => {}
        }
    }
    (app && !e.name.is_empty() && !e.exec.is_empty()).then_some(e)
}

/// (lower-case display name, id for `launch`)
pub fn scan() -> Vec<(String, String)> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let var = |k: &str, or: &str| std::env::var(k).ok().filter(|v| !v.is_empty()).unwrap_or(or.into());
    let mut dirs = vec![PathBuf::from(var("XDG_DATA_HOME", &home.join(".local/share").to_string_lossy()))];
    dirs.extend(var("XDG_DATA_DIRS", "/usr/local/share:/usr/share").split(':').map(PathBuf::from));
    dirs.push("/var/lib/flatpak/exports/share".into());
    dirs.push(home.join(".local/share/flatpak/exports/share"));
    dirs.push("/var/lib/snapd/desktop".into());
    let (mut seen, mut out, mut generic) = (HashSet::new(), Vec::new(), Vec::new());
    for d in dirs {
        let mut files = Vec::new();
        walk(&d.join("applications"), 2, &mut files);
        for f in files {
            // The user's own copy of an entry replaces the system's.
            if !seen.insert(f.file_name().unwrap_or_default().to_owned()) {
                continue;
            }
            let Some(e) = std::fs::read_to_string(&f).ok().and_then(|t| parse(&t)) else { continue };
            let id = f.to_string_lossy().to_string();
            if !e.generic.is_empty() && !e.generic.eq_ignore_ascii_case(&e.name) {
                generic.push((e.generic.to_lowercase(), id.clone()));
            }
            out.push((e.name.to_lowercase(), id));
        }
    }
    // "Terminal" finds Konsole, but only if nothing is called Terminal.
    out.extend(generic);
    out
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "desktop") {
            out.push(p);
        } else if depth > 0 && p.is_dir() {
            walk(&p, depth - 1, out);
        }
    }
}

/// Splits an Exec line into words, without the %u-style blanks meant for file names.
fn words(exec: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' => cur.extend(it.next()),
            '%' => {
                if it.next() == Some('%') {
                    cur.push('%');
                }
            }
            ' ' if !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Starts a program that outlives SkyShot.
fn start(program: &str, args: &[String]) -> bool {
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    match c.spawn() {
        Ok(mut child) => {
            // Collected when it ends, so it doesn't linger as a zombie.
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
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
    let Some(e) = std::fs::read_to_string(id).ok().and_then(|t| parse(&t)) else { return false };
    let w = words(&e.exec);
    w.split_first().is_some_and(|(p, args)| start(p, args))
}

/// Opens a folder or address the way a double-click would.
pub fn open(target: &str) -> bool {
    let target = match target.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", std::env::var("HOME").unwrap_or_default()),
        None => target.to_string(),
    };
    start("xdg-open", &[target])
}

pub fn open_in(browser: &str, url: &str) -> bool {
    start(browser, &[url.to_string()]) || open(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_desktop_files() {
        let e = parse("# hi\n[Desktop Entry]\nType=Application\nName=Files\nName[de]=Dateien\nExec=\"/opt/my app/run\" --new %U\n[Desktop Action x]\nExec=no\n").unwrap();
        assert_eq!(e.name, "Files");
        assert_eq!(words(&e.exec), ["/opt/my app/run", "--new"]);
        assert!(parse("[Desktop Entry]\nType=Application\nName=x\nExec=x\nNoDisplay=true\n").is_none());
    }
}
