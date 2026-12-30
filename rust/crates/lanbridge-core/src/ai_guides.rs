//! Per-app and per-page prompt guide repository stored under `<data_dir>/ai-prompts/`.
//!
//! Guides are plain `.md` / `.txt` files with optional YAML-like frontmatter:
//! ```markdown
//! ---
//! name: 微信 PC 版
//! match: 微信, wechat, weixin.exe
//! description: 聊天、发消息、收发文件常见操作与避坑要点
//! ---
//! 正文内容...
//! ```
//!
//! At task start only a compact index is injected into the system prompt; the model
//! fetches individual guide bodies on demand via the read-only `guides` tool, and
//! loaded bodies are pinned inside the task's system prompt so long-task message
//! compaction never drops them.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

pub const AI_PROMPTS_DIR_NAME: &str = "ai-prompts";
pub const MAX_INDEX_ENTRIES: usize = 60;
pub const MAX_INDEX_CHARS: usize = 3_000;
pub const MAX_GUIDE_BODY_CHARS: usize = 6_000;
pub const MAX_LIST_RESULTS: usize = 40;
const MAX_DESC_CHARS: usize = 100;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_SCAN_FILES: usize = 500;

const README_FILENAME: &str = "README.md";
const INIT_MARKER_FILENAME: &str = ".initialized";
pub const DEFAULT_GUIDE_FILENAME: &str = "browser.md";

const DEFAULT_GUIDE_TEMPLATE: &str = r#"---
name: 浏览器通用操作
match: 浏览器, browser, chrome.exe, msedge.exe, edge, chrome, firefox
description: 打开网页、切换标签页、等待加载与处理常见弹窗的参考提示词
---

1. 优先复用已打开的浏览器窗口（先用 `list_windows` 检查），不要重复新开窗口。
2. 跳转网址时优先用 `Ctrl+L`（或 `Alt+D`）聚焦地址栏，再输入完整 URL 并按回车。
3. 新建标签页用 `Ctrl+T`，关闭当前标签页用 `Ctrl+W`，页内查找文字用 `Ctrl+F`。
4. 页面跳转后先用 `wait_for` 或等待稳定再点击；若被 Cookie 同意框、登录弹窗或广告遮挡，先识别并关闭遮挡层。
5. 需要查看复杂布局或图片按钮时再截图；能用 `ui_tree` / `find` / `click_text` 定位时优先走文本定位。

> 学习提示：你可以复制本文件改名为其他软件（例如 `wechat.md`），或放进一级子目录（例如 `web/feishu.md`），修改顶部的 `name`、`match`、`description` 和正文要点，再在 LanBridge 刷新列表即可生效。
"#;

const README_TEMPLATE: &str = r#"# LanBridge 功能提示词（软件 / 页面）目录

把不同软件或常用网页的专属操作指南放进这个文件夹（支持 `.md` 或 `.txt`，也支持放进一层子目录，例如 `web/feishu.md`）。

## 工作方式

- **按需加载（省 Token）**：每个任务启动时，LanBridge 只会把这里所有指南的「id / 名称 / 匹配词 / 一句话简介」列进系统上下文，不会塞入全部正文。
- **读取后防遗忘**：当 AI 识别到当前任务或中途切换到了某个软件/网页，会调用只读工具 `guides` 读取对应正文，并固定保留在本次任务上下文中，长任务也不会被精简掉。
- **只读与安全**：AI 只能读取本目录内的 `.md` / `.txt` 文件，不能修改、删除或越界访问其他目录。
- **忽略规则**：`README.md` 以及以 `.` 或 `_` 开头的文件/目录不会作为指南加载。

## 文件格式示例

新建 `wechat.md`（也可以放进 `web/feishu.md`）：

```markdown
---
name: 微信 PC 版
match: 微信, wechat, weixin.exe
description: 微信聊天窗口唤醒、搜索联系人、发消息与接收文件的避坑要点
---

1. 微信经常最小化在右下角托盘，优先点击托盘图标唤醒，不要重复启动。
2. 用 `Ctrl+F` 搜索联系人，输入后确认弹出下拉列表再回车。
3. 发送前先核对顶部会话标题确实是目标联系人或群聊。
```

> 没有 `---` 元信息头也能识别：默认用文件名作名称，正文第一行作简介。
"#;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PromptGuideMeta {
    pub id: String,
    pub name: String,
    #[serde(rename = "match")]
    pub match_terms: Vec<String>,
    pub description: String,
    pub relative_path: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PromptGuide {
    pub meta: PromptGuideMeta,
    pub body: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptGuidesSummary {
    pub dir: String,
    pub count: usize,
    pub items: Vec<PromptGuideMeta>,
}

#[derive(Debug, Clone)]
pub struct PromptGuideStore {
    root: PathBuf,
}

impl PromptGuideStore {
    pub fn open(data_dir: &Path) -> Self {
        let root = data_dir.join(AI_PROMPTS_DIR_NAME);
        let store = Self { root };
        store.ensure_dir();
        store
    }

    pub fn dir(&self) -> &Path {
        &self.root
    }

    pub fn ensure_dir(&self) {
        if fs::create_dir_all(&self.root).is_err() {
            return;
        }
        let readme = self.root.join(README_FILENAME);
        if !readme.exists() {
            let _ = fs::write(readme, README_TEMPLATE);
        }
        let marker = self.root.join(INIT_MARKER_FILENAME);
        if !marker.exists() {
            if self.list().is_empty() {
                let sample = self.root.join(DEFAULT_GUIDE_FILENAME);
                if !sample.exists() {
                    let _ = fs::write(sample, DEFAULT_GUIDE_TEMPLATE);
                }
            }
            let _ = fs::write(marker, "1\n");
        }
    }

    pub fn open_dir_in_os(&self) -> Result<(), String> {
        self.ensure_dir();
        let path_str = self.root.to_string_lossy().to_string();
        #[cfg(windows)]
        {
            std::process::Command::new("explorer")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开提示词目录失败：{e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开提示词目录失败：{e}"))?;
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开提示词目录失败：{e}"))?;
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<PromptGuideMeta> {
        let Ok(canon_root) = fs::canonicalize(&self.root) else {
            return Vec::new();
        };
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        collect_guide_files(&canon_root, &canon_root, 0, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let mut items = Vec::new();
        for (rel, path) in files {
            if let Ok(meta) = parse_guide_file(&rel, &path, false) {
                items.push(meta.meta);
            }
        }
        items.sort_by(|a, b| a.id.cmp(&b.id));
        items
    }

    pub fn summary(&self) -> PromptGuidesSummary {
        self.ensure_dir();
        let items = self.list();
        PromptGuidesSummary {
            dir: self.root.to_string_lossy().to_string(),
            count: items.len(),
            items,
        }
    }

    pub fn read(&self, raw_id: &str) -> Result<PromptGuide, String> {
        let id = normalize_guide_id(raw_id)?;
        let canon_root = fs::canonicalize(&self.root)
            .map_err(|e| format!("提示词目录不可用：{e}"))?;

        let mut found: Option<(String, PathBuf)> = None;
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        collect_guide_files(&canon_root, &canon_root, 0, &mut files);
        let id_lower = id.to_lowercase();
        for (rel, path) in files {
            if guide_id_from_rel(&rel).to_lowercase() == id_lower {
                found = Some((rel, path));
                break;
            }
        }

        let Some((rel, path)) = found else {
            return Err(format!(
                "未找到提示词指南「{id}」，请先调用 guides(action=\"list\") 查看可用 id"
            ));
        };
        let canon_target = fs::canonicalize(&path)
            .map_err(|e| format!("读取提示词文件失败：{e}"))?;
        if !canon_target.starts_with(&canon_root) {
            return Err("禁止访问提示词目录之外的文件".to_string());
        }
        parse_guide_file(&rel, &canon_target, true)
    }

    /// Compact index injected into the system prompt at task start.
    /// Returns an empty string when no guides exist so idle setups pay zero extra tokens.
    pub fn render_index(&self) -> String {
        let items = self.list();
        if items.is_empty() {
            return String::new();
        }
        let header = "【可用的软件/页面提示词（按需调用 `guides` 工具读取正文，未用到时不要读取）】";
        let mut lines = vec![header.to_string()];
        let mut used = header.chars().count();
        let mut shown = 0usize;

        for item in items.iter().take(MAX_INDEX_ENTRIES) {
            let mut parts = vec![format!("id=`{}`", item.id), format!("名称={}", item.name)];
            if !item.match_terms.is_empty() {
                let terms: Vec<&str> = item.match_terms.iter().take(6).map(|s| s.as_str()).collect();
                parts.push(format!("匹配={}", terms.join(", ")));
            }
            if !item.description.is_empty() {
                parts.push(format!("简介={}", item.description));
            }
            let line = format!("- {}", parts.join(" | "));
            let line_len = line.chars().count() + 1;
            if shown > 0 && used + line_len > MAX_INDEX_CHARS {
                break;
            }
            used += line_len;
            lines.push(line);
            shown += 1;
        }

        if shown < items.len() {
            lines.push(format!(
                "（共 {} 份，已展示前 {shown} 份；如需查找其他条目请调 `guides(action=\"list\", query=\"关键字\")`）",
                items.len()
            ));
        }
        lines.join("\n")
    }

    pub fn list_tool_json(&self, query: &str) -> Value {
        let q = query.trim().to_lowercase();
        let all = self.list();
        let matched: Vec<&PromptGuideMeta> = all
            .iter()
            .filter(|m| {
                if q.is_empty() {
                    return true;
                }
                m.id.to_lowercase().contains(&q)
                    || m.name.to_lowercase().contains(&q)
                    || m.description.to_lowercase().contains(&q)
                    || m.match_terms
                        .iter()
                        .any(|t| t.to_lowercase().contains(&q))
            })
            .collect();
        let total_matched = matched.len();
        let truncated = total_matched > MAX_LIST_RESULTS;
        let guides: Vec<&PromptGuideMeta> = matched.into_iter().take(MAX_LIST_RESULTS).collect();
        json!({
            "dir": self.root.to_string_lossy().to_string(),
            "total": all.len(),
            "matched": total_matched,
            "truncated": truncated,
            "guides": guides,
        })
    }
}

fn is_hidden_or_ignored_name(name: &str) -> bool {
    name.is_empty() || name.starts_with('.') || name.starts_with('_')
}

fn is_supported_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("md") | Some("txt")
    )
}

fn collect_guide_files(
    canon_root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) {
    if depth > 1 || out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        if is_hidden_or_ignored_name(&file_name) {
            continue;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            // Only follow symlinks that still resolve inside canon_root.
            let Ok(target) = fs::canonicalize(&path) else {
                continue;
            };
            if !target.starts_with(canon_root) {
                continue;
            }
            if target.is_dir() && depth == 0 {
                collect_guide_files(canon_root, &target, depth + 1, out);
            } else if target.is_file() && is_supported_ext(&target) {
                if depth == 0 && file_name.eq_ignore_ascii_case(README_FILENAME) {
                    continue;
                }
                if let Ok(rel) = path.strip_prefix(canon_root) {
                    out.push((rel_to_slash(rel), target));
                }
            }
            continue;
        }
        if file_type.is_dir() {
            if depth == 0 {
                collect_guide_files(canon_root, &path, depth + 1, out);
            }
            continue;
        }
        if !file_type.is_file() || !is_supported_ext(&path) {
            continue;
        }
        if depth == 0 && file_name.eq_ignore_ascii_case(README_FILENAME) {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(canon_root) {
            out.push((rel_to_slash(rel), path));
        }
    }
}

fn rel_to_slash(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn guide_id_from_rel(rel: &str) -> String {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".md") {
        rel[..rel.len() - 3].to_string()
    } else if lower.ends_with(".txt") {
        rel[..rel.len() - 4].to_string()
    } else {
        rel.to_string()
    }
}

pub fn normalize_guide_id(raw: &str) -> Result<String, String> {
    let s = raw.trim().replace('\\', "/");
    if s.is_empty() {
        return Err("缺少提示词指南 id".to_string());
    }
    if s.starts_with('/') || s.contains(':') || s.chars().any(|c| c.is_control()) {
        return Err("非法的提示词指南 id".to_string());
    }
    let trimmed = {
        let lower = s.to_ascii_lowercase();
        if lower.ends_with(".md") {
            &s[..s.len() - 3]
        } else if lower.ends_with(".txt") {
            &s[..s.len() - 4]
        } else {
            &s
        }
    };
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.is_empty() || parts.len() > 2 {
        return Err("非法的提示词指南 id（仅支持顶层或一级子目录）".to_string());
    }
    for p in &parts {
        if p.is_empty() || *p == "." || *p == ".." || is_hidden_or_ignored_name(p) {
            return Err("非法的提示词指南 id".to_string());
        }
    }
    Ok(parts.join("/"))
}

fn parse_guide_file(rel: &str, path: &Path, include_body: bool) -> Result<PromptGuide, String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取文件信息失败：{e}"))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "提示词文件过大（{} KB，上限 {} KB）",
            meta.len() / 1024,
            MAX_FILE_BYTES / 1024
        ));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("读取文件失败（需为 UTF-8）：{e}"))?;
    let content = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let (fm_name, fm_match, fm_desc, body_raw) = split_frontmatter(content);

    let id = guide_id_from_rel(rel);
    let fallback_name = id.rsplit('/').next().unwrap_or(&id).to_string();
    let name = fm_name.filter(|s| !s.is_empty()).unwrap_or(fallback_name);
    let description = fm_desc
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first_summary_line(body_raw));
    let description = clip_chars(&description, MAX_DESC_CHARS);

    let (body, truncated) = if include_body {
        let trimmed = body_raw.trim();
        let total_chars = trimmed.chars().count();
        if total_chars > MAX_GUIDE_BODY_CHARS {
            let cut: String = trimmed.chars().take(MAX_GUIDE_BODY_CHARS).collect();
            (cut, true)
        } else {
            (trimmed.to_string(), false)
        }
    } else {
        (String::new(), false)
    };

    Ok(PromptGuide {
        meta: PromptGuideMeta {
            id,
            name,
            match_terms: fm_match,
            description,
            relative_path: rel.to_string(),
        },
        body,
        truncated,
    })
}

fn split_frontmatter(content: &str) -> (Option<String>, Vec<String>, Option<String>, &str) {
    let mut name: Option<String> = None;
    let mut match_terms: Vec<String> = Vec::new();
    let mut desc: Option<String> = None;

    let normalized_start = content.trim_start_matches(['\r', '\n']);
    let Some(after_open) = normalized_start
        .strip_prefix("---\r\n")
        .or_else(|| normalized_start.strip_prefix("---\n"))
    else {
        return (name, match_terms, desc, content);
    };

    let mut offset = 0usize;
    let mut close_span: Option<(usize, usize)> = None;
    for line in after_open.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare.trim() == "---" {
            close_span = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }
    let Some((fm_end, body_start)) = close_span else {
        return (name, match_terms, desc, content);
    };

    let fm_text = &after_open[..fm_end];
    let body = &after_open[body_start..];
    for line in fm_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':').or_else(|| trimmed.split_once('：')) else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = strip_quotes(v.trim());
        match key.as_str() {
            "name" | "title" | "名称" => {
                if !val.is_empty() {
                    name = Some(val);
                }
            }
            "match" | "aliases" | "keywords" | "apps" | "匹配" | "关键词" => {
                match_terms = parse_match_list(&val);
            }
            "description" | "summary" | "desc" | "简介" | "说明" => {
                if !val.is_empty() {
                    desc = Some(val);
                }
            }
            _ => {}
        }
    }
    (name, match_terms, desc, body)
}

fn strip_quotes(s: &str) -> String {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    }
}

fn parse_match_list(raw: &str) -> Vec<String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    let mut out: Vec<String> = Vec::new();
    for part in inner.split([',', '，', '、', ';', '；', '|']) {
        let item = strip_quotes(part.trim());
        if !item.is_empty()
            && !out
                .iter()
                .any(|x| x.to_lowercase() == item.to_lowercase())
        {
            out.push(item);
        }
    }
    out
}

fn first_summary_line(body: &str) -> String {
    for line in body.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with("```") {
            continue;
        }
        let cleaned = s.trim_start_matches(['#', '-', '*', '>', ' ']).trim();
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    String::new()
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_readme_and_default_sample_once_without_resurrecting() {
        let tmp = std::env::temp_dir().join(format!("lanbridge_guides_{}", uuid::Uuid::new_v4()));
        let store = PromptGuideStore::open(&tmp);
        assert!(store.dir().join(README_FILENAME).exists());
        assert!(store.dir().join(DEFAULT_GUIDE_FILENAME).exists());
        assert!(store.dir().join(INIT_MARKER_FILENAME).exists());

        let items = store.list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "browser");
        assert!(store.render_index().contains("id=`browser`"));

        // Deleting the built-in sample must not recreate it on next open.
        fs::remove_file(store.dir().join(DEFAULT_GUIDE_FILENAME)).unwrap();
        let reopened = PromptGuideStore::open(&tmp);
        assert!(reopened.list().is_empty());
        assert_eq!(reopened.render_index(), "");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_frontmatter_and_subdir_guides_and_filters() {
        let tmp = std::env::temp_dir().join(format!("lanbridge_guides_{}", uuid::Uuid::new_v4()));
        let store = PromptGuideStore::open(&tmp);
        let _ = fs::remove_file(store.dir().join(DEFAULT_GUIDE_FILENAME));
        fs::write(
            store.dir().join("wechat.md"),
            "---\nname: 微信 PC 版\nmatch: [微信, wechat, weixin.exe]\ndescription: 发消息与文件操作指南\n---\n\n1. 先看托盘\n2. 核对窗口标题\n",
        )
        .unwrap();
        fs::create_dir_all(store.dir().join("三角洲")).unwrap();
        fs::write(
            store.dir().join("三角洲").join("三角洲行动.md"),
            "---\nname: 三角洲行动\nmatch: 三角洲、三角洲行动、deltaforce\ndescription: 三角洲行动功能快捷键\n---\n\n按 M 打开地图\n",
        )
        .unwrap();
        fs::create_dir_all(store.dir().join("web")).unwrap();
        fs::write(
            store.dir().join("web").join("feishu.txt"),
            "# 飞书网页端\n打开文档后等待工具栏渲染完成。",
        )
        .unwrap();
        fs::write(store.dir().join("_draft.md"), "draft ignored").unwrap();
        fs::write(store.dir().join(".hidden.md"), "hidden ignored").unwrap();

        let items = store.list();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].id, "web/feishu");
        assert_eq!(items[0].name, "feishu");
        assert!(items[0].description.contains("飞书网页端"));
        assert_eq!(items[1].id, "wechat");
        assert_eq!(items[1].name, "微信 PC 版");
        assert_eq!(items[1].match_terms, vec!["微信", "wechat", "weixin.exe"]);
        assert_eq!(items[2].id, "三角洲/三角洲行动");
        assert_eq!(
            items[2].match_terms,
            vec!["三角洲", "三角洲行动", "deltaforce"]
        );
        let delta_guide = store.read("三角洲/三角洲行动").unwrap();
        assert!(delta_guide.body.contains("按 M 打开地图"));

        let idx = store.render_index();
        assert!(idx.contains("id=`wechat`"));
        assert!(idx.contains("id=`web/feishu`"));
        assert!(!idx.contains("先看托盘")); // body is NOT injected into index

        let filtered = store.list_tool_json("weixin");
        assert_eq!(filtered["matched"], 1);
        assert_eq!(filtered["guides"][0]["id"], "wechat");

        let guide = store.read("WECHAT.md").unwrap();
        assert_eq!(guide.meta.id, "wechat");
        assert!(guide.body.contains("先看托盘"));
        assert!(!guide.truncated);

        let web_guide = store.read("web/feishu").unwrap();
        assert!(web_guide.body.contains("飞书网页端"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_path_traversal_and_deep_ids() {
        assert!(normalize_guide_id("").is_err());
        assert!(normalize_guide_id("../secret").is_err());
        assert!(normalize_guide_id("web/../../secret").is_err());
        assert!(normalize_guide_id("/etc/passwd").is_err());
        assert!(normalize_guide_id("C:/Windows/win.ini").is_err());
        assert!(normalize_guide_id("_draft").is_err());
        assert!(normalize_guide_id("a/b/c").is_err());
        assert_eq!(normalize_guide_id("web\\feishu.md").unwrap(), "web/feishu");

        let tmp = std::env::temp_dir().join(format!("lanbridge_guides_{}", uuid::Uuid::new_v4()));
        let store = PromptGuideStore::open(&tmp);
        assert!(store.read("../secret").is_err());
        assert!(store.read("nonexistent").is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn truncates_oversized_guide_body_cleanly() {
        let tmp = std::env::temp_dir().join(format!("lanbridge_guides_{}", uuid::Uuid::new_v4()));
        let store = PromptGuideStore::open(&tmp);
        let big = "字".repeat(MAX_GUIDE_BODY_CHARS + 500);
        fs::write(store.dir().join("huge.md"), big).unwrap();

        let guide = store.read("huge").unwrap();
        assert!(guide.truncated);
        assert_eq!(guide.body.chars().count(), MAX_GUIDE_BODY_CHARS);
        let _ = fs::remove_dir_all(&tmp);
    }
}
