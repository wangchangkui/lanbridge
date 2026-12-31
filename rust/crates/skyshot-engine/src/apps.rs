//! Opens any installed app or web page by name, without hunting through menus.

use std::sync::OnceLock;

use parking_lot::RwLock;
use crate::sys::apps as sys;
use crate::sys::apps::{ALIASES, BUILT_IN};

const SITES: &[(&str, &str)] = &[
    ("youtube", "https://www.youtube.com"),
    ("google", "https://www.google.com"),
    ("gmail", "https://mail.google.com"),
    ("google maps", "https://maps.google.com"),
    ("google drive", "https://drive.google.com"),
    ("google docs", "https://docs.google.com"),
    ("google calendar", "https://calendar.google.com"),
    ("github", "https://github.com"),
    ("reddit", "https://www.reddit.com"),
    ("twitter", "https://x.com"),
    ("x", "https://x.com"),
    ("chatgpt", "https://chatgpt.com"),
    ("claude", "https://claude.ai"),
    ("gemini", "https://gemini.google.com"),
    ("wikipedia", "https://www.wikipedia.org"),
    ("linkedin", "https://www.linkedin.com"),
    ("instagram", "https://www.instagram.com"),
    ("facebook", "https://www.facebook.com"),
    ("whatsapp", "https://web.whatsapp.com"),
    ("whatsapp web", "https://web.whatsapp.com"),
    ("amazon", "https://www.amazon.com"),
    ("netflix", "https://www.netflix.com"),
    ("stack overflow", "https://stackoverflow.com"),
    ("hacker news", "https://news.ycombinator.com"),
];

/// (lower-case display name, what `sys::apps::launch` takes)
fn index() -> &'static RwLock<Vec<(String, String)>> {
    static I: OnceLock<RwLock<Vec<(String, String)>>> = OnceLock::new();
    I.get_or_init(Default::default)
}

/// Reads the list of installed apps. Quick, but not quick enough to do on every command.
pub fn load_index() {
    let list = sys::scan();
    if !list.is_empty() {
        *index().write() = list;
    }
}

fn tidy(name: &str) -> String {
    let n = name.trim().trim_matches('"').to_lowercase();
    let n = n.strip_prefix("my ").or(n.strip_prefix("the ")).unwrap_or(&n);
    let n = [" app", " application", " program", " browser", " folder"].iter().find_map(|s| n.strip_suffix(s)).unwrap_or(n);
    n.trim().to_string()
}

fn canonical(name: &str) -> String {
    let n = tidy(name);
    ALIASES.iter().find(|(a, _)| *a == n).map_or(n, |(_, t)| t.to_string())
}

/// Office is "Word" in one installation and "Microsoft Word" in another, so both are tried.
fn find(name: &str, list: &[(String, String)]) -> Option<String> {
    best(&canonical(name), list).or_else(|| list.iter().find(|(n, _)| *n == tidy(name))).map(|(_, id)| id.clone())
}

/// Best match, or `None` rather than a guess: opening the wrong app is worse than asking.
fn best<'a>(name: &str, list: &'a [(String, String)]) -> Option<&'a (String, String)> {
    if name.len() < 2 {
        return None;
    }
    if let Some(hit) = list.iter().find(|(n, _)| n == name) {
        return Some(hit);
    }
    let noise = |n: &str| n.contains("uninstall") || n.contains("help") || n.contains("documentation");
    list.iter()
        .filter(|(n, _)| !noise(n))
        .filter(|(n, _)| {
            n.starts_with(&format!("{name} "))
                || n.ends_with(&format!(" {name}"))
                || name.split(' ').all(|w| n.split([' ', '-']).any(|x| x == w))
        })
        .min_by_key(|(n, _)| n.len())
}

pub enum Target {
    App(String),
    BuiltIn(&'static str),
}

pub fn resolve(name: &str) -> Option<Target> {
    if matches!(tidy(name).as_str(), "browser" | "web browser" | "internet") {
        return Some(Target::BuiltIn("https://www.google.com"));
    }
    if let Some(id) = find(name, &index().read()) {
        return Some(Target::App(id));
    }
    let name = canonical(name);
    BUILT_IN.iter().find(|(n, _)| *n == name).map(|(_, t)| Target::BuiltIn(t))
}

pub fn open(name: &str) -> Result<(), String> {
    let find = || resolve(name).filter(|t| !matches!(t, Target::BuiltIn(b) if sys::missing(b)));
    // Not found? It may have been installed since SkyShot started.
    let target = find().or_else(|| {
        load_index();
        find()
    });
    let ok = match target {
        Some(Target::App(id)) => sys::launch(&id),
        Some(Target::BuiltIn(t)) => sys::open(t),
        None => return Err(format!("I couldn't find an app called \"{name}\" on this computer.")),
    };
    if ok { Ok(()) } else { Err(format!("The system couldn't start \"{name}\"")) }
}

/// Whether the window that came up is the system saying it has no app for this.
pub fn asks_for_app(process: &str) -> bool {
    sys::asks_for_app(process)
}

pub fn site(name: &str) -> Option<String> {
    let n = name.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    if let Some((_, u)) = SITES.iter().find(|(s, _)| *s == n) {
        return Some(u.to_string());
    }
    let host = n.split('/').next().unwrap_or("").trim_start_matches("https:").trim_start_matches("http:");
    let tld = host.rsplit('.').next().unwrap_or("");
    let looks_like_url = !n.contains(' ') && host.contains('.') && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic());
    // "notes.txt" is a file, not a site.
    let file = matches!(tld, "txt" | "pdf" | "docx" | "xlsx" | "pptx" | "png" | "jpg" | "exe" | "zip" | "md" | "csv" | "mp4" | "mp3");
    (looks_like_url && !file || n.starts_with("http://") || n.starts_with("https://")).then(|| normalize_url(name.trim()))
}

fn normalize_url(u: &str) -> String {
    if u.starts_with("http://") || u.starts_with("https://") { u.to_string() } else { format!("https://{u}") }
}

pub fn is_browser(process: &str) -> bool {
    let p = process.trim_end_matches(" browser").trim_end_matches("-browser").trim_end_matches("-stable");
    matches!(
        p,
        "chrome" | "google chrome" | "google-chrome" | "chromium" | "msedge" | "microsoft edge" | "microsoft-edge" | "firefox" | "firefox-bin"
            | "brave" | "opera" | "vivaldi" | "vivaldi-bin" | "arc" | "zen" | "safari"
    )
}

/// Opens in the browser the user is already looking at, else their default one.
pub fn open_url(url: &str, browser: Option<&str>) -> Result<(), String> {
    let url = normalize_url(url.trim());
    if url.contains(['"', ' ', '\n']) || url.len() < 11 {
        return Err("that isn't a valid web address".into());
    }
    let ok = match browser {
        Some(exe) => sys::open_in(exe, &url),
        None => sys::open(&url),
    };
    if ok { Ok(()) } else { Err(format!("couldn't open {url}")) }
}

pub fn search_url(q: &str) -> String {
    let enc: String = q
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("https://www.google.com/search?q={enc}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_apps_without_wild_guesses() {
        let l: Vec<(String, String)> = ["google chrome", "visual studio code", "visual studio installer", "uninstall steam", "steam", "snipping tool"]
            .iter().map(|n| (n.to_string(), n.to_string())).collect();
        assert_eq!(best(&canonical("Chrome"), &l).unwrap().0, "google chrome");
        assert_eq!(best(&canonical("vs code"), &l).unwrap().0, "visual studio code");
        assert_eq!(best("steam", &l).unwrap().0, "steam");
        assert_eq!(best("snipping", &l).unwrap().0, "snipping tool");
        assert!(best("the email from john", &l).is_none());
        assert!(best("tea", &l).is_none());
    }

    #[test]
    fn finds_apps_by_the_names_people_use() {
        let l: Vec<(String, String)> = ["word", "microsoft edge", "whatsapp", "tor browser"].iter().map(|n| (n.to_string(), n.to_string())).collect();
        assert_eq!(find("Word", &l).unwrap(), "word");
        assert_eq!(find("Edge browser", &l).unwrap(), "microsoft edge");
        assert_eq!(find("my WhatsApp app", &l).unwrap(), "whatsapp");
        assert!(matches!(resolve("my browser"), Some(Target::BuiltIn(u)) if u.starts_with("https")));
        assert!(matches!(resolve("Downloads folder"), Some(Target::BuiltIn("shell:Downloads" | "~/Downloads"))));
    }

    #[test]
    fn a_missing_app_is_an_error() {
        assert!(open("some app nobody has").is_err());
        #[cfg(windows)]
        {
            // The real thing on this computer: these two always have to agree.
            assert!(!sys::missing("notepad.exe") && !sys::missing("ms-settings:"));
            if sys::missing("calc.exe") && find("calculator", &sys::scan()).is_none() {
                assert!(open("calculator").unwrap_err().contains("calculator"));
            }
        }
    }

    #[test]
    fn reads_the_installed_apps() {
        let t = std::time::Instant::now();
        let list = sys::scan();
        eprintln!("{} apps in {:?}", list.len(), t.elapsed());
        assert!(list.iter().all(|(n, id)| !n.is_empty() && !id.is_empty()));
    }

    #[test]
    fn sites() {
        assert_eq!(site("YouTube").unwrap(), "https://www.youtube.com");
        assert_eq!(site("example.org/a").unwrap(), "https://example.org/a");
        assert!(site("notes.txt").is_none());
        assert!(site("my homework").is_none());
        assert_eq!(search_url("a&b c"), "https://www.google.com/search?q=a%26b+c");
    }
}
