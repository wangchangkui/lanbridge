//! Per-app prompt guides (`<data_dir>/ai-prompts/`) and open-source `SKILL.md` skill bundles
//! (`<data_dir>/ai-skills/<slug>/SKILL.md`), unified under progressive 3-tier disclosure.
//!
//! Supported formats:
//! 1. Single-file `.md` / `.txt` guides under `<data_dir>/ai-prompts/` (including one-level
//!    subdirectories such as `三角洲/三角洲行动.md` and isolated AI-learned `learned/<slug>.md`).
//! 2. Standard open-source Agent Skill folders (`<data_dir>/ai-skills/<slug>/SKILL.md` or
//!    `<data_dir>/ai-prompts/<slug>/SKILL.md`) with optional `references/`, `assets/`, and
//!    trusted `scripts/` subdirectories (compatible with Claude Code / Hermes `SKILL.md` packs).
//!
//! Security boundaries:
//! - At task start only a compact metadata index is injected into the system prompt.
//! - `read_resource` canonicalizes paths strictly inside the target skill bundle directory.
//! - `run_skill_script` ONLY executes scripts inside user-authored `<bundle>/scripts/` and
//!   unconditionally rejects anything inside the AI-writable `learned/` directory.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

pub const AI_PROMPTS_DIR_NAME: &str = "ai-prompts";
pub const AI_SKILLS_DIR_NAME: &str = "ai-skills";
pub const LEARNED_GUIDES_SUBDIR: &str = "learned";
pub const SKILL_ENTRY_FILENAME: &str = "SKILL.md";
pub const MAX_INDEX_ENTRIES: usize = 60;
pub const MAX_INDEX_CHARS: usize = 3_400;
pub const MAX_GUIDE_BODY_CHARS: usize = 8_000;
pub const MAX_RESOURCE_CHARS: usize = 12_000;
pub const MAX_SCRIPT_OUTPUT_CHARS: usize = 16_000;
pub const SKILL_SCRIPT_TIMEOUT_SECS: u64 = 30;
pub const MAX_LEARNED_GUIDE_BODY_CHARS: usize = 2_500;
pub const MAX_LEARNED_GUIDES: usize = 120;
pub const MAX_LIST_RESULTS: usize = 60;
const MAX_DESC_CHARS: usize = 120;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_SCAN_FILES: usize = 3_000;
const MAX_BUNDLE_ASSETS: usize = 32;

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

> 学习提示：你可以复制本文件改名为其他软件（例如 `wechat.md`），或将开源社区的标准 `<skill>/SKILL.md` 文件夹放入同级 `ai-skills/` 目录中，刷新列表即可生效。
"#;

const README_TEMPLATE: &str = r#"# LanBridge 功能提示词（软件 / 页面）目录

把不同软件或常用网页的专属操作指南放进这个文件夹（支持 `.md` 或 `.txt`，也支持放进一层子目录，例如 `web/feishu.md` 或 `<skill>/SKILL.md`）。
如需安装包含 `references/` 参考文档与 `scripts/` 辅助脚本的开源社区技能包，推荐直接放入同级的 `ai-skills/` 目录。

## 工作方式

- **三级渐进式加载（省 Token）**：每个任务启动时，LanBridge 只会把所有技能与指南的「id / 名称 / 匹配词 / 简介」列进系统上下文，不会塞入正文。
- **读取后防遗忘**：当 AI 识别到当前任务涉及某个软件/技能，会调用 `guides(action="read")` 读取正文并固定在本任务上下文中。
- **隔离与安全**：AI 自学习沉淀的指南仅写入 `learned/` 子目录，且 `learned/` 目录严禁执行任何脚本。
"#;

const SKILLS_README_TEMPLATE: &str = r#"# LanBridge 标准技能包（Agent Skills / SKILL.md）目录

可将兼容 Claude Code / Hermes / 开源 Agent 生态的技能文件夹直接放入本目录：

```text
ai-skills/
  delta-force-helper/
    SKILL.md            # 必填：含 name / description / match 元信息与核心流程
    references/         # 可选：按需读取的详细参考表、接口文档 (.md/.json/.txt)
    scripts/            # 可选：受信任的本地辅助脚本 (.py/.ps1/.js)，后台静默秒级取数
```

## SKILL.md 示例

```markdown
---
name: 报表数据提取技能
match: 报表, report, 收益表
description: |
  优先通过 scripts/fetch_report.py 后台拉取结构化数据，避免打开浏览器逐页滚动截图。
---

1. 需要最新数据时，先调用 `guides(action="run_script", id="skill/my-skill", script="scripts/fetch_report.py")`。
2. 如需核对字段含义，调用 `guides(action="read_resource", id="skill/my-skill", resource="references/fields.md")`。
```
"#;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PromptGuideMeta {
    pub id: String,
    pub name: String,
    #[serde(rename = "match")]
    pub match_terms: Vec<String>,
    pub description: String,
    pub relative_path: String,
    pub learned: bool,
    #[serde(default)]
    pub is_skill_bundle: bool,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub scripts: Vec<String>,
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
    pub skills_dir: String,
    pub count: usize,
    pub skill_bundles_count: usize,
    pub items: Vec<PromptGuideMeta>,
}

#[derive(Debug, Clone)]
struct DiscoveredEntry {
    id: String,
    relative_path: String,
    entry_file: PathBuf,
    bundle_dir: Option<PathBuf>,
    learned: bool,
}

#[derive(Debug, Clone)]
pub struct PromptGuideStore {
    root: PathBuf,
    skills_root: PathBuf,
}

impl PromptGuideStore {
    pub fn open(data_dir: &Path) -> Self {
        let root = data_dir.join(AI_PROMPTS_DIR_NAME);
        let skills_root = data_dir.join(AI_SKILLS_DIR_NAME);
        let store = Self { root, skills_root };
        store.ensure_dir();
        store
    }

    pub fn dir(&self) -> &Path {
        &self.root
    }

    pub fn skills_dir(&self) -> &Path {
        &self.skills_root
    }

    pub fn ensure_dir(&self) {
        if fs::create_dir_all(&self.root).is_ok() {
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
        if fs::create_dir_all(&self.skills_root).is_ok() {
            let s_readme = self.skills_root.join(README_FILENAME);
            if !s_readme.exists() {
                let _ = fs::write(s_readme, SKILLS_README_TEMPLATE);
            }
        }
    }

    pub fn open_dir_in_os(&self) -> Result<(), String> {
        self.ensure_dir();
        open_folder_in_os(&self.root, "提示词目录")
    }

    pub fn open_skills_dir_in_os(&self) -> Result<(), String> {
        self.ensure_dir();
        open_folder_in_os(&self.skills_root, "Skills 技能目录")
    }

    fn discover_all(&self) -> Vec<DiscoveredEntry> {
        let mut out: Vec<DiscoveredEntry> = Vec::new();

        // 1. Scan `<data_dir>/ai-prompts/` (single-file guides, `learned/*.md`, and `<subdir>/SKILL.md`).
        if let Ok(canon_prompts) = fs::canonicalize(&self.root) {
            collect_prompts_root_entries(&canon_prompts, &mut out);
        }

        // 2. Scan `<data_dir>/ai-skills/<slug>/SKILL.md` (and optional top-level `<slug>.md`).
        if let Ok(canon_skills) = fs::canonicalize(&self.skills_root) {
            collect_skills_root_entries(&canon_skills, &mut out);
        }

        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn list(&self) -> Vec<PromptGuideMeta> {
        let mut items = Vec::new();
        for entry in self.discover_all() {
            if let Ok(parsed) = parse_discovered_entry(&entry, false) {
                items.push(parsed.meta);
            }
        }
        items.sort_by(|a, b| a.id.cmp(&b.id));
        items
    }

    pub fn summary(&self) -> PromptGuidesSummary {
        self.ensure_dir();
        let items = self.list();
        let skill_bundles_count = items.iter().filter(|i| i.is_skill_bundle).count();
        PromptGuidesSummary {
            dir: self.root.to_string_lossy().to_string(),
            skills_dir: self.skills_root.to_string_lossy().to_string(),
            count: items.len(),
            skill_bundles_count,
            items,
        }
    }

    fn resolve_entry(&self, raw_id: &str) -> Result<DiscoveredEntry, String> {
        let id = normalize_guide_id(raw_id)?;
        let id_lower = id.to_lowercase();
        let all = self.discover_all();

        // Exact case-insensitive ID match first.
        if let Some(hit) = all.iter().find(|e| e.id.to_lowercase() == id_lower) {
            return Ok(hit.clone());
        }
        // Convenience fallback: allow `id="my-skill"` to match `"skill/my-skill"`.
        if !id_lower.contains('/') {
            let prefixed = format!("skill/{id_lower}");
            if let Some(hit) = all.iter().find(|e| e.id.to_lowercase() == prefixed) {
                return Ok(hit.clone());
            }
        }
        Err(format!(
            "未找到技能或提示词指南「{id}」，请先调用 guides(action=\"list\") 查看可用 id"
        ))
    }

    pub fn read(&self, raw_id: &str) -> Result<PromptGuide, String> {
        let entry = self.resolve_entry(raw_id)?;
        self.verify_inside_allowed_roots(&entry.entry_file)?;
        parse_discovered_entry(&entry, true)
    }

    /// Reads an ancillary document (`references/*`, `assets/*`, etc.) inside a `SKILL.md` bundle.
    pub fn read_resource(&self, raw_id: &str, raw_resource: &str) -> Result<Value, String> {
        let entry = self.resolve_entry(raw_id)?;
        let Some(ref bundle_dir) = entry.bundle_dir else {
            return Err(format!(
                "「{}」是单文件提示词，不包含附属资源目录；直接调用 guides(action=\"read\", id=\"{}\") 即可",
                entry.id, entry.id
            ));
        };
        let rel_clean = sanitize_bundle_rel_path(raw_resource)?;
        let canon_bundle =
            fs::canonicalize(bundle_dir).map_err(|e| format!("技能包目录不可用：{e}"))?;
        self.verify_inside_allowed_roots(&canon_bundle)?;

        let candidate = canon_bundle.join(&rel_clean);
        let canon_target = fs::canonicalize(&candidate)
            .map_err(|_| format!("未找到技能资源文件「{rel_clean}」"))?;
        if !canon_target.starts_with(&canon_bundle) || !canon_target.is_file() {
            return Err("禁止访问技能包目录之外的资源文件".to_string());
        }
        let meta = fs::metadata(&canon_target).map_err(|e| format!("读取资源属性失败：{e}"))?;
        if meta.len() > MAX_FILE_BYTES {
            return Err(format!(
                "资源文件过大（{} KB，上限 {} KB）",
                meta.len() / 1024,
                MAX_FILE_BYTES / 1024
            ));
        }
        let raw = fs::read_to_string(&canon_target)
            .map_err(|e| format!("读取技能资源失败（需为 UTF-8 文本）：{e}"))?;
        let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
        let total_chars = clean.chars().count();
        let (content, truncated) = if total_chars > MAX_RESOURCE_CHARS {
            (
                clean.chars().take(MAX_RESOURCE_CHARS).collect::<String>(),
                true,
            )
        } else {
            (clean.to_string(), false)
        };
        Ok(json!({
            "skill_id": entry.id,
            "resource": rel_clean,
            "truncated": truncated,
            "chars": content.chars().count(),
            "content": content,
        }))
    }

    /// Validates whether a skill script exists and is permitted to run (used before safety confirmation).
    pub fn validate_skill_script_target(
        &self,
        raw_id: &str,
        raw_script: &str,
    ) -> Result<(String, PathBuf, PathBuf), String> {
        let entry = self.resolve_entry(raw_id)?;
        if entry.learned {
            return Err("安全限制：AI 自学习目录 (learned/) 严禁执行任何脚本".to_string());
        }
        let Some(ref bundle_dir) = entry.bundle_dir else {
            return Err(format!("「{}」不是目录化 Skill 技能包，无可执行脚本", entry.id));
        };
        let canon_bundle =
            fs::canonicalize(bundle_dir).map_err(|e| format!("技能包目录不可用：{e}"))?;
        self.verify_inside_allowed_roots(&canon_bundle)?;

        // Extra defense-in-depth: ensure bundle is not inside `ai-prompts/learned`.
        if let Ok(canon_learned) = fs::canonicalize(self.root.join(LEARNED_GUIDES_SUBDIR)) {
            if canon_bundle.starts_with(&canon_learned) {
                return Err("安全限制：learned 自学习目录严禁执行任何脚本".to_string());
            }
        }

        let scripts_dir = canon_bundle.join("scripts");
        let canon_scripts = fs::canonicalize(&scripts_dir)
            .map_err(|_| format!("技能包「{}」未包含 scripts/ 子目录", entry.id))?;
        if !canon_scripts.starts_with(&canon_bundle) {
            return Err("scripts 子目录路径越界".to_string());
        }

        let rel_clean = sanitize_bundle_rel_path(raw_script)?;
        let rel_within_scripts = rel_clean
            .strip_prefix("scripts/")
            .unwrap_or(&rel_clean);
        let candidate = canon_scripts.join(rel_within_scripts);
        let canon_script = fs::canonicalize(&candidate)
            .map_err(|_| format!("未找到技能脚本「scripts/{rel_within_scripts}」"))?;
        if !canon_script.starts_with(&canon_scripts) || !canon_script.is_file() {
            return Err("安全限制：仅允许执行技能包 scripts/ 子目录内的受信任脚本".to_string());
        }
        if !is_supported_script_ext(&canon_script) {
            return Err(
                "不支持的脚本后缀（仅支持 .py / .ps1 / .js / .mjs / .cjs / .bat / .cmd / .sh / .exe）"
                    .to_string(),
            );
        }
        Ok((entry.id, canon_bundle, canon_script))
    }

    /// Executes a trusted helper script inside `<skill_bundle>/scripts/` silently with timeout & output cap.
    pub async fn run_skill_script(
        &self,
        raw_id: &str,
        raw_script: &str,
        args: &[String],
    ) -> Result<Value, String> {
        let (skill_id, canon_bundle, canon_script) =
            self.validate_skill_script_target(raw_id, raw_script)?;
        let exec_bundle = strip_windows_verbatim_prefix(&canon_bundle);
        let exec_script = strip_windows_verbatim_prefix(&canon_script);
        let ext = exec_script
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let mut cmd = match ext.as_str() {
            "py" => {
                let mut c = tokio::process::Command::new("python");
                c.arg("-X").arg("utf8").arg(&exec_script);
                c
            }
            "ps1" => {
                let prog = if cfg!(windows) { "powershell" } else { "pwsh" };
                let mut c = tokio::process::Command::new(prog);
                c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                    .arg(&exec_script);
                c
            }
            "js" | "mjs" | "cjs" => {
                let mut c = tokio::process::Command::new("node");
                c.arg(&exec_script);
                c
            }
            "sh" => {
                let mut c = tokio::process::Command::new("sh");
                c.arg(&exec_script);
                c
            }
            "bat" | "cmd" => {
                let mut c = tokio::process::Command::new("cmd.exe");
                c.arg("/C").arg(&exec_script);
                c
            }
            "exe" => tokio::process::Command::new(&exec_script),
            _ => return Err("不支持的脚本类型".to_string()),
        };

        for a in args.iter().take(24) {
            cmd.arg(a);
        }
        cmd.current_dir(&exec_bundle)
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let started = std::time::Instant::now();
        let output = tokio::time::timeout(
            Duration::from_secs(SKILL_SCRIPT_TIMEOUT_SECS),
            cmd.output(),
        )
        .await
        .map_err(|_| {
            format!(
                "技能脚本执行超时（>{SKILL_SCRIPT_TIMEOUT_SECS}s），已自动终止子进程"
            )
        })?
        .map_err(|e| format!("启动技能脚本失败：{e}"))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let combined = match (stdout.is_empty(), stderr.is_empty()) {
            (false, true) => stdout,
            (true, false) => format!("[stderr]\n{stderr}"),
            (false, false) => format!("{stdout}\n\n[stderr]\n{stderr}"),
            (true, true) => String::new(),
        };
        let total_chars = combined.chars().count();
        let (final_out, truncated) = if total_chars > MAX_SCRIPT_OUTPUT_CHARS {
            (
                combined
                    .chars()
                    .take(MAX_SCRIPT_OUTPUT_CHARS)
                    .collect::<String>(),
                true,
            )
        } else {
            (combined, false)
        };
        let exit_code = output.status.code().unwrap_or(-1);
        Ok(json!({
            "ok": output.status.success(),
            "skill_id": skill_id,
            "exit_code": exit_code,
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "truncated": truncated,
            "output": final_out,
        }))
    }

    fn verify_inside_allowed_roots(&self, target: &Path) -> Result<(), String> {
        let canon_target =
            fs::canonicalize(target).map_err(|e| format!("读取技能/提示词路径失败：{e}"))?;
        let in_prompts = fs::canonicalize(&self.root)
            .map(|r| canon_target.starts_with(&r))
            .unwrap_or(false);
        let in_skills = fs::canonicalize(&self.skills_root)
            .map(|r| canon_target.starts_with(&r))
            .unwrap_or(false);
        if in_prompts || in_skills {
            Ok(())
        } else {
            Err("禁止访问技能与提示词目录之外的文件".to_string())
        }
    }

    /// Compact index injected into the system prompt at task start.
    /// Returns an empty string when no guides/skills exist so idle setups pay zero extra tokens.
    pub fn render_index(&self) -> String {
        let items = self.list();
        if items.is_empty() {
            return String::new();
        }
        let header = "【可用的技能包与软件提示词（按需调用 `guides` 工具读取 `SKILL.md` 或指南正文，未用到时不要读取）】";
        let mut lines = vec![header.to_string()];
        let mut used = header.chars().count();
        let mut shown = 0usize;

        for item in items.iter().take(MAX_INDEX_ENTRIES) {
            let mut tags = Vec::new();
            if item.is_skill_bundle {
                tags.push("Skill包");
            }
            if !item.scripts.is_empty() {
                tags.push("含可执行脚本");
            }
            if !item.resources.is_empty() {
                tags.push("含参考资料");
            }
            if item.learned {
                tags.push("自学习");
            }
            let tag_str = if tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", tags.join("·"))
            };
            let mut parts = vec![
                format!("id=`{}`", item.id),
                format!("名称={}{tag_str}", item.name),
            ];
            if !item.match_terms.is_empty() {
                let terms: Vec<&str> = item
                    .match_terms
                    .iter()
                    .take(6)
                    .map(|s| s.as_str())
                    .collect();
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
            "skills_dir": self.skills_root.to_string_lossy().to_string(),
            "total": all.len(),
            "matched": total_matched,
            "truncated": truncated,
            "guides": guides,
        })
    }

    pub fn count_learned_guides(&self) -> usize {
        self.list().into_iter().filter(|g| g.learned).count()
    }

    /// Creates or updates an AI self-learned guide strictly inside `data/ai-prompts/learned/<slug>.md`.
    /// Never overwrites user-authored guides or `ai-skills/` bundles.
    pub fn upsert_learned_guide(
        &self,
        raw_slug: &str,
        name: &str,
        match_terms: &[String],
        description: &str,
        body: &str,
    ) -> Result<PromptGuideMeta, String> {
        self.ensure_dir();
        let slug = sanitize_learned_slug(raw_slug)?;
        let clean_body = body.trim();
        if clean_body.is_empty() {
            return Err("自学习技能正文不能为空".to_string());
        }
        let capped_body = if clean_body.chars().count() > MAX_LEARNED_GUIDE_BODY_CHARS {
            clean_body
                .chars()
                .take(MAX_LEARNED_GUIDE_BODY_CHARS)
                .collect::<String>()
        } else {
            clean_body.to_string()
        };

        let learned_dir = self.root.join(LEARNED_GUIDES_SUBDIR);
        fs::create_dir_all(&learned_dir)
            .map_err(|e| format!("创建 learned 提示词子目录失败：{e}"))?;
        let canon_root =
            fs::canonicalize(&self.root).map_err(|e| format!("提示词目录不可用：{e}"))?;
        let canon_learned =
            fs::canonicalize(&learned_dir).map_err(|e| format!("learned 子目录不可用：{e}"))?;
        if !canon_learned.starts_with(&canon_root) {
            return Err("learned 子目录路径越界".to_string());
        }

        let clean_name = sanitize_frontmatter_line(name);
        let final_name = if clean_name.is_empty() {
            slug.clone()
        } else {
            clip_chars(&clean_name, 48)
        };
        let clean_desc = clip_chars(&sanitize_frontmatter_line(description), MAX_DESC_CHARS);
        let terms: Vec<String> = match_terms
            .iter()
            .map(|t| sanitize_frontmatter_line(t))
            .filter(|t| !t.is_empty())
            .take(8)
            .collect();

        let mut file_text = String::from("---\n");
        file_text.push_str(&format!("name: {final_name}\n"));
        if !terms.is_empty() {
            file_text.push_str(&format!("match: {}\n", terms.join(", ")));
        }
        if !clean_desc.is_empty() {
            file_text.push_str(&format!("description: {clean_desc}\n"));
        }
        file_text.push_str("learned: true\n---\n\n");
        file_text.push_str(&capped_body);
        file_text.push('\n');

        let target_path = canon_learned.join(format!("{slug}.md"));
        fs::write(&target_path, file_text)
            .map_err(|e| format!("写入自学习提示词失败：{e}"))?;

        self.prune_excess_learned_guides(&canon_learned);

        let entry = DiscoveredEntry {
            id: format!("{LEARNED_GUIDES_SUBDIR}/{slug}"),
            relative_path: format!("{LEARNED_GUIDES_SUBDIR}/{slug}.md"),
            entry_file: target_path,
            bundle_dir: None,
            learned: true,
        };
        parse_discovered_entry(&entry, false).map(|g| g.meta)
    }

    /// Removes a single AI self-learned guide inside `data/ai-prompts/learned/`, refusing any user-authored path.
    pub fn delete_learned_guide(&self, raw_id: &str) -> Result<bool, String> {
        let entry = self.resolve_entry(raw_id)?;
        if !entry.learned {
            return Err("安全保护：仅允许在界面直接删除 AI 自学习生成的条目，手写提示词请在目录中管理".to_string());
        }
        let learned_dir = self.root.join(LEARNED_GUIDES_SUBDIR);
        let canon_root =
            fs::canonicalize(&self.root).map_err(|e| format!("提示词目录不可用：{e}"))?;
        let canon_learned =
            fs::canonicalize(&learned_dir).map_err(|e| format!("learned 子目录不可用：{e}"))?;
        let canon_target =
            fs::canonicalize(&entry.entry_file).map_err(|e| format!("读取目标文件失败：{e}"))?;
        if !canon_learned.starts_with(&canon_root)
            || !canon_target.starts_with(&canon_learned)
            || !canon_target.is_file()
        {
            return Err("拒绝越界删除非 learned 目录文件".to_string());
        }
        fs::remove_file(&canon_target).map_err(|e| format!("删除自学习技能失败：{e}"))?;
        Ok(true)
    }

    /// Removes only AI self-learned guides under `data/ai-prompts/learned/`, leaving user guides and `ai-skills/` intact.
    pub fn clear_learned_guides(&self) -> usize {
        let learned_dir = self.root.join(LEARNED_GUIDES_SUBDIR);
        let Ok(canon_root) = fs::canonicalize(&self.root) else {
            return 0;
        };
        let Ok(canon_learned) = fs::canonicalize(&learned_dir) else {
            return 0;
        };
        if !canon_learned.starts_with(&canon_root) || canon_learned == canon_root {
            return 0;
        }
        let Ok(entries) = fs::read_dir(&canon_learned) else {
            return 0;
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && is_supported_ext(&p) && fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    fn prune_excess_learned_guides(&self, canon_learned: &Path) {
        let Ok(entries) = fs::read_dir(canon_learned) else {
            return;
        };
        let mut files: Vec<(PathBuf, std::time::SystemTime)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() || !is_supported_ext(&p) {
                    return None;
                }
                let mtime = e
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::UNIX_EPOCH);
                Some((p, mtime))
            })
            .collect();
        if files.len() <= MAX_LEARNED_GUIDES {
            return;
        }
        files.sort_by_key(|(_, t)| *t);
        let excess = files.len().saturating_sub(MAX_LEARNED_GUIDES);
        for (p, _) in files.into_iter().take(excess) {
            let _ = fs::remove_file(p);
        }
    }
}

fn open_folder_in_os(dir: &Path, label: &str) -> Result<(), String> {
    let path_str = dir.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(&path_str)
            .spawn()
            .map_err(|e| format!("打开{label}失败：{e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path_str)
            .spawn()
            .map_err(|e| format!("打开{label}失败：{e}"))?;
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path_str)
            .spawn()
            .map_err(|e| format!("打开{label}失败：{e}"))?;
    }
    Ok(())
}

fn strip_windows_verbatim_prefix(p: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if !rest.starts_with(r"UNC\") {
                return PathBuf::from(rest);
            }
        }
    }
    p.to_path_buf()
}

fn sanitize_learned_slug(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    let base = lower
        .strip_prefix("learned/")
        .unwrap_or(&lower)
        .trim_end_matches(".md")
        .trim_end_matches(".txt");
    let mut slug = String::new();
    let mut last_sep = false;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_sep = false;
        } else if matches!(ch, '-' | '_' | ' ' | '.') && !slug.is_empty() && !last_sep {
            slug.push('-');
            last_sep = true;
        }
    }
    let cleaned = slug.trim_matches(['-', '_']).to_string();
    if cleaned.len() < 2 || cleaned.len() > 48 {
        return Err("自学习技能标识 slug 需为 2~48 位英文/数字/连字符".to_string());
    }
    Ok(cleaned)
}

fn sanitize_frontmatter_line(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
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

fn is_supported_resource_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("md")
            | Some("txt")
            | Some("json")
            | Some("yaml")
            | Some("yml")
            | Some("toml")
            | Some("csv")
            | Some("xml")
            | Some("html")
    )
}

fn is_supported_script_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("py")
            | Some("ps1")
            | Some("js")
            | Some("mjs")
            | Some("cjs")
            | Some("bat")
            | Some("cmd")
            | Some("sh")
            | Some("exe")
    )
}

fn find_skill_md_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for e in entries.flatten() {
        let fname = e.file_name().to_string_lossy().to_string();
        if fname.eq_ignore_ascii_case(SKILL_ENTRY_FILENAME) && e.path().is_file() {
            return Some(e.path());
        }
    }
    None
}

fn collect_prompts_root_entries(canon_root: &Path, out: &mut Vec<DiscoveredEntry>) {
    let Ok(entries) = fs::read_dir(canon_root) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if is_hidden_or_ignored_name(&fname) {
            continue;
        }
        let Ok(target) = fs::canonicalize(entry.path()) else {
            continue;
        };
        if !target.starts_with(canon_root) {
            continue;
        }
        if target.is_dir() {
            let is_learned_dir = fname.eq_ignore_ascii_case(LEARNED_GUIDES_SUBDIR);
            // If a non-learned subdirectory contains `SKILL.md`, treat the directory as a Skill bundle!
            if !is_learned_dir {
                if let Some(skill_md) = find_skill_md_in_dir(&target) {
                    if let Ok(canon_md) = fs::canonicalize(&skill_md) {
                        if canon_md.starts_with(canon_root) {
                            out.push(DiscoveredEntry {
                                id: fname.clone(),
                                relative_path: format!("{fname}/SKILL.md"),
                                entry_file: canon_md,
                                bundle_dir: Some(target),
                                learned: false,
                            });
                            continue;
                        }
                    }
                }
            }
            // Otherwise scan one level of `.md`/`.txt` files (e.g., `三角洲/三角洲行动.md`, `learned/*.md`).
            let Ok(sub_entries) = fs::read_dir(&target) else {
                continue;
            };
            for sub in sub_entries.flatten() {
                if out.len() >= MAX_SCAN_FILES {
                    break;
                }
                let sub_name = sub.file_name().to_string_lossy().to_string();
                if is_hidden_or_ignored_name(&sub_name) {
                    continue;
                }
                let Ok(sub_target) = fs::canonicalize(sub.path()) else {
                    continue;
                };
                if !sub_target.starts_with(canon_root)
                    || !sub_target.is_file()
                    || !is_supported_ext(&sub_target)
                {
                    continue;
                }
                let rel = format!("{fname}/{sub_name}");
                out.push(DiscoveredEntry {
                    id: guide_id_from_rel(&rel),
                    relative_path: rel,
                    entry_file: sub_target,
                    bundle_dir: None,
                    learned: is_learned_dir,
                });
            }
        } else if target.is_file() && is_supported_ext(&target) {
            if fname.eq_ignore_ascii_case(README_FILENAME) {
                continue;
            }
            out.push(DiscoveredEntry {
                id: guide_id_from_rel(&fname),
                relative_path: fname,
                entry_file: target,
                bundle_dir: None,
                learned: false,
            });
        }
    }
}

fn collect_skills_root_entries(canon_skills: &Path, out: &mut Vec<DiscoveredEntry>) {
    let Ok(entries) = fs::read_dir(canon_skills) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if is_hidden_or_ignored_name(&fname) {
            continue;
        }
        let Ok(target) = fs::canonicalize(entry.path()) else {
            continue;
        };
        if !target.starts_with(canon_skills) {
            continue;
        }
        if target.is_dir() {
            if let Some(skill_md) = find_skill_md_in_dir(&target) {
                if let Ok(canon_md) = fs::canonicalize(&skill_md) {
                    if canon_md.starts_with(canon_skills) {
                        out.push(DiscoveredEntry {
                            id: format!("skill/{fname}"),
                            relative_path: format!("ai-skills/{fname}/SKILL.md"),
                            entry_file: canon_md,
                            bundle_dir: Some(target),
                            learned: false,
                        });
                    }
                }
            }
        } else if target.is_file() && is_supported_ext(&target) {
            if fname.eq_ignore_ascii_case(README_FILENAME) {
                continue;
            }
            let stem = guide_id_from_rel(&fname);
            out.push(DiscoveredEntry {
                id: format!("skill/{stem}"),
                relative_path: format!("ai-skills/{fname}"),
                entry_file: target,
                bundle_dir: None,
                learned: false,
            });
        }
    }
}

fn scan_bundle_inventory(bundle_dir: &Path) -> (Vec<String>, Vec<String>) {
    let mut resources = Vec::new();
    let mut scripts = Vec::new();

    // Scan `scripts/` subdirectory for executable helper scripts.
    let scripts_dir = bundle_dir.join("scripts");
    if scripts_dir.is_dir() {
        collect_rel_files(&scripts_dir, bundle_dir, 0, is_supported_script_ext, &mut scripts);
    }

    // Scan `references/`, `assets/`, `templates/` (and top-level non-SKILL docs) for text resources.
    for sub in ["references", "assets", "templates", "docs"] {
        let d = bundle_dir.join(sub);
        if d.is_dir() {
            collect_rel_files(&d, bundle_dir, 0, is_supported_resource_ext, &mut resources);
        }
    }
    if let Ok(top) = fs::read_dir(bundle_dir) {
        for e in top.flatten() {
            if resources.len() >= MAX_BUNDLE_ASSETS {
                break;
            }
            let fname = e.file_name().to_string_lossy().to_string();
            if is_hidden_or_ignored_name(&fname)
                || fname.eq_ignore_ascii_case(SKILL_ENTRY_FILENAME)
                || fname.eq_ignore_ascii_case(README_FILENAME)
            {
                continue;
            }
            let p = e.path();
            if p.is_file() && is_supported_resource_ext(&p) {
                resources.push(fname);
            }
        }
    }

    resources.sort();
    scripts.sort();
    (resources, scripts)
}

fn collect_rel_files(
    dir: &Path,
    base: &Path,
    depth: usize,
    pred: fn(&Path) -> bool,
    out: &mut Vec<String>,
) {
    if depth > 2 || out.len() >= MAX_BUNDLE_ASSETS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if out.len() >= MAX_BUNDLE_ASSETS {
            break;
        }
        let fname = e.file_name().to_string_lossy().to_string();
        if is_hidden_or_ignored_name(&fname) {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            collect_rel_files(&p, base, depth + 1, pred, out);
        } else if p.is_file() && pred(&p) {
            if let Ok(rel) = p.strip_prefix(base) {
                out.push(rel_to_slash(rel));
            }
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

fn sanitize_bundle_rel_path(raw: &str) -> Result<String, String> {
    let s = raw.trim().replace('\\', "/");
    if s.is_empty() || s.starts_with('/') || s.contains(':') || s.chars().any(|c| c.is_control()) {
        return Err("非法的技能内部文件相对路径".to_string());
    }
    let parts: Vec<&str> = s.split('/').collect();
    if parts.is_empty() || parts.len() > 4 {
        return Err("非法的技能内部文件相对路径".to_string());
    }
    for p in &parts {
        if p.is_empty() || *p == "." || *p == ".." || is_hidden_or_ignored_name(p) {
            return Err("禁止跨目录访问技能外部路径".to_string());
        }
    }
    Ok(parts.join("/"))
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
        return Err("缺少提示词指南或技能 id".to_string());
    }
    if s.starts_with('/') || s.contains(':') || s.chars().any(|c| c.is_control()) {
        return Err("非法的提示词指南或技能 id".to_string());
    }
    let trimmed = {
        let lower = s.to_ascii_lowercase();
        if lower.ends_with("/skill.md") {
            &s[..s.len() - "/skill.md".len()]
        } else if lower.ends_with(".md") {
            &s[..s.len() - 3]
        } else if lower.ends_with(".txt") {
            &s[..s.len() - 4]
        } else {
            &s
        }
    };
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.is_empty() || parts.len() > 2 {
        return Err("非法的提示词指南或技能 id（仅支持顶层或一级子目录）".to_string());
    }
    for p in &parts {
        if p.is_empty() || *p == "." || *p == ".." || is_hidden_or_ignored_name(p) {
            return Err("非法的提示词指南或技能 id".to_string());
        }
    }
    Ok(parts.join("/"))
}

fn parse_discovered_entry(
    entry: &DiscoveredEntry,
    include_body: bool,
) -> Result<PromptGuide, String> {
    let meta = fs::metadata(&entry.entry_file).map_err(|e| format!("读取文件信息失败：{e}"))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "技能/提示词文件过大（{} KB，上限 {} KB）",
            meta.len() / 1024,
            MAX_FILE_BYTES / 1024
        ));
    }
    let raw = fs::read_to_string(&entry.entry_file)
        .map_err(|e| format!("读取文件失败（需为 UTF-8）：{e}"))?;
    let content = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let (fm_name, fm_match, fm_desc, body_raw) = split_frontmatter(content);

    let fallback_name = entry.id.rsplit('/').next().unwrap_or(&entry.id).to_string();
    let name = fm_name.filter(|s| !s.is_empty()).unwrap_or(fallback_name);
    let description = fm_desc
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first_summary_line(body_raw));
    let description = clip_chars(&description, MAX_DESC_CHARS);

    let is_skill_bundle = entry.bundle_dir.is_some();
    let (resources, scripts) = match entry.bundle_dir {
        Some(ref dir) => scan_bundle_inventory(dir),
        None => (Vec::new(), Vec::new()),
    };

    let (mut body, truncated) = if include_body {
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

    if include_body && (!resources.is_empty() || !scripts.is_empty()) {
        let mut appendix = Vec::new();
        appendix.push("\n\n---\n【本 Skill 技能包附属资源与辅助脚本】".to_string());
        if !resources.is_empty() {
            appendix.push(format!(
                "- 参考资料（按需调 `guides(action=\"read_resource\", id=\"{}\", resource=\"<路径>\")`）：{}",
                entry.id,
                resources
                    .iter()
                    .map(|r| format!("`{r}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !scripts.is_empty() && !entry.learned {
            appendix.push(format!(
                "- 辅助脚本（优先后台秒级执行，调 `guides(action=\"run_script\", id=\"{}\", script=\"<路径>\", args=[...])`）：{}",
                entry.id,
                scripts
                    .iter()
                    .map(|s| format!("`{s}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        body.push_str(&appendix.join("\n"));
    }

    Ok(PromptGuide {
        meta: PromptGuideMeta {
            id: entry.id.clone(),
            name,
            match_terms: fm_match,
            description,
            relative_path: entry.relative_path.clone(),
            learned: entry.learned,
            is_skill_bundle,
            resources,
            scripts,
        },
        body,
        truncated,
    })
}

/// Parses YAML-like frontmatter including multi-line `description: |` / `>` and list blocks
/// used by open-source Claude Code / Hermes `SKILL.md` files.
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
    let lines: Vec<&str> = fm_text.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let raw_line = lines[idx];
        let trimmed = raw_line.trim();
        idx += 1;
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed
            .split_once(':')
            .or_else(|| trimmed.split_once('：'))
        else {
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
            "match" | "aliases" | "keywords" | "apps" | "triggers" | "tags" | "匹配" | "关键词" => {
                if val.is_empty() {
                    // Collect YAML bullet list `- item` on indented continuation lines.
                    let mut list_items = Vec::new();
                    while idx < lines.len() {
                        let next_raw = lines[idx];
                        let next_trim = next_raw.trim();
                        if next_trim.starts_with("- ") || next_trim.starts_with("* ") {
                            let item = strip_quotes(next_trim[2..].trim());
                            if !item.is_empty() {
                                list_items.push(item);
                            }
                            idx += 1;
                        } else if next_trim.is_empty() {
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    for it in list_items {
                        if !match_terms
                            .iter()
                            .any(|x| x.to_lowercase() == it.to_lowercase())
                        {
                            match_terms.push(it);
                        }
                    }
                } else {
                    for it in parse_match_list(&val) {
                        if !match_terms
                            .iter()
                            .any(|x| x.to_lowercase() == it.to_lowercase())
                        {
                            match_terms.push(it);
                        }
                    }
                }
            }
            "description" | "summary" | "desc" | "简介" | "说明" => {
                if matches!(val.as_str(), "|" | "|-" | "|+" | ">" | ">-" | ">+") || val.is_empty() {
                    let mut block_parts = Vec::new();
                    while idx < lines.len() {
                        let next_raw = lines[idx];
                        if next_raw.starts_with(' ') || next_raw.starts_with('\t') {
                            let t = next_raw.trim();
                            if !t.is_empty() {
                                block_parts.push(t);
                            }
                            idx += 1;
                        } else if next_raw.trim().is_empty() {
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    let joined = block_parts.join(" ");
                    if !joined.is_empty() {
                        desc = Some(joined);
                    }
                } else {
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
        assert!(store.skills_dir().join(README_FILENAME).exists());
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

    #[tokio::test]
    async fn skill_bundle_progressive_disclosure_resource_sandbox_and_learned_script_block() {
        let tmp = std::env::temp_dir().join(format!("lanbridge_skills_{}", uuid::Uuid::new_v4()));
        let store = PromptGuideStore::open(&tmp);
        let _ = fs::remove_file(store.dir().join(DEFAULT_GUIDE_FILENAME));

        // Create a standard open-source `SKILL.md` bundle in `ai-skills/profit-calc/`.
        let bundle = store.skills_dir().join("profit-calc");
        fs::create_dir_all(bundle.join("references")).unwrap();
        fs::create_dir_all(bundle.join("scripts")).unwrap();
        fs::write(
            bundle.join("SKILL.md"),
            "---\nname: 制造收益计算器\ntriggers:\n  - 收益计算\n  - profit\ndescription: |\n  支持按需读取配方表并后台运行脚本计算最优制造项。\n---\n\n先读配方，再跑脚本。\n",
        )
        .unwrap();
        fs::write(
            bundle.join("references").join("recipes.md"),
            "# 配方表\n碳纤维穿甲箭矢: 281483",
        )
        .unwrap();
        #[cfg(windows)]
        let (script_rel, script_body) = ("scripts/calc.bat", "@echo off\r\necho BEST=281483_%1\r\n");
        #[cfg(not(windows))]
        let (script_rel, script_body) = ("scripts/calc.sh", "#!/bin/sh\necho BEST=281483_$1\n");
        fs::write(bundle.join(script_rel), script_body).unwrap();

        // 1. Level-1 index lists metadata + badges without leaking body or recipes.md.
        let items = store.list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "skill/profit-calc");
        assert!(items[0].is_skill_bundle);
        assert_eq!(items[0].resources, vec!["references/recipes.md"]);
        assert_eq!(items[0].scripts, vec![script_rel]);
        let idx = store.render_index();
        assert!(idx.contains("[Skill包·含可执行脚本·含参考资料]"));
        assert!(!idx.contains("281483"));

        // 2. Level-2 `read` accepts both `"skill/profit-calc"` and `"profit-calc"` and appends manifest.
        let loaded = store.read("profit-calc").unwrap();
        assert!(loaded.body.contains("先读配方，再跑脚本。"));
        assert!(loaded.body.contains("references/recipes.md"));
        assert!(loaded.body.contains(script_rel));

        // 3. Level-3 `read_resource` reads inside bundle and blocks `../` traversal.
        let res = store
            .read_resource("skill/profit-calc", "references/recipes.md")
            .unwrap();
        assert!(res["content"].as_str().unwrap().contains("281483"));
        assert!(store
            .read_resource("skill/profit-calc", "../README.md")
            .is_err());

        // 4. Trusted `run_skill_script` runs silently and returns stdout.
        let run_res = store
            .run_skill_script(
                "skill/profit-calc",
                script_rel,
                &["ARROW".to_string()],
            )
            .await
            .unwrap();
        assert_eq!(run_res["ok"], true);
        assert!(run_res["output"]
            .as_str()
            .unwrap()
            .contains("BEST=281483_ARROW"));

        // 5. Scripts outside `scripts/` or inside `learned/` are strictly blocked!
        assert!(store
            .validate_skill_script_target("skill/profit-calc", "../SKILL.md")
            .is_err());
        store
            .upsert_learned_guide(
                "learned-demo",
                "自学习条目",
                &["demo".to_string()],
                "desc",
                "body",
            )
            .unwrap();
        let err = store
            .validate_skill_script_target("learned/learned-demo", "scripts/evil.bat")
            .unwrap_err();
        assert!(err.contains("严禁执行任何脚本"));

        // 6. Single-entry delete removes `learned/` entry but strictly refuses user-authored Skill bundles!
        assert!(store.delete_learned_guide("skill/profit-calc").is_err());
        assert!(store.delete_learned_guide("learned/learned-demo").unwrap());
        assert_eq!(store.count_learned_guides(), 0);
        assert_eq!(store.list().len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }
}
