//! Native Windows computer-use engine backed by the three tiny MIT C# helpers
//! (`perception-helper.exe`, `input-helper.exe`, `overlay-helper.exe`, ~86 KB total)
//! compiled by `build.rs` and embedded via `include_bytes!` — zero Node.js required.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use image::ImageEncoder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

#[cfg(windows)]
const PERCEPTION_EXE: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/helpers/perception-helper.exe"));
#[cfg(windows)]
const INPUT_EXE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/helpers/input-helper.exe"));
#[cfg(windows)]
const OVERLAY_EXE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/helpers/overlay-helper.exe"));

const MAX_STDERR_LINES: usize = 16;
const HELPER_TIMEOUT: Duration = Duration::from_secs(30);
const OCR_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TREE_LINES: usize = 160;
const MAX_SCRIPT_STEPS: usize = 100;
const MAX_SCRIPT_SECS: u64 = 120;

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

pub fn env_flag_true(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

pub fn overlay_enabled() -> bool {
    if !cfg!(windows) {
        return false;
    }
    match std::env::var("LANBRIDGE_CU_OVERLAY")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("0") | Some("false") | Some("no") | Some("off") => false,
        _ => true,
    }
}

pub fn embedded_bundle_size_bytes() -> usize {
    #[cfg(windows)]
    {
        PERCEPTION_EXE.len() + INPUT_EXE.len() + OVERLAY_EXE.len()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub fn helpers_supported() -> bool {
    cfg!(windows)
}

#[derive(Debug, Clone)]
pub struct HelperPaths {
    pub dir: PathBuf,
    pub perception: PathBuf,
    pub input: PathBuf,
    pub overlay: PathBuf,
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let want_hash = hex::encode(Sha256::digest(bytes));
    if let Ok(existing) = std::fs::read(path) {
        if hex::encode(Sha256::digest(&existing)) == want_hash {
            return Ok(());
        }
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入 {} 失败: {e}", tmp.display()))?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("重命名 {} -> {} 失败: {e}", tmp.display(), path.display()))
}

pub fn extract_helpers(data_dir: &Path) -> Result<HelperPaths, String> {
    #[cfg(windows)]
    {
        let dir = data_dir.join("native-cu-helpers");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("创建 helper 目录 {} 失败: {e}", dir.display()))?;
        let perception = dir.join("perception-helper.exe");
        let input = dir.join("input-helper.exe");
        let overlay = dir.join("overlay-helper.exe");
        write_if_changed(&perception, PERCEPTION_EXE)?;
        write_if_changed(&input, INPUT_EXE)?;
        write_if_changed(&overlay, OVERLAY_EXE)?;
        Ok(HelperPaths {
            dir,
            perception,
            input,
            overlay,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
        Err("当前平台暂不支持 Windows 原生 computer-use helpers".to_string())
    }
}

// ==================== Persistent JSON-line helper process ====================

fn stderr_hint_from(tail: &Mutex<VecDeque<String>>) -> String {
    let g = tail.lock().unwrap();
    if g.is_empty() {
        return String::new();
    }
    format!(" | stderr: {}", g.iter().cloned().collect::<Vec<_>>().join(" / "))
}

pub struct JsonLineHelper {
    name: &'static str,
    exe: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl JsonLineHelper {
    pub fn spawn(name: &'static str, exe: &Path) -> Result<Self, String> {
        let (child, stdin, stdout, stderr_tail) = Self::spawn_inner(name, exe)?;
        Ok(Self {
            name,
            exe: exe.to_path_buf(),
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
            stderr_tail,
        })
    }

    fn spawn_inner(
        name: &'static str,
        exe: &Path,
    ) -> Result<(Child, ChildStdin, BufReader<ChildStdout>, Arc<Mutex<VecDeque<String>>>), String>
    {
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 {name} ({}) 失败: {e}", exe.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("无法打开 {name} stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("无法打开 {name} stdout"))?;
        let stderr = child.stderr.take();
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        if let Some(pipe) = stderr {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let mut g = tail.lock().unwrap();
                    if g.len() >= MAX_STDERR_LINES {
                        g.pop_front();
                    }
                    g.push_back(line);
                }
            });
        }
        Ok((child, stdin, BufReader::new(stdout), stderr_tail))
    }

    fn respawn(&mut self) -> Result<(), String> {
        self.stdin.take();
        let _ = self.child.start_kill();
        let (child, stdin, stdout, stderr_tail) = Self::spawn_inner(self.name, &self.exe)?;
        self.child = child;
        self.stdin = Some(stdin);
        self.stdout = stdout;
        self.stderr_tail = stderr_tail;
        Ok(())
    }

    async fn call_once(
        &mut self,
        id: u64,
        line: &[u8],
        timeout: Duration,
    ) -> Result<Value, (String, bool)> {
        let tail = self.stderr_tail.clone();
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| (format!("{} stdin 已关闭", self.name), true))?;
        stdin
            .write_all(line)
            .await
            .map_err(|e| (format!("写入 {} 失败: {e}{}", self.name, stderr_hint_from(&tail)), true))?;
        stdin
            .flush()
            .await
            .map_err(|e| (format!("刷新 {} 失败: {e}{}", self.name, stderr_hint_from(&tail)), true))?;

        let name = self.name;
        let read_fut = async {
            let mut buf = String::new();
            loop {
                buf.clear();
                let n = self
                    .stdout
                    .read_line(&mut buf)
                    .await
                    .map_err(|e| (format!("读取 {name} 失败: {e}{}", stderr_hint_from(&tail)), true))?;
                if n == 0 {
                    return Err((format!("{name} 已退出{}", stderr_hint_from(&tail)), true));
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if val.get("id").and_then(|v| v.as_u64()) != Some(id) {
                    continue;
                }
                if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                    let code = val.get("code").and_then(|v| v.as_str()).unwrap_or("");
                    return if code.is_empty() {
                        Err((err.to_string(), false))
                    } else {
                        Err((format!("[{code}] {err}"), false))
                    };
                }
                return Ok(val.get("result").cloned().unwrap_or(Value::Null));
            }
        };
        tokio::time::timeout(timeout, read_fut)
            .await
            .map_err(|_| {
                (
                    format!("{name} 请求超时 ({}s)", timeout.as_secs()),
                    true,
                )
            })?
    }

    pub async fn call(
        &mut self,
        cmd: &str,
        mut args: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if let Ok(Some(_)) = self.child.try_wait() {
            let _ = self.respawn();
        }
        let id = self.next_id;
        self.next_id += 1;
        let obj = args
            .as_object_mut()
            .ok_or_else(|| "helper args 必须是对象".to_string())?;
        obj.insert("id".to_string(), json!(id));
        obj.insert("cmd".to_string(), json!(cmd));
        let mut line = serde_json::to_string(&args).map_err(|e| e.to_string())?;
        line.push('\n');

        match self.call_once(id, line.as_bytes(), timeout).await {
            Ok(val) => Ok(val),
            Err((_first_err, true)) => {
                // Helper crashed, timed out, or closed its pipe: respawn once and retry cleanly.
                self.respawn()?;
                let retry_id = self.next_id;
                self.next_id += 1;
                if let Some(obj) = args.as_object_mut() {
                    obj.insert("id".to_string(), json!(retry_id));
                }
                let mut retry_line = serde_json::to_string(&args).map_err(|e| e.to_string())?;
                retry_line.push('\n');
                self.call_once(retry_id, retry_line.as_bytes(), timeout)
                    .await
                    .map_err(|(e, _)| e)
            }
            Err((app_err, false)) => Err(app_err),
        }
    }

    pub async fn shutdown(&mut self) {
        self.stdin.take();
        let _ = tokio::time::timeout(Duration::from_millis(500), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

pub struct OverlayProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    pub pid: u32,
}

impl OverlayProcess {
    pub async fn spawn(exe: &Path) -> Result<Self, String> {
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 overlay-helper 失败: {e}"))?;
        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take();
        if let Some(stdout) = child.stdout.take() {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let _ = tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line)).await;
        }
        Ok(Self { child, stdin, pid })
    }

    pub async fn send(&mut self, msg: Value) {
        let Some(ref mut stdin) = self.stdin else {
            return;
        };
        if let Ok(mut s) = serde_json::to_string(&msg) {
            s.push('\n');
            let _ = stdin.write_all(s.as_bytes()).await;
            let _ = stdin.flush().await;
        }
    }

    pub async fn shutdown(&mut self) {
        self.send(json!({ "cmd": "hide" })).await;
        self.stdin.take();
        let _ = tokio::time::timeout(Duration::from_millis(300), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

// ==================== Windows key codes (matching winKeyCodes.ts) ====================

/// Returns (vk, scan, extended) for `input-helper.exe`.
pub fn win_key_code(raw: &str) -> Option<(u16, u16, bool)> {
    let k = raw.trim().to_ascii_lowercase();
    let code = match k.as_str() {
        "esc" | "escape" => (0x1B, 0x01, false),
        "1" => (0x31, 0x02, false),
        "2" => (0x32, 0x03, false),
        "3" => (0x33, 0x04, false),
        "4" => (0x34, 0x05, false),
        "5" => (0x35, 0x06, false),
        "6" => (0x36, 0x07, false),
        "7" => (0x37, 0x08, false),
        "8" => (0x38, 0x09, false),
        "9" => (0x39, 0x0A, false),
        "0" => (0x30, 0x0B, false),
        "-" | "minus" => (0xBD, 0x0C, false),
        "=" | "equal" => (0xBB, 0x0D, false),
        "backspace" | "bs" => (0x08, 0x0E, false),
        "tab" => (0x09, 0x0F, false),
        "[" | "bracketleft" => (0xDB, 0x1A, false),
        "]" | "bracketright" => (0xDD, 0x1B, false),
        "return" | "enter" => (0x0D, 0x1C, false),
        "ctrl" | "control" | "lctrl" | "leftcontrol" | "control_l" => (0xA2, 0x1D, false),
        "rctrl" | "rightcontrol" | "control_r" => (0xA3, 0x1D, true),
        ";" | "semicolon" => (0xBA, 0x27, false),
        "'" | "quote" => (0xDE, 0x28, false),
        "`" | "grave" => (0xC0, 0x29, false),
        "shift" | "lshift" | "leftshift" | "shift_l" => (0xA0, 0x2A, false),
        "rshift" | "rightshift" | "shift_r" => (0xA1, 0x36, false),
        "\\" | "backslash" => (0xDC, 0x2B, false),
        "," | "comma" => (0xBC, 0x33, false),
        "." | "period" => (0xBE, 0x34, false),
        "/" | "slash" => (0xBF, 0x35, false),
        "alt" | "lalt" | "leftalt" | "alt_l" => (0xA4, 0x38, false),
        "ralt" | "rightalt" | "alt_r" => (0xA5, 0x38, true),
        "space" | " " => (0x20, 0x39, false),
        "capslock" => (0x14, 0x3A, false),
        "home" => (0x24, 0x47, true),
        "up" => (0x26, 0x48, true),
        "pageup" | "pgup" | "page_up" => (0x21, 0x49, true),
        "left" => (0x25, 0x4B, true),
        "right" => (0x27, 0x4D, true),
        "end" => (0x23, 0x4F, true),
        "down" => (0x28, 0x50, true),
        "pagedown" | "pgdn" | "page_down" => (0x22, 0x51, true),
        "insert" | "ins" => (0x2D, 0x52, true),
        "delete" | "del" => (0x2E, 0x53, true),
        "win" | "lwin" | "super" | "super_l" | "meta" | "cmd" => (0x5B, 0x5B, true),
        "rwin" | "super_r" => (0x5C, 0x5C, true),
        "menu" => (0x5D, 0x5D, true),
        "q" => (0x51, 0x10, false),
        "w" => (0x57, 0x11, false),
        "e" => (0x45, 0x12, false),
        "r" => (0x52, 0x13, false),
        "t" => (0x54, 0x14, false),
        "y" => (0x59, 0x15, false),
        "u" => (0x55, 0x16, false),
        "i" => (0x49, 0x17, false),
        "o" => (0x4F, 0x18, false),
        "p" => (0x50, 0x19, false),
        "a" => (0x41, 0x1E, false),
        "s" => (0x53, 0x1F, false),
        "d" => (0x44, 0x20, false),
        "f" => (0x46, 0x21, false),
        "g" => (0x47, 0x22, false),
        "h" => (0x48, 0x23, false),
        "j" => (0x4A, 0x24, false),
        "k" => (0x4B, 0x25, false),
        "l" => (0x4C, 0x26, false),
        "z" => (0x5A, 0x2C, false),
        "x" => (0x58, 0x2D, false),
        "c" => (0x43, 0x2E, false),
        "v" => (0x56, 0x2F, false),
        "b" => (0x42, 0x30, false),
        "n" => (0x4E, 0x31, false),
        "m" => (0x4D, 0x32, false),
        "f1" => (0x70, 0x3B, false),
        "f2" => (0x71, 0x3C, false),
        "f3" => (0x72, 0x3D, false),
        "f4" => (0x73, 0x3E, false),
        "f5" => (0x74, 0x3F, false),
        "f6" => (0x75, 0x40, false),
        "f7" => (0x76, 0x41, false),
        "f8" => (0x77, 0x42, false),
        "f9" => (0x78, 0x43, false),
        "f10" => (0x79, 0x44, false),
        "f11" => (0x7A, 0x57, false),
        "f12" => (0x7B, 0x58, false),
        _ => return None,
    };
    Some(code)
}

pub fn parse_key_combo(combo: &str) -> Result<Vec<(u16, u16, bool)>, String> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return Err("按键不能为空".to_string());
    }
    let parts: Vec<&str> = if trimmed == "+" {
        vec!["+"]
    } else {
        trimmed
            .split('+')
            .flat_map(|p| {
                // Support underscore legacy names like ctrl_c / alt_f4 / win_d.
                if p.contains('_') && !matches!(p.to_ascii_lowercase().as_str(), "page_up" | "page_down" | "control_l" | "control_r" | "shift_l" | "shift_r" | "alt_l" | "alt_r" | "super_l" | "super_r") {
                    p.split('_').collect::<Vec<_>>()
                } else {
                    vec![p]
                }
            })
            .filter(|s| !s.trim().is_empty())
            .collect()
    };
    let mut keys = Vec::new();
    for p in parts {
        let code = win_key_code(p)
            .ok_or_else(|| format!("不支持的按键名称：{p}（完整组合：{combo}）"))?;
        keys.push(code);
    }
    if keys.is_empty() {
        return Err("未解析到任何按键".to_string());
    }
    Ok(keys)
}

// ==================== Perception formatting & matching ====================

fn short_role(role: &str) -> String {
    let r = role.strip_prefix("AX").unwrap_or(role);
    match r {
        "StaticText" => "text".to_string(),
        "TextField" => "input".to_string(),
        "TextArea" => "textarea".to_string(),
        "CheckBox" => "checkbox".to_string(),
        "RadioButton" => "radio".to_string(),
        "ComboBox" => "combobox".to_string(),
        "MenuItem" => "menuitem".to_string(),
        "MenuBar" => "menubar".to_string(),
        "MenuBarItem" => "menubaritem".to_string(),
        "TabGroup" => "tabs".to_string(),
        "WebArea" => "web".to_string(),
        "ScrollBar" => "scrollbar".to_string(),
        "StandardWindow" => "window".to_string(),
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
    let win_w = win.get("w").and_then(|v| v.as_f64()).unwrap_or(0.0).round();
    let win_h = win.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0).round();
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
        let depth = node.get("d").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

        // Skip unlabeled, valueless container noise.
        if depth > 0
            && title.is_empty()
            && val.is_empty()
            && !focused
            && matches!(role.as_str(), "group" | "unknown" | "scrollbar" | "splitter")
        {
            continue;
        }
        if lines.len() >= MAX_TREE_LINES {
            break;
        }
        let indent = "  ".repeat(depth.min(8));
        let mut s = format!("{indent}{role}");
        if !title.is_empty() {
            let t = clip_inline(title, 60);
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
        if let Some((x, y, w, h)) = node_rect(node) {
            let cx = (x + w / 2.0).round() as i64;
            let cy = (y + h / 2.0).round() as i64;
            s.push_str(&format!(" @{cx},{cy} {}x{}", w.round() as i64, h.round() as i64));
        }
        lines.push(s);
    }

    let mut out = format!(
        "{mon_prefix}app \"{app}\" | window \"{win_title}\" {win_w}x{win_h} | {} of {} elements shown | {elapsed_ms} ms | format: role \"label\" [value=...] @cx,cy wxh (global logical px)",
        lines.len(),
        nodes.len()
    );
    if let Some(note) = tree.get("note").and_then(|v| v.as_str()) {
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
    pub walk: Option<i64>,
    pub i: Option<i64>,
    pub score: i32,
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
    let rf = role_filter.map(|r| short_role(r));
    let walk = tree.get("walk").and_then(|v| v.as_i64());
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
        } else if !tl.is_empty() && !q_compact.is_empty() && norm_compact(title).contains(&q_compact) {
            68
        } else if !vl.is_empty() && vl.contains(&q) {
            58
        } else if !dl.is_empty() && dl.contains(&q) {
            50
        } else {
            continue;
        };

        // Slight boost for clickable interactive controls.
        if matches!(
            role.as_str(),
            "button" | "link" | "menuitem" | "tab" | "checkbox" | "radio" | "input"
        ) {
            score += 6;
        }
        let label = if !title.is_empty() {
            title
        } else if !val.is_empty() {
            val
        } else {
            desc
        };
        hits.push(FoundTarget {
            source: "uia",
            role,
            label: clip_inline(label, 80),
            center: [(x + w / 2.0).round(), (y + h / 2.0).round()],
            rect: [x.round(), y.round(), w.round(), h.round()],
            walk,
            i: node.get("i").and_then(|v| v.as_i64()),
            score,
        });
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score));
    hits.truncate(12);
    hits
}

fn find_from_ocr(ocr_res: &Value, query: &str) -> Vec<FoundTarget> {
    let q = norm_compact(query);
    let lines = ocr_res
        .get("lines")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let mut hits = Vec::new();
    for line in lines {
        let text = line.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
        let has_match_box = line.get("mx").is_some();
        let tl = norm_compact(text);
        if !has_match_box && !tl.contains(&q) {
            continue;
        }
        let (x, y, w, h) = if has_match_box {
            (
                line["mx"].as_f64().unwrap_or(0.0),
                line["my"].as_f64().unwrap_or(0.0),
                line["mw"].as_f64().unwrap_or(0.0),
                line["mh"].as_f64().unwrap_or(0.0),
            )
        } else {
            (
                line.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
                line.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
                line.get("w").and_then(|v| v.as_f64()).unwrap_or(0.0),
                line.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0),
            )
        };
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        hits.push(FoundTarget {
            source: "ocr",
            role: "ocr_text".to_string(),
            label: clip_inline(text, 80),
            center: [(x + w / 2.0).round(), (y + h / 2.0).round()],
            rect: [x.round(), y.round(), w.round(), h.round()],
            walk: None,
            i: None,
            score: if tl == q { 90 } else { 60 },
        });
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score));
    hits.truncate(12);
    hits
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
            wfs.sort_by(|a, b| b.updated_at.partial_cmp(&a.updated_at).unwrap_or(std::cmp::Ordering::Equal));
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
            serde_json::to_string(&redacted).unwrap_or_default().as_bytes(),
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
        // Keep recent.* bounded to 30 entries.
        let mut recents: Vec<(String, f64)> = data
            .workflows
            .iter()
            .filter(|(k, _)| k.starts_with("recent."))
            .map(|(k, v)| (k.clone(), v.updated_at))
            .collect();
        if recents.len() > 30 {
            recents.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            for (k, _) in recents.into_iter().take(data.workflows.len().saturating_sub(30)) {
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
                    .map(|w| json!({ "name": w.name, "description": w.description, "steps": w.steps.len(), "runs": w.runs }))
                    .collect();
                Ok(json!({ "dir": self.path.parent().map(|p| p.display().to_string()).unwrap_or_default(), "workflows": workflows, "notes": data.notes }))
            }
            "get_workflow" => {
                let name = args.get("name").and_then(|v| v.as_str()).ok_or("缺少 name")?;
                let wf = data.workflows.get(name).ok_or_else(|| format!("未找到工作流：{name}"))?;
                Ok(serde_json::to_value(wf).unwrap_or(Value::Null))
            }
            "save_workflow" => {
                let name = args.get("name").and_then(|v| v.as_str()).ok_or("缺少 name")?.trim().to_string();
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
                let app = args.get("app").and_then(|v| v.as_str()).ok_or("缺少 app")?.trim().to_string();
                let note = args.get("note").and_then(|v| v.as_str()).ok_or("缺少 note")?.trim().to_string();
                data.notes.push(AppNote {
                    app,
                    note,
                    updated_at: now_f64(),
                });
                self.save(&data)?;
                Ok(json!({ "ok": true }))
            }
            "notes" => {
                let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                let filtered: Vec<&AppNote> = data
                    .notes
                    .iter()
                    .filter(|n| app.is_empty() || n.app.to_lowercase().contains(&app))
                    .collect();
                Ok(json!({ "notes": filtered }))
            }
            "forget_note" => {
                let needle = args.get("note").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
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
    // Reject noisy probe bundles such as `left_click -> sleep -> screenshot` or `key(esc) -> sleep -> screenshot`.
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
        let action = s.get("action").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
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

fn substitute_vars(val: &Value, vars: &HashMap<String, Value>) -> Value {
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

// ==================== High-level Native Computer-Use Session ====================

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub is_error: bool,
    pub text: String,
    pub jpeg_images: Vec<Vec<u8>>,
}

impl ToolOutput {
    fn ok_text(text: impl Into<String>) -> Self {
        Self {
            is_error: false,
            text: text.into(),
            jpeg_images: Vec::new(),
        }
    }

    fn err_text(text: impl Into<String>) -> Self {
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CoordOriginMode {
    Global,
    ScreenshotLocal(MonitorFrame),
}

/// Maps an input coordinate `(raw_x, raw_y)` to global virtual-desktop logical pixels.
/// - If `explicit_mon` is provided (`monitor: k` on the tool call), `[0..lw, 0..lh]` is offset by `(ox, oy)`
///   (while an already-global coordinate strictly outside `[0..lw, 0..lh]` that sits inside the monitor's
///   global bounds is preserved without double-adding).
/// - Otherwise, when the most recent coordinate-bearing perception was a `screenshot` of a non-zero-origin
///   monitor (`CoordOriginMode::ScreenshotLocal`), local image coordinates `[0..lw, 0..lh]` are offset by
///   `(ox, oy)` automatically so models never have to compute negative or cross-screen offsets.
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
            let suffix = if min {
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
            lines.push(format!("- {prefix}{label}{suffix}"));
        }
    }
    lines.join("\n")
}

fn parse_monitors_from_value(val: &Value) -> Vec<MonitorFrame> {
    val.get("monitors")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let id = m.get("id")?.as_u64()? as usize;
                    let primary = m.get("primary").and_then(|v| v.as_bool()).unwrap_or(id == 1);
                    let ox = m.get("x")?.as_f64()?;
                    let oy = m.get("y")?.as_f64()?;
                    let lw = m.get("w")?.as_f64()?;
                    let lh = m.get("h")?.as_f64()?;
                    if lw <= 0.0 || lh <= 0.0 {
                        return None;
                    }
                    Some(MonitorFrame {
                        id,
                        primary,
                        ox,
                        oy,
                        lw,
                        lh,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub struct NativeCuSession {
    perception: JsonLineHelper,
    input: JsonLineHelper,
    overlay: Option<OverlayProcess>,
    memory: MemoryStore,
    scale: f64,
    coord_mode: CoordOriginMode,
    preferred_monitor: Option<usize>,
    last_captured_monitor: usize,
    known_monitors: Vec<MonitorFrame>,
}

impl NativeCuSession {
    pub async fn start(data_dir: &Path, memory: MemoryStore) -> Result<Self, String> {
        Self::start_with_monitor(data_dir, memory, None).await
    }

    pub async fn start_with_monitor(
        data_dir: &Path,
        memory: MemoryStore,
        initial_monitor: Option<usize>,
    ) -> Result<Self, String> {
        let paths = extract_helpers(data_dir)?;
        let mut perception = JsonLineHelper::spawn("perception-helper", &paths.perception)?;
        let input = match JsonLineHelper::spawn("input-helper", &paths.input) {
            Ok(h) => h,
            Err(e) => {
                perception.shutdown().await;
                return Err(e);
            }
        };
        let overlay = if overlay_enabled() {
            OverlayProcess::spawn(&paths.overlay).await.ok()
        } else {
            None
        };
        let pre = perception
            .call("preflight", json!({}), Duration::from_secs(10))
            .await
            .unwrap_or(Value::Null);
        let scale = pre
            .get("scale")
            .and_then(|v| v.as_f64())
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0);
        let pref = initial_monitor.filter(|m| *m >= 1);
        Ok(Self {
            perception,
            input,
            overlay,
            memory,
            scale,
            coord_mode: CoordOriginMode::Global,
            preferred_monitor: pref,
            last_captured_monitor: pref.unwrap_or(1),
            known_monitors: Vec::new(),
        })
    }

    pub fn last_monitor_zero_based(&self) -> i64 {
        (self.last_captured_monitor.saturating_sub(1)) as i64
    }

    async fn lookup_monitor(&mut self, id: usize) -> Result<MonitorFrame, String> {
        if let Some(m) = self.known_monitors.iter().find(|m| m.id == id).copied() {
            return Ok(m);
        }
        let req = self.exclude_arg(json!({}));
        if let Ok(val) = self.perception.call("windows", req, HELPER_TIMEOUT).await {
            self.known_monitors = parse_monitors_from_value(&val);
        }
        self.known_monitors
            .iter()
            .find(|m| m.id == id)
            .copied()
            .ok_or_else(|| {
                let total = self.known_monitors.len().max(1);
                format!("显示器编号无效：{id}（当前可用编号 1..{total}）")
            })
    }

    async fn resolve_action_coord(&mut self, args: &Value, field: &str) -> Result<(f64, f64), String> {
        let (rx, ry) = parse_coord_field(args, field)?;
        let explicit_mon = match args.get("monitor").and_then(|v| v.as_u64()) {
            Some(mid) if mid >= 1 => Some(self.lookup_monitor(mid as usize).await?),
            _ => None,
        };
        Ok(resolve_target_coord(rx, ry, explicit_mon, self.coord_mode))
    }

    fn exclude_arg(&self, mut args: Value) -> Value {
        if let Some(ref ov) = self.overlay {
            if ov.pid > 0 {
                if let Some(obj) = args.as_object_mut() {
                    obj.insert("exclude".to_string(), json!(ov.pid));
                }
            }
        }
        args
    }

    pub async fn preflight(&mut self) -> Result<Value, String> {
        self.perception
            .call("preflight", json!({}), Duration::from_secs(10))
            .await
    }

    pub async fn cursor_pos(&mut self) -> Result<(f64, f64), String> {
        let r = self.input.call("pos", json!({}), HELPER_TIMEOUT).await?;
        Ok((
            r.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
            r.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
        ))
    }

    pub async fn shutdown(&mut self) {
        if let Some(mut ov) = self.overlay.take() {
            ov.shutdown().await;
        }
        self.perception.shutdown().await;
        self.input.shutdown().await;
    }

    async fn show_overlay(&mut self, msg: Value) {
        if let Some(ref mut ov) = self.overlay {
            ov.send(msg).await;
        }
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
            match self.memory.execute(&json!({ "action": "get_workflow", "name": wf_name })) {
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
                _ => return ToolOutput::err_text("run_script 需要提供非空 steps 数组或 workflow 名称"),
            }
        };
        if steps.len() > MAX_SCRIPT_STEPS {
            return ToolOutput::err_text(format!("steps 超过上限（最多 {MAX_SCRIPT_STEPS} 步）"));
        }

        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(MAX_SCRIPT_SECS);
        let mut report = Vec::new();
        let mut images = Vec::new();

        for (idx, raw_step) in steps.iter().enumerate() {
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
                        if let (Some(key), Some(val)) = (
                            step.get("save_as").and_then(|v| v.as_str()),
                            saved,
                        ) {
                            vars.insert(key.to_string(), val);
                        }
                        images.append(&mut imgs);
                        report.push(format!("{}. {act}: {}", idx + 1, clip_inline(&msg, 120)));
                        break;
                    }
                    Err(e) if attempt < retries => {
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
        let mut req = json!({});
        if let Some(a) = app.filter(|s| !s.trim().is_empty()) {
            req["app"] = json!(a);
        }
        if let Some(w) = window.filter(|s| !s.trim().is_empty()) {
            req["window"] = json!(w);
        }
        let t0 = Instant::now();
        let val = self.perception.call("tree", req, HELPER_TIMEOUT).await?;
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
        let uia_hits = find_in_tree(&tree, query, role);
        if !uia_hits.is_empty() {
            return Ok(uia_hits);
        }
        // Fallback to Windows.Media.Ocr over the target window rectangle.
        let win = tree.get("window").cloned().unwrap_or(Value::Null);
        let (x, y, w, h) = (
            win.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
            win.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
            win.get("w").and_then(|v| v.as_f64()).unwrap_or(0.0),
            win.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0),
        );
        if w <= 1.0 || h <= 1.0 {
            return Ok(Vec::new());
        }
        let req = self.exclude_arg(json!({ "x": x, "y": y, "w": w, "h": h, "text": query }));
        let ocr = self.perception.call("ocrfind", req, OCR_TIMEOUT).await?;
        Ok(find_from_ocr(&ocr, query))
    }

    async fn play_events(&mut self, events: Vec<Value>, end_ms: f64) -> Result<(), String> {
        self.input
            .call(
                "play",
                json!({ "events": events, "end": end_ms }),
                Duration::from_secs(60),
            )
            .await?;
        Ok(())
    }

    async fn click_at(&mut self, x: f64, y: f64, button: &str, clicks: u8) -> Result<(), String> {
        let btn = match button {
            "right" | "middle" => button,
            _ => "left",
        };
        let count = clicks.clamp(1, 3);
        self.show_overlay(json!({ "cmd": "move", "x": x, "y": y, "ms": 240 })).await;
        let mut events = vec![json!([0, "m", 1, x, y, 0])];
        for i in 1..=6 {
            let f = i as f64 / 6.0;
            let eased = if f < 0.5 { 2.0 * f * f } else { 1.0 - (-2.0 * f + 2.0).powi(2) / 2.0 };
            events.push(json!([i as f64 * 40.0, "m", 1, x, y, eased]));
        }
        let mut t = 260.0;
        for _ in 0..count {
            events.push(json!([t, "b", btn, true, 1]));
            events.push(json!([t + 25.0, "b", btn, false, 1]));
            t += 75.0;
        }
        self.play_events(events, t).await?;
        if let Ok((ax, ay)) = self.cursor_pos().await {
            let drift = (ax - x).hypot(ay - y);
            if drift > 25.0 {
                return Err(format!(
                    "真实鼠标未能移动到目标位置（目标 @{x:.0},{y:.0}，实际 @{ax:.0},{ay:.0}，偏差 {drift:.0}px）。目标窗口可能以管理员权限运行（Windows UIPI 拦截），请右键「以管理员身份运行」LanBridge 后重试。"
                ));
            }
        }
        self.show_overlay(json!({ "cmd": "click", "x": x, "y": y, "button": btn, "count": count })).await;
        Ok(())
    }

    async fn type_text(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.show_overlay(json!({ "cmd": "type", "text": text, "ms": 300 })).await;
        let mut events = Vec::new();
        let mut t = 0.0;
        for part in text.split('\n').enumerate() {
            if part.0 > 0 {
                events.push(json!([t, "k", 0x0D, 0x1C, false, true]));
                events.push(json!([t + 15.0, "k", 0x0D, 0x1C, false, false]));
                t += 35.0;
            }
            if !part.1.is_empty() {
                events.push(json!([t, "c", part.1, true]));
                t += 20.0;
            }
        }
        self.play_events(events, t + 10.0).await
    }

    async fn press_combo(&mut self, combo: &str) -> Result<(), String> {
        let keys = parse_key_combo(combo)?;
        self.show_overlay(json!({ "cmd": "key", "text": combo })).await;
        let mut events = Vec::new();
        let mut t = 0.0;
        for &(vk, scan, ext) in &keys {
            events.push(json!([t, "k", vk, scan, ext, true]));
            t += 20.0;
        }
        t += 25.0;
        for &(vk, scan, ext) in keys.iter().rev() {
            events.push(json!([t, "k", vk, scan, ext, false]));
            t += 20.0;
        }
        self.play_events(events, t + 10.0).await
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
                if node_count > 2 {
                    self.coord_mode = CoordOriginMode::Global;
                }
                let s = format_ui_tree(&raw, ms);
                Ok((s, None, Vec::new()))
            }
            "find" => {
                if text.trim().is_empty() {
                    return Err("find 需要提供 text".to_string());
                }
                let hits = self.find_targets(text, app, window, role).await?;
                if hits.is_empty() {
                    return Ok((format!("未找到 \"{text}\"（已尝试 UIA 和 OCR）"), None, Vec::new()));
                }
                self.coord_mode = CoordOriginMode::Global;
                let saved = json!(hits[0].center);
                self.show_overlay(json!({
                    "cmd": "box", "x": hits[0].rect[0], "y": hits[0].rect[1], "w": hits[0].rect[2], "h": hits[0].rect[3]
                })).await;
                let summary = serde_json::to_string(&hits).unwrap_or_default();
                Ok((format!("找到 {} 个匹配：\n{summary}", hits.len()), Some(saved), Vec::new()))
            }
            "click_text" => {
                if text.trim().is_empty() {
                    return Err("click_text 需要提供 text".to_string());
                }
                let button = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
                let clicks = args.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                self.show_overlay(json!({ "cmd": "caption", "text": format!("查找并点击「{}」", clip_inline(text, 24)), "ttl": 3 })).await;
                let hits = self.find_targets(text, app, window, role).await?;
                let Some(top) = hits.first() else {
                    return Err(format!("未找到可点击文本 \"{text}\"（已尝试 UIA 和 OCR）"));
                };
                self.show_overlay(json!({
                    "cmd": "box", "x": top.rect[0], "y": top.rect[1], "w": top.rect[2], "h": top.rect[3]
                })).await;
                // Prefer UIA Invoke/Toggle/Select when occluded on left single-click.
                if top.source == "uia" && button == "left" && clicks == 1 {
                    if let (Some(walk), Some(i)) = (top.walk, top.i) {
                        let ht = self
                            .perception
                            .call(
                                "hittest",
                                json!({ "walk": walk, "i": i, "x": top.center[0], "y": top.center[1] }),
                                HELPER_TIMEOUT,
                            )
                            .await
                            .unwrap_or(Value::Null);
                        if ht.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                            if let Ok(pr) = self
                                .perception
                                .call("press", json!({ "walk": walk, "i": i }), HELPER_TIMEOUT)
                                .await
                            {
                                if pr.get("pressed").and_then(|v| v.as_bool()) == Some(true) {
                                    let how = pr.get("how").and_then(|v| v.as_str()).unwrap_or("invoke");
                                    return Ok((
                                        format!("已通过 UIA({how}) 触发 \"{}\" @{},{}", top.label, top.center[0], top.center[1]),
                                        Some(json!(top.center)),
                                        Vec::new(),
                                    ));
                                }
                            }
                        }
                    }
                }
                self.click_at(top.center[0], top.center[1], button, clicks).await?;
                Ok((
                    format!("已点击 [{}] \"{}\" @{},{}", top.source, top.label, top.center[0], top.center[1]),
                    Some(json!(top.center)),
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
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    let hits = self.find_targets(text, app, window, role).await.unwrap_or_default();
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
                Ok((format!("断言通过：\"{text}\""), hits.first().map(|h| json!(h.center)), Vec::new()))
            }
            "pixel" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                let req = self.exclude_arg(json!({ "x": x, "y": y }));
                let r = self.perception.call("pixel", req, HELPER_TIMEOUT).await?;
                let hex = r.get("hex").and_then(|v| v.as_str()).unwrap_or("#000000").to_string();
                Ok((format!("pixel @{x},{y} = {hex}"), Some(json!(hex)), Vec::new()))
            }
            "focus_app" => {
                let target_app = app.filter(|s| !s.trim().is_empty()).unwrap_or(text);
                if target_app.trim().is_empty() {
                    return Err("focus_app 需要提供 app 或 text".to_string());
                }
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5_000)
                    .clamp(500, 15_000);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    let mut req = json!({ "app": target_app });
                    if let Some(w) = window.filter(|s| !s.trim().is_empty()) {
                        req["window"] = json!(w);
                    }
                    match self.perception.call("activate", req, HELPER_TIMEOUT).await {
                        Ok(res) => {
                            self.preferred_monitor = None;
                            if let Some(m) = res.get("monitor").and_then(|v| v.as_u64()) {
                                self.last_captured_monitor = (m as usize).max(1);
                            }
                            return Ok((format!("已切换窗口：{res}"), None, Vec::new()));
                        }
                        Err(e) if Instant::now() < deadline => {
                            let _ = e;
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
                    .max(1);
                let mut req = json!({ "monitor": target_mon });
                if let Some(a) = app.filter(|s| !s.trim().is_empty()) {
                    req["app"] = json!(a);
                } else if !text.trim().is_empty() {
                    req["app"] = json!(text.trim());
                }
                if let Some(w) = window.filter(|s| !s.trim().is_empty()) {
                    req["window"] = json!(w);
                }
                let res = self.perception.call("movewindow", req, HELPER_TIMEOUT).await?;
                self.preferred_monitor = None;
                self.coord_mode = CoordOriginMode::Global;
                self.last_captured_monitor = target_mon as usize;
                Ok((format!("已移动窗口到屏{target_mon}：{res}"), None, Vec::new()))
            }
            "open" => {
                if text.trim().is_empty() {
                    return Err("open 需要提供 text（应用名、文件路径或 URL）".to_string());
                }
                open_target_windows(text.trim())?;
                Ok((format!("已打开：{text}"), None, Vec::new()))
            }
            "left_click" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                self.click_at(x, y, "left", 1).await?;
                Ok((format!("已左键单击 @{x},{y}"), None, Vec::new()))
            }
            "double_click" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                self.click_at(x, y, "left", 2).await?;
                Ok((format!("已双击 @{x},{y}"), None, Vec::new()))
            }
            "right_click" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                self.click_at(x, y, "right", 1).await?;
                Ok((format!("已右键单击 @{x},{y}"), None, Vec::new()))
            }
            "mouse_move" => {
                let (x, y) = self.resolve_action_coord(args, "coordinate").await?;
                self.show_overlay(json!({ "cmd": "move", "x": x, "y": y, "ms": 260 })).await;
                let mut events = vec![json!([0, "m", 1, x, y, 0])];
                for i in 1..=6 {
                    let f = i as f64 / 6.0;
                    let eased = if f < 0.5 { 2.0 * f * f } else { 1.0 - (-2.0 * f + 2.0).powi(2) / 2.0 };
                    events.push(json!([i as f64 * 42.0, "m", 1, x, y, eased]));
                }
                self.play_events(events, 270.0).await?;
                Ok((format!("已移动鼠标到 @{x},{y}"), None, Vec::new()))
            }
            "mouse_move_relative" => {
                let dx = args.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let dy = args.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0);
                self.play_events(vec![json!([0, "r", dx, dy])], 20.0).await?;
                Ok((format!("已相对移动鼠标 ({dx}, {dy})"), None, Vec::new()))
            }
            "left_click_drag" => {
                let (sx, sy) = self.resolve_action_coord(args, "start_coordinate").await?;
                let (ex, ey) = self.resolve_action_coord(args, "coordinate").await?;
                self.show_overlay(json!({ "cmd": "caption", "text": format!("拖拽 ({sx:.0},{sy:.0}) → ({ex:.0},{ey:.0})"), "ttl": 3 })).await;
                self.show_overlay(json!({ "cmd": "move", "x": sx, "y": sy, "ms": 180 })).await;
                let mut events = vec![json!([0, "m", 1, sx, sy, 0])];
                for i in 1..=5 {
                    events.push(json!([i as f64 * 35.0, "m", 1, sx, sy, i as f64 / 5.0]));
                }
                events.push(json!([200, "b", "left", true, 1]));
                events.push(json!([230, "m", 2, ex, ey, 0]));
                for i in 1..=12 {
                    let f = i as f64 / 12.0;
                    events.push(json!([230.0 + i as f64 * 35.0, "m", 2, ex, ey, f]));
                }
                events.push(json!([670, "b", "left", false, 1]));
                self.show_overlay(json!({ "cmd": "path", "points": [[sx, sy], [ex, ey]], "ms": 420 })).await;
                self.play_events(events, 690.0).await?;
                Ok((format!("已拖拽 ({sx},{sy}) → ({ex},{ey})"), None, Vec::new()))
            }
            "scroll" => {
                let dy = args.get("scroll_y").and_then(|v| v.as_i64()).unwrap_or(0)
                    * 120
                    + args.get("delta_y").and_then(|v| v.as_i64()).unwrap_or(0);
                let dx = args.get("delta_x").and_then(|v| v.as_i64()).unwrap_or(0);
                let final_dy = if dy == 0 && dx == 0 {
                    // Support scroll_direction + scroll_amount style.
                    let amt = args.get("scroll_amount").and_then(|v| v.as_i64()).unwrap_or(3) * 120;
                    match args.get("scroll_direction").and_then(|v| v.as_str()).unwrap_or("down") {
                        "up" => -amt,
                        _ => amt,
                    }
                } else {
                    dy
                };
                if args.get("coordinate").is_some() {
                    if let Ok((x, y)) = self.resolve_action_coord(args, "coordinate").await {
                        let _ = self.play_events(vec![json!([0, "m", 1, x, y, 0]), json!([50, "m", 1, x, y, 1])], 60.0).await;
                    }
                }
                self.play_events(vec![json!([0, "s", dx, final_dy])], 30.0).await?;
                Ok((format!("已滚动 dx={dx}, dy={final_dy}"), None, Vec::new()))
            }
            "type" => {
                self.type_text(text).await?;
                Ok((format!("已输入 {} 个字符", text.chars().count()), None, Vec::new()))
            }
            "key" => {
                self.press_combo(text).await?;
                Ok((format!("已按键：{text}"), None, Vec::new()))
            }
            "clipboard_get" => {
                let mut cb = arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
                let s = cb.get_text().unwrap_or_default();
                Ok((s.clone(), Some(json!(s)), Vec::new()))
            }
            "clipboard_set" => {
                let mut cb = arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
                cb.set_text(text.to_string()).map_err(|e| format!("写入剪贴板失败: {e}"))?;
                Ok((format!("已写入剪贴板（{} 字符）", text.chars().count()), None, Vec::new()))
            }
            "list_windows" | "list_monitors" => {
                let req = self.exclude_arg(json!({}));
                match self.perception.call("windows", req, HELPER_TIMEOUT).await {
                    Ok(val) => {
                        self.known_monitors = parse_monitors_from_value(&val);
                        Ok((format_windows_report(&val), None, Vec::new()))
                    }
                    Err(_) => {
                        let wins = list_visible_windows();
                        if wins.is_empty() {
                            Ok(("当前未检测到可见窗口".to_string(), None, Vec::new()))
                        } else {
                            Ok((format!("当前可见窗口（{} 个）：\n{}", wins.len(), wins.join("\n")), None, Vec::new()))
                        }
                    }
                }
            }
            "alt_tab" => {
                self.press_combo("alt+tab").await?;
                Ok(("已按键：alt+tab".to_string(), None, Vec::new()))
            }
            "paste" => {
                let mut cb = arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
                let prev = cb.get_text().ok();
                cb.set_text(text.to_string()).map_err(|e| format!("写入剪贴板失败: {e}"))?;
                self.press_combo("ctrl+v").await?;
                tokio::time::sleep(Duration::from_millis(160)).await;
                if let Some(old) = prev {
                    let _ = cb.set_text(old);
                }
                Ok((format!("已粘贴 {} 个字符", text.chars().count()), None, Vec::new()))
            }
            "run_sequence" => {
                let events = args
                    .get("events")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .ok_or("run_sequence 需要 events 数组")?;
                let end_ms = args.get("end_ms").and_then(|v| v.as_f64()).unwrap_or(500.0);
                self.play_events(events, end_ms).await?;
                Ok(("已回放原生键鼠序列".to_string(), None, Vec::new()))
            }
            "sleep" | "wait" => {
                let ms = args
                    .get("duration_ms")
                    .or_else(|| args.get("timeout_ms"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(500)
                    .min(10_000);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                Ok((format!("已等待 {ms} ms"), None, Vec::new()))
            }
            "screenshot" | "get_screenshot" => {
                let max_w = args.get("max_width").and_then(|v| v.as_u64()).unwrap_or(1280) as u32;
                let explicit_mon = args.get("monitor").and_then(|v| v.as_u64()).filter(|m| *m >= 1);
                let mut req = json!({ "maxw": max_w, "quality": 80 });
                if let Some(m) = explicit_mon {
                    req["monitor"] = json!(m);
                } else if let Some(a) = app.filter(|s| !s.trim().is_empty()) {
                    req["app"] = json!(a);
                } else if let Some(w) = window.filter(|s| !s.trim().is_empty()) {
                    req["window"] = json!(w);
                } else if let Some(pm) = self.preferred_monitor {
                    req["monitor"] = json!(pm);
                }
                if let Some(w) = window.filter(|s| !s.trim().is_empty()) {
                    req["window"] = json!(w);
                }
                let req = self.exclude_arg(req);

                match self.perception.call("screenshot", req, HELPER_TIMEOUT).await {
                    Ok(res) => {
                        let b64 = res
                            .get("jpeg")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| "截屏未返回图像数据".to_string())?;
                        let jpeg = base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .map_err(|e| format!("截屏解码失败: {e}"))?;
                        let mon_id = res.get("monitor").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                        let mon_count = res.get("monitor_count").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                        let primary = res.get("primary").and_then(|v| v.as_bool()).unwrap_or(mon_id == 1);
                        let ox = res.get("ox").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let oy = res.get("oy").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let lw = res.get("lw").and_then(|v| v.as_f64()).unwrap_or(1920.0);
                        let lh = res.get("lh").and_then(|v| v.as_f64()).unwrap_or(1080.0);
                        let iw = res.get("iw").and_then(|v| v.as_u64()).unwrap_or(0);
                        let ih = res.get("ih").and_then(|v| v.as_u64()).unwrap_or(0);

                        let frame = MonitorFrame {
                            id: mon_id,
                            primary,
                            ox,
                            oy,
                            lw,
                            lh,
                        };
                        if let Some(slot) = self.known_monitors.iter_mut().find(|m| m.id == mon_id) {
                            *slot = frame;
                        } else {
                            self.known_monitors.push(frame);
                        }
                        self.last_captured_monitor = mon_id;
                        self.coord_mode = CoordOriginMode::ScreenshotLocal(frame);

                        let lw_i = lw.round() as i64;
                        let lh_i = lh.round() as i64;
                        let ox_i = ox.round() as i64;
                        let oy_i = oy.round() as i64;
                        let note = if mon_count > 1 {
                            let tag = if primary { "·主屏" } else { "·副屏" };
                            format!(
                                "截图 [屏{mon_id}/共{mon_count}屏{tag}] {iw}x{ih}（本屏逻辑尺寸 {lw_i}x{lh_i}，全局起点 @({ox_i},{oy_i})；基于本截图点击请直接传本屏局部逻辑坐标 [0..{lw_i}, 0..{lh_i}]，底层会自动换算到该屏；如需查看其他屏幕可传 monitor: 1..{mon_count}）"
                            )
                        } else {
                            format!(
                                "截图 {iw}x{ih}（逻辑屏幕 {lw_i}x{lh_i}；所有点击坐标请使用逻辑屏幕像素，优先使用 find/click_text）"
                            )
                        };
                        Ok((note, None, vec![jpeg]))
                    }
                    Err(e) if explicit_mon.unwrap_or(1) <= 1 => {
                        if let Some((jpeg, lw, lh, iw, ih)) = capture_screenshot_jpeg(self.scale, max_w) {
                            self.last_captured_monitor = 1;
                            self.coord_mode = CoordOriginMode::Global;
                            let note = format!(
                                "截图 {iw}x{ih}（逻辑屏幕 {lw}x{lh}；所有点击坐标请使用逻辑屏幕像素，优先使用 find/click_text）"
                            );
                            Ok((note, None, vec![jpeg]))
                        } else {
                            Err(format!("截屏失败：{e}"))
                        }
                    }
                    Err(e) => Err(format!("截屏失败：{e}")),
                }
            }
            other => Err(format!("未知 computer action：{other}")),
        }
    }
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

fn list_visible_windows() -> Vec<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible,
        };
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if got > 0 {
                let title = String::from_utf16_lossy(&buf[..got as usize]).trim().to_string();
                if !title.is_empty() && title != "Program Manager" {
                    let list = &mut *(lparam as *mut Vec<String>);
                    if list.len() < 40 {
                        list.push(title);
                    }
                }
            }
            1
        }
        let mut list = Vec::<String>::new();
        unsafe {
            EnumWindows(Some(cb), &mut list as *mut Vec<String> as LPARAM);
        }
        list
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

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

fn find_best_shortcut_in(roots: &[PathBuf], query: &str) -> Option<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        if root.is_dir() {
            collect_shortcuts_recursive(root, 4, &mut files);
        }
    }
    files
        .into_iter()
        .filter_map(|p| shortcut_match_score(query, &p).map(|s| (s, p)))
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.as_os_str().len().cmp(&a.1.as_os_str().len())))
        .map(|(_, p)| p)
}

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

fn open_target_windows(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let lower = target.to_ascii_lowercase();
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
            _ => target,
        };
        let is_uri_or_path = mapped.contains("://")
            || mapped.ends_with(':')
            || mapped.starts_with("ms-")
            || Path::new(mapped).exists();
        if is_uri_or_path {
            return std::process::Command::new("rundll32.exe")
                .args(["url.dll,FileProtocolHandler", mapped])
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开 {target} 失败: {e}"));
        }
        // Check Start Menu & Desktop .lnk/.url shortcuts before falling back to PATH.
        if let Some(lnk) = find_best_shortcut_in(&shortcut_search_roots(), target) {
            return std::process::Command::new("explorer.exe")
                .arg(&lnk)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开快捷方式 {} 失败: {e}", lnk.display()));
        }
        std::process::Command::new(mapped)
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                format!(
                    "打开 {target} 失败: {e}（已查找开始菜单与桌面快捷方式；可先用 list_windows 看是否已打开）"
                )
            })
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        Err("当前平台暂不支持 open".to_string())
    }
}

/// Captures primary screen via Win32 GDI and reports both image size and logical screen size.
pub fn capture_screenshot_jpeg(scale: f64, max_width: u32) -> Option<(Vec<u8>, u32, u32, u32, u32)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::{
            BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
            GetDeviceCaps, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, SRCCOPY,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        const DESKTOPHORZRES: i32 = 118;
        const DESKTOPVERTRES: i32 = 117;
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            if sw <= 0 || sh <= 0 {
                return None;
            }
            let hdc_scr = GetDC(std::ptr::null_mut());
            if hdc_scr.is_null() {
                return None;
            }
            let phys_w = GetDeviceCaps(hdc_scr, DESKTOPHORZRES).max(sw) as f64;
            let phys_h = GetDeviceCaps(hdc_scr, DESKTOPVERTRES).max(sh) as f64;
            let eff_scale = if scale > 0.0 { scale } else { 1.0 };
            let logical_w = (phys_w / eff_scale).round().max(1.0) as u32;
            let logical_h = (phys_h / eff_scale).round().max(1.0) as u32;

            let hdc_mem = CreateCompatibleDC(hdc_scr);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: sw,
                    biHeight: -sh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let hbm = CreateDIBSection(
                hdc_scr,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if hbm.is_null() || bits.is_null() {
                DeleteDC(hdc_mem);
                ReleaseDC(std::ptr::null_mut(), hdc_scr);
                return None;
            }
            let old = SelectObject(hdc_mem, hbm);
            let ok = BitBlt(hdc_mem, 0, 0, sw, sh, hdc_scr, 0, 0, SRCCOPY);
            let total = (sw as usize) * (sh as usize) * 4;
            let mut rgba = vec![0u8; total];
            if ok != 0 {
                let src = std::slice::from_raw_parts(bits as *const u8, total);
                for (dst_px, src_px) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
            }
            SelectObject(hdc_mem, old);
            DeleteObject(hbm);
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_scr);
            if ok == 0 {
                return None;
            }
            let img = image::RgbaImage::from_raw(sw as u32, sh as u32, rgba)?;
            let dyn_img = image::DynamicImage::ImageRgba8(img);
            let out_img = if dyn_img.width() > max_width {
                let nh = (dyn_img.height() as f64 * max_width as f64 / dyn_img.width() as f64)
                    .round() as u32;
                dyn_img.resize(max_width, nh.max(1), image::imageops::FilterType::Triangle)
            } else {
                dyn_img
            };
            let rgb = out_img.to_rgb8();
            let (iw, ih) = (rgb.width(), rgb.height());
            let mut out = Vec::new();
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut out), 80);
            enc.write_image(rgb.as_raw(), iw, ih, image::ExtendedColorType::Rgb8)
                .ok()?;
            Some((out, logical_w, logical_h, iw, ih))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (scale, max_width);
        None
    }
}

// ==================== Compact Tool Schemas & Prompt ====================

pub fn system_instructions(memory: &MemoryStore) -> String {
    format!(
        r#"你是 LanBridge 原生电脑操控代理（Rust + Windows C# helpers，无需 Node.js）。
没有轮数上限——你可以持续推进，直到**确认目标真正完成**或明确卡住需要向用户汇报，再输出最终文字总结结束。

工作原则（防重复、少走弯路、可验证）：
1. **多步任务先建清单**：第一步先调用 `plan` 工具（`action: "set"`）拆解步骤目标。每完成一个子目标且亲眼验证成功（读到内容/看到画面/状态变化）后，立刻用 `plan` 标记 `status: "done"` 并写上 `note`（例如已记录的数据或结果）；**已经标记 done 的步骤绝对不要重复执行**。若某种做法失败，标记或记住该做法，下次必须换新方法，**不要重复原样重试**。
2. **先查现有窗口再打开应用**：不确定应用是否已开或在哪时，先调 `computer.list_windows` 查看全部可见窗口，已开则用 `focus_app` 切换；未开再用 `open`（`open` 会自动搜索开始菜单和桌面 `.lnk` 快捷方式，例如 `open("wegame")`）。
3. **优先复用记忆与专属指南**：若下方已记住的工作流能完成任务，直接用 `run_script` 传 `workflow` 回放；若下方列出了匹配的软件/页面提示词，先用 `guides`（`action: "read"`）读取要点再操作（若与实际界面不符以当前画面为准）。
4. **文本优先于截图**：先用 `ui_tree`、`find`、`click_text`、`wait_for`、`pixel`（UIA + Windows.Media.Ocr）。只在看布局/图片或文本找不到时才调 `screenshot`。
5. **批量执行**：已知连续步骤放进一次 `run_script`（`steps` 数组），支持 `save_as` + `"$var"`、每步 `optional`/`retry`/`timeout_ms`。
6. **多屏（主屏/副屏）协同**：`list_windows` 会列出所有屏幕尺寸及每个窗口所在的屏幕编号（如 `[屏2]`）。目标在副屏时默认**原地操作**（不要随意挪动用户的双屏窗口布局）：`focus_app`、`find`、`click_text` 原生支持跨屏；`screenshot` 会自动截取当前焦点窗口所在的屏幕（也可传 `monitor: 2` 查看指定副屏），基于截图点击时直接传该图内的 `[0..宽, 0..高]` 局部逻辑坐标，底层会自动换算副屏偏移。仅在用户要求移屏或副屏未开需要拉回时才调用 `move_window`。
7. **坐标与汇报**：坐标一律使用逻辑屏幕像素；完成后用简洁中文汇报结果，绝不编造未验证的操作。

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
                    "run_script", "run_sequence", "sleep", "screenshot"
                ]
            },
            "monitor": {
                "type": "integer",
                "description": "显示器编号（1=主屏，2/3...=副屏）。用于 screenshot 查看指定屏幕、move_window 将窗口移到指定屏幕，或配合 coordinate 按该屏局部逻辑坐标点击"
            },
            "text": { "type": "string", "description": "要查找/点击/等待的文本、输入内容、按键组合(如 ctrl+s)、或 open 目标" },
            "app": { "type": "string", "description": "目标应用名或进程名" },
            "window": { "type": "string", "description": "窗口标题关键字" },
            "role": { "type": "string", "description": "控件角色过滤，如 button, input, menuitem, link, tab" },
            "coordinate": { "type": "array", "items": { "type": "number" }, "description": "[x, y] 逻辑像素坐标" },
            "start_coordinate": { "type": "array", "items": { "type": "number" }, "description": "拖拽起点 [x, y]" },
            "dx": { "type": "number" },
            "dy": { "type": "number" },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "clicks": { "type": "integer" },
            "scroll_direction": { "type": "string", "enum": ["up", "down"] },
            "scroll_amount": { "type": "integer" },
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
            "params": { "type": "object", "description": "回放工作流时替换 {{param}} 参数" },
            "events": { "type": "array", "description": "run_sequence 原生输入事件数组" },
            "end_ms": { "type": "number" }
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
                "enum": ["list", "save_workflow", "get_workflow", "delete_workflow", "note", "notes", "forget_note"]
            },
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
                "description": "步骤列表；每项含 id(整数/字符串)、goal(目标描述)、status(pending|in_progress|done|failed|skipped)、note(验证结果或失败原因)",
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
                "enum": ["list", "read"],
                "description": "list=按可选关键字列出提示词指南目录；read=按 id 读取指定软件/页面的提示词正文"
            },
            "id": {
                "type": "string",
                "description": "action=read 时必填，例如 wechat 或 web/feishu"
            },
            "query": {
                "type": "string",
                "description": "action=list 时可选，按名称/匹配词/简介筛选"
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
                "description": "通过 Windows UI Automation + OCR + 原生键鼠操控电脑，支持 list_windows、open(自动搜快捷方式) 和 run_script 批量执行。",
                "parameters": computer_schema()
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "plan",
                "description": "维护当前任务的步骤清单与完成标记（done/failed），防止重复执行已完成步骤或反复重试已失败做法。",
                "parameters": plan_schema()
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "guides",
                "description": "只读查询并加载 data/ai-prompts/ 下的软件/页面专属操作提示词。读取后正文会自动固定在本任务系统上下文中，不会因历史消息精简而丢失。",
                "parameters": guides_schema()
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "memory",
                "description": "管理跨会话保存的工作流与应用备注（自动脱敏密码）。",
                "parameters": memory_schema()
            }
        }),
    ]
}

pub fn anthropic_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "computer",
            "description": "通过 Windows UI Automation + OCR + 原生键鼠操控电脑，支持 list_windows、open(自动搜快捷方式) 和 run_script 批量执行。",
            "input_schema": computer_schema()
        }),
        json!({
            "name": "plan",
            "description": "维护当前任务的步骤清单与完成标记（done/failed），防止重复执行已完成步骤或反复重试已失败做法。",
            "input_schema": plan_schema()
        }),
        json!({
            "name": "guides",
            "description": "只读查询并加载 data/ai-prompts/ 下的软件/页面专属操作提示词。读取后正文会自动固定在本任务系统上下文中，不会因历史消息精简而丢失。",
            "input_schema": guides_schema()
        }),
        json!({
            "name": "memory",
            "description": "管理跨会话保存的工作流与应用备注（自动脱敏密码）。",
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
    fn key_combo_parsing_works() {
        let ctrl_s = parse_key_combo("ctrl+s").unwrap();
        assert_eq!(ctrl_s, vec![(0xA2, 0x1D, false), (0x53, 0x1F, false)]);
        let alt_f4 = parse_key_combo("alt_f4").unwrap();
        assert_eq!(alt_f4, vec![(0xA4, 0x38, false), (0x73, 0x3E, false)]);
        let shift_t = parse_key_combo("ctrl+shift+t").unwrap();
        assert_eq!(shift_t.len(), 3);
        assert!(parse_key_combo("unknownkey123").is_err());
    }

    #[test]
    fn ui_tree_formatting_and_find_rank_correctly() {
        let tree = json!({
            "walk": 7,
            "app": "Notepad",
            "window": { "title": "Untitled - Notepad", "x": 0, "y": 0, "w": 800, "h": 600 },
            "nodes": [
                { "i": 0, "d": 0, "role": "AXWindow", "title": "Untitled - Notepad", "x": 0, "y": 0, "w": 800, "h": 600, "en": true },
                { "i": 1, "d": 1, "role": "AXGroup", "x": 0, "y": 0, "w": 800, "h": 600, "en": true },
                { "i": 2, "d": 2, "role": "AXStaticText", "title": "Save As...", "x": 10, "y": 10, "w": 80, "h": 24, "en": true },
                { "i": 3, "d": 2, "role": "AXButton", "title": "Save", "x": 100, "y": 500, "w": 80, "h": 30, "en": true, "foc": true }
            ]
        });
        let formatted = format_ui_tree(&tree, 18);
        assert!(formatted.contains("button \"Save\" [focused] @140,515 80x30"));
        assert!(!formatted.contains("group @400,300")); // unlabeled noise skipped

        let hits = find_in_tree(&tree, "save", Some("button"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].center, [140.0, 515.0]);
        assert_eq!(hits[0].walk, Some(7));
        assert_eq!(hits[0].i, Some(3));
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
        // Noisy click -> sleep -> screenshot probes must not pollute recent memory.
        store.record_recent(&[
            json!({ "action": "left_click", "coordinate": [100, 200] }),
            json!({ "action": "sleep", "duration_ms": 5000 }),
            json!({ "action": "screenshot" }),
        ]);
        store.record_recent(&[
            json!({ "action": "key", "text": "esc" }),
            json!({ "action": "sleep", "duration_ms": 300 }),
            json!({ "action": "screenshot" }),
        ]);
        assert_eq!(store.execute(&json!({ "action": "list" })).unwrap()["workflows"].as_array().unwrap().len(), 0);

        store.record_recent(&[
            json!({ "action": "open", "text": "notepad" }),
            json!({ "action": "type", "text": "hi" }),
            json!({ "action": "key", "text": "ctrl+s" }),
        ]);
        let list = store.execute(&json!({ "action": "list" })).unwrap();
        assert_eq!(list["workflows"].as_array().unwrap().len(), 1);
        store
            .execute(&json!({ "action": "note", "app": "Weixin", "note": "OCR fallback needed" }))
            .unwrap();
        let prompt = store.prompt_instructions();
        assert!(prompt.contains("recent."));
        assert!(prompt.contains("Weixin"));
    }

    #[cfg(windows)]
    #[test]
    fn embedded_helpers_are_compact_under_200kb() {
        let total = embedded_bundle_size_bytes();
        assert!(total > 10_000, "helpers should be non-empty, got {total}");
        assert!(total < 200_000, "helpers should stay tiny, got {total}");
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

        // Primary monitor: local == global
        assert_eq!(
            resolve_target_coord(500.0, 400.0, None, CoordOriginMode::ScreenshotLocal(mon1)),
            (500.0, 400.0)
        );

        // Right 2K secondary monitor after screenshot: both 500 and 2100 (within 0..2560) offset cleanly
        assert_eq!(
            resolve_target_coord(
                500.0,
                400.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon2_right)
            ),
            (2420.0, 400.0)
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
        // Out-of-local-bounds already-global coordinate (> 2560) is not double-added
        assert_eq!(
            resolve_target_coord(
                4020.0,
                1200.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon2_right)
            ),
            (4020.0, 1200.0)
        );

        // Left/top negative secondary monitor: positive local coords map into negative virtual space
        assert_eq!(
            resolve_target_coord(
                500.0,
                400.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon3_left)
            ),
            (-1420.0, 200.0)
        );
        // Already-negative global coordinate is preserved untouched
        assert_eq!(
            resolve_target_coord(
                -1420.0,
                200.0,
                None,
                CoordOriginMode::ScreenshotLocal(mon3_left)
            ),
            (-1420.0, 200.0)
        );

        // After ui_tree/find switches to Global mode, global coords pass through unless monitor is explicit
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
                { "app": "三角洲行动", "title": "Delta Force", "monitor": 2, "front": true, "minimized": false, "x": 1920, "y": 0, "w": 2560, "h": 1440 },
                { "app": "微信", "title": "微信", "monitor": 2, "front": false, "minimized": true }
            ]
        });
        let report = format_windows_report(&win_payload);
        assert!(report.contains("屏1 [主屏]: 1920x1080 @(0,0)"));
        assert!(report.contains("屏2 [副屏]: 2560x1440 @(1920,0)"));
        assert!(report.contains("[屏2] [当前焦点] 三角洲行动 — \"Delta Force\" @(1920,0) 2560x1440"));
        assert!(report.contains("[屏2] 微信 [最小化]"));

        let tree = json!({
            "walk": 1,
            "app": "三角洲行动",
            "monitor": 2,
            "monitor_count": 2,
            "window": { "title": "Delta Force", "x": 1920, "y": 0, "w": 2560, "h": 1440 },
            "nodes": [
                { "i": 0, "d": 0, "role": "AXWindow", "title": "Delta Force", "x": 1920, "y": 0, "w": 2560, "h": 1440, "en": true }
            ]
        });
        let formatted = format_ui_tree(&tree, 12);
        assert!(formatted.starts_with("[屏2/共2屏] app \"三角洲行动\""));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires interactive Windows desktop"]
    async fn live_embedded_helpers_smoke() {
        // Test WITH overlay enabled to verify WDA_EXCLUDEFROMCAPTURE + multi-monitor BitBlt never crashes!
        std::env::set_var("LANBRIDGE_CU_OVERLAY", "1");
        let tmp = tempfile::tempdir().unwrap();
        let mem = MemoryStore::open(tmp.path());
        let mut session = NativeCuSession::start(tmp.path(), mem).await.unwrap();
        let pre = session.preflight().await.unwrap();
        println!("preflight = {pre}");
        let wins = session.execute_tool("computer", &json!({ "action": "list_windows" })).await;
        println!("list_windows is_error={}:\n{}", wins.is_error, wins.text);
        let mon_count = session.known_monitors.len().max(1);
        for mid in 1..=mon_count {
            let shot = session
                .execute_tool("computer", &json!({ "action": "screenshot", "monitor": mid }))
                .await;
            println!(
                "screenshot(monitor={mid}) is_error={} imgs={} text={}",
                shot.is_error,
                shot.jpeg_images.len(),
                shot.text
            );
            assert!(!shot.is_error && shot.jpeg_images.len() == 1 && !shot.jpeg_images[0].is_empty());
        }
        // Simulate an unexpected perception-helper crash and verify transparent auto-respawn.
        let _ = session.perception.child.kill().await;
        let recovered = session
            .execute_tool("computer", &json!({ "action": "screenshot" }))
            .await;
        println!(
            "post-kill auto-respawn screenshot is_error={} text={}",
            recovered.is_error, recovered.text
        );
        assert!(!recovered.is_error && recovered.jpeg_images.len() == 1);
        session.shutdown().await;
        assert!(!wins.is_error && wins.text.contains("屏1"));
        assert!(pre["accessibility"].as_bool() == Some(true));
    }
}
