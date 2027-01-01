//! Hermes-inspired 4-Layer Cognitive Memory & Self-Learning Engine for LanBridge.
//!
//! Layers:
//! 1. Bounded human-readable Markdown core profiles under `<data_dir>/ai-memory/`:
//!    - `USER.md` (owner preferences, tone, habits, constraints — max 1,500 chars)
//!    - `CONTACTS.md` (people, nicknames, WeChat/Feishu/email handles, relationships — max 2,500 chars)
//!    - `MEMORY.md` (host environment facts, project paths, aliases — max 2,000 chars)
//! 2. Rolling 6-hour cross-task context bridge + CJK-segmented SQLite `FTS5` episodic search.
//! 3. Self-evolving procedural skills under `<data_dir>/ai-prompts/learned/*.md`.
//! 4. Asynchronous, text-only post-task reflection & consolidation loop (zero screenshot overhead).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{Local, TimeZone};
use serde::Serialize;
use serde_json::{json, Value};

use crate::ai_agent::extract_json_object;
use crate::ai_guides::PromptGuideStore;
use crate::db::{now_unix_f64, Database, MemoryEpisode};

pub const AI_MEMORY_DIR_NAME: &str = "ai-memory";
pub const AI_MEMORY_ENABLED_DB_KEY: &str = "ai_memory_enabled_v1";
pub const AI_AUTO_LEARN_ENABLED_DB_KEY: &str = "ai_auto_learn_enabled_v1";

pub const USER_MD_FILENAME: &str = "USER.md";
pub const CONTACTS_MD_FILENAME: &str = "CONTACTS.md";
pub const MEMORY_MD_FILENAME: &str = "MEMORY.md";
const README_MD_FILENAME: &str = "README.md";

pub const USER_MD_MAX_CHARS: usize = 1_500;
pub const CONTACTS_MD_MAX_CHARS: usize = 2_500;
pub const MEMORY_MD_MAX_CHARS: usize = 2_000;

pub const RECENT_CONTEXT_WINDOW_SECS: f64 = 6.0 * 3600.0;
pub const RECENT_CONTEXT_MAX_ITEMS: usize = 4;
pub const RECENT_CONTEXT_MAX_CHARS: usize = 1_200;

const MEMORY_README_TEMPLATE: &str = r#"# LanBridge 跨任务记忆档案目录 (Hermes 风格)

本目录下的 Markdown 文件由 LanBridge AI 操控引擎自动维护，你也可以随时用任意文本编辑器直接查看、修改或删减：

- `USER.md`（上限 1,500 字）：主人画像、沟通偏好、工作习惯与禁止事项。
- `CONTACTS.md`（上限 2,500 字）：人物关系与通讯映射（如真实姓名/称呼 ↔ 微信/飞书/邮箱备注名、身份关系、常办事项）。
- `MEMORY.md`（上限 2,000 字）：本机环境事实、常用项目路径与服务别名（自动脱敏，严禁存放密码或密钥）。

> 说明：空文件不会占用任何模型上下文 Token；所有文件均设有严格字数上限，促使 AI 持续浓缩高价值事实而非无限堆积。
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryDocKind {
    User,
    Contacts,
    Memory,
}

impl MemoryDocKind {
    pub fn from_target(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" | "user.md" | "profile" => Some(Self::User),
            "contacts" | "contacts.md" | "person" | "people" => Some(Self::Contacts),
            "memory" | "memory.md" | "env" | "environment" => Some(Self::Memory),
            _ => None,
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::User => USER_MD_FILENAME,
            Self::Contacts => CONTACTS_MD_FILENAME,
            Self::Memory => MEMORY_MD_FILENAME,
        }
    }

    pub fn max_chars(self) -> usize {
        match self {
            Self::User => USER_MD_MAX_CHARS,
            Self::Contacts => CONTACTS_MD_MAX_CHARS,
            Self::Memory => MEMORY_MD_MAX_CHARS,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::User => "主人画像 (USER.md)",
            Self::Contacts => "人物关系与通讯录 (CONTACTS.md)",
            Self::Memory => "本机环境事实 (MEMORY.md)",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CognitiveMemorySummary {
    pub dir: String,
    pub memory_enabled: bool,
    pub auto_learn_enabled: bool,
    pub user_chars: usize,
    pub user_max_chars: usize,
    pub contacts_chars: usize,
    pub contacts_max_chars: usize,
    pub memory_chars: usize,
    pub memory_max_chars: usize,
    pub learned_guides_count: usize,
    pub episodes_count: usize,
}

#[derive(Clone)]
pub struct CognitiveMemoryService {
    db: Database,
    guides: PromptGuideStore,
    root: PathBuf,
    write_lock: Arc<Mutex<()>>,
}

impl CognitiveMemoryService {
    pub fn new(db: Database, guides: PromptGuideStore) -> Self {
        let root = db.data_dir.join(AI_MEMORY_DIR_NAME);
        let svc = Self {
            db,
            guides,
            root,
            write_lock: Arc::new(Mutex::new(())),
        };
        svc.ensure_dir();
        svc
    }

    pub fn dir(&self) -> &Path {
        &self.root
    }

    pub fn ensure_dir(&self) {
        if fs::create_dir_all(&self.root).is_err() {
            return;
        }
        let readme = self.root.join(README_MD_FILENAME);
        if !readme.exists() {
            let _ = fs::write(readme, MEMORY_README_TEMPLATE);
        }
        for kind in [
            MemoryDocKind::User,
            MemoryDocKind::Contacts,
            MemoryDocKind::Memory,
        ] {
            let p = self.root.join(kind.filename());
            if !p.exists() {
                let _ = fs::write(p, "");
            }
        }
    }

    pub fn is_memory_enabled(&self) -> bool {
        self.db.get_kv(AI_MEMORY_ENABLED_DB_KEY, "1").trim() != "0"
    }

    pub fn set_memory_enabled(&self, enabled: bool) {
        self.db
            .set_kv(AI_MEMORY_ENABLED_DB_KEY, if enabled { "1" } else { "0" });
    }

    pub fn is_auto_learn_enabled(&self) -> bool {
        self.db.get_kv(AI_AUTO_LEARN_ENABLED_DB_KEY, "1").trim() != "0"
    }

    pub fn set_auto_learn_enabled(&self, enabled: bool) {
        self.db.set_kv(
            AI_AUTO_LEARN_ENABLED_DB_KEY,
            if enabled { "1" } else { "0" },
        );
    }

    pub fn open_dir_in_os(&self) -> Result<(), String> {
        self.ensure_dir();
        let path_str = self.root.to_string_lossy().to_string();
        #[cfg(windows)]
        {
            std::process::Command::new("explorer")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开记忆目录失败：{e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开记忆目录失败：{e}"))?;
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开记忆目录失败：{e}"))?;
        }
        Ok(())
    }

    pub fn summary(&self) -> CognitiveMemorySummary {
        self.ensure_dir();
        CognitiveMemorySummary {
            dir: self.root.to_string_lossy().to_string(),
            memory_enabled: self.is_memory_enabled(),
            auto_learn_enabled: self.is_auto_learn_enabled(),
            user_chars: self.read_doc(MemoryDocKind::User).chars().count(),
            user_max_chars: USER_MD_MAX_CHARS,
            contacts_chars: self.read_doc(MemoryDocKind::Contacts).chars().count(),
            contacts_max_chars: CONTACTS_MD_MAX_CHARS,
            memory_chars: self.read_doc(MemoryDocKind::Memory).chars().count(),
            memory_max_chars: MEMORY_MD_MAX_CHARS,
            learned_guides_count: self.guides.count_learned_guides(),
            episodes_count: self.db.count_memory_episodes(),
        }
    }

    pub fn clear_all_learned_data(&self) -> Value {
        let _guard = self.write_lock.lock().unwrap();
        self.ensure_dir();
        for kind in [
            MemoryDocKind::User,
            MemoryDocKind::Contacts,
            MemoryDocKind::Memory,
        ] {
            let _ = fs::write(self.root.join(kind.filename()), "");
        }
        let guides_removed = self.guides.clear_learned_guides();
        let episodes_removed = self.db.clear_memory_episodes();
        json!({
            "ok": true,
            "guides_removed": guides_removed,
            "episodes_removed": episodes_removed,
            "summary": self.summary(),
        })
    }

    pub fn read_doc(&self, kind: MemoryDocKind) -> String {
        let p = self.root.join(kind.filename());
        fs::read_to_string(p)
            .ok()
            .map(|s| s.strip_prefix('\u{feff}').unwrap_or(&s).trim().to_string())
            .unwrap_or_default()
    }

    pub fn write_doc_checked(&self, kind: MemoryDocKind, content: &str) -> Result<usize, String> {
        let _guard = self.write_lock.lock().unwrap();
        self.write_doc_locked(kind, content)
    }

    fn write_doc_locked(&self, kind: MemoryDocKind, content: &str) -> Result<usize, String> {
        self.ensure_dir();
        let cleaned = redact_sensitive_memory(content).trim().to_string();
        let count = cleaned.chars().count();
        let limit = kind.max_chars();
        if count > limit {
            return Err(format!(
                "{} 超出字符上限（当前 {} 字，上限 {} 字）。请先用 read_profile 读取并合并浓缩旧条目后再用 update_profile 覆盖写入，避免丢失关键记忆。",
                kind.label_zh(),
                count,
                limit
            ));
        }
        let body = if cleaned.is_empty() {
            String::new()
        } else {
            format!("{cleaned}\n")
        };
        fs::write(self.root.join(kind.filename()), body)
            .map_err(|e| format!("写入 {} 失败：{e}", kind.filename()))?;
        Ok(count)
    }

    /// Upserts a person/contact line in `CONTACTS.md` (merging in place if the same person heading already exists).
    pub fn remember_person(&self, person: &str, detail: &str) -> Result<usize, String> {
        let _guard = self.write_lock.lock().unwrap();
        let name = redact_sensitive_memory(person).trim().to_string();
        let info = redact_sensitive_memory(detail)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("；");
        if name.is_empty() || info.is_empty() {
            return Err("person 与 detail 均不能为空".to_string());
        }
        let new_line = format!("- **{name}**：{info}");
        let existing = self.read_doc(MemoryDocKind::Contacts);
        let prefix_match = format!("- **{name}**");
        let mut replaced = false;
        let mut lines: Vec<String> = existing
            .lines()
            .map(|l| {
                let t = l.trim();
                if t.starts_with(&prefix_match) {
                    replaced = true;
                    new_line.clone()
                } else {
                    t.to_string()
                }
            })
            .filter(|l| !l.is_empty())
            .collect();
        if !replaced {
            lines.push(new_line);
        }
        self.write_doc_locked(MemoryDocKind::Contacts, &lines.join("\n"))
    }

    pub fn remember_fact(&self, kind: MemoryDocKind, fact: &str) -> Result<usize, String> {
        let _guard = self.write_lock.lock().unwrap();
        let clean_fact = redact_sensitive_memory(fact)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("；");
        if clean_fact.is_empty() {
            return Err("fact 内容不能为空".to_string());
        }
        let bullet = if clean_fact.starts_with("- ") {
            clean_fact
        } else {
            format!("- {clean_fact}")
        };
        let existing = self.read_doc(kind);
        let mut lines: Vec<String> = existing
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        if !lines.iter().any(|l| l == &bullet) {
            lines.push(bullet);
        }
        self.write_doc_locked(kind, &lines.join("\n"))
    }

    /// Renders the frozen startup cognitive context (non-empty core Markdown docs + 6-hour recent cross-task bridge).
    /// Returns an empty string when memory is disabled or all stores are empty (zero baseline token overhead).
    pub fn render_startup_context(&self) -> String {
        if !self.is_memory_enabled() {
            return String::new();
        }
        let mut blocks: Vec<String> = Vec::new();
        for kind in [
            MemoryDocKind::User,
            MemoryDocKind::Contacts,
            MemoryDocKind::Memory,
        ] {
            let content = self.read_doc(kind);
            if !content.is_empty() {
                blocks.push(format!("【{}】\n{}", kind.label_zh(), content));
            }
        }

        let recent_bridge = self.render_recent_episodes_bridge();
        if !recent_bridge.is_empty() {
            blocks.push(recent_bridge);
        }
        blocks.join("\n\n")
    }

    pub fn render_recent_episodes_bridge(&self) -> String {
        let episodes = self.db.list_recent_memory_episodes(
            RECENT_CONTEXT_WINDOW_SECS,
            RECENT_CONTEXT_MAX_ITEMS,
        );
        if episodes.is_empty() {
            return String::new();
        }
        let now = now_unix_f64();
        let header = "【近期跨任务上下文（供“刚才那个人/文件/窗口”等连续指代参考；以下历史任务已结束，切勿重复执行）】";
        let mut lines = vec![header.to_string()];
        let mut used = header.chars().count();

        for ep in episodes {
            let age_str = format_relative_age(now - ep.created_at);
            let inst = clip_one_line(&ep.instruction, 90);
            let sum = clip_one_line(
                ep.summary
                    .split("\n\n本次消耗 Token")
                    .next()
                    .unwrap_or(&ep.summary),
                140,
            );
            let mut meta_parts = Vec::new();
            if !ep.entities.trim().is_empty() {
                meta_parts.push(format!("人物/对象={}", clip_one_line(&ep.entities, 50)));
            }
            if !ep.apps.trim().is_empty() {
                meta_parts.push(format!("应用={}", clip_one_line(&ep.apps, 40)));
            }
            let meta_tag = if meta_parts.is_empty() {
                String::new()
            } else {
                format!(" ({})", meta_parts.join(" | "))
            };
            let line = format!("- [{age_str} · {}] 指令：「{inst}」{meta_tag} → 结果：{sum}", ep.status);
            let len = line.chars().count() + 1;
            if lines.len() > 1 && used + len > RECENT_CONTEXT_MAX_CHARS {
                break;
            }
            used += len;
            lines.push(line);
        }
        lines.join("\n")
    }

    /// Synchronously records the completed/stopped task episode into SQLite + FTS5 so an immediate
    /// follow-up task 1 second later already sees it in both the 6h bridge and `search_history`.
    pub fn record_task_episode_sync(
        &self,
        task_id: &str,
        instruction: &str,
        summary: &str,
        status: &str,
    ) {
        if !self.is_memory_enabled() {
            return;
        }
        let clean_inst = redact_sensitive_memory(instruction);
        let clean_sum = redact_sensitive_memory(
            summary
                .split("\n\n本次消耗 Token")
                .next()
                .unwrap_or(summary)
                .trim(),
        );
        self.db.upsert_memory_episode(&MemoryEpisode {
            task_id: task_id.to_string(),
            instruction: clean_inst,
            summary: clean_sum,
            entities: String::new(),
            apps: String::new(),
            learned_note: String::new(),
            status: status.to_string(),
            created_at: now_unix_f64(),
        });
    }

    /// Intercepts cognitive `memory` tool actions; returns `None` for legacy `MemoryStore` workflow actions.
    pub fn handle_tool_call(&self, args: &Value) -> Option<Result<Value, String>> {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        match action {
            "search_history" => {
                let query = args
                    .get("query")
                    .or_else(|| args.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if query.is_empty() {
                    return Some(Err("search_history 需要提供 query 搜索关键词（如人名、软件或事项）".to_string()));
                }
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5)
                    .clamp(1, 15) as usize;
                let hits = self.db.search_memory_episodes(query, limit);
                let items: Vec<Value> = hits
                    .into_iter()
                    .map(|ep| {
                        json!({
                            "task_id": ep.task_id,
                            "time": format_timestamp_local(ep.created_at),
                            "status": ep.status,
                            "instruction": ep.instruction,
                            "entities": ep.entities,
                            "apps": ep.apps,
                            "learned_note": ep.learned_note,
                            "summary": ep.summary,
                        })
                    })
                    .collect();
                Some(Ok(json!({
                    "query": query,
                    "matched": items.len(),
                    "episodes": items,
                })))
            }
            "read_profile" => {
                let target = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("all")
                    .trim();
                if target.eq_ignore_ascii_case("all") {
                    Some(Ok(json!({
                        "user_md": self.read_doc(MemoryDocKind::User),
                        "contacts_md": self.read_doc(MemoryDocKind::Contacts),
                        "memory_md": self.read_doc(MemoryDocKind::Memory),
                    })))
                } else if let Some(kind) = MemoryDocKind::from_target(target) {
                    Some(Ok(json!({
                        "target": kind.filename(),
                        "max_chars": kind.max_chars(),
                        "content": self.read_doc(kind),
                    })))
                } else {
                    Some(Err("target 需为 user、contacts、memory 或 all".to_string()))
                }
            }
            "remember_person" => {
                let person = args
                    .get("person")
                    .or_else(|| args.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let detail = args
                    .get("detail")
                    .or_else(|| args.get("note"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                Some(self.remember_person(person, detail).map(|chars| {
                    json!({
                        "ok": true,
                        "file": CONTACTS_MD_FILENAME,
                        "chars": chars,
                        "max_chars": CONTACTS_MD_MAX_CHARS,
                    })
                }))
            }
            "remember_fact" => {
                let target = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("memory");
                let Some(kind) = MemoryDocKind::from_target(target) else {
                    return Some(Err("target 需为 user、contacts 或 memory".to_string()));
                };
                let fact = args
                    .get("fact")
                    .or_else(|| args.get("note"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                Some(self.remember_fact(kind, fact).map(|chars| {
                    json!({
                        "ok": true,
                        "file": kind.filename(),
                        "chars": chars,
                        "max_chars": kind.max_chars(),
                    })
                }))
            }
            "update_profile" => {
                let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
                let Some(kind) = MemoryDocKind::from_target(target) else {
                    return Some(Err("target 需为 user、contacts 或 memory".to_string()));
                };
                let content = args
                    .get("content")
                    .or_else(|| args.get("note"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                Some(self.write_doc_checked(kind, content).map(|chars| {
                    json!({
                        "ok": true,
                        "file": kind.filename(),
                        "chars": chars,
                        "max_chars": kind.max_chars(),
                    })
                }))
            }
            _ => None,
        }
    }

    /// Builds the lightweight text-only reflection system + user prompts for post-task self-learning.
    pub fn build_reflection_prompts(
        &self,
        instruction: &str,
        steers: &[String],
        steps_digest: &[String],
        failed_attempts: &[String],
        summary: &str,
    ) -> (String, String) {
        let sys = format!(
            r#"你是 LanBridge 桌面智能体的后台记忆与自学习复盘器（借鉴 Hermes Agent 架构）。
请根据刚结束的一次桌面任务轨迹，提炼高价值、可跨任务复用的长期记忆，并严格只输出一个 JSON 对象（不要输出额外解释）：

规则：
1. **严格定长与去重合并**：
   - `user_md_full`（上限 {USER_MD_MAX_CHARS} 字）：仅当本次发现了新的主人偏好、习惯、常用路径或被主人纠正了通用行为时，基于现有 `USER.md` 合并输出完整新内容；无新增则填 `null`。
   - `contacts_md_full`（上限 {CONTACTS_MD_MAX_CHARS} 字）：仅当本次涉及具体人物/联系人（如真实姓名、昵称称呼 ↔ 微信/飞书/钉钉/邮箱备注名、身份关系、沟通事项规律）且有新信息时，基于现有 `CONTACTS.md` 合并输出完整新内容（每行 `- **称呼**：平台备注与关系说明`）；无新增则填 `null`。
   - `memory_md_full`（上限 {MEMORY_MD_MAX_CHARS} 字）：仅当发现了本机固定环境事实（常用软件位置、项目路径、内部服务别名）时合并输出完整新内容；无新增则填 `null`。
2. **软件避坑技能自学习 (`learned_guide`)**：
   - 仅当本次操作某个具体软件/网页时**踩过坑后成功解决、收到了主人中途补充纠正 (`steers`)、或摸索出非显而易见的正确入口/快捷键流程**时，才生成 `learned_guide`；普通顺畅的常规操作必须填 `null`，宁缺毋滥！
   - `learned_guide.slug` 必须为 2~40 位小写英文与连字符（如 `wechat-send-file`、`feishu-doc-share`）。
3. **绝对安全脱敏**：严禁把任何密码、验证码、API Key、Token 或隐私聊天正文写进任何字段！

JSON 输出格式：
{{
  "entities": ["涉及的人物或关键对象，如 老张(微信:张伟-采购)"],
  "apps": ["涉及的软件或网站名"],
  "learned_note": "一句话浓缩本次值得检索的关键事实（不超过 80 字，无则空字符串）",
  "user_md_full": null,
  "contacts_md_full": null,
  "memory_md_full": null,
  "learned_guide": null
}}
（若需输出 `learned_guide`，其结构为：{{"slug":"app-topic","name":"中文名","match":["匹配词1","进程名.exe"],"description":"一句话简介","body":"1. 要点一\n2. 要点二"}}）"#
        );

        let cur_user = self.read_doc(MemoryDocKind::User);
        let cur_contacts = self.read_doc(MemoryDocKind::Contacts);
        let cur_memory = self.read_doc(MemoryDocKind::Memory);
        let existing_learned: Vec<String> = self
            .guides
            .list()
            .into_iter()
            .filter(|g| g.learned)
            .map(|g| format!("{} ({})", g.id, g.name))
            .collect();

        let user_msg = format!(
            "【现有 USER.md】\n{}\n\n【现有 CONTACTS.md】\n{}\n\n【现有 MEMORY.md】\n{}\n\n【已有自学习技能】\n{}\n\n【本次任务原始指令】\n{}\n\n【用户中途补充/纠正 (steers)】\n{}\n\n【过程中失败过的尝试】\n{}\n\n【关键执行步骤摘要】\n{}\n\n【任务最终结果】\n{}",
            if cur_user.is_empty() { "(空)" } else { &cur_user },
            if cur_contacts.is_empty() { "(空)" } else { &cur_contacts },
            if cur_memory.is_empty() { "(空)" } else { &cur_memory },
            if existing_learned.is_empty() {
                "(无)".to_string()
            } else {
                existing_learned.join(", ")
            },
            redact_sensitive_memory(instruction),
            if steers.is_empty() {
                "(无)".to_string()
            } else {
                redact_sensitive_memory(&steers.join("\n"))
            },
            if failed_attempts.is_empty() {
                "(无)".to_string()
            } else {
                redact_sensitive_memory(&failed_attempts.join("\n"))
            },
            redact_sensitive_memory(&steps_digest.join("\n")),
            redact_sensitive_memory(
                summary
                    .split("\n\n本次消耗 Token")
                    .next()
                    .unwrap_or(summary)
                    .trim()
            ),
        );
        (sys, user_msg)
    }

    /// Parses and applies the structured JSON reflection result atomically.
    pub fn apply_reflection_response(
        &self,
        task_id: &str,
        raw_response: &str,
    ) -> Result<Value, String> {
        let obj = extract_json_object(raw_response)?;
        let mut updated_docs: Vec<&'static str> = Vec::new();

        for (field, kind) in [
            ("user_md_full", MemoryDocKind::User),
            ("contacts_md_full", MemoryDocKind::Contacts),
            ("memory_md_full", MemoryDocKind::Memory),
        ] {
            if let Some(txt) = obj.get(field).and_then(|v| v.as_str()) {
                let trimmed = redact_sensitive_memory(txt).trim().to_string();
                if !trimmed.is_empty() {
                    let bounded: String = trimmed.chars().take(kind.max_chars()).collect();
                    if self.write_doc_checked(kind, &bounded).is_ok() {
                        updated_docs.push(kind.filename());
                    }
                }
            }
        }

        let mut learned_guide_id: Option<String> = None;
        if let Some(lg) = obj.get("learned_guide").and_then(|v| v.as_object()) {
            let slug = lg.get("slug").and_then(|v| v.as_str()).unwrap_or("");
            let name = lg.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let desc = lg.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let body = lg
                .get("body")
                .and_then(|v| v.as_str())
                .map(redact_sensitive_memory)
                .unwrap_or_default();
            let match_terms: Vec<String> = lg
                .get("match")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if !slug.is_empty() && !body.trim().is_empty() {
                if let Ok(meta) =
                    self.guides
                        .upsert_learned_guide(slug, name, &match_terms, desc, &body)
                {
                    learned_guide_id = Some(meta.id);
                }
            }
        }

        let entities = obj
            .get("entities")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let apps = obj
            .get("apps")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let learned_note = obj
            .get("learned_note")
            .and_then(|v| v.as_str())
            .map(redact_sensitive_memory)
            .unwrap_or_default();

        if let Some(mut existing_ep) = self.db.get_memory_episode(task_id) {
            if !entities.is_empty() {
                existing_ep.entities = redact_sensitive_memory(&entities);
            }
            if !apps.is_empty() {
                existing_ep.apps = redact_sensitive_memory(&apps);
            }
            if !learned_note.trim().is_empty() {
                existing_ep.learned_note = clip_one_line(&learned_note, 160);
            }
            self.db.upsert_memory_episode(&existing_ep);
        }

        Ok(json!({
            "updated_docs": updated_docs,
            "learned_guide": learned_guide_id,
        }))
    }
}

/// Decides whether a completed task carries enough signal to justify a background reflection call,
/// skipping trivial 1-2 step scroll/window-switch actions to save tokens.
pub fn should_trigger_reflection(
    instruction: &str,
    steers: &[String],
    step_count: usize,
    had_errors: bool,
) -> bool {
    if !steers.is_empty() || step_count >= 4 || had_errors {
        return true;
    }
    let low = instruction.to_lowercase();
    const SIGNAL_TERMS: &[&str] = &[
        "记住", "记得", "以后", "偏好", "习惯", "默认", "微信", "飞书", "钉钉", "企微", "企业微信",
        "邮箱", "邮件", "发给", "发送给", "转给", "联系", "告诉", "老板", "同事", "客户", "群",
        "老", "总", "哥", "姐", "老师", "wechat", "feishu", "lark", "slack", "email",
    ];
    SIGNAL_TERMS.iter().any(|kw| low.contains(kw))
}

/// Redacts common API keys, Bearer tokens, and explicit password/secret assignments before writing memory.
pub fn redact_sensitive_memory(input: &str) -> String {
    let mut lines_out = Vec::new();
    for line in input.lines() {
        lines_out.push(redact_line_tokens(line));
    }
    lines_out.join("\n")
}

fn redact_line_tokens(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;

    // 1. Redact sk-*, ghp_*, gho_*, github_pat_* token patterns
    while let Some(pos) = find_secret_prefix(rest) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let tok_len = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .map(char::len_utf8)
            .sum::<usize>();
        let token = &after[..tok_len];
        if token.len() >= 16 {
            out.push_str("[REDACTED_KEY]");
        } else {
            out.push_str(token);
        }
        rest = &after[tok_len..];
    }
    out.push_str(rest);

    // 2. Redact Bearer <token>
    if let Some(bpos) = out.to_ascii_lowercase().find("bearer ") {
        let val_start = bpos + 7;
        let tail = &out[val_start..];
        let tok_len = tail
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | ',' | ';'))
            .map(char::len_utf8)
            .sum::<usize>();
        if tok_len >= 12 {
            out.replace_range(val_start..val_start + tok_len, "[REDACTED_TOKEN]");
        }
    }

    // 3. Redact explicit password/secret value assignments (e.g. "密码: xxx", "password=xxx")
    for kw in ["密码", "口令", "password", "passwd", "api_key", "apikey", "secret_key"] {
        if let Some(kpos) = out.to_lowercase().find(kw) {
            let after_kw = kpos + kw.len();
            let tail = &out[after_kw..];
            let sep_trimmed = tail.trim_start_matches(' ');
            if let Some(after_sep) = sep_trimmed
                .strip_prefix(':')
                .or_else(|| sep_trimmed.strip_prefix('：'))
                .or_else(|| sep_trimmed.strip_prefix('='))
                .or_else(|| sep_trimmed.strip_prefix("是"))
                .or_else(|| sep_trimmed.strip_prefix("为"))
            {
                let ws_lead = after_sep.len() - after_sep.trim_start_matches(' ').len();
                let val_slice = &after_sep[ws_lead..];
                let val_len = val_slice
                    .chars()
                    .take_while(|c| {
                        !c.is_whitespace()
                            && !matches!(c, '，' | '。' | '；' | ',' | ';' | ')' | '）')
                    })
                    .map(char::len_utf8)
                    .sum::<usize>();
                if val_len >= 3 && !val_slice[..val_len].starts_with("[REDACTED") {
                    let abs_val_start = out.len() - val_slice.len();
                    out.replace_range(abs_val_start..abs_val_start + val_len, "[已脱敏]");
                }
            }
        }
    }

    out
}

fn find_secret_prefix(s: &str) -> Option<usize> {
    ["sk-", "ghp_", "gho_", "github_pat_", "xoxb-", "xoxp-"]
        .iter()
        .filter_map(|p| s.find(p))
        .min()
}

fn clip_one_line(s: &str, max_chars: usize) -> String {
    let single = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if single.chars().count() <= max_chars {
        single
    } else {
        let prefix: String = single.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

fn format_relative_age(age_secs: f64) -> String {
    let s = age_secs.max(0.0) as u64;
    if s < 60 {
        "刚刚".to_string()
    } else if s < 3600 {
        format!("{}分钟前", s / 60)
    } else {
        let h = s / 3600;
        let m = (s % 3600) / 60;
        if m == 0 {
            format!("{h}小时前")
        } else {
            format!("{h}小时{m}分前")
        }
    }
}

fn format_timestamp_local(ts: f64) -> String {
    let secs = ts as i64;
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => format!("{secs}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn setup_mem() -> (PathBuf, Database, PromptGuideStore, CognitiveMemoryService) {
        let dir = std::env::temp_dir().join(format!("lanbridge_cog_mem_{}", Uuid::new_v4()));
        let db = Database::open(&dir).unwrap();
        let guides = PromptGuideStore::open(&dir);
        let mem = CognitiveMemoryService::new(db.clone(), guides.clone());
        (dir, db, guides, mem)
    }

    #[test]
    fn cjk_fts5_person_search_and_bm25_ranking() {
        let (dir, db, _guides, mem) = setup_mem();
        let now = now_unix_f64();

        db.upsert_memory_episode(&MemoryEpisode {
            task_id: "t1".to_string(),
            instruction: "给微信里的老张发一下变电站报价单".to_string(),
            summary: "已在微信搜索「张伟-采购」并发送报价单.xlsx".to_string(),
            entities: "老张, 张伟-采购".to_string(),
            apps: "WeChat.exe".to_string(),
            learned_note: "老张微信备注是张伟-采购".to_string(),
            status: "completed".to_string(),
            created_at: now - 120.0,
        });
        db.upsert_memory_episode(&MemoryEpisode {
            task_id: "t2".to_string(),
            instruction: "给老李和小张分别同步飞书周报链接".to_string(),
            summary: "已在飞书发送给李文博与张晓".to_string(),
            entities: "老李, 李文博, 小张".to_string(),
            apps: "Feishu.exe".to_string(),
            learned_note: "".to_string(),
            status: "completed".to_string(),
            created_at: now - 60.0,
        });

        // 2-char Chinese bigram "老张" matches t1 cleanly and does NOT match t2 ("老李" + "小张")
        let res_laozhang = mem
            .handle_tool_call(&json!({ "action": "search_history", "query": "老张" }))
            .unwrap()
            .unwrap();
        assert_eq!(res_laozhang["matched"], 1);
        assert_eq!(res_laozhang["episodes"][0]["task_id"], "t1");

        // 3-char Chinese name "李文博" matches t2
        let res_li = mem
            .handle_tool_call(&json!({ "action": "search_history", "query": "李文博" }))
            .unwrap()
            .unwrap();
        assert_eq!(res_li["matched"], 1);
        assert_eq!(res_li["episodes"][0]["task_id"], "t2");

        // Multi-term query "张伟 xlsx" ranks t1 #1
        let res_multi = mem
            .handle_tool_call(&json!({ "action": "search_history", "query": "张伟 xlsx" }))
            .unwrap()
            .unwrap();
        assert_eq!(res_multi["episodes"][0]["task_id"], "t1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_markdown_profiles_enforce_caps_merge_contacts_and_redact_secrets() {
        let (dir, _db, _guides, mem) = setup_mem();

        // Empty startup context costs 0 tokens
        assert_eq!(mem.render_startup_context(), "");

        // Upserting same person twice merges in place rather than duplicating lines
        mem.remember_person("王总", "飞书备注「王明-技术总监」").unwrap();
        mem.remember_person("王总", "飞书「王明-技术总监」，微信「Ming_W」，架构评审汇报人")
            .unwrap();
        let contacts = mem.read_doc(MemoryDocKind::Contacts);
        assert_eq!(contacts.lines().count(), 1);
        assert!(contacts.contains("Ming_W"));

        // Secret redaction strips API keys, Bearer tokens, and explicit password assignments
        mem.remember_fact(
            MemoryDocKind::Memory,
            "测试环境地址 http://127.0.0.1:8080 密码：MySuperSecret99 Key=sk-proj1234567890abcdef token Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        )
        .unwrap();
        let env_doc = mem.read_doc(MemoryDocKind::Memory);
        assert!(!env_doc.contains("MySuperSecret99"));
        assert!(!env_doc.contains("sk-proj1234567890"));
        assert!(!env_doc.contains("eyJhbGciOiJIUzI1Ni"));
        assert!(env_doc.contains("[已脱敏]"));
        assert!(env_doc.contains("[REDACTED_KEY]"));
        assert!(env_doc.contains("[REDACTED_TOKEN]"));

        // Hard character limit rejects oversized writes cleanly
        let oversized = "字".repeat(USER_MD_MAX_CHARS + 50);
        let err = mem
            .write_doc_checked(MemoryDocKind::User, &oversized)
            .unwrap_err();
        assert!(err.contains("超出字符上限"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rolling_six_hour_bridge_includes_recent_and_excludes_stale_episodes() {
        let (dir, db, _guides, mem) = setup_mem();
        let now = now_unix_f64();

        // Stale episode (9 hours ago) -> excluded from startup prompt, still searchable via FTS5
        db.upsert_memory_episode(&MemoryEpisode {
            task_id: "old_9h".to_string(),
            instruction: "整理季度归档文件夹".to_string(),
            summary: "已归档到 D:\\Archive\\Q3".to_string(),
            entities: "".to_string(),
            apps: "explorer.exe".to_string(),
            learned_note: "".to_string(),
            status: "completed".to_string(),
            created_at: now - 9.0 * 3600.0,
        });

        // Recent episode (3 minutes ago) -> included in startup bridge
        db.upsert_memory_episode(&MemoryEpisode {
            task_id: "recent_3m".to_string(),
            instruction: "给飞书陈姐发设计稿压缩包".to_string(),
            summary: "已发送给飞书联系人「陈雪-设计」".to_string(),
            entities: "陈姐(陈雪-设计)".to_string(),
            apps: "Feishu.exe".to_string(),
            learned_note: "".to_string(),
            status: "completed".to_string(),
            created_at: now - 180.0,
        });

        let startup = mem.render_startup_context();
        assert!(startup.contains("陈雪-设计"));
        assert!(!startup.contains("季度归档文件夹"));

        let search_old = db.search_memory_episodes("季度归档", 5);
        assert_eq!(search_old.len(), 1);
        assert_eq!(search_old[0].task_id, "old_9h");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reflection_updates_contacts_episodes_and_isolates_learned_guides() {
        let (dir, db, guides, mem) = setup_mem();

        // Create a user-authored top-level guide that must NEVER be touched by clear_all_learned_data
        fs::write(
            guides.dir().join("my_handwritten.md"),
            "---\nname: 手写专属指南\nmatch: myapp\n---\n手写内容不可删除\n",
        )
        .unwrap();

        mem.record_task_episode_sync(
            "task_ref_1",
            "通过微信给刘哥发一下会议纪要",
            "已在托盘唤醒微信并发送给「刘洋-研发」",
            "completed",
        );

        let simulated_llm_reflection = r#"<think>用户纠正了微信在系统托盘唤醒，且明确了刘哥对应刘洋-研发。</think>
```json
{
  "entities": ["刘哥 (微信: 刘洋-研发)"],
  "apps": ["Weixin.exe"],
  "learned_note": "刘哥对应微信好友「刘洋-研发」，微信常驻托盘需先唤醒",
  "user_md_full": "- 偏好简洁汇报发送结果",
  "contacts_md_full": "- **刘哥**：微信备注「刘洋-研发」，常接收会议纪要",
  "memory_md_full": null,
  "learned_guide": {
    "slug": "wechat-tray-send",
    "name": "微信托盘唤醒与发消息",
    "match": ["微信", "wechat", "weixin.exe"],
    "description": "托盘唤醒与搜索联系人核对会话标题",
    "body": "1. 若 list_windows 未见微信，先检查托盘唤醒。\n2. Ctrl+F 搜索后核对顶部标题再回车发送。"
  }
}
```"#;

        let res = mem
            .apply_reflection_response("task_ref_1", simulated_llm_reflection)
            .unwrap();
        assert_eq!(res["learned_guide"], "learned/wechat-tray-send");

        assert!(mem.read_doc(MemoryDocKind::Contacts).contains("刘洋-研发"));
        assert!(mem.read_doc(MemoryDocKind::User).contains("偏好简洁汇报"));

        // Learned guide is automatically indexed by PromptGuideStore with learned=true
        let all_guides = guides.list();
        let learned = all_guides
            .iter()
            .find(|g| g.id == "learned/wechat-tray-send")
            .expect("learned guide indexed");
        assert!(learned.learned);
        let handwritten = all_guides
            .iter()
            .find(|g| g.id == "my_handwritten")
            .expect("handwritten guide intact");
        assert!(!handwritten.learned);

        // Enriched entity is now searchable via FTS5
        let hits = db.search_memory_episodes("刘洋", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].task_id, "task_ref_1");

        // Clearing learned data wipes learned/* + memory docs + episodes, but preserves handwritten guide!
        let _ = mem.clear_all_learned_data();
        assert_eq!(mem.read_doc(MemoryDocKind::Contacts), "");
        assert_eq!(guides.count_learned_guides(), 0);
        assert!(guides.read("my_handwritten").is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
