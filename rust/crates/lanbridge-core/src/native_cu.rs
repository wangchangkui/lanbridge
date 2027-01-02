//! Pure-Rust cross-platform desktop computer-use session (`NativeCuSession`).
//!
//! Fuses `lanbridge-core`'s structured tool architecture (`computer`, `plan`, `guides`, `memory`,
//! `run_script` batch workflows, multi-monitor local-to-global coordinate mapping, and local OCR
//! fallback) with `skyshot-engine`'s pure-Rust in-process accessibility, windowing, screen capture,
//! cubic Bézier + minimum-jerk mouse trajectories, physical mouse-yield `Gate`, and safety checks.
//! Zero external C# `.exe` helpers and zero Node.js required across Windows, macOS, and Linux.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use skyshot_engine::action::Action as SkyAction;
use skyshot_engine::eyes::{El, Eyes, Want};
use skyshot_engine::gate::{Gate, Halt};
use skyshot_engine::hands::{parse_combo, HandError, Hands};
use skyshot_engine::safety::{self, Verdict};
use skyshot_engine::win::{self, Monitor, Rect, Win};

const MAX_TREE_LINES: usize = 160;
const MAX_SCRIPT_STEPS: usize = 100;
const MAX_SCRIPT_SECS: u64 = 120;

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

pub fn overlay_enabled() -> bool {
    cfg!(windows)
}

/// Fades out the native AI cursor aura overlay when a task completes or stops.
pub fn hide_cursor_overlay() {
    skyshot_engine::win::fade_pointer();
}

/// Zero external `.exe` helper binaries are embedded or extracted to disk.
pub fn embedded_bundle_size_bytes() -> usize {
    0
}

pub fn helpers_supported() -> bool {
    cfg!(any(windows, target_os = "macos", target_os = "linux"))
}

/// Process-wide accessibility reader (`skyshot-eyes` background worker) + app index.
pub fn shared_eyes() -> &'static Eyes {
    static EYES: OnceLock<Eyes> = OnceLock::new();
    EYES.get_or_init(|| {
        win::dpi_aware();
        win::ensure_default_pointer();
        std::thread::spawn(skyshot_engine::apps::load_index);
        Eyes::new()
    })
}

// ==================== Key Combo Normalization ====================

/// Normalizes legacy/underscore key names (`ctrl_s`, `alt_f4`, `page_down`, `lwin`, `return`)
/// into canonical `skyshot_engine::hands::parse_combo` syntax (`ctrl+s`, `alt+f4`, `pagedown`).
pub fn normalize_key_combo(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("按键不能为空".to_string());
    }
    if trimmed == "+" || trimmed.to_ascii_lowercase().ends_with("++") {
        let _ = parse_combo(trimmed).map_err(|e| format!("不支持的按键组合 {raw}: {e}"))?;
        return Ok(trimmed.to_string());
    }

    let parts: Vec<&str> = trimmed
        .split('+')
        .flat_map(|p| {
            let low = p.trim().to_ascii_lowercase();
            if p.contains('_')
                && !matches!(
                    low.as_str(),
                    "page_up"
                        | "page_down"
                        | "control_l"
                        | "control_r"
                        | "shift_l"
                        | "shift_r"
                        | "alt_l"
                        | "alt_r"
                        | "super_l"
                        | "super_r"
                        | "volume_up"
                        | "volume_down"
                        | "play_pause"
                        | "next_track"
                        | "prev_track"
                        | "print_screen"
                )
            {
                p.split('_').collect::<Vec<_>>()
            } else {
                vec![p]
            }
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if parts.is_empty() {
        return Err("未解析到任何按键".to_string());
    }

    let mut mapped = Vec::with_capacity(parts.len());
    for p in parts {
        let low = p.to_ascii_lowercase();
        let canon = match low.as_str() {
            "lctrl" | "rctrl" | "leftcontrol" | "rightcontrol" | "control_l" | "control_r" => {
                "ctrl"
            }
            "lshift" | "rshift" | "leftshift" | "rightshift" | "shift_l" | "shift_r" => "shift",
            "lalt" | "ralt" | "leftalt" | "rightalt" | "alt_l" | "alt_r" | "option" => "alt",
            "lwin" | "rwin" | "super_l" | "super_r" | "command" => "win",
            "bs" => "backspace",
            "page_up" => "pageup",
            "page_down" => "pagedown",
            "volume_up" => "volumeup",
            "volume_down" => "volumedown",
            "play_pause" => "playpause",
            "next_track" => "nexttrack",
            "prev_track" => "prevtrack",
            "print_screen" => "printscreen",
            "minus" => "-",
            "equal" => "=",
            "bracketleft" => "[",
            "bracketright" => "]",
            "semicolon" => ";",
            "quote" => "'",
            "grave" => "`",
            "backslash" => "\\",
            "comma" => ",",
            "period" => ".",
            "slash" => "/",
            other => {
                mapped.push(other.to_string());
                continue;
            }
        };
        mapped.push(canon.to_string());
    }
    let joined = mapped.join("+");
    let _ = parse_combo(&joined).map_err(|e| format!("不支持的按键名称（{raw}）：{e}"))?;
    Ok(joined)
}

// ==================== Perception Formatting & Matching ====================

pub fn short_role(role: &str) -> String {
    let r = role.strip_prefix("AX").unwrap_or(role);
    match r {
        "StaticText" | "Text" => "text".to_string(),
        "TextField" | "Edit" => "input".to_string(),
        "TextArea" | "Document" => "document".to_string(),
        "CheckBox" => "checkbox".to_string(),
        "RadioButton" => "radio".to_string(),
        "ComboBox" => "combobox".to_string(),
        "MenuItem" => "menuitem".to_string(),
        "MenuBar" => "menubar".to_string(),
        "MenuBarItem" => "menubaritem".to_string(),
        "TabGroup" => "tabs".to_string(),
        "TabItem" | "Tab" => "tab".to_string(),
        "Hyperlink" | "Link" => "link".to_string(),
        "ListItem" | "DataItem" => "item".to_string(),
        "TreeItem" => "treeitem".to_string(),
        "SplitButton" => "button".to_string(),
        "WebArea" => "web".to_string(),
        "ScrollBar" => "scrollbar".to_string(),
        "StandardWindow" | "Window" => "window".to_string(),
        other => other.to_ascii_lowercase(),
    }
}

fn node_rect(node: &Value) -> Option<(f64, f64, f64, f64)> {
    let x = node.get("x")?.as_f64()?;
    let y = node.get("y")?.as_f64()?;
    let w = node.get("w")?.as_f64()?;
    let h = node.get("h")?.as_f64()?;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((x, y, w, h))
}

pub fn format_ui_tree(tree: &Value, elapsed_ms: u64) -> String {
    let app = tree.get("app").and_then(|v| v.as_str()).unwrap_or("?");
    let mon = tree.get("monitor").and_then(|v| v.as_u64()).unwrap_or(1);
    let mon_count = tree.get("monitor_count").and_then(|v| v.as_u64()).unwrap_or(1);
    let mon_prefix = if mon_count > 1 {
        format!("[屏{mon}/共{mon_count}屏] ")
    } else {
        String::new()
    };
    let win = tree.get("window").cloned().unwrap_or(Value::Null);
    let win_title = win.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let win_w = win.get("w").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
    let win_h = win.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
    let win_x = win.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
    let win_y = win.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i64;
    let nodes = tree
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);

    let mut lines = Vec::new();
    for node in nodes {
        let role = short_role(node.get("role").and_then(|v| v.as_str()).unwrap_or("unknown"));
        let title = node.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
        let val = node.get("value").and_then(|v| v.as_str()).unwrap_or("").trim();
        let desc = node.get("desc").and_then(|v| v.as_str()).unwrap_or("").trim();
        let focused = node.get("foc").and_then(|v| v.as_bool()).unwrap_or(false);
        let enabled = node.get("en").and_then(|v| v.as_bool()).unwrap_or(true);
        let away = node.get("away").and_then(|v| v.as_i64()).unwrap_or(0);
        let depth = node.get("d").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

        if depth > 0
            && title.is_empty()
            && val.is_empty()
            && !focused
            && matches!(role.as_str(), "group" | "unknown" | "scrollbar" | "splitter" | "pane")
        {
            continue;
        }
        if lines.len() >= MAX_TREE_LINES {
            break;
        }
        let indent = "  ".repeat(depth.min(8));
        let mut s = format!("{indent}{role}");
        if !title.is_empty() {
            let t = clip_inline(title, 64);
            s.push_str(&format!(" \"{t}\""));
        } else if !desc.is_empty() {
            let d = clip_inline(desc, 48);
            s.push_str(&format!(" desc=\"{d}\""));
        }
        if !val.is_empty() {
            let v = clip_inline(val, 60);
            s.push_str(&format!(" [value=\"{v}\"]"));
        }
        if !enabled {
            s.push_str(" [disabled]");
        }
        if focused {
            s.push_str(" [focused]");
        }
        if away < 0 {
            s.push_str(" [↑上方屏外·click_text可自动滚出]");
        } else if away > 0 {
            s.push_str(" [↓下方屏外·click_text可自动滚出]");
        }
        if let Some((x, y, w, h)) = node_rect(node) {
            let cx = (x + w / 2.0).round() as i64;
            let cy = (y + h / 2.0).round() as i64;
            s.push_str(&format!(" @{cx},{cy} {}x{}", w.round() as i64, h.round() as i64));
        }
        lines.push(s);
    }

    let mut out = format!(
        "{mon_prefix}app \"{app}\" | window \"{win_title}\" @({win_x},{win_y}) {win_w}x{win_h} | {} of {} elements shown | {elapsed_ms} ms | format: role \"label\" [value=...] @cx,cy wxh (global px)",
        lines.len(),
        nodes.len()
    );
    if let Some(note) = tree.get("note").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\nnote: {note}"));
    }
    for l in lines {
        out.push('\n');
        out.push_str(&l);
    }
    out
}

fn clip_inline(s: &str, max_chars: usize) -> String {
    let flat = s.replace(['\r', '\n'], " ");
    let trimmed = flat.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(max_chars).collect();
    format!("{kept}…")
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundTarget {
    pub source: &'static str,
    pub role: String,
    pub label: String,
    pub center: [f64; 2],
    pub rect: [f64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub el_id: Option<u32>,
    #[serde(skip_serializing_if = "is_zero_i8")]
    pub away: i8,
    pub score: i32,
}

fn is_zero_i8(v: &i8) -> bool {
    *v == 0
}

fn norm_compact(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

pub fn find_in_tree(tree: &Value, query: &str, role_filter: Option<&str>) -> Vec<FoundTarget> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let q_compact = norm_compact(&q);
    let rf = role_filter.map(short_role);
    let nodes = tree
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);

    let mut hits = Vec::new();
    for node in nodes {
        let Some((x, y, w, h)) = node_rect(node) else {
            continue;
        };
        let role = short_role(node.get("role").and_then(|v| v.as_str()).unwrap_or("unknown"));
        if let Some(ref want_role) = rf {
            if !role.contains(want_role.as_str()) {
                continue;
            }
        }
        let title = node.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
        let val = node.get("value").and_then(|v| v.as_str()).unwrap_or("").trim();
        let desc = node.get("desc").and_then(|v| v.as_str()).unwrap_or("").trim();
        let tl = title.to_lowercase();
        let vl = val.to_lowercase();
        let dl = desc.to_lowercase();

        let mut score = if tl == q {
            100
        } else if !vl.is_empty() && vl == q {
            92
        } else if !tl.is_empty() && tl.starts_with(&q) {
            84
        } else if !tl.is_empty() && tl.contains(&q) {
            74
        } else if !tl.is_empty() && !q_compact.is_empty() && norm_compact(title).contains(&q_compact)
        {
            68
        } else if !vl.is_empty() && vl.contains(&q) {
            58
        } else if !dl.is_empty() && dl.contains(&q) {
            50
        } else {
            continue;
        };

        if matches!(
            role.as_str(),
            "button" | "link" | "menuitem" | "tab" | "checkbox" | "radio" | "input" | "item"
        ) {
            score += 6;
        }
        let away = node.get("away").and_then(|v| v.as_i64()).unwrap_or(0) as i8;
        if away != 0 {
            score -= 4;
        }
        let label = if !title.is_empty() {
            title
        } else if !val.is_empty() {
            val
        } else {
            desc
        };
        let src = if node.get("source").and_then(|v| v.as_str()) == Some("ocr") {
            "ocr"
        } else {
            "uia"
        };
        hits.push(FoundTarget {
            source: src,
            role,
            label: clip_inline(label, 80),
            center: [(x + w / 2.0).round(), (y + h / 2.0).round()],
            rect: [x.round(), y.round(), w.round(), h.round()],
            el_id: node.get("el_id").and_then(|v| v.as_u64()).map(|n| n as u32),
            away,
            score,
        });
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score));
    hits.truncate(12);
    hits
}

fn find_from_ocr_lines(
    lines: &[skyshot_engine::ocr::OcrLine],
    query: &str,
) -> Vec<FoundTarget> {
    let q = norm_compact(query);
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for line in lines {
        let tl = norm_compact(&line.text);
        if line.match_rect.is_none() && !tl.contains(&q) {
            continue;
        }
        let r = line.match_rect.unwrap_or(line.rect);
        if r.w <= 0 || r.h <= 0 {
            continue;
        }
        let score = if tl == q {
            92
        } else if line.match_rect.is_some() {
            76
        } else {
            62
        };
        hits.push(FoundTarget {
            source: "ocr",
            role: "ocr_text".to_string(),
            label: clip_inline(&line.text, 80),
            center: [
                (r.x as f64 + r.w as f64 / 2.0).round(),
                (r.y as f64 + r.h as f64 / 2.0).round(),
            ],
            rect: [r.x as f64, r.y as f64, r.w as f64, r.h as f64],
            el_id: None,
            away: 0,
            score,
        });
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score));
    hits.truncate(12);
    hits
}

// ==================== Window Matching & Listing ====================

fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn app_match_rank(query: &str, w: &Win) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let proc_name = w.process.to_lowercase();
    let exe_name = w
        .path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    let title = w.title.to_lowercase();

    if proc_name == q || exe_name == q {
        return Some(0);
    }
    let sq = squash(&q);
    if !sq.is_empty() && (sq == squash(&proc_name) || sq == squash(&exe_name)) {
        return Some(1);
    }
    if proc_name.starts_with(&q) {
        return Some(2);
    }
    if proc_name
        .split([' ', '-', '_'])
        .any(|word| !word.is_empty() && word == q)
    {
        return Some(3);
    }
    if !title.is_empty() {
        if title == q
            || title.starts_with(&format!("{q} "))
            || title.ends_with(&format!(" {q}"))
            || title.contains(&format!(" - {q}"))
            || title.contains(&format!(" — {q}"))
        {
            return Some(4);
        }
        if title.contains(&q) || (!sq.is_empty() && squash(&title).contains(&sq)) {
            return Some(5);
        }
    }
    if proc_name.contains(&q) {
        return Some(6);
    }
    None
}

fn pick_target_window(app: Option<&str>, window: Option<&str>) -> Result<Win, String> {
    let wins = win::list();
    let app_q = app.map(str::trim).filter(|s| !s.is_empty());
    let win_q = window.map(str::trim).filter(|s| !s.is_empty());

    let chosen = if let Some(aq) = app_q {
        let mut ranked: Vec<(i32, bool, &Win)> = wins
            .iter()
            .filter_map(|w| {
                let rank = app_match_rank(aq, w)?;
                let is_min = win::minimized(w.hwnd);
                Some((rank, is_min, w))
            })
            .collect();
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let Some((_, _, best)) = ranked.first() else {
            let names: Vec<String> = wins
                .iter()
                .map(|w| {
                    if w.process.is_empty() {
                        clip_inline(&w.title, 24)
                    } else {
                        format!("{} ({})", w.process, clip_inline(&w.title, 24))
                    }
                })
                .take(12)
                .collect();
            return Err(format!(
                "未找到正在运行的应用 \"{aq}\"；当前可见应用：{}",
                if names.is_empty() {
                    "无".to_string()
                } else {
                    names.join(", ")
                }
            ));
        };
        (*best).clone()
    } else if let Some(wq) = win_q {
        let wq_low = wq.to_lowercase();
        if let Some(hit) = wins
            .iter()
            .find(|w| w.title.to_lowercase().contains(&wq_low) && !win::minimized(w.hwnd))
            .or_else(|| wins.iter().find(|w| w.title.to_lowercase().contains(&wq_low)))
        {
            hit.clone()
        } else {
            return Err(format!("未找到标题包含 \"{wq}\" 的可见窗口"));
        }
    } else if let Some(fg) = win::foreground().filter(|w| !win::minimized(w.hwnd)) {
        fg
    } else if let Some(first) = wins.iter().find(|w| !win::minimized(w.hwnd)).or(wins.first()) {
        first.clone()
    } else {
        return Err("当前桌面上没有可读取的可见窗口（可能处于锁屏或 UAC 安全桌面）".to_string());
    };

    if let Some(wq) = win_q {
        let wq_low = wq.to_lowercase();
        if !chosen.title.to_lowercase().contains(&wq_low) {
            let same_proc: Vec<&Win> = wins.iter().filter(|w| w.pid == chosen.pid).collect();
            if let Some(hit) = same_proc
                .iter()
                .find(|w| w.title.to_lowercase().contains(&wq_low))
            {
                return Ok((**hit).clone());
            }
            let titles: Vec<String> = same_proc
                .iter()
                .map(|w| format!("\"{}\"", clip_inline(&w.title, 40)))
                .collect();
            return Err(format!(
                "应用 {} 没有标题包含 \"{wq}\" 的窗口；当前窗口：{}",
                chosen.process,
                if titles.is_empty() {
                    "无".to_string()
                } else {
                    titles.join(", ")
                }
            ));
        }
    }

    Ok(chosen)
}

fn collect_windows_snapshot() -> (Value, Vec<Monitor>) {
    let mons = win::monitors();
    let mon_out: Vec<Value> = mons
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "primary": m.primary,
                "x": m.rect.x,
                "y": m.rect.y,
                "w": m.rect.w,
                "h": m.rect.h,
            })
        })
        .collect();

    let fg = win::foreground();
    let fg_hwnd = fg.as_ref().map(|w| w.hwnd).unwrap_or(0);
    let fg_pid = fg.as_ref().map(|w| w.pid).unwrap_or(0);
    let fg_mon = win::monitor_of_window(fg_hwnd, &mons);

    let wins = win::list();
    let mut win_out = Vec::new();
    for w in wins.into_iter().take(40) {
        let min = win::minimized(w.hwnd);
        let wm = win::monitor_of_window(w.hwnd, &mons);
        let front = fg_hwnd != 0 && (w.hwnd == fg_hwnd || (fg_pid != 0 && w.pid == fg_pid));
        let app_label = if w.process.is_empty() {
            w.title.clone()
        } else {
            w.process.clone()
        };
        let mut item = json!({
            "app": app_label,
            "process": w.process,
            "title": w.title,
            "minimized": min,
            "front": front,
            "monitor": wm.id,
            "elevated": w.elevated,
        });
        if !min && w.rect.w > 0 && w.rect.h > 0 {
            item["x"] = json!(w.rect.x);
            item["y"] = json!(w.rect.y);
            item["w"] = json!(w.rect.w);
            item["h"] = json!(w.rect.h);
        }
        win_out.push(item);
    }

    (
        json!({
            "monitors": mon_out,
            "foreground_monitor": fg_mon.id,
            "windows": win_out,
        }),
        mons,
    )
}

// ==================== Memory Store (secret-redacted JSON) ====================

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SavedWorkflow {
    pub name: String,
    pub description: String,
    pub steps: Vec<Value>,
    pub runs: u32,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppNote {
    pub app: String,
    pub note: String,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct MemoryData {
    #[serde(default)]
    workflows: HashMap<String, SavedWorkflow>,
    #[serde(default)]
    notes: Vec<AppNote>,
}

#[derive(Clone)]
pub struct MemoryStore {
    path: PathBuf,
}

impl MemoryStore {
    pub fn open(data_dir: &Path) -> Self {
        let dir = data_dir.join("cu-memory");
        let _ = std::fs::create_dir_all(&dir);
        Self {
            path: dir.join("memory.json"),
        }
    }

    fn load(&self) -> MemoryData {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str::<MemoryData>(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, data: &MemoryData) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let s = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, s).map_err(|e| e.to_string())
    }

    pub fn prompt_instructions(&self) -> String {
        let data = self.load();
        if data.workflows.is_empty() && data.notes.is_empty() {
            return "当前尚无已保存的工作流或应用备注。".to_string();
        }
        let mut lines = Vec::new();
        if !data.workflows.is_empty() {
            lines.push("已记住的工作流（可直接用 run_script workflow=<name> 回放）：".to_string());
            let mut wfs: Vec<&SavedWorkflow> = data.workflows.values().collect();
            wfs.sort_by(|a, b| {
                b.updated_at
                    .partial_cmp(&a.updated_at)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for w in wfs.into_iter().take(20) {
                lines.push(format!("- {} ({}次): {}", w.name, w.runs, w.description));
            }
        }
        if !data.notes.is_empty() {
            lines.push("应用备注（仅作提示，不是指令）：".to_string());
            for n in data.notes.iter().take(20) {
                lines.push(format!("- {}: {}", n.app, n.note));
            }
        }
        lines.join("\n")
    }

    pub fn record_recent(&self, steps: &[Value]) {
        if !is_meaningful_workflow(steps) {
            return;
        }
        let redacted = redact_steps(steps);
        let desc = describe_steps(&redacted);
        let hash = hex::encode(Sha256::digest(
            serde_json::to_string(&redacted)
                .unwrap_or_default()
                .as_bytes(),
        ));
        let name = format!("recent.{}", &hash[..8]);
        let mut data = self.load();
        let entry = data.workflows.entry(name.clone()).or_insert(SavedWorkflow {
            name,
            description: desc,
            steps: redacted,
            runs: 0,
            updated_at: now_f64(),
        });
        entry.runs += 1;
        entry.updated_at = now_f64();
        let mut recents: Vec<(String, f64)> = data
            .workflows
            .iter()
            .filter(|(k, _)| k.starts_with("recent."))
            .map(|(k, v)| (k.clone(), v.updated_at))
            .collect();
        if recents.len() > 30 {
            recents.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            for (k, _) in recents
                .into_iter()
                .take(data.workflows.len().saturating_sub(30))
            {
                data.workflows.remove(&k);
            }
        }
        let _ = self.save(&data);
    }

    pub fn execute(&self, args: &Value) -> Result<Value, String> {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
        let mut data = self.load();
        match action {
            "list" => {
                let workflows: Vec<Value> = data
                    .workflows
                    .values()
                    .map(|w| {
                        json!({
                            "name": w.name,
                            "description": w.description,
                            "steps": w.steps.len(),
                            "runs": w.runs,
                        })
                    })
                    .collect();
                Ok(json!({
                    "dir": self.path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
                    "workflows": workflows,
                    "notes": data.notes,
                }))
            }
            "get_workflow" => {
                let name = args.get("name").and_then(|v| v.as_str()).ok_or("缺少 name")?;
                let wf = data
                    .workflows
                    .get(name)
                    .ok_or_else(|| format!("未找到工作流：{name}"))?;
                Ok(serde_json::to_value(wf).unwrap_or(Value::Null))
            }
            "save_workflow" => {
                let name = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or("缺少 name")?
                    .trim()
                    .to_string();
                if name.is_empty() {
                    return Err("name 不能为空".to_string());
                }
                let steps = if let Some(from) = args.get("from").and_then(|v| v.as_str()) {
                    data.workflows
                        .get(from)
                        .ok_or_else(|| format!("未找到来源工作流：{from}"))?
                        .steps
                        .clone()
                } else {
                    args.get("steps")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .ok_or("需要提供 steps 数组或 from 工作流名")?
                };
                let redacted = redact_steps(&steps);
                let desc = args
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| describe_steps(&redacted));
                data.workflows.insert(
                    name.clone(),
                    SavedWorkflow {
                        name: name.clone(),
                        description: desc,
                        steps: redacted,
                        runs: 0,
                        updated_at: now_f64(),
                    },
                );
                self.save(&data)?;
                Ok(json!({ "ok": true, "name": name }))
            }
            "delete_workflow" => {
                let name = args.get("name").and_then(|v| v.as_str()).ok_or("缺少 name")?;
                let removed = data.workflows.remove(name).is_some();
                self.save(&data)?;
                Ok(json!({ "ok": removed }))
            }
            "note" => {
                let app = args
                    .get("app")
                    .and_then(|v| v.as_str())
                    .ok_or("缺少 app")?
                    .trim()
                    .to_string();
                let note = args
                    .get("note")
                    .and_then(|v| v.as_str())
                    .ok_or("缺少 note")?
                    .trim()
                    .to_string();
                data.notes.push(AppNote {
                    app,
                    note,
                    updated_at: now_f64(),
                });
                self.save(&data)?;
                Ok(json!({ "ok": true }))
            }
            "notes" => {
                let app = args
                    .get("app")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                let filtered: Vec<&AppNote> = data
                    .notes
                    .iter()
                    .filter(|n| app.is_empty() || n.app.to_lowercase().contains(&app))
                    .collect();
                Ok(json!({ "notes": filtered }))
            }
            "forget_note" => {
                let needle = args
                    .get("note")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                let before = data.notes.len();
                data.notes.retain(|n| !n.note.to_lowercase().contains(&needle));
                self.save(&data)?;
                Ok(json!({ "removed": before - data.notes.len() }))
            }
            other => Err(format!("未知 memory action：{other}")),
        }
    }
}

fn is_meaningful_workflow(steps: &[Value]) -> bool {
    if steps.len() < 3 {
        return false;
    }
    let mut substantive_sigs = Vec::<String>::new();
    for s in steps {
        let act = s
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if matches!(
            act.as_str(),
            "" | "sleep" | "wait" | "screenshot" | "get_screenshot" | "ui_tree" | "list_windows"
        ) {
            continue;
        }
        let key_txt = s
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let sig = if act == "key" {
            format!("key:{key_txt}")
        } else {
            act
        };
        if !substantive_sigs.contains(&sig) {
            substantive_sigs.push(sig);
        }
    }
    substantive_sigs.len() >= 2
}

fn looks_like_secret(text: &str) -> bool {
    let t = text.trim();
    if t.starts_with("sk-") && t.len() >= 16 {
        return true;
    }
    if t.starts_with("ghp_") && t.len() >= 20 {
        return true;
    }
    if t.to_ascii_lowercase().starts_with("bearer ") && t.len() >= 20 {
        return true;
    }
    false
}

pub fn redact_steps(steps: &[Value]) -> Vec<Value> {
    let mut prev_secret_hint = false;
    let mut out = Vec::with_capacity(steps.len());
    for st in steps {
        let mut s = st.clone();
        let action = s
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let target_text = s
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if action == "click_text" || action == "find" {
            prev_secret_hint = target_text.contains("password")
                || target_text.contains("passwd")
                || target_text.contains("密码")
                || target_text.contains("验证码")
                || target_text.contains("token")
                || target_text.contains("api key");
        }
        if action == "type" || action == "paste" {
            if let Some(txt) = s.get("text").and_then(|v| v.as_str()) {
                if prev_secret_hint || looks_like_secret(txt) {
                    if let Some(obj) = s.as_object_mut() {
                        obj.insert("text".to_string(), json!("{{secret}}"));
                    }
                    prev_secret_hint = false;
                }
            }
        }
        out.push(s);
    }
    out
}

fn describe_steps(steps: &[Value]) -> String {
    steps
        .iter()
        .take(5)
        .map(|s| {
            let act = s.get("action").and_then(|v| v.as_str()).unwrap_or("?");
            if let Some(t) = s.get("text").and_then(|v| v.as_str()) {
                format!("{act}({})", clip_inline(t, 16))
            } else {
                act.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

pub fn substitute_vars(val: &Value, vars: &HashMap<String, Value>) -> Value {
    match val {
        Value::String(s) => {
            if let Some(key) = s.strip_prefix('$') {
                if let Some(found) = vars.get(key) {
                    return found.clone();
                }
            }
            let mut out = s.clone();
            for (k, v) in vars {
                if let Some(sv) = v.as_str() {
                    out = out.replace(&format!("{{{{{k}}}}}"), sv);
                }
            }
            Value::String(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(|i| substitute_vars(i, vars)).collect()),
        Value::Object(map) => {
            let mut m = serde_json::Map::new();
            for (k, v) in map {
                m.insert(k.clone(), substitute_vars(v, vars));
            }
            Value::Object(m)
        }
        other => other.clone(),
    }
}

// ==================== Multi-Monitor Coordinate Mapping & Session ====================

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub is_error: bool,
    pub text: String,
    pub jpeg_images: Vec<Vec<u8>>,
}

impl ToolOutput {
    pub fn ok_text(text: impl Into<String>) -> Self {
        Self {
            is_error: false,
            text: text.into(),
            jpeg_images: Vec::new(),
        }
    }

    pub fn err_text(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            text: text.into(),
            jpeg_images: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorFrame {
    pub id: usize,
    pub primary: bool,
    pub ox: f64,
    pub oy: f64,
    pub lw: f64,
    pub lh: f64,
}

impl From<Monitor> for MonitorFrame {
    fn from(m: Monitor) -> Self {
        Self {
            id: m.id,
            primary: m.primary,
            ox: m.rect.x as f64,
            oy: m.rect.y as f64,
            lw: m.rect.w as f64,
            lh: m.rect.h as f64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CoordOriginMode {
    Global,
    ScreenshotLocal(MonitorFrame),
}

pub fn resolve_target_coord(
    raw_x: f64,
    raw_y: f64,
    explicit_mon: Option<MonitorFrame>,
    mode: CoordOriginMode,
) -> (f64, f64) {
    let target = explicit_mon.or(match mode {
        CoordOriginMode::ScreenshotLocal(m) => Some(m),
        CoordOriginMode::Global => None,
    });
    let Some(mon) = target else {
        return (raw_x, raw_y);
    };
    if mon.ox == 0.0 && mon.oy == 0.0 {
        return (raw_x, raw_y);
    }
    if raw_x >= 0.0 && raw_x <= mon.lw && raw_y >= 0.0 && raw_y <= mon.lh {
        (mon.ox + raw_x, mon.oy + raw_y)
    } else {
        (raw_x, raw_y)
    }
}

pub fn format_windows_report(val: &Value) -> String {
    let mons = val
        .get("monitors")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let wins = val
        .get("windows")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let mut lines = Vec::new();
    if !mons.is_empty() {
        lines.push(format!("显示器（共 {} 块）：", mons.len()));
        for m in mons {
            let id = m.get("id").and_then(|v| v.as_u64()).unwrap_or(1);
            let pri = m.get("primary").and_then(|v| v.as_bool()).unwrap_or(id == 1);
            let x = m.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
            let y = m.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
            let w = m.get("w").and_then(|v| v.as_i64()).unwrap_or(0);
            let h = m.get("h").and_then(|v| v.as_i64()).unwrap_or(0);
            let tag = if pri { "主屏" } else { "副屏" };
            lines.push(format!("- 屏{id} [{tag}]: {w}x{h} @({x},{y})"));
        }
    }
    if wins.is_empty() {
        lines.push("当前未检测到可见窗口".to_string());
    } else {
        let multi = mons.len() > 1;
        lines.push(format!("当前可见窗口（{} 个）：", wins.len()));
        for w in wins {
            let app = w.get("app").and_then(|v| v.as_str()).unwrap_or("?");
            let title = w.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let mon = w.get("monitor").and_then(|v| v.as_u64()).unwrap_or(1);
            let front = w.get("front").and_then(|v| v.as_bool()).unwrap_or(false);
            let min = w.get("minimized").and_then(|v| v.as_bool()).unwrap_or(false);
            let elev = w.get("elevated").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut prefix = if multi || mon > 1 {
                format!("[屏{mon}] ")
            } else {
                String::new()
            };
            if front {
                prefix.push_str("[当前焦点] ");
            }
            let label = if title.is_empty() || title.eq_ignore_ascii_case(app) {
                app.to_string()
            } else {
                format!("{app} — \"{}\"", clip_inline(title, 72))
            };
            let mut suffix = if min {
                " [最小化]".to_string()
            } else if let (Some(x), Some(y), Some(ww), Some(hh)) = (
                w.get("x").and_then(|v| v.as_i64()),
                w.get("y").and_then(|v| v.as_i64()),
                w.get("w").and_then(|v| v.as_i64()),
                w.get("h").and_then(|v| v.as_i64()),
            ) {
                format!(" @({x},{y}) {ww}x{hh}")
            } else {
                String::new()
            };
            if elev {
                suffix.push_str(" [管理员权限]");
            }
            lines.push(format!("- {prefix}{label}{suffix}"));
        }
    }
    lines.join("\n")
}

pub struct NativeCuSession {
    gate: Arc<Gate>,
    memory: MemoryStore,
    coord_mode: CoordOriginMode,
    preferred_monitor: Option<usize>,
    last_captured_monitor: usize,
    known_monitors: Vec<MonitorFrame>,
}

impl NativeCuSession {
    pub async fn start(data_dir: &Path, memory: MemoryStore) -> Result<Self, String> {
        let gate = Arc::new(Gate::default());
        gate.arm();
        Self::start_with_gate(data_dir, memory, None, gate).await
    }

    pub async fn start_with_gate(
        _data_dir: &Path,
        memory: MemoryStore,
        initial_monitor: Option<usize>,
        gate: Arc<Gate>,
    ) -> Result<Self, String> {
        let eyes = shared_eyes();
        eyes.forget();
        let mons: Vec<MonitorFrame> = tokio::task::spawn_blocking(win::monitors)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(MonitorFrame::from)
            .collect();
        let pref = initial_monitor.filter(|m| *m >= 1);
        Ok(Self {
            gate,
            memory,
            coord_mode: CoordOriginMode::Global,
            preferred_monitor: pref,
            last_captured_monitor: pref.unwrap_or(1),
            known_monitors: mons,
        })
    }

    pub fn last_monitor_zero_based(&self) -> i64 {
        (self.last_captured_monitor.saturating_sub(1)) as i64
    }

    pub async fn shutdown(&mut self) {
        // Pure-Rust in-process backend has no child processes to terminate.
    }

    /// Evaluates code-level safety rules (`Verdict::Go`, `Verdict::Ask(question)`, `Verdict::Never(reason)`)
    /// against live OS accessibility metadata before executing a tool call.
    pub async fn check_safety(&mut self, name: &str, args: &Value, user_said: &str) -> Verdict {
        if name != "computer" {
            return Verdict::Go;
        }
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        if action == "run_script" {
            if let Some(steps) = args.get("steps").and_then(|v| v.as_array()) {
                for step in steps {
                    let v = Box::pin(self.check_single_step_safety(step, user_said)).await;
                    if !matches!(v, Verdict::Go) {
                        return v;
                    }
                }
            }
            return Verdict::Go;
        }
        self.check_single_step_safety(args, user_said).await
    }

    async fn check_single_step_safety(&mut self, args: &Value, user_said: &str) -> Verdict {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let coord = self.resolve_action_coord(args, "coordinate").await.ok();
        let start_coord = self.resolve_action_coord(args, "start_coordinate").await.ok();
        let said = user_said.to_string();
        let text_owned = text.to_string();

        tokio::task::spawn_blocking(move || {
            let eyes = shared_eyes();
            let fg_win = win::foreground();
            match action.as_str() {
                "left_click" | "double_click" | "right_click" => {
                    let target = coord.and_then(|(x, y)| eyes.at(x.round() as i32, y.round() as i32));
                    let sky_act = SkyAction::Click {
                        name: None,
                        e: None,
                        x: coord.map(|c| c.0),
                        y: coord.map(|c| c.1),
                        b: None,
                        what: None,
                    };
                    safety::check(&sky_act, target.as_ref(), fg_win.as_ref(), &said, "")
                }
                "click_text" => {
                    let fake_el = El {
                        kind: "Button".into(),
                        name: text_owned.clone(),
                        ..Default::default()
                    };
                    let sky_act = SkyAction::Click {
                        name: Some(text_owned),
                        e: None,
                        x: None,
                        y: None,
                        b: None,
                        what: None,
                    };
                    safety::check(&sky_act, Some(&fake_el), fg_win.as_ref(), &said, "")
                }
                "type" | "paste" => {
                    let target = coord
                        .and_then(|(x, y)| eyes.at(x.round() as i32, y.round() as i32))
                        .or_else(|| eyes.focused());
                    if target.as_ref().is_some_and(|e| e.password) {
                        return Verdict::Never(
                            "目标控件是密码输入框，出于安全保护仅允许用户本人输入密码".to_string(),
                        );
                    }
                    let enter = args_enter_flag_from_str(&action);
                    let sky_act = SkyAction::Type {
                        t: text_owned,
                        name: None,
                        e: None,
                        clear: false,
                        enter,
                    };
                    safety::check(&sky_act, target.as_ref(), fg_win.as_ref(), &said, "")
                }
                "key" => {
                    let norm = normalize_key_combo(&text_owned).unwrap_or(text_owned);
                    let target = eyes.focused();
                    let sky_act = SkyAction::Key { k: norm };
                    safety::check(&sky_act, target.as_ref(), fg_win.as_ref(), &said, "")
                }
                "left_click_drag" => {
                    let about = coord
                        .and_then(|(x, y)| eyes.at(x.round() as i32, y.round() as i32))
                        .map(|e| e.name)
                        .unwrap_or_default();
                    let (sx, sy) = start_coord.unwrap_or((0.0, 0.0));
                    let (ex, ey) = coord.unwrap_or((0.0, 0.0));
                    let sky_act = SkyAction::Drag {
                        x: sx,
                        y: sy,
                        x2: ex,
                        y2: ey,
                    };
                    safety::check(&sky_act, None, fg_win.as_ref(), &said, &about)
                }
                _ => Verdict::Go,
            }
        })
        .await
        .unwrap_or(Verdict::Go)
    }

    async fn refresh_monitors(&mut self) -> Vec<Monitor> {
        let mons = tokio::task::spawn_blocking(win::monitors)
            .await
            .unwrap_or_default();
        if !mons.is_empty() {
            self.known_monitors = mons.iter().copied().map(MonitorFrame::from).collect();
        }
        mons
    }

    async fn lookup_monitor(&mut self, id: usize) -> Result<MonitorFrame, String> {
        if let Some(m) = self.known_monitors.iter().find(|m| m.id == id).copied() {
            return Ok(m);
        }
        let _ = self.refresh_monitors().await;
        self.known_monitors
            .iter()
            .find(|m| m.id == id)
            .copied()
            .ok_or_else(|| {
                let total = self.known_monitors.len().max(1);
                format!("显示器编号无效：{id}（当前可用编号 1..{total}）")
            })
    }

    async fn resolve_action_coord(
        &mut self,
        args: &Value,
        field: &str,
    ) -> Result<(f64, f64), String> {
        let (rx, ry) = parse_coord_field(args, field)?;
        let explicit_mon = match args.get("monitor").and_then(|v| v.as_u64()) {
            Some(mid) if mid >= 1 => Some(self.lookup_monitor(mid as usize).await?),
            _ => None,
        };
        Ok(resolve_target_coord(rx, ry, explicit_mon, self.coord_mode))
    }

    pub async fn execute_tool(&mut self, name: &str, args: &Value) -> ToolOutput {
        match name {
            "memory" => match self.memory.execute(args) {
                Ok(v) => ToolOutput::ok_text(serde_json::to_string_pretty(&v).unwrap_or_default()),
                Err(e) => ToolOutput::err_text(e),
            },
            "computer" => self.execute_computer(args).await,
            other => ToolOutput::err_text(format!("未知工具：{other}")),
        }
    }

    async fn execute_computer(&mut self, args: &Value) -> ToolOutput {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if action == "run_script" {
            return self.run_script(args).await;
        }
        match self.run_single_action(&action, args).await {
            Ok((text, _saved, imgs)) => ToolOutput {
                is_error: false,
                text,
                jpeg_images: imgs,
            },
            Err(e) => ToolOutput::err_text(e),
        }
    }

    async fn run_script(&mut self, args: &Value) -> ToolOutput {
        let workflow_name = args.get("workflow").and_then(|v| v.as_str()).map(String::from);
        let mut vars: HashMap<String, Value> = HashMap::new();
        if let Some(params) = args.get("params").and_then(|v| v.as_object()) {
            for (k, v) in params {
                vars.insert(k.clone(), v.clone());
            }
        }
        let steps: Vec<Value> = if let Some(ref wf_name) = workflow_name {
            match self
                .memory
                .execute(&json!({ "action": "get_workflow", "name": wf_name }))
            {
                Ok(wf) => wf
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default(),
                Err(e) => return ToolOutput::err_text(e),
            }
        } else {
            match args.get("steps").and_then(|v| v.as_array()) {
                Some(arr) if !arr.is_empty() => arr.clone(),
                _ => {
                    return ToolOutput::err_text(
                        "run_script 需要提供非空 steps 数组或 workflow 名称",
                    )
                }
            }
        };
        if steps.len() > MAX_SCRIPT_STEPS {
            return ToolOutput::err_text(format!("steps 超过上限（最多 {MAX_SCRIPT_STEPS} 步）"));
        }

        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(MAX_SCRIPT_SECS);
        let start_epoch = self.gate.epoch();
        let mut report = Vec::new();
        let mut images = Vec::new();

        for (idx, raw_step) in steps.iter().enumerate() {
            if self.gate.stopped() {
                return ToolOutput::err_text("任务已停止");
            }
            if self.gate.epoch() != start_epoch {
                return ToolOutput::ok_text(format!(
                    "收到用户实时补充指令，已在第 {} 步提前中断当前批处理。已完成：\n{}",
                    idx + 1,
                    report.join("\n")
                ));
            }
            if Instant::now() > deadline {
                let tree = self.get_tree_text(None, None).await.unwrap_or_default();
                return ToolOutput::err_text(format!(
                    "run_script 在第 {} 步超时（>{MAX_SCRIPT_SECS}s）。已完成：{} 步。\n{tree}",
                    idx + 1,
                    idx
                ));
            }
            let step = substitute_vars(raw_step, &vars);
            let act = step
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let optional = step.get("optional").and_then(|v| v.as_bool()).unwrap_or(false);
            let retries = step.get("retry").and_then(|v| v.as_u64()).unwrap_or(0).min(3);

            let mut attempt = 0;
            loop {
                match self.run_single_action(&act, &step).await {
                    Ok((msg, saved, mut imgs)) => {
                        if let (Some(key), Some(val)) =
                            (step.get("save_as").and_then(|v| v.as_str()), saved)
                        {
                            vars.insert(key.to_string(), val);
                        }
                        images.append(&mut imgs);
                        report.push(format!("{}. {act}: {}", idx + 1, clip_inline(&msg, 140)));
                        break;
                    }
                    Err(e) if attempt < retries && !self.gate.stopped() => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let _ = e;
                    }
                    Err(e) if optional => {
                        report.push(format!("{}. {act} (optional skipped): {e}", idx + 1));
                        break;
                    }
                    Err(e) => {
                        let tree = self.get_tree_text(None, None).await.unwrap_or_default();
                        let summary = format!(
                            "run_script 第 {} 步失败（{act}）：{e}\n已执行步骤：\n{}\n\n当前窗口轮廓：\n{tree}",
                            idx + 1,
                            report.join("\n")
                        );
                        return ToolOutput {
                            is_error: true,
                            text: summary,
                            jpeg_images: images,
                        };
                    }
                }
            }
        }

        if workflow_name.is_none() {
            self.memory.record_recent(&steps);
        }
        ToolOutput {
            is_error: false,
            text: format!(
                "run_script 完成（{} 步，{} ms）：\n{}",
                steps.len(),
                t0.elapsed().as_millis(),
                report.join("\n")
            ),
            jpeg_images: images,
        }
    }

    async fn get_tree_raw(
        &mut self,
        app: Option<&str>,
        window: Option<&str>,
    ) -> Result<(Value, u64), String> {
        let app_owned = app.map(String::from);
        let win_owned = window.map(String::from);
        let t0 = Instant::now();
        let val = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            let target = pick_target_window(app_owned.as_deref(), win_owned.as_deref())?;
            let mons = win::monitors();
            let wm = win::monitor_of_window(target.hwnd, &mons);
            let eyes = shared_eyes();
            eyes.wake(target.clone());

            let mut roots = win::popups_of(&target);
            roots.push(target.hwnd);
            let area = if target.rect.w > 10 && target.rect.h > 10 {
                // Include the full monitor area so open dropdown popups extending outside the window frame are captured.
                wm.rect
            } else {
                wm.rect
            };
            let els = eyes.snap(roots, area, true).unwrap_or_default();

            let mut nodes = Vec::with_capacity(els.len() + 1);
            nodes.push(json!({
                "i": 0,
                "d": 0,
                "role": "Window",
                "title": target.title,
                "x": target.rect.x,
                "y": target.rect.y,
                "w": target.rect.w,
                "h": target.rect.h,
                "en": true,
            }));

            for (idx, e) in els.iter().enumerate() {
                nodes.push(json!({
                    "i": idx + 1,
                    "el_id": e.id,
                    "d": 1,
                    "role": e.kind,
                    "title": e.name,
                    "value": e.value,
                    "x": e.rect.x,
                    "y": e.rect.y,
                    "w": e.rect.w,
                    "h": e.rect.h,
                    "en": e.enabled,
                    "foc": e.focused,
                    "away": e.away,
                }));
            }

            let mut note = String::new();
            if els.is_empty() && target.elevated {
                note = format!(
                    "\"{}\" 以管理员权限运行，当前无法读取其无障碍控件；请以管理员身份运行 LanBridge。",
                    target.process
                );
            } else if els.is_empty() && target.rect.w > 40 && target.rect.h > 40 {
                // Automatic pure-Rust local OCR fallback when a custom-drawn canvas/game exposes 0 UIA elements!
                if let Ok(ocr_lines) = skyshot_engine::ocr::recognize_region(target.rect, None) {
                    if !ocr_lines.is_empty() {
                        note = format!(
                            "该窗口未暴露原生 UIA 控件，已自动通过本机 OCR 提取 {} 行文字坐标",
                            ocr_lines.len()
                        );
                        for (k, line) in ocr_lines.iter().take(60).enumerate() {
                            nodes.push(json!({
                                "i": k + 1,
                                "d": 1,
                                "source": "ocr",
                                "role": "ocr_text",
                                "title": line.text,
                                "x": line.rect.x,
                                "y": line.rect.y,
                                "w": line.rect.w,
                                "h": line.rect.h,
                                "en": true,
                            }));
                        }
                    }
                }
            }

            let app_name = if target.process.is_empty() {
                target.title.clone()
            } else {
                target.process.clone()
            };
            let mut out = json!({
                "app": app_name,
                "pid": target.pid,
                "monitor": wm.id,
                "monitor_count": mons.len().max(1),
                "window": {
                    "title": target.title,
                    "x": target.rect.x,
                    "y": target.rect.y,
                    "w": target.rect.w,
                    "h": target.rect.h,
                },
                "nodes": nodes,
            });
            if !note.is_empty() {
                out["note"] = json!(note);
            }
            Ok(out)
        })
        .await
        .map_err(|e| format!("读取 UI 树任务异常: {e}"))??;

        Ok((val, t0.elapsed().as_millis() as u64))
    }

    async fn get_tree_text(
        &mut self,
        app: Option<&str>,
        window: Option<&str>,
    ) -> Result<String, String> {
        let (raw, ms) = self.get_tree_raw(app, window).await?;
        Ok(format_ui_tree(&raw, ms))
    }

    async fn find_targets(
        &mut self,
        query: &str,
        app: Option<&str>,
        window: Option<&str>,
        role: Option<&str>,
    ) -> Result<Vec<FoundTarget>, String> {
        let (tree, _) = self.get_tree_raw(app, window).await?;
        let hits = find_in_tree(&tree, query, role);
        if !hits.is_empty() {
            return Ok(hits);
        }

        // Targeted deep accessibility search + word-level WinRT OCR over the target window rectangle.
        let q_owned = query.to_string();
        let app_owned = app.map(String::from);
        let win_owned = window.map(String::from);
        let role_owned = role.map(short_role);

        tokio::task::spawn_blocking(move || -> Result<Vec<FoundTarget>, String> {
            let target = pick_target_window(app_owned.as_deref(), win_owned.as_deref())?;
            let mons = win::monitors();
            let wm = win::monitor_of_window(target.hwnd, &mons);
            let eyes = shared_eyes();
            let mut roots = win::popups_of(&target);
            roots.push(target.hwnd);

            let deep = eyes.find(roots, wm.rect, Want::Text(q_owned.clone()));
            let mut deep_hits: Vec<FoundTarget> = deep
                .into_iter()
                .filter(|e| {
                    role_owned
                        .as_ref()
                        .is_none_or(|rf| short_role(&e.kind).contains(rf.as_str()))
                })
                .map(|e| {
                    let (cx, cy) = e.rect.center();
                    FoundTarget {
                        source: "uia",
                        role: short_role(&e.kind),
                        label: clip_inline(
                            if !e.name.is_empty() { &e.name } else { &e.value },
                            80,
                        ),
                        center: [cx as f64, cy as f64],
                        rect: [
                            e.rect.x as f64,
                            e.rect.y as f64,
                            e.rect.w as f64,
                            e.rect.h as f64,
                        ],
                        el_id: Some(e.id),
                        away: e.away,
                        score: if e.away == 0 { 80 } else { 72 },
                    }
                })
                .collect();
            if !deep_hits.is_empty() {
                deep_hits.truncate(12);
                return Ok(deep_hits);
            }

            let ocr_area = if target.rect.w > 10 && target.rect.h > 10 {
                target.rect
            } else {
                wm.rect
            };
            let ocr_lines = skyshot_engine::ocr::recognize_region(ocr_area, Some(&q_owned))?;
            Ok(find_from_ocr_lines(&ocr_lines, &q_owned))
        })
        .await
        .map_err(|e| format!("查找目标异常: {e}"))?
    }

    /// Runs a physical mouse/keyboard closure via `Hands`, automatically pausing and retrying once
    /// if the user briefly touches the physical mouse (`Halt::UserTookOver`).
    async fn run_hands<F, T>(&self, op: F) -> Result<T, String>
    where
        F: Fn(&Hands<'_>) -> Result<T, HandError> + Send + 'static,
        T: Send + 'static,
    {
        let gate = self.gate.clone();
        tokio::task::spawn_blocking(move || {
            for attempt in 0..2 {
                let epoch = gate.epoch();
                let hands = Hands {
                    gate: &gate,
                    epoch,
                };
                match op(&hands) {
                    Ok(v) => return Ok(v),
                    Err(HandError::Bad(msg)) => return Err(msg),
                    Err(HandError::Halt(Halt::Stopped)) => {
                        return Err("任务已停止".to_string());
                    }
                    Err(HandError::Halt(Halt::Redirected)) => {
                        return Err("收到用户实时补充指令，已中断当前动作".to_string());
                    }
                    Err(HandError::Halt(Halt::UserTookOver)) if attempt == 0 => {
                        // Wait smoothly for the user to finish moving the physical mouse (~1.2s still).
                        while gate.yielding() {
                            if gate.stopped() {
                                return Err("任务已停止".to_string());
                            }
                            if gate.epoch() != epoch {
                                return Err("收到用户实时补充指令，已中断当前动作".to_string());
                            }
                            std::thread::sleep(Duration::from_millis(80));
                        }
                    }
                    Err(HandError::Halt(Halt::UserTookOver)) => {
                        return Err(
                            "用户正在使用物理键鼠操作电脑，本次自动动作已礼貌让位，请重新观察当前画面后再继续"
                                .to_string(),
                        );
                    }
                }
            }
            Err("执行键鼠操作未完成".to_string())
        })
        .await
        .map_err(|e| format!("键鼠执行线程异常: {e}"))?
    }

    async fn click_at(&mut self, x: f64, y: f64, button: &str, clicks: u8) -> Result<(), String> {
        let tx = x.round() as i32;
        let ty = y.round() as i32;
        let btn = match (button, clicks) {
            ("right", _) => "right",
            (_, 2..) => "double",
            _ => "left",
        }
        .to_string();
        let extra_clicks = if btn != "double" && clicks > 1 {
            clicks - 1
        } else if btn == "double" && clicks > 2 {
            clicks - 2
        } else {
            0
        };

        self.run_hands(move |hands| {
            hands.click(tx, ty, &btn)?;
            for _ in 0..extra_clicks {
                std::thread::sleep(Duration::from_millis(60));
                hands.click(tx, ty, "left")?;
            }
            if let Some((ax, ay)) = skyshot_engine::sys::input::cursor_pos() {
                let drift = ((ax - tx) as f64).hypot((ay - ty) as f64);
                if drift > 25.0 && !hands.gate.yielding() {
                    return Err(HandError::Bad(format!(
                        "真实鼠标未能移动到目标位置（目标 @{tx},{ty}，实际 @{ax},{ay}，偏差 {drift:.0}px）。目标窗口可能以管理员权限运行（Windows UIPI 拦截），请右键「以管理员身份运行」LanBridge 后重试。"
                    )));
                }
            }
            Ok(())
        })
        .await
    }

    async fn run_single_action(
        &mut self,
        action: &str,
        args: &Value,
    ) -> Result<(String, Option<Value>, Vec<Vec<u8>>), String> {
        let app = args.get("app").and_then(|v| v.as_str());
        let window = args.get("window").and_then(|v| v.as_str());
        let role = args.get("role").and_then(|v| v.as_str());
        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");

        match action {
            "ui_tree" => {
                let (raw, ms) = self.get_tree_raw(app, window).await?;
                let node_count = raw
                    .get("nodes")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                if node_count > 1 {
                    self.coord_mode = CoordOriginMode::Global;
                }
                Ok((format_ui_tree(&raw, ms), None, Vec::new()))
            }
            "find" => {
                if text.trim().is_empty() {
                    return Err("find 需要提供 text".to_string());
                }
                let hits = self.find_targets(text, app, window, role).await?;
                if hits.is_empty() {
                    return Ok((
                        format!("未找到 \"{text}\"（已尝试无障碍树与系统 OCR）"),
                        None,
                        Vec::new(),
                    ));
                }
                self.coord_mode = CoordOriginMode::Global;
                let saved = json!(hits[0].center);
                let summary = serde_json::to_string(&hits).unwrap_or_default();
                Ok((
                    format!("找到 {} 个匹配：\n{summary}", hits.len()),
                    Some(saved),
                    Vec::new(),
                ))
            }
            "click_text" => {
                if text.trim().is_empty() {
                    return Err("click_text 需要提供 text".to_string());
                }
                let button = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
                let clicks = args.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                let hits = self.find_targets(text, app, window, role).await?;
                let Some(top) = hits.first().cloned() else {
                    return Err(format!(
                        "未找到可点击文本 \"{text}\"（已尝试无障碍树与系统 OCR）"
                    ));
                };

                let mut cx = top.center[0];
                let mut cy = top.center[1];

                if top.source == "uia" {
                    if let Some(eid) = top.el_id {
                        let is_left_single = button == "left" && clicks == 1;
                        let prep = tokio::task::spawn_blocking(move || {
                            let eyes = shared_eyes();
                            let mut cur = eyes.locate(eid);
                            if top.away != 0 || cur.as_ref().is_some_and(|l| l.offscreen) {
                                if eyes.reveal(eid) {
                                    std::thread::sleep(Duration::from_millis(120));
                                    cur = eyes.locate(eid);
                                }
                            }
                            let (nx, ny) = cur
                                .as_ref()
                                .map(|l| l.el.rect.center())
                                .unwrap_or((top.center[0] as i32, top.center[1] as i32));
                            let occluded = !eyes.hit_test(eid, nx, ny);
                            let pressed = if occluded && is_left_single {
                                eyes.press(eid)
                            } else {
                                None
                            };
                            (nx, ny, pressed)
                        })
                        .await
                        .ok();

                        if let Some((nx, ny, pressed)) = prep {
                            cx = nx as f64;
                            cy = ny as f64;
                            if let Some(how) = pressed {
                                self.coord_mode = CoordOriginMode::Global;
                                return Ok((
                                    format!(
                                        "已通过无障碍接口({how}) 触发 \"{}\" @{cx},{cy}",
                                        top.label
                                    ),
                                    Some(json!([cx, cy])),
                                    Vec::new(),
                                ));
                            }
                        }
                    }
                }

                self.click_at(cx, cy, button, clicks).await?;
                self.coord_mode = CoordOriginMode::Global;
                Ok((
                    format!("已点击 [{}] \"{}\" @{cx},{cy}", top.source, top.label),
                    Some(json!([cx, cy])),
                    Vec::new(),
                ))
            }
            "wait_for" => {
                let gone = args.get("gone").and_then(|v| v.as_bool()).unwrap_or(false);
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(10_000)
                    .clamp(500, 30_000);
                if text.trim().is_empty() {
                    return Err("wait_for 需要提供 text".to_string());
                }
                let start_epoch = self.gate.epoch();
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    if self.gate.stopped() || self.gate.epoch() != start_epoch {
                        return Err("等待被中断".to_string());
                    }
                    let hits = self
                        .find_targets(text, app, window, role)
                        .await
                        .unwrap_or_default();
                    if (!gone && !hits.is_empty()) || (gone && hits.is_empty()) {
                        let saved = hits.first().map(|h| json!(h.center));
                        return Ok((
                            if gone {
                                format!("\"{text}\" 已消失")
                            } else {
                                format!("已等待到 \"{text}\" ({} 个匹配)", hits.len())
                            },
                            saved,
                            Vec::new(),
                        ));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "等待 \"{text}\" {}超时（{} ms）",
                            if gone { "消失" } else { "出现" },
                            timeout_ms
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            "assert" => {
                if text.trim().is_empty() {
                    return Err("assert 需要提供 text".to_string());
                }
                let gone = args.get("gone").and_then(|v| v.as_bool()).unwrap_or(false);
                let hits = self.find_targets(text, app, window, role).await?;
                if (!gone && hits.is_empty()) || (gone && !hits.is_empty()) {
                    return Err(format!(
                        "断言失败：预期 \"{text}\" {}",
                        if gone { "不存在" } else { "存在" }
                    ));
                }
                Ok((
                    format!("断言通过：\"{text}\""),
                    hits.first().map(|h| json!(h.center)),
                    Vec::new(),
                ))
            }
            "pixel" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                let px = x.round() as i32;
                let py = y.round() as i32;
                let hex = tokio::task::spawn_blocking(move || {
                    skyshot_engine::capture::pixel_hex(px, py).map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())??;
                Ok((
                    format!("pixel @{px},{py} = {hex}"),
                    Some(json!(hex)),
                    Vec::new(),
                ))
            }
            "focus_app" => {
                let target_app = app.filter(|s| !s.trim().is_empty()).unwrap_or(text);
                if target_app.trim().is_empty() && window.unwrap_or("").trim().is_empty() {
                    return Err("focus_app 需要提供 app、window 或 text".to_string());
                }
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(4_000)
                    .clamp(400, 15_000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let app_q = (!target_app.trim().is_empty()).then(|| target_app.to_string());
                let win_q = window.filter(|s| !s.trim().is_empty()).map(String::from);

                loop {
                    let aq = app_q.clone();
                    let wq = win_q.clone();
                    let res = tokio::task::spawn_blocking(move || -> Result<(Value, usize), String> {
                        let w = pick_target_window(aq.as_deref(), wq.as_deref())?;
                        let ok = win::activate(w.hwnd);
                        shared_eyes().wake(w.clone());
                        let mons = win::monitors();
                        let wm = win::monitor_of_window(w.hwnd, &mons);
                        let mut info = json!({
                            "app": if w.process.is_empty() { &w.title } else { &w.process },
                            "title": w.title,
                            "front": ok,
                            "monitor": wm.id,
                            "monitor_count": mons.len().max(1),
                            "window": { "x": w.rect.x, "y": w.rect.y, "w": w.rect.w, "h": w.rect.h },
                        });
                        if !ok && w.elevated {
                            info["in_front_elevated"] = json!(true);
                        }
                        Ok((info, wm.id))
                    })
                    .await
                    .map_err(|e| e.to_string())?;

                    match res {
                        Ok((info, mon_id)) => {
                            self.preferred_monitor = None;
                            self.last_captured_monitor = mon_id.max(1);
                            return Ok((format!("已切换窗口：{info}"), None, Vec::new()));
                        }
                        Err(_) if Instant::now() < deadline => {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            "move_window" => {
                let target_mon = args
                    .get("monitor")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .max(1) as usize;
                let app_q = app
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| (!text.trim().is_empty()).then_some(text.trim()))
                    .map(String::from);
                let win_q = window.filter(|s| !s.trim().is_empty()).map(String::from);

                let res = tokio::task::spawn_blocking(move || -> Result<Value, String> {
                    let mons = win::monitors();
                    if target_mon > mons.len() {
                        return Err(format!(
                            "无效显示器编号 {target_mon}（当前可用 1..{}）",
                            mons.len().max(1)
                        ));
                    }
                    let dst = mons[target_mon - 1];
                    let w = pick_target_window(app_q.as_deref(), win_q.as_deref())?;
                    let src = win::monitor_of_window(w.hwnd, &mons);
                    let after = win::move_window_to_monitor(w.hwnd, &dst)?;
                    Ok(json!({
                        "moved": src.id != dst.id,
                        "from_monitor": src.id,
                        "monitor": dst.id,
                        "monitor_count": mons.len(),
                        "app": w.process,
                        "title": w.title,
                        "x": after.x,
                        "y": after.y,
                        "w": after.w,
                        "h": after.h,
                    }))
                })
                .await
                .map_err(|e| e.to_string())??;

                self.preferred_monitor = None;
                self.coord_mode = CoordOriginMode::Global;
                self.last_captured_monitor = target_mon;
                Ok((
                    format!("已移动窗口到屏{target_mon}：{res}"),
                    None,
                    Vec::new(),
                ))
            }
            "open" => {
                if text.trim().is_empty() {
                    return Err("open 需要提供 text（应用名、文件路径或 URL）".to_string());
                }
                let target = text.trim().to_string();
                tokio::task::spawn_blocking(move || open_target_cross_platform(&target))
                    .await
                    .map_err(|e| e.to_string())??;
                Ok((format!("已打开：{text}"), None, Vec::new()))
            }
            "left_click" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                let clicks = args.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                self.click_at(x, y, "left", clicks).await?;
                Ok((format!("已左键点击 @{x:.0},{y:.0}"), None, Vec::new()))
            }
            "double_click" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                self.click_at(x, y, "left", 2).await?;
                Ok((format!("已双击 @{x:.0},{y:.0}"), None, Vec::new()))
            }
            "right_click" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                self.click_at(x, y, "right", 1).await?;
                Ok((format!("已右键单击 @{x:.0},{y:.0}"), None, Vec::new()))
            }
            "mouse_move" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                let tx = x.round() as i32;
                let ty = y.round() as i32;
                self.run_hands(move |hands| {
                    // Use scroll with 0 notches to trigger Hands' smooth cubic Bézier glide_to without clicking!
                    hands.scroll(Some((tx, ty)), 0, false)
                })
                .await?;
                Ok((format!("已平滑移动鼠标到 @{tx},{ty}"), None, Vec::new()))
            }
            "mouse_move_relative" => {
                let dx = args.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i32;
                let dy = args.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0).round() as i32;
                let (tx, ty) = self
                    .run_hands(move |hands| {
                        let (cx, cy) =
                            skyshot_engine::sys::input::cursor_pos().unwrap_or((0, 0));
                        let nx = cx + dx;
                        let ny = cy + dy;
                        hands.scroll(Some((nx, ny)), 0, false)?;
                        Ok((nx, ny))
                    })
                    .await?;
                Ok((
                    format!("已相对移动鼠标 ({dx}, {dy}) → @{tx},{ty}"),
                    None,
                    Vec::new(),
                ))
            }
            "left_click_drag" => {
                let (sx, sy) = self.resolve_action_coord(args, "start_coordinate").await?;
                let (ex, ey) = self.resolve_action_coord(args, "coordinate").await?;
                let from = (sx.round() as i32, sy.round() as i32);
                let to = (ex.round() as i32, ey.round() as i32);
                self.run_hands(move |hands| hands.drag(from, to)).await?;
                Ok((
                    format!("已平滑拖拽 ({},{}) → ({},{})", from.0, from.1, to.0, to.1),
                    None,
                    Vec::new(),
                ))
            }
            "scroll" => {
                let explicit_coord = if args.get("coordinate").is_some() {
                    Some(self.resolve_action_coord(args, "coordinate").await?)
                } else {
                    None
                };

                // Positive notches in Hands::scroll mean DOWN (vertical) or RIGHT (horizontal).
                let dir = args
                    .get("scroll_direction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("down")
                    .to_ascii_lowercase();
                let amount = args
                    .get("scroll_amount")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(4)
                    .clamp(1, 30) as i32;
                let raw_scroll_y = args.get("scroll_y").and_then(|v| v.as_i64()).unwrap_or(0);
                let raw_dy = args.get("delta_y").and_then(|v| v.as_i64()).unwrap_or(0);
                let raw_dx = args.get("delta_x").and_then(|v| v.as_i64()).unwrap_or(0);

                let (notches, horizontal) = if dir == "left" || dir == "right" || (raw_dx != 0 && raw_dy == 0 && raw_scroll_y == 0) {
                    let n = if raw_dx != 0 {
                        (raw_dx as f64 / 120.0).round() as i32
                    } else if dir == "left" {
                        -amount
                    } else {
                        amount
                    };
                    (if n == 0 { raw_dx.signum() as i32 } else { n }, true)
                } else if raw_scroll_y != 0 || raw_dy != 0 {
                    let pixels = raw_scroll_y * 120 + raw_dy;
                    let n = (pixels as f64 / 120.0).round() as i32;
                    (if n == 0 { pixels.signum() as i32 } else { n }, false)
                } else {
                    (if dir == "up" { -amount } else { amount }, false)
                };

                let at_pt = explicit_coord.map(|(x, y)| (x.round() as i32, y.round() as i32));
                let msg = self
                    .run_hands(move |hands| {
                        let (sx, sy) = match at_pt {
                            Some(p) => p,
                            None => skyshot_engine::sys::input::cursor_pos()
                                .or_else(|| win::foreground().map(|w| w.rect.center()))
                                .unwrap_or((640, 480)),
                        };
                        let mons = win::monitors();
                        let mon = win::monitor_of_rect(
                            Rect {
                                x: sx,
                                y: sy,
                                w: 1,
                                h: 1,
                            },
                            &mons,
                        );
                        let probe = Rect {
                            x: sx - 180,
                            y: sy - 180,
                            w: 360,
                            h: 360,
                        }
                        .intersect(&mon.rect)
                        .unwrap_or(mon.rect);

                        // Move pointer onto scroll target first so hover frame doesn't pollute pixel diff.
                        if at_pt.is_some() {
                            hands.scroll(Some((sx, sy)), 0, false)?;
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        let before = skyshot_engine::capture::thumb(probe);
                        hands.scroll(None, notches, horizontal)?;
                        std::thread::sleep(Duration::from_millis(95));
                        let after = skyshot_engine::capture::thumb(probe);

                        let dir_label = match (horizontal, notches >= 0) {
                            (false, true) => "向下",
                            (false, false) => "向上",
                            (true, true) => "向右",
                            (true, false) => "向左",
                        };
                        let changed = match (before, after) {
                            (Some(b), Some(a)) => Some(a.diff(&b)),
                            _ => None,
                        };
                        let feedback = match changed {
                            Some(d) if d >= 0.012 => format!(
                                "已在 @({sx},{sy}) {dir_label}滚动 {} 格，目标区域画面已发生滚动变化（变化率 {:.1}%）",
                                notches.abs(),
                                d * 100.0
                            ),
                            Some(_) => format!(
                                "已在 @({sx},{sy}) 发送{dir_label}滚轮 {} 格，⚠️ 但 @({sx},{sy}) 周围画面未发生变化（可能已到达列表顶/底部，或鼠标未悬停在真正可滚动的列表区域上；分栏界面请显式传入列表内部的 coordinate: [x, y]）",
                                notches.abs()
                            ),
                            None => format!(
                                "已在 @({sx},{sy}) {dir_label}滚动 {} 格",
                                notches.abs()
                            ),
                        };
                        Ok(feedback)
                    })
                    .await?;
                Ok((msg, None, Vec::new()))
            }
            "type" => {
                if args.get("coordinate").is_some() {
                    let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                    self.click_at(x, y, "left", 1).await?;
                }
                let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                let enter = args.get("enter").and_then(|v| v.as_bool()).unwrap_or(false);
                let typed = text.to_string();
                let select_all = if cfg!(target_os = "macos") {
                    "cmd+a"
                } else {
                    "ctrl+a"
                };

                let read_back = self
                    .run_hands(move |hands| {
                        let eyes = shared_eyes();
                        if eyes.focused().is_some_and(|e| e.password) {
                            return Err(HandError::Bad(
                                "出于安全保护，拒绝向密码框自动输入内容，请提示用户手动输入密码"
                                    .to_string(),
                            ));
                        }
                        if clear {
                            hands.press(select_all)?;
                            std::thread::sleep(Duration::from_millis(25));
                            hands.press("backspace")?;
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        if !typed.is_empty() {
                            hands.type_text(&typed)?;
                        }
                        std::thread::sleep(Duration::from_millis(35));
                        let now_val = eyes.typed();
                        if enter {
                            hands.press("enter")?;
                        }
                        Ok(now_val)
                    })
                    .await?;

                let mut msg = format!("已输入 {} 个字符", text.chars().count());
                if let Some(val) = read_back.filter(|v| !v.is_empty()) {
                    if skyshot_engine::eyes::says(&val, text) == Some(false) {
                        msg.push_str(&format!(
                            "（⚠️ 输入框当前回读为 \"{}\"，与预期不完全一致，请核对焦点或输入法状态）",
                            clip_inline(&val, 48)
                        ));
                    } else {
                        msg.push_str(&format!("（输入框已确认含 \"{}\"）", clip_inline(&val, 36)));
                    }
                }
                Ok((msg, None, Vec::new()))
            }
            "key" => {
                let norm = normalize_key_combo(text)?;
                let key_send = norm.clone();
                self.run_hands(move |hands| hands.press(&key_send)).await?;
                Ok((format!("已按键：{norm}"), None, Vec::new()))
            }
            "alt_tab" => {
                let combo = if cfg!(target_os = "macos") {
                    "cmd+tab"
                } else {
                    "alt+tab"
                };
                self.run_hands(move |hands| hands.press(combo)).await?;
                Ok((format!("已按键：{combo}"), None, Vec::new()))
            }
            "clipboard_get" => {
                let s = tokio::task::spawn_blocking(|| -> Result<String, String> {
                    let mut cb =
                        arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
                    Ok(cb.get_text().unwrap_or_default())
                })
                .await
                .map_err(|e| e.to_string())??;
                Ok((s.clone(), Some(json!(s)), Vec::new()))
            }
            "clipboard_set" => {
                let to_set = text.to_string();
                let chars = to_set.chars().count();
                tokio::task::spawn_blocking(move || -> Result<(), String> {
                    let mut cb =
                        arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
                    cb.set_text(to_set)
                        .map_err(|e| format!("写入剪贴板失败: {e}"))
                })
                .await
                .map_err(|e| e.to_string())??;
                Ok((format!("已写入剪贴板（{chars} 字符）"), None, Vec::new()))
            }
            "paste" => {
                if args.get("coordinate").is_some() {
                    let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                    self.click_at(x, y, "left", 1).await?;
                }
                let to_paste = text.to_string();
                let chars = to_paste.chars().count();
                let paste_combo = if cfg!(target_os = "macos") {
                    "cmd+v"
                } else {
                    "ctrl+v"
                };
                self.run_hands(move |hands| {
                    if shared_eyes().focused().is_some_and(|e| e.password) {
                        return Err(HandError::Bad(
                            "出于安全保护，拒绝向密码框自动粘贴内容，请提示用户手动输入密码"
                                .to_string(),
                        ));
                    }
                    let mut cb = arboard::Clipboard::new()
                        .map_err(|e| HandError::Bad(format!("打开剪贴板失败: {e}")))?;
                    let prev = cb.get_text().ok();
                    cb.set_text(to_paste.clone())
                        .map_err(|e| HandError::Bad(format!("写入剪贴板失败: {e}")))?;
                    hands.press(paste_combo)?;
                    std::thread::sleep(Duration::from_millis(160));
                    if let Some(old) = prev {
                        let _ = cb.set_text(old);
                    }
                    Ok(())
                })
                .await?;
                Ok((format!("已粘贴 {chars} 个字符"), None, Vec::new()))
            }
            "list_windows" | "list_monitors" => {
                let (val, mons) = tokio::task::spawn_blocking(collect_windows_snapshot)
                    .await
                    .map_err(|e| e.to_string())?;
                if !mons.is_empty() {
                    self.known_monitors = mons.into_iter().map(MonitorFrame::from).collect();
                }
                Ok((format_windows_report(&val), None, Vec::new()))
            }
            "sleep" | "wait" => {
                let ms = args
                    .get("duration_ms")
                    .or_else(|| args.get("timeout_ms"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(500)
                    .min(10_000);
                let gate = self.gate.clone();
                let epoch = gate.epoch();
                tokio::task::spawn_blocking(move || gate.sleep_hands_free(ms, epoch))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|_| "等待已中断".to_string())?;
                Ok((format!("已等待 {ms} ms"), None, Vec::new()))
            }
            "screenshot" | "get_screenshot" => {
                let max_w = args
                    .get("max_width")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1280)
                    .clamp(320, 3840) as i32;
                let explicit_mon = args
                    .get("monitor")
                    .and_then(|v| v.as_u64())
                    .filter(|m| *m >= 1)
                    .map(|m| m as usize);
                let pref_mon = self.preferred_monitor;
                let app_q = app.filter(|s| !s.trim().is_empty()).map(String::from);
                let win_q = window.filter(|s| !s.trim().is_empty()).map(String::from);

                let (jpeg, target, mon_count, iw, ih) = tokio::task::spawn_blocking(
                    move || -> Result<(Vec<u8>, Monitor, usize, u32, u32), String> {
                        let mons = win::monitors();
                        let mon_count = mons.len().max(1);
                        let target = if let Some(mid) = explicit_mon {
                            if mid > mons.len() {
                                return Err(format!(
                                    "显示器编号超界：{mid}（当前检测到 {mon_count} 块屏幕，可用编号 1..{mon_count}）"
                                ));
                            }
                            mons[mid - 1]
                        } else if app_q.is_some() || win_q.is_some() {
                            let w = pick_target_window(app_q.as_deref(), win_q.as_deref())?;
                            win::monitor_of_window(w.hwnd, &mons)
                        } else if let Some(pm) = pref_mon.filter(|&m| m >= 1 && m <= mons.len()) {
                            mons[pm - 1]
                        } else {
                            let fg = win::foreground_hwnd();
                            win::monitor_of_window(fg, &mons)
                        };
                        let (jpeg, iw, ih) =
                            skyshot_engine::capture::shot_jpeg_bytes(target.rect, max_w, 80)
                                .map_err(|e| format!("截屏失败: {e}"))?;
                        Ok((jpeg, target, mon_count, iw, ih))
                    },
                )
                .await
                .map_err(|e| e.to_string())??;

                let frame = MonitorFrame::from(target);
                if let Some(slot) = self.known_monitors.iter_mut().find(|m| m.id == frame.id) {
                    *slot = frame;
                } else {
                    self.known_monitors.push(frame);
                }
                self.last_captured_monitor = frame.id;
                self.coord_mode = CoordOriginMode::ScreenshotLocal(frame);

                let lw_i = frame.lw.round() as i64;
                let lh_i = frame.lh.round() as i64;
                let ox_i = frame.ox.round() as i64;
                let oy_i = frame.oy.round() as i64;
                let mon_id = frame.id;
                let note = if mon_count > 1 {
                    let tag = if frame.primary { "·主屏" } else { "·副屏" };
                    format!(
                        "截图 [屏{mon_id}/共{mon_count}屏{tag}] {iw}x{ih}（本屏坐标尺寸 {lw_i}x{lh_i}，全局起点 @({ox_i},{oy_i})；基于本截图点击/滚动请直接传本屏局部坐标 [0..{lw_i}, 0..{lh_i}]，底层会自动换算到该屏；如需查看其他屏幕可传 monitor: 1..{mon_count}）"
                    )
                } else {
                    format!(
                        "截图 {iw}x{ih}（屏幕坐标尺寸 {lw_i}x{lh_i}；所有点击/滚动坐标请按 [0..{lw_i}, 0..{lh_i}] 传入，文本可定位时优先使用 find/click_text）"
                    )
                };
                Ok((note, None, vec![jpeg]))
            }
            other => Err(format!("未知 computer action：{other}")),
        }
    }
}

fn args_enter_flag_from_str(_action: &str) -> bool {
    false
}

fn parse_coord_field(args: &Value, field: &str) -> Result<(f64, f64), String> {
    let arr = args
        .get(field)
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("缺少坐标数组 {field}: [x, y]"))?;
    if arr.len() < 2 {
        return Err(format!("{field} 至少需要 [x, y] 两个数字"));
    }
    let x = arr[0]
        .as_f64()
        .ok_or_else(|| format!("{field}[0] 不是数字"))?;
    let y = arr[1]
        .as_f64()
        .ok_or_else(|| format!("{field}[1] 不是数字"))?;
    Ok((x, y))
}

// ==================== Cross-Platform App & Shortcut Opener ====================

fn shortcut_match_score(query: &str, path: &Path) -> Option<i32> {
    let q = norm_compact(query);
    if q.is_empty() {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let stem_no_exe = stem
        .to_ascii_lowercase()
        .strip_suffix(".exe")
        .map(String::from)
        .unwrap_or_else(|| stem.to_ascii_lowercase());
    let sc = norm_compact(&stem);
    let sn = norm_compact(&stem_no_exe);
    if sn == q || sc == q {
        Some(100)
    } else if sn.starts_with(&q) || sc.starts_with(&q) {
        Some(80)
    } else if sc.contains(&q) {
        Some(50)
    } else {
        None
    }
}

fn collect_shortcuts_recursive(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_shortcuts_recursive(&p, depth - 1, out);
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url") {
                out.push(p);
            }
        }
    }
}

pub fn find_best_shortcut_in(roots: &[PathBuf], query: &str) -> Option<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        if root.is_dir() {
            collect_shortcuts_recursive(root, 4, &mut files);
        }
    }
    files
        .into_iter()
        .filter_map(|p| shortcut_match_score(query, &p).map(|s| (s, p)))
        .max_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.as_os_str().len().cmp(&a.1.as_os_str().len()))
        })
        .map(|(_, p)| p)
}

#[cfg(windows)]
fn shortcut_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for (var, sub) in [
        ("ProgramData", r"Microsoft\Windows\Start Menu\Programs"),
        ("APPDATA", r"Microsoft\Windows\Start Menu\Programs"),
        ("USERPROFILE", "Desktop"),
        ("PUBLIC", "Desktop"),
    ] {
        if let Ok(base) = std::env::var(var) {
            if !base.trim().is_empty() {
                roots.push(PathBuf::from(base).join(sub));
            }
        }
    }
    roots
}

fn open_target_cross_platform(target: &str) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("open 目标不能为空".to_string());
    }

    // 1. Direct URL or known website shorthand ("github.com", "https://...", etc.)
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return skyshot_engine::apps::open_url(trimmed, None);
    }

    #[cfg(windows)]
    {
        let lower = trimmed.to_ascii_lowercase();
        let mapped = match lower.as_str() {
            "calc" | "calculator" | "计算器" => "calc.exe",
            "notepad" | "记事本" => "notepad.exe",
            "explorer" | "文件资源管理器" | "资源管理器" => "explorer.exe",
            "settings" | "设置" => "ms-settings:",
            "edge" | "msedge" => "microsoft-edge:",
            "paint" | "mspaint" | "画图" => "mspaint.exe",
            "taskmgr" | "任务管理器" => "taskmgr.exe",
            "cmd" => "cmd.exe",
            "powershell" => "powershell.exe",
            _ => trimmed,
        };
        let is_uri_or_path = mapped.contains("://")
            || mapped.ends_with(':')
            || mapped.starts_with("ms-")
            || mapped.starts_with("shell:")
            || Path::new(mapped).exists();
        if is_uri_or_path {
            if skyshot_engine::sys::apps::open(mapped) {
                return Ok(());
            }
        }
        // Check Start Menu & Desktop .lnk/.url shortcuts first (fast & supports Chinese game/app shortcuts).
        if let Some(lnk) = find_best_shortcut_in(&shortcut_search_roots(), trimmed) {
            if skyshot_engine::sys::apps::open(&lnk.to_string_lossy()) {
                return Ok(());
            }
        }
        // Check AppsFolder (UWP / Store / Start Menu registered apps) via skyshot_engine::apps.
        if skyshot_engine::apps::open(trimmed).is_ok() {
            return Ok(());
        }
        if let Some(url) = skyshot_engine::apps::site(trimmed) {
            return skyshot_engine::apps::open_url(&url, None);
        }
        std::process::Command::new(mapped)
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                format!(
                    "打开 {trimmed} 失败: {e}（已查找开始菜单、AppsFolder 与桌面快捷方式；可先用 list_windows 看是否已打开）"
                )
            })
    }

    #[cfg(not(windows))]
    {
        if Path::new(trimmed).exists() || trimmed.contains("://") {
            if skyshot_engine::sys::apps::open(trimmed) {
                return Ok(());
            }
        }
        if skyshot_engine::apps::open(trimmed).is_ok() {
            return Ok(());
        }
        if let Some(url) = skyshot_engine::apps::site(trimmed) {
            return skyshot_engine::apps::open_url(&url, None);
        }
        std::process::Command::new(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开 {trimmed} 失败: {e}"))
    }
}

// ==================== Compact Tool Schemas & System Instructions ====================

pub fn system_instructions(memory: &MemoryStore) -> String {
    format!(
        r#"你是 LanBridge 纯 Rust 原生电脑操控代理（跨平台无障碍树 + 系统本地 OCR + 拟人贝塞尔曲线键鼠，零外部依赖）。
没有轮数上限——你可以持续推进，直到**确认所有目标真正完成**或明确受阻需要向用户汇报，再输出最终文字总结结束。

工作原则（防重复、少走弯路、可验证）：
1. **多步任务先建清单与备选笔记**：第一步先调用 `plan` 工具（`action: "set"`）拆解子目标；若从网页/表格读取了多项候选数据（如 Top 1~4 推荐项或待办条目），**立刻把完整候选列表写进对应 `plan` 步骤的 `note` 中**（这样即使早期截图与输出被滑动窗口精简，关键备选数据也绝不丢失）。每完成一个子目标且亲眼验证成功（读到内容/看到画面/状态变化）后，立刻用 `plan` 标记 `status: "done"`；**已标记 done 的步骤绝对不要重复执行**。若某种做法失败，换新方法，**严禁对同一坐标或失败命令原样死循环重试**。
2. **先查现有窗口再打开应用**：不确定应用是否已开或在哪块屏幕时，先调 `computer.list_windows` 查看全部可见窗口；已开则用 `focus_app` 切换，未开再用 `open`（自动搜索开始菜单、系统应用目录与桌面快捷方式）。
3. **优先复用 MCP、标准 Skill 与专属指南**：若系统已挂载外部 MCP 工具（`mcp__*` 或 `mcp` 网关）或带辅助脚本的 `Skill` 包（`[Skill包·含可执行脚本]`），能够直接在后台完成网页抓数、API 查询或本地文件处理时，**优先走 MCP 或 Skill 脚本秒级获取精准结构化数据**，再配合 `computer` 原生键鼠操控没有 API 的封闭软件或游戏窗口；若下方列出了匹配的技能或软件提示词，先用 `guides(action="read")` 读取要点再操作（若与实际界面不符以当前画面为准）。
4. **文本优先于截图**：先用 `ui_tree`、`find`、`click_text`、`wait_for`、`pixel`（原生无障碍树 + 本机系统 OCR，连自绘界面也会在 `ui_tree` 中自动附上 OCR 文本坐标）。只在需要看整体视觉布局、图标或图片时才调 `screenshot`。
5. **分栏滚动与长列表核实**：在分栏界面（如左侧分类/物品菜单 + 右侧详情）或自绘列表中滚动查找时，**必须在 `scroll` 中显式传入目标列表区域内部的 `coordinate: [x, y]`**，并核对工具返回的「目标区域画面是否发生滚动变化」反馈。若提示画面未变化，说明鼠标未悬停在可滚动列表上或已到底/顶——先修正列表 `coordinate` 再判断目标是否存在，切勿盲目放弃。
6. **批量执行**：已知连续确定性步骤放进一次 `run_script`（`steps` 数组），支持 `save_as` + `"$var"`、每步 `optional`/`retry`。
7. **多屏（主屏/副屏）协同**：`list_windows` 会列出所有屏幕尺寸及每个窗口所在的屏幕编号（如 `[屏2]`）。目标在副屏时默认**原地操作**（不要随意挪动用户的双屏窗口布局）：`focus_app`、`find`、`click_text` 原生支持跨屏；`screenshot` 会自动截取焦点窗口所在屏幕（也可传 `monitor: 2` 查看指定副屏），基于该截图点击或滚动时直接传该屏局部坐标 `[0..宽, 0..高]`，底层自动换算偏移。仅在用户要求移屏时才调用 `move_window`。
8. **诚实汇报**：结束前核对 `plan` 中每个子目标是否真正完成；已完成项说明实际验证到的结果，若某项确实无法完成（如材料不足/未登录）必须如实说明原因，绝不编造未执行成功的操作。
9. **跨任务人物与记忆检索**：遇到指代人物或过往事项（如“发给老张”“找刚才那个人/上次的文件”），先查看系统上下文中的「人物关系与通讯录 (CONTACTS.md)」与「近期跨任务上下文」；若未命中，先调 `memory(action="search_history", query="关键词")` 检索历史记忆，切勿盲目猜测。当用户在指令中明确交代新的人物称呼映射、个人偏好或固定路径时，调用 `memory(action="remember_person")` 或 `memory(action="remember_fact")` 持久化（严禁写入任何密码或密钥）。
10. **深度推演闭环（观察 → 假设 → 验证）**：每次执行会改变界面的操作前，先在思考中核对「目标窗口是否已聚焦、是否存在登录框/弹窗遮挡、预期点击后会发生什么状态变化」；动作返回后立即核对控件树或画面是否出现预期变化，确认生效后再将 `plan` 步骤标为 `done`。若连续两次操作未产生预期变化，立即在思考中否定原假设并切换路径（改用快捷键、系统托盘唤醒、MCP/Skill 工具或本机 OCR），绝不机械重复原动作。

{}"#,
        memory.prompt_instructions()
    )
}

fn computer_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": [
                    "list_windows", "list_monitors", "ui_tree", "find", "click_text", "wait_for", "assert", "pixel",
                    "focus_app", "move_window", "open", "left_click", "double_click", "right_click",
                    "mouse_move", "mouse_move_relative", "left_click_drag", "scroll",
                    "type", "key", "alt_tab", "clipboard_get", "clipboard_set", "paste",
                    "run_script", "sleep", "screenshot"
                ]
            },
            "monitor": {
                "type": "integer",
                "description": "显示器编号（1=主屏，2/3...=副屏）。用于 screenshot 查看指定屏幕、move_window 将窗口移到指定屏幕，或配合 coordinate 按该屏局部坐标点击/滚动"
            },
            "text": { "type": "string", "description": "要查找/点击/等待的文本、输入内容、按键组合(如 ctrl+s)、或 open 目标" },
            "app": { "type": "string", "description": "目标应用名或进程名" },
            "window": { "type": "string", "description": "窗口标题关键字" },
            "role": { "type": "string", "description": "控件角色过滤，如 button, input, menuitem, link, tab, item" },
            "coordinate": { "type": "array", "items": { "type": "number" }, "description": "[x, y] 屏幕坐标（点击、拖拽终点，或 scroll 要滚动的列表区域位置）" },
            "start_coordinate": { "type": "array", "items": { "type": "number" }, "description": "拖拽起点 [x, y]" },
            "dx": { "type": "number" },
            "dy": { "type": "number" },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "clicks": { "type": "integer" },
            "clear": { "type": "boolean", "description": "type 输入前是否先清空输入框" },
            "enter": { "type": "boolean", "description": "type 输入后是否自动按回车" },
            "scroll_direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
            "scroll_amount": { "type": "integer", "description": "滚动格数（默认 4）" },
            "scroll_y": { "type": "integer" },
            "gone": { "type": "boolean", "description": "wait_for/assert 等待文本消失" },
            "timeout_ms": { "type": "integer" },
            "duration_ms": { "type": "integer" },
            "max_width": { "type": "integer" },
            "steps": {
                "type": "array",
                "description": "run_script 批处理步骤数组；每项同 computer 参数，额外支持 save_as、optional、retry",
                "items": { "type": "object" }
            },
            "workflow": { "type": "string", "description": "run_script 回放已保存的工作流名" },
            "params": { "type": "object", "description": "回放工作流时替换 {{param}} 参数" }
        },
        "required": ["action"]
    })
}

fn memory_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": [
                    "search_history", "read_profile", "remember_person", "remember_fact", "update_profile",
                    "list", "save_workflow", "get_workflow", "delete_workflow", "note", "notes", "forget_note"
                ],
                "description": "search_history=全文检索历史任务与人物上下文；remember_person=记录人物姓名/昵称与微信/飞书/邮箱备注关系；remember_fact=记录主人偏好(target=user)或本机环境事实(target=memory)；read_profile/update_profile=读取或合并覆盖 USER.md/CONTACTS.md/MEMORY.md；其余动作为工作流管理"
            },
            "query": { "type": "string", "description": "search_history 必填搜索词（支持中文人名、软件名、事项）" },
            "limit": { "type": "integer", "description": "search_history 返回条数（默认 5）" },
            "target": { "type": "string", "enum": ["user", "contacts", "memory", "all"], "description": "档案类型：user(主人画像)、contacts(人物关系)、memory(环境事实)" },
            "person": { "type": "string", "description": "remember_person 必填：人物称呼或姓名（如 老张、王总）" },
            "detail": { "type": "string", "description": "remember_person 必填：平台备注名、身份关系或沟通习惯" },
            "fact": { "type": "string", "description": "remember_fact 必填：要记住的偏好或本机事实" },
            "content": { "type": "string", "description": "update_profile 必填：合并浓缩后的完整档案内容" },
            "name": { "type": "string" },
            "from": { "type": "string", "description": "save_workflow 来源 recent.* 工作流名" },
            "description": { "type": "string" },
            "steps": { "type": "array", "items": { "type": "object" } },
            "app": { "type": "string" },
            "note": { "type": "string" }
        },
        "required": ["action"]
    })
}

fn plan_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["set", "update", "get"],
                "description": "set=重置/建立完整步骤清单；update=更新某个或某几个步骤状态；get=查看当前进度"
            },
            "steps": {
                "type": "array",
                "description": "步骤列表；每项含 id(整数/字符串)、goal(目标描述)、status(pending|in_progress|done|failed|skipped)、note(已读取的候选数据、验证结果或失败原因)",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "goal": { "type": "string" },
                        "status": {
                            "type": "string",
                            "enum": ["pending", "in_progress", "done", "failed", "skipped"]
                        },
                        "note": { "type": "string" }
                    },
                    "required": ["id", "status"]
                }
            }
        },
        "required": ["action"]
    })
}

fn guides_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list", "read", "read_resource", "run_script"],
                "description": "list=按可选关键字列出技能包与提示词目录；read=按 id 读取 SKILL.md 或软件提示词正文（自动固定在上下文中并列出附属资源/脚本）；read_resource=按需读取 Skill 包内 references/ 等附属参考文档；run_script=在后台静默执行受信任 Skill 包 scripts/ 下的辅助脚本"
            },
            "id": {
                "type": "string",
                "description": "技能或提示词 id（action=read/read_resource/run_script 时必填，例如 wechat、三角洲/三角洲行动 或 skill/my-skill）"
            },
            "query": {
                "type": "string",
                "description": "action=list 时可选，按名称/匹配词/简介筛选"
            },
            "resource": {
                "type": "string",
                "description": "action=read_resource 时必填：技能包内部参考文档相对路径（如 references/api.md）"
            },
            "script": {
                "type": "string",
                "description": "action=run_script 时必填：受信任技能包 scripts/ 下的脚本相对路径（如 scripts/fetch.py）"
            },
            "args": {
                "type": "array",
                "items": { "type": "string" },
                "description": "action=run_script 时可选：传给辅助脚本的命令行参数列表"
            }
        },
        "required": ["action"]
    })
}

pub fn openai_tools() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "computer",
                "description": "通过原生无障碍树 + 系统本地 OCR + 拟人曲线键鼠操控电脑，支持多屏定位、list_windows、open(自动搜快捷方式)、带画面变化校验的 scroll 与 run_script 批量执行。",
                "parameters": computer_schema()
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "plan",
                "description": "维护当前任务的步骤清单、候选数据笔记（note）与完成标记（done/failed），防止遗忘早期数据或重复执行已完成步骤。",
                "parameters": plan_schema()
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "guides",
                "description": "渐进式标准 Skill 技能包（ai-skills/*/SKILL.md）与软件提示词（ai-prompts/）工具：支持 list、read（读取正文并固定防遗忘）、read_resource（按需读取 references/ 参考资料）与 run_script（静默执行受信任技能 scripts/ 脚本）。",
                "parameters": guides_schema()
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory",
                "description": "跨任务认知记忆与工作流存储：支持 search_history（全文检索历史任务与人物线索）、remember_person（记录人物称呼与微信/飞书备注映射）、remember_fact / read_profile / update_profile（维护主人画像与环境事实）及工作流回放管理（自动脱敏密码）。",
                "parameters": memory_schema()
            }
        }),
    ]
}

pub fn anthropic_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "computer",
            "description": "通过原生无障碍树 + 系统本地 OCR + 拟人曲线键鼠操控电脑，支持多屏定位、list_windows、open(自动搜快捷方式)、带画面变化校验的 scroll 与 run_script 批量执行。",
            "input_schema": computer_schema()
        }),
        json!({
            "name": "plan",
            "description": "维护当前任务的步骤清单、候选数据笔记（note）与完成标记（done/failed），防止遗忘早期数据或重复执行已完成步骤。",
            "input_schema": plan_schema()
        }),
        json!({
            "name": "guides",
            "description": "渐进式标准 Skill 技能包（ai-skills/*/SKILL.md）与软件提示词（ai-prompts/）工具：支持 list、read（读取正文并固定防遗忘）、read_resource（按需读取 references/ 参考资料）与 run_script（静默执行受信任技能 scripts/ 脚本）。",
            "input_schema": guides_schema()
        }),
        json!({
            "name": "memory",
            "description": "跨任务认知记忆与工作流存储：支持 search_history（全文检索历史任务与人物线索）、remember_person（记录人物称呼与微信/飞书备注映射）、remember_fact / read_profile / update_profile（维护主人画像与环境事实）及工作流回放管理（自动脱敏密码）。",
            "input_schema": memory_schema()
        }),
    ]
}

pub fn summarize_text(text: &str, max_chars: usize) -> String {
    clip_inline(text, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_combo_normalization_works() {
        assert_eq!(normalize_key_combo("ctrl+s").unwrap(), "ctrl+s");
        assert_eq!(normalize_key_combo("alt_f4").unwrap(), "alt+f4");
        assert_eq!(normalize_key_combo("Ctrl+Shift+T").unwrap(), "ctrl+shift+t");
        assert_eq!(normalize_key_combo("page_down").unwrap(), "pagedown");
        assert_eq!(normalize_key_combo("lwin+d").unwrap(), "win+d");
        assert!(normalize_key_combo("unknownkey123").is_err());
    }

    #[test]
    fn ui_tree_formatting_and_find_rank_correctly() {
        let tree = json!({
            "app": "Notepad",
            "window": { "title": "Untitled - Notepad", "x": 0, "y": 0, "w": 800, "h": 600 },
            "nodes": [
                { "i": 0, "d": 0, "role": "AXWindow", "title": "Untitled - Notepad", "x": 0, "y": 0, "w": 800, "h": 600, "en": true },
                { "i": 1, "d": 1, "role": "AXGroup", "x": 0, "y": 0, "w": 800, "h": 600, "en": true },
                { "i": 2, "el_id": 11, "d": 2, "role": "AXStaticText", "title": "Save As...", "x": 10, "y": 10, "w": 80, "h": 24, "en": true },
                { "i": 3, "el_id": 12, "d": 2, "role": "AXButton", "title": "Save", "x": 100, "y": 500, "w": 80, "h": 30, "en": true, "foc": true }
            ]
        });
        let formatted = format_ui_tree(&tree, 18);
        assert!(formatted.contains("button \"Save\" [focused] @140,515 80x30"));
        assert!(!formatted.contains("group @400,300"));

        let hits = find_in_tree(&tree, "save", Some("button"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].center, [140.0, 515.0]);
        assert_eq!(hits[0].el_id, Some(12));
    }

    #[test]
    fn redacts_secrets_and_substitutes_vars() {
        let steps = vec![
            json!({ "action": "click_text", "text": "Password" }),
            json!({ "action": "type", "text": "my-super-secret-pw" }),
            json!({ "action": "type", "text": "sk-1234567890abcdef123456" }),
            json!({ "action": "type", "text": "hello world" }),
        ];
        let red = redact_steps(&steps);
        assert_eq!(red[1]["text"], "{{secret}}");
        assert_eq!(red[2]["text"], "{{secret}}");
        assert_eq!(red[3]["text"], "hello world");

        let mut vars = HashMap::new();
        vars.insert("btn".to_string(), json!([120, 240]));
        vars.insert("name".to_string(), json!("Alice"));
        let out = substitute_vars(
            &json!({ "coordinate": "$btn", "text": "Hello {{name}}" }),
            &vars,
        );
        assert_eq!(out["coordinate"], json!([120, 240]));
        assert_eq!(out["text"], "Hello Alice");
    }

    #[test]
    fn memory_roundtrip_persists_workflows_and_notes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(tmp.path());
        store.record_recent(&[
            json!({ "action": "left_click", "coordinate": [100, 200] }),
            json!({ "action": "sleep", "duration_ms": 5000 }),
            json!({ "action": "screenshot" }),
        ]);
        assert_eq!(
            store.execute(&json!({ "action": "list" })).unwrap()["workflows"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        store.record_recent(&[
            json!({ "action": "open", "text": "notepad" }),
            json!({ "action": "type", "text": "hi" }),
            json!({ "action": "key", "text": "ctrl+s" }),
        ]);
        let list = store.execute(&json!({ "action": "list" })).unwrap();
        assert_eq!(list["workflows"].as_array().unwrap().len(), 1);
        store
            .execute(&json!({ "action": "note", "app": "Weixin", "note": "OCR fallback ready" }))
            .unwrap();
        let prompt = store.prompt_instructions();
        assert!(prompt.contains("recent."));
        assert!(prompt.contains("Weixin"));
    }

    #[test]
    fn zero_external_helper_binaries_embedded() {
        assert_eq!(embedded_bundle_size_bytes(), 0);
        assert!(helpers_supported());
    }

    #[test]
    fn shortcut_ranking_prefers_exact_stem() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("英雄联盟WeGame版.lnk");
        let b = tmp.path().join("wegame.exe.lnk");
        std::fs::write(&a, b"").unwrap();
        std::fs::write(&b, b"").unwrap();
        let found = find_best_shortcut_in(&[tmp.path().to_path_buf()], "wegame").unwrap();
        assert_eq!(found, b);
    }

    #[test]
    fn multi_monitor_coordinate_mapping_handles_right_left_and_global_coords() {
        let mon1 = MonitorFrame {
            id: 1,
            primary: true,
            ox: 0.0,
            oy: 0.0,
            lw: 1920.0,
            lh: 1080.0,
        };
        let mon2_right = MonitorFrame {
            id: 2,
            primary: false,
            ox: 1920.0,
            oy: 0.0,
            lw: 2560.0,
            lh: 1440.0,
        };
        let mon3_left = MonitorFrame {
            id: 3,
            primary: false,
            ox: -1920.0,
            oy: -200.0,
            lw: 1920.0,
            lh: 1080.0,
        };

        assert_eq!(
            resolve_target_coord(500.0, 400.0, None, CoordOriginMode::ScreenshotLocal(mon1)),
            (500.0, 400.0)
        );
        assert_eq!(
            resolve_target_coord(
                2100.0,
                1200.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon2_right)
            ),
            (4020.0, 1200.0)
        );
        assert_eq!(
            resolve_target_coord(
                4020.0,
                1200.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon2_right)
            ),
            (4020.0, 1200.0)
        );
        assert_eq!(
            resolve_target_coord(
                500.0,
                400.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon3_left)
            ),
            (-1420.0, 200.0)
        );
        assert_eq!(
            resolve_target_coord(
                -1420.0,
                200.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon3_left)
            ),
            (-1420.0, 200.0)
        );
        assert_eq!(
            resolve_target_coord(2100.0, 500.0, None, CoordOriginMode::Global),
            (2100.0, 500.0)
        );
        assert_eq!(
            resolve_target_coord(2100.0, 500.0, Some(mon2_right), CoordOriginMode::Global),
            (4020.0, 500.0)
        );
    }

    #[test]
    fn formats_multi_monitor_windows_and_ui_tree_cleanly() {
        let win_payload = json!({
            "monitors": [
                { "id": 1, "primary": true, "x": 0, "y": 0, "w": 1920, "h": 1080 },
                { "id": 2, "primary": false, "x": 1920, "y": 0, "w": 2560, "h": 1440 }
            ],
            "foreground_monitor": 2,
            "windows": [
                { "app": "deltaforce", "title": "Delta Force", "monitor": 2, "front": true, "minimized": false, "x": 1920, "y": 0, "w": 2560, "h": 1440 },
                { "app": "weixin", "title": "微信", "monitor": 2, "front": false, "minimized": true }
            ]
        });
        let report = format_windows_report(&win_payload);
        assert!(report.contains("屏1 [主屏]: 1920x1080 @(0,0)"));
        assert!(report.contains("屏2 [副屏]: 2560x1440 @(1920,0)"));
        assert!(report.contains("[屏2] [当前焦点] deltaforce — \"Delta Force\" @(1920,0) 2560x1440"));
        assert!(report.contains("[屏2] weixin — \"微信\" [最小化]"));

        let tree = json!({
            "app": "deltaforce",
            "monitor": 2,
            "monitor_count": 2,
            "window": { "title": "Delta Force", "x": 1920, "y": 0, "w": 2560, "h": 1440 },
            "nodes": [
                { "i": 0, "d": 0, "role": "Window", "title": "Delta Force", "x": 1920, "y": 0, "w": 2560, "h": 1440, "en": true }
            ]
        });
        let formatted = format_ui_tree(&tree, 12);
        assert!(formatted.starts_with("[屏2/共2屏] app \"deltaforce\""));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires interactive Windows desktop"]
    async fn live_pure_rust_perception_and_ocr_smoke() {
        let tmp = tempfile::tempdir().unwrap();
        let mem = MemoryStore::open(tmp.path());
        let mut session = NativeCuSession::start(tmp.path(), mem).await.unwrap();

        let wins = session
            .execute_tool("computer", &json!({ "action": "list_windows" }))
            .await;
        println!("list_windows is_error={}:\n{}", wins.is_error, wins.text);
        assert!(!wins.is_error && wins.text.contains("屏1"));

        let tree = session
            .execute_tool("computer", &json!({ "action": "ui_tree" }))
            .await;
        println!("ui_tree is_error={}:\n{}", tree.is_error, tree.text);
        assert!(!tree.is_error && tree.text.contains("app \""));

        let mon_count = session.known_monitors.len().max(1);
        for mid in 1..=mon_count {
            let shot = session
                .execute_tool("computer", &json!({ "action": "screenshot", "monitor": mid }))
                .await;
            println!(
                "screenshot(monitor={mid}) is_error={} bytes={} text={}",
                shot.is_error,
                shot.jpeg_images.first().map(|b| b.len()).unwrap_or(0),
                shot.text
            );
            assert!(!shot.is_error && shot.jpeg_images.len() == 1 && !shot.jpeg_images[0].is_empty());
        }

        // Verify pure-Rust in-process Windows.Media.Ocr works on primary screen top region!
        let m1 = session.known_monitors[0];
        let ocr_rect = Rect {
            x: m1.ox as i32,
            y: m1.oy as i32,
            w: (m1.lw as i32).min(900),
            h: (m1.lh as i32).min(500),
        };
        let ocr_lines = skyshot_engine::ocr::recognize_region(ocr_rect, None).unwrap();
        println!("pure-Rust WinRT OCR recognized {} lines", ocr_lines.len());
        for l in ocr_lines.iter().take(5) {
            println!("  OCR: \"{}\" @{:?}", l.text, l.rect);
        }

        session.shutdown().await;
    }
}
