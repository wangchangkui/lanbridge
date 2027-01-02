use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use skyshot_engine::gate::Gate;
use skyshot_engine::safety::Verdict;
use uuid::Uuid;

use crate::ai_guides::{PromptGuide, PromptGuideStore, PromptGuidesSummary};
use crate::ai_mcp::{McpManager, McpPublicSummary};
use crate::ai_memory::{
    should_trigger_reflection, CognitiveMemoryService, CognitiveMemorySummary,
};
use crate::codex_auth::CodexAuthService;
use crate::db::Database;
use crate::events::EventBus;
use crate::native_cu::{
    anthropic_tools, embedded_bundle_size_bytes, helpers_supported, openai_tools, overlay_enabled,
    summarize_text, system_instructions, MemoryStore, NativeCuSession, ToolOutput,
};
use crate::remote::RemoteDesktopService;

pub const AI_CONFIG_DB_KEY: &str = "ai_harness_config_v1";
pub const AI_PERMISSION_DB_KEY: &str = "ai_operation_permission_v1";
pub const AI_SYSTEM_PROMPT_DB_KEY: &str = "ai_system_prompt_v1";
const SYSTEM_PROMPT_UNSET_SENTINEL: &str = "__LANBRIDGE_UNSET__";
const MAX_SYSTEM_PROMPT_CHARS: usize = 4000;
const MAX_LOADED_GUIDES: usize = 6;
const MAX_LOADED_GUIDES_CHARS: usize = 12_000;
pub const DEFAULT_AI_SYSTEM_PROMPT: &str = r#"执行桌面任务时请优先遵循以下高效习惯：
1. 先查专属提示词：开始任务或切换到新软件/网页时，若上下文提供了「可用的软件/页面提示词」清单且存在匹配条目，先调用 `guides`（`action: "read"`）读取并记住其要点，再执行操作；清单为空或无匹配项时无需调用。指南仅供先验参考，若与当前界面版本不符，以实际观察为准。
2. 复用已运行软件，避免重复启动：需要操作某个应用时，先用 `list_windows` 检查是否已在运行；若窗口未显示，优先查看底部任务栏图标以及右下角系统托盘/隐藏图标区（`^`）中是否有对应图标可点击唤醒，不要动辄重新启动。
3. 善用当前平台快捷键：Windows 优先考虑 `Alt+Tab`（切换窗口）、`Win+D`（显示桌面）、`Win+S`（搜索）、`Ctrl+L` / `Alt+D`（浏览器地址栏）、`Ctrl+T` / `Ctrl+W` / `Ctrl+F`（标签页与页内查找）、`Ctrl+C/V/A`、`Alt+F4`、`Esc`；macOS 对应使用 `Cmd` 组合键。
4. 先观察再行动，减少盲点：点击或输入前先确认目标窗口已聚焦；文本或控件能定位时优先用 `ui_tree`/`find`/`click_text`，界面加载或游戏/应用启动时耐心等待页面稳定后再判断失败。
5. 失败立即换思路：同一操作未生效时先核对窗口状态或弹窗遮挡（例如登录框、更新提示、托盘最小化），不要原样重复点击或重复搜索。
6. 谨慎与可验证：涉及删除、付款、退出未保存文档或修改系统关键设置前先确认意图；完成每一步后核对画面或文本结果，再向用户简洁汇报实际看到的结论。"#;
pub const ENGINE_NAME: &str = "native-cu";

pub fn compose_initial_task_prompt(custom_prompt: &str, instruction: &str) -> String {
    let cp = custom_prompt.trim();
    if cp.is_empty() {
        instruction.to_string()
    } else {
        format!("【系统提示词】\n{cp}\n\n【任务目标】\n{instruction}")
    }
}

fn compose_system_prompt(
    base: &str,
    cognitive_memory: &str,
    mcp_context: &str,
    guide_index: &str,
    loaded_guides: &str,
    ledger: &str,
) -> String {
    let mut sections = vec![base];
    for extra in [
        cognitive_memory,
        mcp_context,
        guide_index,
        loaded_guides,
        ledger,
    ] {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            sections.push(trimmed);
        }
    }
    sections.join("\n\n")
}

/// 0 means unlimited turns: the AI decides when the task is complete (user can stop anytime).
const MAX_STEPS: usize = 0;
const MAX_IMAGES_IN_HISTORY: usize = 2;
const MAX_TOOL_TEXT_CHARS: usize = 16_000;
const COMPACT_AFTER_MESSAGES: usize = 14;
const COMPACT_TEXT_KEEP_CHARS: usize = 260;

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

/// Process-wide physical mouse-yield & double-Esc emergency-stop hook bridge.
struct GlobalHookBridge {
    gate: Arc<Gate>,
    active_service: Mutex<Option<Weak<AiAgentInner>>>,
}

fn global_hook_bridge() -> &'static Arc<GlobalHookBridge> {
    static BRIDGE: OnceLock<Arc<GlobalHookBridge>> = OnceLock::new();
    BRIDGE.get_or_init(|| {
        let gate = Arc::new(Gate::default());
        let bridge = Arc::new(GlobalHookBridge {
            gate: gate.clone(),
            active_service: Mutex::new(None),
        });
        let b2 = bridge.clone();
        skyshot_engine::hooks::install(gate, move || {
            let target = b2
                .active_service
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|w| w.upgrade()));
            if let Some(inner) = target {
                let svc = AiAgentService { inner };
                let _ = svc.stop_task("检测到连按两次 Esc，已紧急停止并交还键鼠控制权");
            }
        });
        bridge
    })
}

pub fn is_local_or_lan_url(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".local") || h.ends_with(".ts.net") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
            }
            IpAddr::V6(v6) => v6.is_loopback(),
        };
    }
    false
}

fn mask_secret(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.len() <= 8 {
        return "*".repeat(s.len());
    }
    format!("{}••••{}", &s[..4], &s[s.len() - 4..])
}

fn is_masked_or_keep(submitted: Option<&str>, prev: &str) -> bool {
    let Some(val) = submitted else {
        return true;
    };
    let s = val.trim();
    if s.is_empty() && !prev.is_empty() {
        return true;
    }
    s.contains("••••") || s == mask_secret(prev)
}

fn same_url_authority(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return a.is_empty() && b.is_empty();
    }
    let (Ok(ua), Ok(ub)) = (reqwest::Url::parse(a), reqwest::Url::parse(b)) else {
        return false;
    };
    ua.scheme().eq_ignore_ascii_case(ub.scheme())
        && ua.host_str().map(|s| s.to_ascii_lowercase())
            == ub.host_str().map(|s| s.to_ascii_lowercase())
        && ua.port_or_known_default() == ub.port_or_known_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiProfile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_proto")]
    pub protocol: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub codex_account: String,
    #[serde(default = "default_coord_mode")]
    pub coord_mode: String,
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
}

fn default_proto() -> String {
    "openai_chat".to_string()
}

fn default_coord_mode() -> String {
    "auto".to_string()
}

fn default_reasoning_effort() -> String {
    "auto".to_string()
}

pub fn normalize_reasoning_effort(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "disabled" | "false" => "off",
        "low" | "minimal" => "low",
        "medium" => "medium",
        "high" | "xhigh" | "max" => "high",
        _ => "auto",
    }
}

fn effective_effort_level(effort: &str) -> &'static str {
    match normalize_reasoning_effort(effort) {
        "low" => "low",
        "high" => "high",
        _ => "medium",
    }
}

fn anthropic_thinking_budget(effort: &str) -> u64 {
    match normalize_reasoning_effort(effort) {
        "low" => 2048,
        "high" => 12288,
        _ => 6144,
    }
}

fn model_omits_temperature_when_thinking(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("/o1")
        || m.contains("/o3")
        || m.contains("/o4")
        || m.starts_with("gpt-5")
        || m.contains("/gpt-5")
        || m.contains("reasoner")
}

fn candidate_oai_thinking_styles(
    base_url: &str,
    model: &str,
    cached: Option<&str>,
) -> Vec<&'static str> {
    if let Some(c) = cached {
        return if c == "plain" {
            vec!["plain"]
        } else {
            vec![
                match c {
                    "reasoning_effort" => "reasoning_effort",
                    "deepseek_thinking" => "deepseek_thinking",
                    "enable_thinking" => "enable_thinking",
                    "chat_template_thinking" => "chat_template_thinking",
                    _ => "plain",
                },
                "plain",
            ]
        };
    }
    let m = model.to_ascii_lowercase();
    let u = base_url.to_ascii_lowercase();
    if (m.contains("qwen") || m.contains("qwq")) && is_local_or_lan_url(base_url) {
        vec![
            "chat_template_thinking",
            "enable_thinking",
            "reasoning_effort",
            "plain",
        ]
    } else if m.contains("qwen") || m.contains("qwq") {
        vec!["enable_thinking", "reasoning_effort", "plain"]
    } else if (m.contains("deepseek") || m.contains("glm"))
        && (u.contains("deepseek.com") || u.contains("bigmodel.cn"))
    {
        vec!["deepseek_thinking", "reasoning_effort", "plain"]
    } else {
        vec![
            "reasoning_effort",
            "deepseek_thinking",
            "enable_thinking",
            "plain",
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawAiConfig {
    #[serde(default)]
    active_profile_id: String,
    #[serde(default)]
    profiles: Vec<AiProfile>,
}

impl Default for RawAiConfig {
    fn default() -> Self {
        let p = AiProfile {
            id: "prof_default".to_string(),
            name: "OpenAI Compatible".to_string(),
            protocol: "openai_chat".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4o-mini".to_string(),
            api_key: String::new(),
            codex_account: String::new(),
            coord_mode: "auto".to_string(),
            reasoning_effort: "auto".to_string(),
        };
        Self {
            active_profile_id: p.id.clone(),
            profiles: vec![p],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct StepEntry {
    step: usize,
    text: String,
    action: String,
    kind: String,
    ts: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct TokenUsage {
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
}

impl TokenUsage {
    fn from_openai(resp: &Value) -> Option<Self> {
        let u = resp.get("usage")?;
        let input_tokens = u
            .get("prompt_tokens")
            .or_else(|| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = u
            .get("completion_tokens")
            .or_else(|| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let raw_total = u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let total_tokens = if raw_total > 0 {
            raw_total
        } else {
            input_tokens.saturating_add(output_tokens)
        };
        if input_tokens == 0 && output_tokens == 0 && total_tokens == 0 {
            None
        } else {
            Some(Self {
                input_tokens,
                output_tokens,
                total_tokens,
            })
        }
    }

    fn from_anthropic(resp: &Value) -> Option<Self> {
        let u = resp.get("usage")?;
        let base_in = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cache_create = u
            .get("cache_creation_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_read = u
            .get("cache_read_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let input_tokens = base_in
            .saturating_add(cache_create)
            .saturating_add(cache_read);
        let output_tokens = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let total_tokens = input_tokens.saturating_add(output_tokens);
        if total_tokens == 0 {
            None
        } else {
            Some(Self {
                input_tokens,
                output_tokens,
                total_tokens,
            })
        }
    }
}

fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_token_summary_line(input: u64, output: u64, total: u64, reported: bool) -> String {
    if reported || total > 0 {
        let eff_total = if total > 0 {
            total
        } else {
            input.saturating_add(output)
        };
        format!(
            "本次消耗 Token：{}（输入 {} · 输出 {}）",
            fmt_count(eff_total),
            fmt_count(input),
            fmt_count(output)
        )
    } else {
        "本次消耗 Token：接口未返回用量".to_string()
    }
}

#[derive(Debug, Clone, Serialize)]
struct TaskState {
    task_id: String,
    instruction: String,
    state: String,
    active: bool,
    step: usize,
    max_steps: usize,
    engine: String,
    model: String,
    thought: String,
    tool_calls: usize,
    screenshots: usize,
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
    token_usage_reported: bool,
    elapsed_ms: u64,
    summary: String,
    error: String,
    allow_all: bool,
    logs: Vec<StepEntry>,
    steps_log: Vec<StepEntry>,
    frames: HashMap<String, Value>,
    model_log: Vec<Value>,
    messages: Vec<Value>,
    plan: Vec<PlanItem>,
    updated_at: f64,
    monitor_id: i64,
    pending_confirm: Option<Value>,
    confirm_id: String,
    confirm_question: String,
}

impl Default for TaskState {
    fn default() -> Self {
        Self {
            task_id: String::new(),
            instruction: String::new(),
            state: "idle".to_string(),
            active: false,
            step: 0,
            max_steps: MAX_STEPS,
            engine: ENGINE_NAME.to_string(),
            model: String::new(),
            thought: String::new(),
            tool_calls: 0,
            screenshots: 0,
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            token_usage_reported: false,
            elapsed_ms: 0,
            summary: String::new(),
            error: String::new(),
            allow_all: false,
            logs: Vec::new(),
            steps_log: Vec::new(),
            frames: HashMap::new(),
            model_log: Vec::new(),
            messages: Vec::new(),
            plan: Vec::new(),
            updated_at: now_f64(),
            monitor_id: 0,
            pending_confirm: None,
            confirm_id: String::new(),
            confirm_question: String::new(),
        }
    }
}

struct AiAgentInner {
    db: Database,
    bus: EventBus,
    codex: CodexAuthService,
    guides: PromptGuideStore,
    mcp: McpManager,
    ai_memory: CognitiveMemoryService,
    http: reqwest::Client,
    thinking_caps: Mutex<HashMap<String, String>>,
    state: Mutex<TaskState>,
    frames: Mutex<HashMap<String, Vec<u8>>>,
    stop_flag: AtomicBool,
    pause_flag: AtomicBool,
    gate: Arc<Gate>,
    steer_queue: Mutex<VecDeque<String>>,
    confirm_tx: Mutex<Option<tokio::sync::oneshot::Sender<bool>>>,
}

#[derive(Clone)]
pub struct AiAgentService {
    inner: Arc<AiAgentInner>,
}

pub fn extract_json_object(raw: &str) -> Result<Value, String> {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return Err("AI 未返回任何内容".to_string());
    }
    while let (Some(a), Some(b)) = (s.find("<think>"), s.find("</think>")) {
        if b > a {
            s.replace_range(a..b + "</think>".len(), "");
        } else {
            break;
        }
    }
    let s = s.trim();
    if let Some(start) = s.find("```") {
        let rest = &s[start + 3..];
        let rest = rest.strip_prefix("json").unwrap_or(rest);
        if let Some(end) = rest.find("```") {
            let inner = rest[..end].trim();
            if let Ok(v) = serde_json::from_str::<Value>(inner) {
                if v.is_object() {
                    return Ok(v);
                }
            }
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        if v.is_object() {
            return Ok(v);
        }
    }
    if let (Some(a), Some(b)) = (s.find('{'), s.rfind('}')) {
        if b > a {
            let v: Value = serde_json::from_str(&s[a..=b])
                .map_err(|_| "AI 返回的内容不是合法 JSON，请重试".to_string())?;
            if v.is_object() {
                return Ok(v);
            }
        }
    }
    Err("AI 返回的内容不是合法 JSON，请重试".to_string())
}

impl AiAgentService {
    pub fn new(db: Database, remote: RemoteDesktopService, bus: EventBus) -> Self {
        let _ = remote;
        let codex = CodexAuthService::new(&db.data_dir);
        let guides = PromptGuideStore::open(&db.data_dir);
        let mcp = McpManager::open(&db.data_dir);
        let ai_memory = CognitiveMemoryService::new(db.clone(), guides.clone());
        let allow_all = db.get_kv(AI_PERMISSION_DB_KEY, "ask") == "all";
        let mut init = TaskState::default();
        init.allow_all = allow_all;
        let hook_bridge = global_hook_bridge();
        let inner = Arc::new(AiAgentInner {
            db,
            bus,
            codex,
            guides,
            mcp,
            ai_memory,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
            thinking_caps: Mutex::new(HashMap::new()),
            state: Mutex::new(init),
            frames: Mutex::new(HashMap::new()),
            stop_flag: AtomicBool::new(false),
            pause_flag: AtomicBool::new(false),
            gate: hook_bridge.gate.clone(),
            steer_queue: Mutex::new(VecDeque::new()),
            confirm_tx: Mutex::new(None),
        });
        Self { inner }
    }

    pub fn shutdown_background(&self) {
        let mcp = self.inner.mcp.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                mcp.shutdown_all().await;
            });
        } else if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(mcp.shutdown_all());
        }
    }

    pub fn codex_auth(&self) -> &CodexAuthService {
        &self.inner.codex
    }

    pub fn guides_summary(&self) -> PromptGuidesSummary {
        self.inner.guides.summary()
    }

    pub fn read_guide_detail(&self, id: &str) -> Result<PromptGuide, String> {
        self.inner.guides.read(id)
    }

    pub fn delete_learned_guide(&self, id: &str) -> Result<Value, String> {
        self.inner.guides.delete_learned_guide(id)?;
        let cfg = self.get_public_config();
        self.inner.bus.publish("ai_config_updated", &cfg);
        Ok(json!({
            "ok": true,
            "guides": self.inner.guides.summary(),
            "memory": self.inner.ai_memory.summary(),
        }))
    }

    pub fn open_guides_dir(&self) -> Result<(), String> {
        self.inner.guides.open_dir_in_os()
    }

    pub fn open_skills_dir(&self) -> Result<(), String> {
        self.inner.guides.open_skills_dir_in_os()
    }

    pub fn mcp_summary(&self) -> McpPublicSummary {
        self.inner.mcp.summary()
    }

    pub fn open_mcp_dir(&self) -> Result<(), String> {
        self.inner.mcp.open_dir_in_os()
    }

    pub fn get_mcp_raw_json(&self) -> String {
        self.inner.mcp.get_raw_config_json()
    }

    pub async fn save_mcp_raw_json(&self, raw: &str) -> Result<McpPublicSummary, String> {
        let res = self.inner.mcp.save_raw_config_and_reload(raw).await?;
        self.inner
            .bus
            .publish("ai_config_updated", &self.get_public_config());
        Ok(res)
    }

    pub async fn reload_mcp(&self) -> McpPublicSummary {
        let res = self.inner.mcp.reload_all().await;
        self.inner
            .bus
            .publish("ai_config_updated", &self.get_public_config());
        res
    }

    pub fn memory_summary(&self) -> CognitiveMemorySummary {
        self.inner.ai_memory.summary()
    }

    pub fn open_memory_dir(&self) -> Result<(), String> {
        self.inner.ai_memory.open_dir_in_os()
    }

    pub fn clear_learned_memory(&self) -> Value {
        let res = self.inner.ai_memory.clear_all_learned_data();
        self.inner
            .bus
            .publish("ai_config_updated", &self.get_public_config());
        res
    }

    fn load_raw_config(&self) -> RawAiConfig {
        let raw = self.inner.db.get_kv(AI_CONFIG_DB_KEY, "");
        if raw.trim().is_empty() {
            return RawAiConfig::default();
        }
        serde_json::from_str::<RawAiConfig>(&raw).unwrap_or_default()
    }

    fn save_raw_config(&self, cfg: &RawAiConfig) {
        if let Ok(json) = serde_json::to_string(cfg) {
            self.inner.db.set_kv(AI_CONFIG_DB_KEY, &json);
        }
    }

    pub fn get_active_profile(&self) -> AiProfile {
        let cfg = self.load_raw_config();
        cfg.profiles
            .iter()
            .find(|p| p.id == cfg.active_profile_id)
            .cloned()
            .or_else(|| cfg.profiles.first().cloned())
            .unwrap_or_else(|| RawAiConfig::default().profiles.remove(0))
    }

    fn profile_for_request(&self, id: Option<&str>) -> Option<AiProfile> {
        let cfg = self.load_raw_config();
        match id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(target_id) => cfg.profiles.into_iter().find(|p| p.id == target_id),
            None => cfg
                .profiles
                .iter()
                .find(|p| p.id == cfg.active_profile_id)
                .cloned()
                .or_else(|| cfg.profiles.into_iter().next()),
        }
    }

    pub fn get_system_prompt(&self) -> String {
        let raw = self
            .inner
            .db
            .get_kv(AI_SYSTEM_PROMPT_DB_KEY, SYSTEM_PROMPT_UNSET_SENTINEL);
        if raw == SYSTEM_PROMPT_UNSET_SENTINEL {
            DEFAULT_AI_SYSTEM_PROMPT.to_string()
        } else {
            raw.trim().to_string()
        }
    }

    pub fn get_public_config(&self) -> Value {
        let cfg = self.load_raw_config();
        let sys_prompt = self.get_system_prompt();
        let profiles: Vec<Value> = cfg
            .profiles
            .iter()
            .map(|p| {
                let proto = normalize_protocol(&p.protocol);
                let label = if p.name.trim().is_empty() {
                    if p.model.is_empty() {
                        proto.to_string()
                    } else {
                        p.model.clone()
                    }
                } else {
                    p.name.clone()
                };
                json!({
                    "id": p.id,
                    "name": label,
                    "protocol": proto,
                    "base_url": p.base_url,
                    "model": p.model,
                    "coord_mode": p.coord_mode,
                    "reasoning_effort": normalize_reasoning_effort(&p.reasoning_effort),
                    "codex_account": p.codex_account,
                    "api_key_masked": mask_secret(&p.api_key),
                    "has_key": !p.api_key.trim().is_empty(),
                })
            })
            .collect();
        json!({
            "active_profile_id": cfg.active_profile_id,
            "profiles": profiles,
            "codex_accounts": self.inner.codex.list_accounts(),
            "system_prompt": sys_prompt,
            "default_system_prompt": DEFAULT_AI_SYSTEM_PROMPT,
            "guides": self.inner.guides.summary(),
            "mcp": self.inner.mcp.summary(),
            "memory": self.inner.ai_memory.summary(),
        })
    }

    pub fn update_config(&self, payload: &Value) -> Result<Value, String> {
        let existing = self.load_raw_config();
        let old_keys: HashMap<String, String> = existing
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.api_key.clone()))
            .collect();
        let old_codex: HashMap<String, String> = existing
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.codex_account.clone()))
            .collect();

        let old_effort: HashMap<String, String> = existing
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.reasoning_effort.clone()))
            .collect();

        let mut next = existing.clone();
        if let Some(arr) = payload.get("profiles").and_then(|v| v.as_array()) {
            let mut list = Vec::new();
            for item in arr {
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|| format!("prof_{}", &Uuid::new_v4().simple().to_string()[..8]));
                let prev_key = old_keys.get(&id).map(|s| s.as_str()).unwrap_or("");
                let submitted = item.get("api_key").and_then(|v| v.as_str());
                let api_key = if is_masked_or_keep(submitted, prev_key) {
                    prev_key.to_string()
                } else {
                    submitted.unwrap_or("").trim().to_string()
                };
                let proto = normalize_protocol(
                    item.get("protocol")
                        .and_then(|v| v.as_str())
                        .unwrap_or("openai_chat"),
                )
                .to_string();
                let codex_account = item
                    .get("codex_account")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|| old_codex.get(&id).cloned().unwrap_or_default());
                let base_url = item
                    .get("base_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('/')
                    .to_string();
                let model = item
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(120)
                    .collect();
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let coord_mode = item
                    .get("coord_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("auto")
                    .to_string();
                let reasoning_effort = item
                    .get("reasoning_effort")
                    .and_then(|v| v.as_str())
                    .map(normalize_reasoning_effort)
                    .map(String::from)
                    .unwrap_or_else(|| {
                        old_effort
                            .get(&id)
                            .map(|s| normalize_reasoning_effort(s).to_string())
                            .unwrap_or_else(default_reasoning_effort)
                    });

                list.push(AiProfile {
                    id,
                    name,
                    protocol: proto,
                    base_url,
                    model,
                    api_key,
                    codex_account,
                    coord_mode,
                    reasoning_effort,
                });
            }
            if !list.is_empty() {
                next.profiles = list;
            }
        }
        if let Some(active) = payload.get("active_profile_id").and_then(|v| v.as_str()) {
            let trimmed = active.trim();
            if next.profiles.iter().any(|p| p.id == trimmed) {
                next.active_profile_id = trimmed.to_string();
            }
        }
        if !next
            .profiles
            .iter()
            .any(|p| p.id == next.active_profile_id)
        {
            if let Some(first) = next.profiles.first() {
                next.active_profile_id = first.id.clone();
            }
        }
        if let Some(sp) = payload.get("system_prompt").and_then(|v| v.as_str()) {
            let trimmed: String = sp.trim().chars().take(MAX_SYSTEM_PROMPT_CHARS).collect();
            self.inner.db.set_kv(AI_SYSTEM_PROMPT_DB_KEY, &trimmed);
        }
        if let Some(mem_on) = payload.get("memory_enabled").and_then(|v| v.as_bool()) {
            self.inner.ai_memory.set_memory_enabled(mem_on);
        }
        if let Some(learn_on) = payload.get("auto_learn_enabled").and_then(|v| v.as_bool()) {
            self.inner.ai_memory.set_auto_learn_enabled(learn_on);
        }
        self.save_raw_config(&next);
        Ok(self.get_public_config())
    }

    pub fn get_status(&self) -> Value {
        let guard = self.inner.state.lock().unwrap();
        serde_json::to_value(&*guard).unwrap_or_default()
    }

    pub fn is_active(&self) -> bool {
        let guard = self.inner.state.lock().unwrap();
        guard.active
    }

    pub fn get_capabilities(&self) -> Value {
        let supported = helpers_supported();
        json!({
            "computer_use": supported,
            "native_screen_capture": supported,
            "native_input": supported,
            "protocols": ["openai_chat", "anthropic", "openai_codex"],
            "voice_transcription": true,
            "engine": ENGINE_NAME,
            "requires_node": false,
            "yield_on_mouse": true,
            "embedded_helpers_bytes": embedded_bundle_size_bytes(),
            "overlay_enabled": overlay_enabled(),
            "primary_model": self.get_active_profile().model,
        })
    }

    pub fn get_frame(
        &self,
        task_id: &str,
        step: usize,
        kind: &str,
        revision: usize,
    ) -> Option<Vec<u8>> {
        let fm = self.inner.frames.lock().unwrap();
        let key = format!("{task_id}:{step}:{kind}:{revision}");
        if let Some(b) = fm.get(&key) {
            return Some(b.clone());
        }
        if kind == "screen" {
            let fallback = format!("{task_id}:{step}:before:{revision}");
            return fm.get(&fallback).cloned();
        }
        None
    }

    pub async fn call_text_model(
        &self,
        sys_prompt: &str,
        user_prompt: &str,
        jpeg_bytes: Option<&[u8]>,
    ) -> Result<String, String> {
        let prof = self.get_active_profile();
        if prof.protocol == "openai_codex" {
            if prof.codex_account.trim().is_empty() {
                return Err("请先在桌面端「AI 操控」中登录并选择 Codex 账号".to_string());
            }
            if prof.model.trim().is_empty() {
                return Err("请先拉取并选择 Codex 模型名称".to_string());
            }
            let mut content = vec![json!({ "type": "input_text", "text": user_prompt })];
            if let Some(jpeg) = jpeg_bytes {
                let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
                content.push(json!({
                    "type": "input_image",
                    "image_url": format!("data:image/jpeg;base64,{b64}")
                }));
            }
            let body = json!({
                "model": prof.model,
                "instructions": sys_prompt,
                "input": [{ "role": "user", "content": content }],
            });
            let res = self
                .inner
                .codex
                .call_responses(&prof.codex_account, &body)
                .await?;
            return Ok(res.text);
        }
        if prof.base_url.is_empty() || prof.model.is_empty() {
            return Err("请先在桌面端「设置 → AI 模型」中填写 Base URL 和模型名称".to_string());
        }
        if !is_local_or_lan_url(&prof.base_url) && prof.api_key.trim().is_empty() {
            return Err(format!("模型「{}」尚未填写 API Key", prof.model));
        }

        if prof.protocol == "anthropic" {
            let url = format!("{}/messages", prof.base_url.trim_end_matches('/'));
            let mut content = Vec::new();
            if let Some(jpeg) = jpeg_bytes {
                content.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/jpeg",
                        "data": base64::engine::general_purpose::STANDARD.encode(jpeg),
                    }
                }));
            }
            content.push(json!({ "type": "text", "text": user_prompt }));
            let mut req = self
                .inner
                .http
                .post(url)
                .header("anthropic-version", "2023-06-01")
                .header("User-Agent", "LanBridge-Rust/2.0")
                .json(&json!({
                    "model": prof.model,
                    "max_tokens": 1024,
                    "temperature": 0.1,
                    "system": sys_prompt,
                    "messages": [{ "role": "user", "content": content }],
                }));
            if !prof.api_key.is_empty() {
                req = req.header("x-api-key", &prof.api_key);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("请求 Anthropic 接口失败: {e}"))?;
            let status = resp.status();
            let v: Value = resp
                .json()
                .await
                .map_err(|e| format!("解析 Anthropic 响应失败: {e}"))?;
            if !status.is_success() {
                return Err(format!("Anthropic 接口错误 ({status}): {v}"));
            }
            let text = v
                .get("content")
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            return Ok(text);
        }

        let url = format!("{}/chat/completions", prof.base_url.trim_end_matches('/'));
        let user_content = if let Some(jpeg) = jpeg_bytes {
            let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
            json!([
                { "type": "text", "text": user_prompt },
                { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{b64}") } }
            ])
        } else {
            json!(user_prompt)
        };
        let mut req = self
            .inner
            .http
            .post(url)
            .header("User-Agent", "LanBridge-Rust/2.0")
            .json(&json!({
                "model": prof.model,
                "temperature": 0.1,
                "max_tokens": 1024,
                "messages": [
                    { "role": "system", "content": sys_prompt },
                    { "role": "user", "content": user_content },
                ]
            }));
        if !prof.api_key.is_empty() {
            req = req.bearer_auth(&prof.api_key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("请求 OpenAI 兼容接口失败: {e}"))?;
        let status = resp.status();
        let v: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析模型响应失败: {e}"))?;
        if !status.is_success() {
            return Err(format!("模型接口错误 ({status}): {v}"));
        }
        let text = v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        Ok(text)
    }

    pub async fn list_provider_models(&self, payload: &Value) -> Result<Vec<String>, String> {
        let orig = self.profile_for_request(payload.get("id").and_then(|v| v.as_str()));
        let prev_key = orig.as_ref().map(|p| p.api_key.as_str()).unwrap_or("");
        let prev_base = orig.as_ref().map(|p| p.base_url.as_str()).unwrap_or("");
        let prev_codex = orig.as_ref().map(|p| p.codex_account.as_str()).unwrap_or("");
        let proto = normalize_protocol(
            payload
                .get("protocol")
                .and_then(|v| v.as_str())
                .unwrap_or("openai_chat"),
        );
        if proto == "openai_codex" {
            let acct = payload
                .get("codex_account")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(prev_codex)
                .trim();
            if acct.is_empty() {
                return Err("请先点击「Codex 登录」并选择账号".to_string());
            }
            return self.inner.codex.fetch_models(acct).await;
        }
        let base_url = payload
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
        let submitted_key = payload.get("api_key").and_then(|v| v.as_str());
        let api_key = if is_masked_or_keep(submitted_key, prev_key) {
            if !same_url_authority(base_url, prev_base) {
                return Err("更换服务商地址后，请重新输入对应的 API Key".to_string());
            }
            prev_key.to_string()
        } else {
            submitted_key.unwrap_or("").trim().to_string()
        };
        if base_url.is_empty() {
            return Err("请先填写 Base URL".to_string());
        }
        let url = format!("{base_url}/models");
        let mut req = self.inner.http.get(url).timeout(Duration::from_secs(10));
        if !api_key.is_empty() {
            req = req.bearer_auth(&api_key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("无法获取模型列表: {e}"))?;
        let v: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析模型列表失败: {e}"))?;
        let ids: Vec<String> = v["data"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(|s| s.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        Ok(ids)
    }

    pub async fn test_profile_connection(&self, payload: &Value) -> Result<Value, String> {
        let orig = self.profile_for_request(payload.get("id").and_then(|v| v.as_str()));
        let prev_key = orig.as_ref().map(|p| p.api_key.as_str()).unwrap_or("");
        let prev_codex = orig.as_ref().map(|p| p.codex_account.as_str()).unwrap_or("");
        let prev_proto = orig
            .as_ref()
            .map(|p| p.protocol.as_str())
            .unwrap_or("openai_chat");
        let prev_model = orig.as_ref().map(|p| p.model.as_str()).unwrap_or("");
        let prev_base = orig.as_ref().map(|p| p.base_url.as_str()).unwrap_or("");
        let proto = normalize_protocol(
            payload
                .get("protocol")
                .and_then(|v| v.as_str())
                .unwrap_or(prev_proto),
        );
        let model = payload
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(prev_model)
            .trim();
        if proto == "openai_codex" {
            let acct = payload
                .get("codex_account")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(prev_codex)
                .trim();
            if acct.is_empty() {
                return Err("请先点击「Codex 登录」并选择账号".to_string());
            }
            if model.is_empty() {
                return Err("请先拉取并选择模型名称".to_string());
            }
            let t0 = std::time::Instant::now();
            let body = json!({
                "model": model,
                "instructions": "Reply OK",
                "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "Reply OK" }] }],
            });
            let _ = self.inner.codex.call_responses(acct, &body).await?;
            return Ok(json!({ "ok": true, "latency_ms": t0.elapsed().as_millis(), "model": model }));
        }
        let base_url = payload
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or(prev_base)
            .trim()
            .trim_end_matches('/');
        let submitted_key = payload.get("api_key").and_then(|v| v.as_str());
        let api_key = if is_masked_or_keep(submitted_key, prev_key) {
            if !same_url_authority(base_url, prev_base) {
                return Err("更换服务商地址后，请重新输入对应的 API Key".to_string());
            }
            prev_key.to_string()
        } else {
            submitted_key.unwrap_or("").trim().to_string()
        };
        if base_url.is_empty() || model.is_empty() {
            return Err("请填写 Base URL 和模型名称".to_string());
        }
        let t0 = std::time::Instant::now();
        let url = if proto == "anthropic" {
            format!("{base_url}/messages")
        } else {
            format!("{base_url}/chat/completions")
        };
        let mut req = if proto == "anthropic" {
            self.inner
                .http
                .post(url)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": 16,
                    "messages": [{ "role": "user", "content": "Reply OK" }],
                }))
        } else {
            self.inner.http.post(url).json(&json!({
                "model": model,
                "max_tokens": 16,
                "messages": [{ "role": "user", "content": "Reply OK" }],
            }))
        };
        if !api_key.is_empty() {
            req = if proto == "anthropic" {
                req.header("x-api-key", &api_key)
            } else {
                req.bearer_auth(&api_key)
            };
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("连接测试失败: {e}"))?;
        let status = resp.status();
        let ms = t0.elapsed().as_millis();
        if !status.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("接口返回 {status}: {txt}"));
        }
        Ok(json!({ "ok": true, "latency_ms": ms, "model": model }))
    }

    pub async fn transcribe_audio(
        &self,
        audio_bytes: Vec<u8>,
        filename: &str,
        mime_type: &str,
    ) -> Result<String, String> {
        let prof = self.get_active_profile();
        if prof.base_url.is_empty() {
            return Err("请先配置 OpenAI 兼容模型地址以支持语音转文字".to_string());
        }
        let url = format!("{}/audio/transcriptions", prof.base_url.trim_end_matches('/'));
        let part = reqwest::multipart::Part::bytes(audio_bytes)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .map_err(|e| e.to_string())?;
        let form = reqwest::multipart::Form::new()
            .text("model", "whisper-1")
            .part("file", part);
        let mut req = self.inner.http.post(url).multipart(form);
        if !prof.api_key.is_empty() {
            req = req.bearer_auth(&prof.api_key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("语音转文字请求失败: {e}"))?;
        let status = resp.status();
        let v: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析转写结果失败: {e}"))?;
        if !status.is_success() {
            return Err(format!("转写接口错误 ({status}): {v}"));
        }
        Ok(v["text"].as_str().unwrap_or("").trim().to_string())
    }

    pub fn set_permission(&self, allow_all: bool) {
        self.inner
            .db
            .set_kv(AI_PERMISSION_DB_KEY, if allow_all { "all" } else { "ask" });
        {
            let mut guard = self.inner.state.lock().unwrap();
            guard.allow_all = allow_all;
            guard.updated_at = now_f64();
            if allow_all && guard.active && guard.state == "waiting_confirm" {
                guard.pending_confirm = None;
                guard.confirm_id.clear();
                guard.confirm_question.clear();
                guard.state = "acting".to_string();
            }
        }
        if allow_all {
            if let Some(tx) = self.inner.confirm_tx.lock().unwrap().take() {
                let _ = tx.send(true);
            }
        }
        let snap = self.get_status();
        self.inner.bus.publish("ai_task_update", &snap);
    }

    /// Responds to a `waiting_confirm` sensitive action prompt (`POST /api/ai/confirm`).
    pub fn confirm_task(&self, approved: bool) -> Value {
        let had_tx = if let Some(tx) = self.inner.confirm_tx.lock().unwrap().take() {
            let _ = tx.send(approved);
            true
        } else {
            false
        };
        if had_tx {
            let mut g = self.inner.state.lock().unwrap();
            g.pending_confirm = None;
            g.confirm_id.clear();
            g.confirm_question.clear();
            if g.active && g.state == "waiting_confirm" {
                g.state = if approved { "acting" } else { "thinking" }.to_string();
            }
            g.updated_at = now_f64();
        }
        let snap = self.get_status();
        self.inner.bus.publish("ai_task_update", &snap);
        snap
    }

    /// Injects a live mid-task steering instruction from the user (`POST /api/ai/control` `"steer"`).
    pub fn steer_task(&self, text: &str) -> Value {
        let clean = text.trim();
        if clean.is_empty() {
            return self.get_status();
        }
        let is_running = { self.inner.state.lock().unwrap().active };
        if !is_running {
            return self.start_task(clean, 0).unwrap_or_else(|_| self.get_status());
        }

        self.inner
            .steer_queue
            .lock()
            .unwrap()
            .push_back(clean.to_string());
        self.inner.pause_flag.store(false, Ordering::SeqCst);
        self.inner.gate.set_paused(false);
        self.inner.gate.redirect();
        if let Some(tx) = self.inner.confirm_tx.lock().unwrap().take() {
            let _ = tx.send(false);
        }

        let step = {
            let mut g = self.inner.state.lock().unwrap();
            g.pending_confirm = None;
            g.confirm_id.clear();
            g.confirm_question.clear();
            g.state = "thinking".to_string();
            g.messages.push(json!({
                "role": "user",
                "text": clean,
                "replayable": true,
            }));
            g.updated_at = now_f64();
            g.step
        };
        self.push_log(
            step,
            format!("收到实时补充指令：{clean}"),
            "info",
            Some("thinking"),
        );
        self.get_status()
    }

    pub fn stop_task(&self, reason: &str) -> Value {
        self.inner.stop_flag.store(true, Ordering::SeqCst);
        self.inner.pause_flag.store(false, Ordering::SeqCst);
        self.inner.gate.stop();
        self.inner.gate.disarm();
        crate::native_cu::hide_cursor_overlay();
        if let Some(tx) = self.inner.confirm_tx.lock().unwrap().take() {
            let _ = tx.send(false);
        }
        let mut guard = self.inner.state.lock().unwrap();
        if guard.active {
            guard.active = false;
            guard.state = "stopped".to_string();
            guard.pending_confirm = None;
            guard.confirm_id.clear();
            guard.confirm_question.clear();
            let final_msg = if guard.token_usage_reported || guard.total_tokens > 0 {
                let line = format_token_summary_line(
                    guard.input_tokens,
                    guard.output_tokens,
                    guard.total_tokens,
                    guard.token_usage_reported,
                );
                format!("{reason}\n\n{line}")
            } else {
                reason.to_string()
            };
            guard.summary = final_msg.clone();
            guard.thought = reason.to_string();
            guard.updated_at = now_f64();
            let step = guard.step;
            let entry = StepEntry {
                step,
                text: final_msg.clone(),
                action: reason.to_string(),
                kind: "stopped".to_string(),
                ts: now_f64(),
            };
            guard.logs.push(entry.clone());
            guard.steps_log.push(entry);
            guard.messages.push(json!({
                "role": "assistant",
                "text": final_msg,
                "replayable": false,
            }));
        }
        let snap = serde_json::to_value(&*guard).unwrap_or_default();
        drop(guard);
        self.persist_snapshot();
        self.inner.bus.publish("ai_task_update", &snap);
        snap
    }

    pub fn set_paused(&self, paused: bool) -> Value {
        self.inner.pause_flag.store(paused, Ordering::SeqCst);
        self.inner.gate.set_paused(paused);
        let mut guard = self.inner.state.lock().unwrap();
        if guard.active {
            guard.state = if paused {
                "paused".to_string()
            } else if guard.pending_confirm.is_some() {
                "waiting_confirm".to_string()
            } else {
                "thinking".to_string()
            };
            guard.updated_at = now_f64();
        }
        let snap = serde_json::to_value(&*guard).unwrap_or_default();
        drop(guard);
        self.inner.bus.publish("ai_task_update", &snap);
        snap
    }

    pub fn get_history(&self, limit: usize) -> Vec<Value> {
        self.inner.db.list_ai_task_runs(limit)
    }

    fn persist_snapshot(&self) {
        let g = self.inner.state.lock().unwrap();
        if g.task_id.is_empty() {
            return;
        }
        let steps_json = serde_json::to_string(&g.steps_log).unwrap_or_else(|_| "[]".to_string());
        let plan_json = serde_json::to_string(&g.plan).unwrap_or_else(|_| "[]".to_string());
        let finished = !g.active && matches!(g.state.as_str(), "completed" | "error" | "stopped");
        let task_id = g.task_id.clone();
        let inst = g.instruction.clone();
        let model = g.model.clone();
        let engine = g.engine.clone();
        let status = g.state.clone();
        let summary = g.summary.clone();
        let error = g.error.clone();
        let step = g.step;
        let calls = g.tool_calls;
        let shots = g.screenshots;
        let elapsed = g.elapsed_ms;
        drop(g);
        self.inner.db.upsert_ai_task_run(
            &task_id,
            &inst,
            &model,
            &engine,
            &status,
            &summary,
            &error,
            step,
            calls,
            shots,
            elapsed,
            &steps_json,
            &plan_json,
            finished,
        );
    }

    fn emit_state(&self) {
        self.persist_snapshot();
        let snap = self.get_status();
        self.inner.bus.publish("ai_task_update", &snap);
    }

    pub fn start_task(&self, instruction: &str, monitor_id: i64) -> Result<Value, String> {
        self.start_task_with_guide(instruction, monitor_id, None)
    }

    pub fn start_task_with_guide(
        &self,
        instruction: &str,
        monitor_id: i64,
        guide_id: Option<&str>,
    ) -> Result<Value, String> {
        let clean = instruction.trim();
        if clean.is_empty() {
            return Err("请输入或说出要执行的操控指令".to_string());
        }
        if clean.len() > 6000 {
            return Err("指令长度超过限制（最大 6000 字符）".to_string());
        }
        let task_id = format!("ai_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let model_name = self.get_active_profile().model;
        {
            let mut guard = self.inner.state.lock().unwrap();
            if guard.active {
                return Err("当前已有 AI 任务正在执行，请先停止或等待完成".to_string());
            }
            self.inner.stop_flag.store(false, Ordering::SeqCst);
            self.inner.pause_flag.store(false, Ordering::SeqCst);
            self.inner.steer_queue.lock().unwrap().clear();
            *self.inner.confirm_tx.lock().unwrap() = None;
            self.inner.gate.arm();
            if let Ok(mut active_slot) = global_hook_bridge().active_service.lock() {
                *active_slot = Some(Arc::downgrade(&self.inner));
            }

            guard.task_id = task_id.clone();
            guard.instruction = clean.to_string();
            guard.state = "thinking".to_string();
            guard.active = true;
            guard.step = 0;
            guard.engine = ENGINE_NAME.to_string();
            guard.model = model_name;
            guard.thought = "正在准备纯 Rust 原生操控环境…".to_string();
            guard.tool_calls = 0;
            guard.screenshots = 0;
            guard.input_tokens = 0;
            guard.output_tokens = 0;
            guard.total_tokens = 0;
            guard.token_usage_reported = false;
            guard.elapsed_ms = 0;
            guard.summary.clear();
            guard.error.clear();
            guard.monitor_id = monitor_id;
            guard.pending_confirm = None;
            guard.confirm_id.clear();
            guard.confirm_question.clear();
            let start_entry = StepEntry {
                step: 0,
                text: format!("收到任务（{ENGINE_NAME}）：{clean}"),
                action: format!("收到任务：{clean}"),
                kind: "start".to_string(),
                ts: now_f64(),
            };
            guard.logs = vec![start_entry.clone()];
            guard.steps_log = vec![start_entry];
            guard.frames.clear();
            guard.model_log.clear();
            guard.plan.clear();
            guard.messages.push(json!({
                "role": "user",
                "text": clean,
                "replayable": true,
            }));
            guard.updated_at = now_f64();
        }
        self.inner.frames.lock().unwrap().clear();
        self.emit_state();

        let svc = self.clone();
        let inst = clean.to_string();
        let gid = guide_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        tokio::spawn(async move {
            svc.run_agent_loop(task_id, inst, gid).await;
        });

        Ok(self.get_status())
    }

    async fn wait_for_stop(&self) {
        while !self.inner.stop_flag.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(90)).await;
        }
    }

    async fn wait_while_paused_or_yielding(&self, step: usize) -> bool {
        let mut logged_yield = false;
        while self.inner.pause_flag.load(Ordering::SeqCst) || self.inner.gate.yielding() {
            if self.inner.stop_flag.load(Ordering::SeqCst) {
                return false;
            }
            if !self.inner.pause_flag.load(Ordering::SeqCst)
                && self.inner.gate.yielding()
                && !logged_yield
            {
                logged_yield = true;
                self.push_log(
                    step,
                    "检测到用户移动物理鼠标，已自动让位暂停（松开约 1.2 秒后自动恢复）".to_string(),
                    "info",
                    Some("paused"),
                );
            }
            tokio::time::sleep(Duration::from_millis(140)).await;
        }
        !self.inner.stop_flag.load(Ordering::SeqCst)
    }

    async fn request_user_confirmation(
        &self,
        step: usize,
        action_label: &str,
        question: &str,
    ) -> Option<bool> {
        let cid = format!("cfm_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        *self.inner.confirm_tx.lock().unwrap() = Some(tx);
        {
            let mut g = self.inner.state.lock().unwrap();
            if !g.active {
                return None;
            }
            g.state = "waiting_confirm".to_string();
            g.confirm_id = cid.clone();
            g.confirm_question = question.to_string();
            g.pending_confirm = Some(json!({
                "id": cid,
                "question": question,
                "action": action_label,
            }));
            g.thought = format!("等待确认：{question}");
            g.updated_at = now_f64();
        }
        self.push_log(
            step,
            format!("⚠️ 请求确认敏感操作（{action_label}）：{question}"),
            "warn",
            Some("waiting_confirm"),
        );

        let decision = tokio::select! {
            res = rx => res.ok(),
            _ = self.wait_for_stop() => None,
        };
        *self.inner.confirm_tx.lock().unwrap() = None;
        {
            let mut g = self.inner.state.lock().unwrap();
            g.pending_confirm = None;
            g.confirm_id.clear();
            g.confirm_question.clear();
            if g.active && g.state == "waiting_confirm" {
                g.state = "acting".to_string();
            }
            g.updated_at = now_f64();
        }
        self.emit_state();
        decision
    }

    fn drain_steer_messages(&self) -> Vec<String> {
        let mut q = self.inner.steer_queue.lock().unwrap();
        q.drain(..).collect()
    }

    fn push_log(&self, step: usize, text: String, kind: &str, state: Option<&str>) {
        {
            let mut g = self.inner.state.lock().unwrap();
            if let Some(s) = state {
                g.state = s.to_string();
            }
            let has_step_thought = g
                .logs
                .iter()
                .rev()
                .take_while(|e| e.step == step)
                .any(|e| e.kind == "thought");
            if kind == "thought"
                || kind == "info"
                || kind == "warn"
                || (kind == "action" && !has_step_thought)
            {
                g.thought = text.clone();
            }
            let entry = StepEntry {
                step,
                text: text.clone(),
                action: text,
                kind: kind.to_string(),
                ts: now_f64(),
            };
            g.logs.push(entry.clone());
            g.steps_log.push(entry);
            g.updated_at = now_f64();
        }
        self.emit_state();
    }

    fn push_model_log(
        &self,
        step: usize,
        elapsed_ms: u64,
        thought: &str,
        reasoning: &str,
        action: &str,
        summary: &str,
        error: &str,
        usage: Option<&TokenUsage>,
    ) {
        let planning_label = if reasoning.trim().is_empty() {
            "原生工具调用 + 进度账本"
        } else {
            "交错深度思考 + 进度账本"
        };
        let mut g = self.inner.state.lock().unwrap();
        g.model_log.push(json!({
            "step": step,
            "elapsed_ms": elapsed_ms,
            "source": ENGINE_NAME,
            "planning": planning_label,
            "control_count": 0,
            "error": error,
            "usage": usage,
            "output": {
                "thought": thought,
                "reasoning": reasoning,
                "action": action,
                "summary": summary,
            }
        }));
        g.updated_at = now_f64();
    }

    fn record_usage(&self, usage: Option<&TokenUsage>) {
        let Some(u) = usage else { return };
        let mut g = self.inner.state.lock().unwrap();
        g.input_tokens = g.input_tokens.saturating_add(u.input_tokens);
        g.output_tokens = g.output_tokens.saturating_add(u.output_tokens);
        g.total_tokens = g.total_tokens.saturating_add(u.total_tokens);
        g.token_usage_reported = true;
        g.updated_at = now_f64();
    }

    fn fail_task(&self, step: usize, err: String, started_at: Instant) {
        self.inner.gate.disarm();
        crate::native_cu::hide_cursor_overlay();
        if self.inner.stop_flag.load(Ordering::SeqCst) {
            return;
        }
        {
            let mut g = self.inner.state.lock().unwrap();
            if !g.active {
                return;
            }
            g.active = false;
            g.state = "error".to_string();
            g.pending_confirm = None;
            g.confirm_id.clear();
            g.confirm_question.clear();
            let final_err = if g.token_usage_reported || g.total_tokens > 0 {
                let line = format_token_summary_line(
                    g.input_tokens,
                    g.output_tokens,
                    g.total_tokens,
                    g.token_usage_reported,
                );
                format!("{err}\n\n{line}")
            } else {
                err.clone()
            };
            g.error = err.clone();
            g.summary = final_err.clone();
            g.thought = err.clone();
            g.elapsed_ms = started_at.elapsed().as_millis() as u64;
            let entry = StepEntry {
                step,
                text: final_err.clone(),
                action: err.clone(),
                kind: "error".to_string(),
                ts: now_f64(),
            };
            g.logs.push(entry.clone());
            g.steps_log.push(entry);
            g.messages.push(json!({
                "role": "assistant",
                "text": format!("执行失败：{final_err}"),
                "replayable": false,
            }));
            g.updated_at = now_f64();
        }
        self.emit_state();
    }

    fn finish_task(&self, step: usize, summary: String, started_at: Instant) {
        self.inner.gate.disarm();
        crate::native_cu::hide_cursor_overlay();
        if self.inner.stop_flag.load(Ordering::SeqCst) {
            return;
        }
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        {
            let mut g = self.inner.state.lock().unwrap();
            if !g.active {
                return;
            }
            g.active = false;
            g.state = "completed".to_string();
            g.pending_confirm = None;
            g.confirm_id.clear();
            g.confirm_question.clear();
            g.elapsed_ms = elapsed_ms;
            let token_line = format_token_summary_line(
                g.input_tokens,
                g.output_tokens,
                g.total_tokens,
                g.token_usage_reported,
            );
            let final_summary = format!("{summary}\n\n{token_line}");
            g.summary = final_summary.clone();
            g.thought = summary;
            let calls = g.tool_calls;
            let shots = g.screenshots;
            let token_badge = if g.token_usage_reported || g.total_tokens > 0 {
                let eff_total = if g.total_tokens > 0 {
                    g.total_tokens
                } else {
                    g.input_tokens.saturating_add(g.output_tokens)
                };
                format!("{} Token", fmt_count(eff_total))
            } else {
                "Token 未返回".to_string()
            };
            let done_msg = format!(
                "任务完成（{:.1}s · {step} 轮 · {calls} 次调用 · {shots} 张截图 · {token_badge}）",
                elapsed_ms as f64 / 1000.0
            );
            let entry = StepEntry {
                step,
                text: done_msg.clone(),
                action: done_msg,
                kind: "completed".to_string(),
                ts: now_f64(),
            };
            g.logs.push(entry.clone());
            g.steps_log.push(entry);
            g.messages.push(json!({
                "role": "assistant",
                "text": final_summary,
                "replayable": false,
            }));
            g.updated_at = now_f64();
        }
        self.emit_state();
    }

    fn record_tool_images(&self, task_id: &str, step: usize, images: &[Vec<u8>]) {
        if images.is_empty() {
            return;
        }
        let monitor_id = { self.inner.state.lock().unwrap().monitor_id };
        for (idx, jpeg) in images.iter().enumerate() {
            let mut fm = self.inner.frames.lock().unwrap();
            if fm.len() > 24 {
                fm.clear();
            }
            fm.insert(format!("{task_id}:{step}:screen:{}", idx + 1), jpeg.clone());
        }
        let mut g = self.inner.state.lock().unwrap();
        g.screenshots += images.len();
        g.frames.insert(
            step.to_string(),
            json!({
                "screen": 1,
                "monitor_id": monitor_id,
            }),
        );
        g.updated_at = now_f64();
    }

    async fn call_llm_tools(
        &self,
        prof: &AiProfile,
        sys_prompt: &str,
        messages: &[Value],
        tools: &[Value],
    ) -> Result<LlmTurn, String> {
        let effort = normalize_reasoning_effort(&prof.reasoning_effort);
        let want_thinking = effort != "off";

        if prof.protocol == "openai_codex" {
            if prof.codex_account.trim().is_empty() {
                return Err("请先在桌面端「AI 操控」中登录并选择 Codex 账号".to_string());
            }
            if prof.model.trim().is_empty() {
                return Err("请先拉取并选择 Codex 模型名称".to_string());
            }
            let cap_key = format!("codex::{}", prof.model.to_ascii_lowercase());
            let codex_unsupported = self
                .inner
                .thinking_caps
                .lock()
                .unwrap()
                .get(&cap_key)
                .map(|s| s == "unsupported")
                .unwrap_or(false);

            let res = if want_thinking && !codex_unsupported {
                let body = json!({
                    "model": prof.model,
                    "instructions": sys_prompt,
                    "tools": tools,
                    "input": messages,
                    "reasoning": {
                        "effort": effective_effort_level(effort),
                        "summary": "auto",
                    },
                    "include": ["reasoning.encrypted_content"],
                });
                match self
                    .inner
                    .codex
                    .call_responses(&prof.codex_account, &body)
                    .await
                {
                    Ok(ok_res) => ok_res,
                    Err(err) if err.contains("400") || err.to_ascii_lowercase().contains("reasoning") => {
                        self.inner
                            .thinking_caps
                            .lock()
                            .unwrap()
                            .insert(cap_key, "unsupported".to_string());
                        let stripped_input: Vec<Value> = messages
                            .iter()
                            .filter(|m| m.get("type").and_then(|v| v.as_str()) != Some("reasoning"))
                            .cloned()
                            .collect();
                        let plain_body = json!({
                            "model": prof.model,
                            "instructions": sys_prompt,
                            "tools": tools,
                            "input": stripped_input,
                        });
                        self.inner
                            .codex
                            .call_responses(&prof.codex_account, &plain_body)
                            .await?
                    }
                    Err(err) => return Err(err),
                }
            } else {
                let stripped_input: Vec<Value> = messages
                    .iter()
                    .filter(|m| m.get("type").and_then(|v| v.as_str()) != Some("reasoning"))
                    .cloned()
                    .collect();
                let body = json!({
                    "model": prof.model,
                    "instructions": sys_prompt,
                    "tools": tools,
                    "input": stripped_input,
                });
                self.inner
                    .codex
                    .call_responses(&prof.codex_account, &body)
                    .await?
            };

            let tool_calls = res
                .tool_calls
                .into_iter()
                .map(|tc| {
                    let (arguments, parse_error) =
                        match serde_json::from_str::<Value>(&tc.arguments) {
                            Ok(v) if v.is_object() => (v, None),
                            Ok(_) => (json!({}), Some("arguments 必须是 JSON 对象".to_string())),
                            Err(e) => (json!({}), Some(e.to_string())),
                        };
                    ParsedToolCall {
                        id: tc.call_id,
                        name: tc.name,
                        arguments,
                        parse_error,
                    }
                })
                .collect();
            return Ok(LlmTurn {
                assistant_message: Value::Null,
                codex_reasoning_items: res.reasoning_items,
                text: res.text,
                reasoning: res.reasoning,
                tool_calls,
                usage: res.usage.map(|u| TokenUsage {
                    input_tokens: u.input_tokens,
                    output_tokens: u.output_tokens,
                    total_tokens: u.total_tokens,
                }),
            });
        }
        if prof.base_url.is_empty() || prof.model.is_empty() {
            return Err("请先在桌面端「设置 → AI 模型」中填写 Base URL 和模型名称".to_string());
        }
        if !is_local_or_lan_url(&prof.base_url) && prof.api_key.trim().is_empty() {
            return Err(format!("模型「{}」尚未填写 API Key", prof.model));
        }

        if prof.protocol == "anthropic" {
            let url = format!("{}/messages", prof.base_url.trim_end_matches('/'));
            let cap_key = format!(
                "ant::{}::{}",
                prof.base_url.to_ascii_lowercase(),
                prof.model.to_ascii_lowercase()
            );
            let ant_unsupported = self
                .inner
                .thinking_caps
                .lock()
                .unwrap()
                .get(&cap_key)
                .map(|s| s == "unsupported")
                .unwrap_or(false);

            if want_thinking && !ant_unsupported {
                let budget = anthropic_thinking_budget(effort);
                let max_tok = budget + 4096;
                let mut req = self
                    .inner
                    .http
                    .post(&url)
                    .header("anthropic-version", "2023-06-01")
                    .header("anthropic-beta", "interleaved-thinking-2025-05-14")
                    .header("User-Agent", "LanBridge-Rust/2.5")
                    .json(&json!({
                        "model": prof.model,
                        "max_tokens": max_tok,
                        "thinking": {
                            "type": "enabled",
                            "budget_tokens": budget,
                        },
                        "system": sys_prompt,
                        "tools": tools,
                        "messages": messages,
                    }));
                if !prof.api_key.is_empty() {
                    req = req.header("x-api-key", &prof.api_key);
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| format!("请求 Anthropic 接口失败: {e}"))?;
                let status = resp.status();
                let v: Value = resp
                    .json()
                    .await
                    .map_err(|e| format!("解析 Anthropic 响应失败: {e}"))?;
                if status.is_success() {
                    return parse_anthropic_turn(&v);
                }
                if status.as_u16() == 400 {
                    self.inner
                        .thinking_caps
                        .lock()
                        .unwrap()
                        .insert(cap_key, "unsupported".to_string());
                } else {
                    return Err(format!("Anthropic 接口错误 ({status}): {v}"));
                }
            }

            // Fallback / thinking-off Anthropic request (strip thinking blocks if falling back)
            let cleaned_msgs: Vec<Value> = messages
                .iter()
                .map(|m| {
                    let mut cloned = m.clone();
                    if let Some(arr) = cloned.get_mut("content").and_then(|v| v.as_array_mut()) {
                        arr.retain(|b| {
                            !matches!(
                                b.get("type").and_then(|v| v.as_str()),
                                Some("thinking") | Some("redacted_thinking")
                            )
                        });
                    }
                    cloned
                })
                .collect();
            let mut req = self
                .inner
                .http
                .post(&url)
                .header("anthropic-version", "2023-06-01")
                .header("User-Agent", "LanBridge-Rust/2.5")
                .json(&json!({
                    "model": prof.model,
                    "max_tokens": 4096,
                    "temperature": 0.1,
                    "system": sys_prompt,
                    "tools": tools,
                    "messages": cleaned_msgs,
                }));
            if !prof.api_key.is_empty() {
                req = req.header("x-api-key", &prof.api_key);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("请求 Anthropic 接口失败: {e}"))?;
            let status = resp.status();
            let v: Value = resp
                .json()
                .await
                .map_err(|e| format!("解析 Anthropic 响应失败: {e}"))?;
            if !status.is_success() {
                return Err(format!("Anthropic 接口错误 ({status}): {v}"));
            }
            return parse_anthropic_turn(&v);
        }

        let url = format!("{}/chat/completions", prof.base_url.trim_end_matches('/'));
        let cap_key = format!(
            "oai::{}::{}",
            prof.base_url.to_ascii_lowercase(),
            prof.model.to_ascii_lowercase()
        );
        let cached_style = self
            .inner
            .thinking_caps
            .lock()
            .unwrap()
            .get(&cap_key)
            .cloned();

        let styles: Vec<&'static str> = if want_thinking {
            candidate_oai_thinking_styles(&prof.base_url, &prof.model, cached_style.as_deref())
        } else {
            vec!["off"]
        };

        let max_tok: u64 = match effort {
            "high" => 12288,
            "off" => 4096,
            _ => 8192,
        };
        let omit_temp = want_thinking && model_omits_temperature_when_thinking(&prof.model);

        let mut last_err = String::new();
        for (idx, style) in styles.iter().enumerate() {
            let strip_reasoning_hist = *style == "off";
            let mut oai_msgs = Vec::with_capacity(messages.len() + 1);
            oai_msgs.push(json!({ "role": "system", "content": sys_prompt }));
            for m in messages {
                if strip_reasoning_hist && m.get("reasoning_content").is_some() {
                    let mut c = m.clone();
                    if let Some(obj) = c.as_object_mut() {
                        obj.remove("reasoning_content");
                    }
                    oai_msgs.push(c);
                } else {
                    oai_msgs.push(m.clone());
                }
            }

            let mut body = json!({
                "model": prof.model,
                "max_tokens": max_tok,
                "tools": tools,
                "tool_choice": "auto",
                "messages": oai_msgs,
            });
            if !omit_temp {
                body["temperature"] = json!(0.1);
            }
            match *style {
                "reasoning_effort" => {
                    body["reasoning_effort"] = json!(effective_effort_level(effort));
                }
                "deepseek_thinking" => {
                    body["thinking"] = json!({ "type": "enabled" });
                }
                "enable_thinking" => {
                    body["enable_thinking"] = json!(true);
                }
                "chat_template_thinking" => {
                    body["chat_template_kwargs"] = json!({ "enable_thinking": true });
                }
                _ => {}
            }

            let mut req = self
                .inner
                .http
                .post(&url)
                .header("User-Agent", "LanBridge-Rust/2.5")
                .json(&body);
            if !prof.api_key.is_empty() {
                req = req.bearer_auth(&prof.api_key);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("请求 OpenAI 兼容接口失败: {e}"))?;
            let status = resp.status();
            let v: Value = resp
                .json()
                .await
                .map_err(|e| format!("解析模型响应失败: {e}"))?;

            if status.is_success() {
                if want_thinking {
                    self.inner
                        .thinking_caps
                        .lock()
                        .unwrap()
                        .insert(cap_key, (*style).to_string());
                }
                return parse_openai_turn(&v);
            }

            let err_str = format!("模型接口错误 ({status}): {v}");
            let is_param_rejection = matches!(status.as_u16(), 400 | 422);
            if is_param_rejection && idx + 1 < styles.len() {
                last_err = err_str;
                continue;
            }
            // Final safety fallback: if strict validator rejected `reasoning_content` or `temperature` on `"plain"`, retry stripped once.
            if is_param_rejection {
                let low_v = v.to_string().to_ascii_lowercase();
                if low_v.contains("reasoning_content") || low_v.contains("temperature") {
                    for msg_item in body["messages"].as_array_mut().into_iter().flatten() {
                        if let Some(obj) = msg_item.as_object_mut() {
                            obj.remove("reasoning_content");
                        }
                    }
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("temperature");
                    }
                    let mut retry_req = self
                        .inner
                        .http
                        .post(&url)
                        .header("User-Agent", "LanBridge-Rust/2.5")
                        .json(&body);
                    if !prof.api_key.is_empty() {
                        retry_req = retry_req.bearer_auth(&prof.api_key);
                    }
                    if let Ok(r2) = retry_req.send().await {
                        let s2 = r2.status();
                        if let Ok(v2) = r2.json::<Value>().await {
                            if s2.is_success() {
                                return parse_openai_turn(&v2);
                            }
                        }
                    }
                }
            }
            return Err(if last_err.is_empty() { err_str } else { err_str });
        }
        Err(last_err)
    }

    async fn run_agent_loop(
        &self,
        task_id: String,
        instruction: String,
        initial_guide_id: Option<String>,
    ) {
        let started_at = Instant::now();
        let prof = self.get_active_profile();
        if prof.protocol == "openai_codex" {
            if prof.codex_account.trim().is_empty() {
                self.fail_task(
                    0,
                    "请先在桌面端「AI 操控」中登录并选择 Codex 账号".to_string(),
                    started_at,
                );
                return;
            }
            if prof.model.trim().is_empty() {
                self.fail_task(
                    0,
                    "请先拉取并选择 Codex 模型名称".to_string(),
                    started_at,
                );
                return;
            }
        } else {
            if prof.base_url.is_empty() || prof.model.is_empty() {
                self.fail_task(
                    0,
                    "请先在桌面端「设置 → AI 模型」中填写 Base URL 和模型名称".to_string(),
                    started_at,
                );
                return;
            }
            if !is_local_or_lan_url(&prof.base_url) && prof.api_key.trim().is_empty() {
                self.fail_task(
                    0,
                    format!("模型「{}」尚未填写 API Key", prof.model),
                    started_at,
                );
                return;
            }
        }

        let memory = MemoryStore::open(&self.inner.db.data_dir);
        self.push_log(
            0,
            format!("正在初始化 {ENGINE_NAME}（纯 Rust 原生跨平台无障碍 + 本机 OCR + 贝塞尔曲线键鼠，零外部进程）…"),
            "info",
            Some("thinking"),
        );

        let initial_monitor = {
            let mid = self.inner.state.lock().unwrap().monitor_id;
            if mid > 0 {
                Some((mid + 1) as usize)
            } else {
                None
            }
        };
        let mut cu = tokio::select! {
            res = NativeCuSession::start_with_gate(
                &self.inner.db.data_dir,
                memory.clone(),
                initial_monitor,
                self.inner.gate.clone(),
            ) => match res {
                Ok(c) => c,
                Err(e) => {
                    self.fail_task(0, e, started_at);
                    return;
                }
            },
            _ = self.wait_for_stop() => return,
        };

        self.inner.mcp.ensure_ready_for_task().await;
        let is_anthropic = prof.protocol == "anthropic";
        let is_codex = prof.protocol == "openai_codex";
        let mut llm_tools = if is_anthropic {
            anthropic_tools()
        } else if is_codex {
            openai_tools_to_responses(&openai_tools())
        } else {
            openai_tools()
        };
        self.inner
            .mcp
            .extend_llm_tools(&mut llm_tools, is_anthropic, is_codex);
        let base_sys_prompt = system_instructions(&memory);
        let cognitive_ctx = self.inner.ai_memory.render_startup_context();
        let mcp_ctx = self.inner.mcp.render_system_context();
        let guide_index = self.inner.guides.render_index();
        let guide_count = self.inner.guides.list().len();
        let mcp_tool_count = self.inner.mcp.list_tools().len();
        let custom_sys_prompt = self.get_system_prompt();
        let initial_user_prompt = compose_initial_task_prompt(&custom_sys_prompt, &instruction);
        let mut tracker = TaskTracker::default();
        if let Some(ref gid) = initial_guide_id {
            if let Ok(guide) = self.inner.guides.read(gid) {
                let _ = tracker.pin_guide(&guide);
            }
        }
        let mut all_user_said = instruction.clone();
        let mut recorded_steers: Vec<String> = Vec::new();

        let mut messages: Vec<Value> = if is_anthropic {
            vec![json!({ "role": "user", "content": [{ "type": "text", "text": initial_user_prompt }] })]
        } else if is_codex {
            vec![json!({ "role": "user", "content": [{ "type": "input_text", "text": initial_user_prompt }] })]
        } else {
            vec![json!({ "role": "user", "content": initial_user_prompt })]
        };

        let prompt_note = if custom_sys_prompt.is_empty() {
            "未附加系统提示词"
        } else {
            "已随首条消息注入系统提示词（仅一次）"
        };
        let guide_note = if guide_count == 0 {
            "无技能/提示词".to_string()
        } else {
            format!("已附技能与提示词索引 {guide_count} 份")
        };
        let mcp_note = if mcp_tool_count == 0 {
            String::new()
        } else {
            format!(" · MCP 工具 {mcp_tool_count} 个")
        };
        let think_note = format!("思考档位:{}", normalize_reasoning_effort(&prof.reasoning_effort));
        self.push_log(
            0,
            format!(
                "原生引擎已就绪（{think_note} · {prompt_note} · {guide_note}{mcp_note} · 鼠标让位保护 · 双击Esc急停）"
            ),
            "info",
            None,
        );

        let mut step: usize = 0;
        loop {
            step += 1;
            if !self.wait_while_paused_or_yielding(step).await {
                break;
            }

            // Inject any live user steering instructions queued since the last turn.
            let steers = self.drain_steer_messages();
            if !steers.is_empty() {
                recorded_steers.extend(steers.iter().cloned());
                let combined = steers.join("\n");
                all_user_said.push('\n');
                all_user_said.push_str(&combined);
                let steer_prompt = format!(
                    "【用户实时补充指令（请立即按最新要求调整后续步骤与 plan 清单）】\n{combined}"
                );
                append_user_text_message(&mut messages, &steer_prompt, is_anthropic, is_codex);
            }

            {
                let mut g = self.inner.state.lock().unwrap();
                g.step = step;
                g.state = "thinking".to_string();
                g.elapsed_ms = started_at.elapsed().as_millis() as u64;
                g.updated_at = now_f64();
            }
            self.emit_state();

            let loaded_guides = tracker.render_loaded_guides();
            let ledger = tracker.render_ledger();
            let sys_prompt = compose_system_prompt(
                &base_sys_prompt,
                &cognitive_ctx,
                &mcp_ctx,
                &guide_index,
                &loaded_guides,
                &ledger,
            );

            let turn_t0 = Instant::now();
            let turn = tokio::select! {
                res = self.call_llm_tools(&prof, &sys_prompt, &messages, &llm_tools) => match res {
                    Ok(t) => t,
                    Err(e) => {
                        cu.shutdown().await;
                        self.fail_task(step, e, started_at);
                        return;
                    }
                },
                _ = self.wait_for_stop() => break,
            };
            let turn_ms = turn_t0.elapsed().as_millis() as u64;
            self.record_usage(turn.usage.as_ref());
            let action_names: String = turn
                .tool_calls
                .iter()
                .map(describe_tool_call_brief)
                .collect::<Vec<_>>()
                .join(", ");
            let raw_thought = if !turn.text.trim().is_empty() {
                turn.text.trim()
            } else {
                turn.reasoning.trim()
            };
            let model_thought = if !raw_thought.is_empty() {
                raw_thought.to_string()
            } else if !action_names.is_empty() {
                format!("执行：{action_names}")
            } else {
                String::new()
            };
            let final_text = if !turn.text.trim().is_empty() {
                turn.text.trim()
            } else {
                turn.reasoning.trim()
            };
            self.push_model_log(
                step,
                turn_ms,
                &model_thought,
                turn.reasoning.trim(),
                if action_names.is_empty() {
                    "完成"
                } else {
                    &action_names
                },
                if turn.tool_calls.is_empty() {
                    final_text
                } else {
                    ""
                },
                "",
                turn.usage.as_ref(),
            );

            // If user sent a steer message while the LLM request was in-flight, discard stale final completion and continue!
            if turn.tool_calls.is_empty() && !self.inner.steer_queue.lock().unwrap().is_empty() {
                continue;
            }

            if is_codex {
                for r_item in &turn.codex_reasoning_items {
                    messages.push(r_item.clone());
                }
                if !turn.text.trim().is_empty() {
                    messages.push(json!({
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": turn.text }],
                    }));
                }
                for tc in &turn.tool_calls {
                    messages.push(json!({
                        "type": "function_call",
                        "call_id": tc.id,
                        "name": tc.name,
                        "arguments": serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_string()),
                    }));
                }
            } else {
                messages.push(turn.assistant_message);
            }
            if turn.tool_calls.is_empty() {
                if !final_text.is_empty() {
                    self.push_log(step, summarize_text(final_text, 320), "completed", None);
                }
                let summary = if final_text.is_empty() {
                    "任务已完成".to_string()
                } else {
                    final_text.to_string()
                };
                cu.shutdown().await;
                self.inner.ai_memory.record_task_episode_sync(
                    &task_id,
                    &instruction,
                    &summary,
                    "completed",
                );
                let had_errors = !tracker.failed_attempts.is_empty();
                let should_reflect = self.inner.ai_memory.is_memory_enabled()
                    && self.inner.ai_memory.is_auto_learn_enabled()
                    && should_trigger_reflection(
                        &instruction,
                        &recorded_steers,
                        step,
                        had_errors,
                    );
                let steps_digest: Vec<String> = if should_reflect {
                    let mut recent_steps: Vec<String> = self
                        .inner
                        .state
                        .lock()
                        .unwrap()
                        .steps_log
                        .iter()
                        .filter(|e| e.kind != "thought")
                        .rev()
                        .take(16)
                        .map(|e| {
                            format!(
                                "[step {} · {}] {}",
                                e.step,
                                e.kind,
                                summarize_text(&e.text, 120)
                            )
                        })
                        .collect();
                    recent_steps.reverse();
                    recent_steps
                } else {
                    Vec::new()
                };
                let failed_clone = tracker.failed_attempts.clone();
                let summary_for_reflect = summary.clone();
                self.finish_task(step, summary, started_at);
                if should_reflect {
                    let svc_bg = self.clone();
                    tokio::spawn(async move {
                        svc_bg
                            .run_post_task_reflection(
                                task_id,
                                instruction,
                                recorded_steers,
                                steps_digest,
                                failed_clone,
                                summary_for_reflect,
                            )
                            .await;
                    });
                }
                return;
            }
            if !turn.reasoning.trim().is_empty() {
                self.push_log(
                    step,
                    format!(
                        "[深度思考] {}",
                        summarize_text(turn.reasoning.trim(), 320)
                    ),
                    "thought",
                    None,
                );
            } else if !raw_thought.is_empty() {
                self.push_log(step, summarize_text(raw_thought, 320), "thought", None);
            }

            let mut anthropic_results: Vec<Value> = Vec::new();
            let mut openai_pending_images: Vec<String> = Vec::new();
            let turn_epoch = self.inner.gate.epoch();

            for tc in turn.tool_calls {
                if !self.wait_while_paused_or_yielding(step).await {
                    cu.shutdown().await;
                    return;
                }
                let action_label = describe_tool_call_brief(&tc);

                let call_res = if self.inner.gate.epoch() != turn_epoch {
                    ToolOutput {
                        is_error: false,
                        text: "（收到用户实时补充指令，已跳过本轮剩余旧操作）".to_string(),
                        jpeg_images: Vec::new(),
                    }
                } else if let Some(parse_err) = tc.parse_error {
                    ToolOutput {
                        is_error: true,
                        text: format!("参数 JSON 解析失败，请修正后重试：{parse_err}"),
                        jpeg_images: Vec::new(),
                    }
                } else if tc.name == "plan" {
                    self.push_log(
                        step,
                        format!("调用 {action_label}"),
                        "action",
                        Some("acting"),
                    );
                    let out = tracker.handle_plan_tool(&tc.arguments);
                    let snapshot = tracker.plan.clone();
                    {
                        let mut g = self.inner.state.lock().unwrap();
                        g.plan = snapshot;
                        g.updated_at = now_f64();
                    }
                    self.emit_state();
                    out
                } else if tc.name == "guides" {
                    self.push_log(
                        step,
                        format!("调用 {action_label}"),
                        "action",
                        Some("acting"),
                    );
                    let g_act = tc
                        .arguments
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    if g_act == "run_script" {
                        let raw_id = tc
                            .arguments
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let raw_script = tc
                            .arguments
                            .get("script")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let script_args: Vec<String> = tc
                            .arguments
                            .get("args")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        match self
                            .inner
                            .guides
                            .validate_skill_script_target(raw_id, raw_script)
                        {
                            Err(e) => ToolOutput::err_text(e),
                            Ok((skill_id, _, _)) => {
                                let allow_all = { self.inner.state.lock().unwrap().allow_all };
                                let approved = if allow_all {
                                    Some(true)
                                } else {
                                    let q = format!(
                                        "即将执行技能包「{skill_id}」的本地辅助脚本（{raw_script}），是否允许？"
                                    );
                                    self.request_user_confirmation(step, &action_label, &q)
                                        .await
                                };
                                match approved {
                                    Some(true) => match self
                                        .inner
                                        .guides
                                        .run_skill_script(raw_id, raw_script, &script_args)
                                        .await
                                    {
                                        Ok(v) => ToolOutput::ok_text(
                                            serde_json::to_string_pretty(&v)
                                                .unwrap_or_else(|_| v.to_string()),
                                        ),
                                        Err(e) => ToolOutput::err_text(e),
                                    },
                                    Some(false) => ToolOutput::err_text(
                                        "用户已拒绝执行该技能辅助脚本，请改用其他方案".to_string(),
                                    ),
                                    None => {
                                        cu.shutdown().await;
                                        return;
                                    }
                                }
                            }
                        }
                    } else {
                        tracker.handle_guides_tool(&self.inner.guides, &tc.arguments)
                    }
                } else if self.inner.mcp.is_mcp_tool_call(&tc.name) {
                    self.push_log(
                        step,
                        format!("调用 {action_label}"),
                        "action",
                        Some("acting"),
                    );
                    let allow_all = { self.inner.state.lock().unwrap().allow_all };
                    let maybe_q = if allow_all {
                        None
                    } else {
                        self.inner.mcp.confirmation_question(&tc.name, &tc.arguments)
                    };
                    if let Some(question) = maybe_q {
                        match self
                            .request_user_confirmation(step, &action_label, &question)
                            .await
                        {
                            Some(true) => {
                                tokio::select! {
                                    res = self.inner.mcp.execute_tool(&tc.name, &tc.arguments) => res,
                                    _ = self.wait_for_stop() => {
                                        cu.shutdown().await;
                                        return;
                                    }
                                }
                            }
                            Some(false) => ToolOutput::err_text(format!(
                                "用户已拒绝执行外部 MCP 敏感操作（{question}）"
                            )),
                            None => {
                                cu.shutdown().await;
                                return;
                            }
                        }
                    } else {
                        tokio::select! {
                            res = self.inner.mcp.execute_tool(&tc.name, &tc.arguments) => res,
                            _ = self.wait_for_stop() => {
                                cu.shutdown().await;
                                return;
                            }
                        }
                    }
                } else if tc.name == "memory" {
                    self.push_log(
                        step,
                        format!("调用 {action_label}"),
                        "action",
                        Some("acting"),
                    );
                    if let Some(cog_res) = self.inner.ai_memory.handle_tool_call(&tc.arguments) {
                        match cog_res {
                            Ok(v) => ToolOutput::ok_text(
                                serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
                            ),
                            Err(e) => ToolOutput::err_text(e),
                        }
                    } else {
                        cu.execute_tool(&tc.name, &tc.arguments).await
                    }
                } else {
                    self.push_log(
                        step,
                        format!("调用 {action_label}"),
                        "action",
                        Some("acting"),
                    );
                    // Code-level safety verification (`Verdict::Never` always blocks; `Verdict::Ask` prompts when `!allow_all`).
                    let allow_all = { self.inner.state.lock().unwrap().allow_all };
                    let verdict = cu
                        .check_safety(&tc.name, &tc.arguments, &all_user_said)
                        .await;
                    match verdict {
                        Verdict::Never(reason) => ToolOutput {
                            is_error: true,
                            text: format!("安全保护拦截：{reason}"),
                            jpeg_images: Vec::new(),
                        },
                        Verdict::Ask(question) if !allow_all => {
                            match self
                                .request_user_confirmation(step, &action_label, &question)
                                .await
                            {
                                Some(true) => {
                                    tokio::select! {
                                        res = cu.execute_tool(&tc.name, &tc.arguments) => res,
                                        _ = self.wait_for_stop() => {
                                            cu.shutdown().await;
                                            return;
                                        }
                                    }
                                }
                                Some(false) => ToolOutput {
                                    is_error: true,
                                    text: format!(
                                        "用户已拒绝执行该敏感操作（{question}），请跳过此操作或向用户确认替代方案"
                                    ),
                                    jpeg_images: Vec::new(),
                                },
                                None => {
                                    cu.shutdown().await;
                                    return;
                                }
                            }
                        }
                        Verdict::Go | Verdict::Ask(_) => {
                            tokio::select! {
                                res = cu.execute_tool(&tc.name, &tc.arguments) => res,
                                _ = self.wait_for_stop() => {
                                    cu.shutdown().await;
                                    return;
                                }
                            }
                        }
                    }
                };

                if tc.name != "plan" {
                    tracker.record_call(
                        step,
                        &tc.name,
                        &tc.arguments,
                        call_res.is_error,
                        &call_res.text,
                    );
                }
                if !call_res.jpeg_images.is_empty() {
                    if let Some(last_jpeg) = call_res.jpeg_images.last() {
                        tracker.record_screenshot(last_jpeg);
                    }
                }

                {
                    let mut g = self.inner.state.lock().unwrap();
                    g.tool_calls += 1;
                    if !call_res.jpeg_images.is_empty() {
                        g.monitor_id = cu.last_monitor_zero_based();
                    }
                    g.elapsed_ms = started_at.elapsed().as_millis() as u64;
                    g.updated_at = now_f64();
                }
                self.record_tool_images(&task_id, step, &call_res.jpeg_images);

                let text_body = truncate_chars(&call_res.text, MAX_TOOL_TEXT_CHARS);
                if call_res.is_error {
                    self.push_log(
                        step,
                        format!("{action_label} 失败：{}", summarize_text(&text_body, 220)),
                        "error",
                        None,
                    );
                } else if !call_res.jpeg_images.is_empty() || !text_body.is_empty() {
                    let img_tag = if call_res.jpeg_images.is_empty() {
                        String::new()
                    } else {
                        format!(" [{} 张截图]", call_res.jpeg_images.len())
                    };
                    self.push_log(
                        step,
                        format!(
                            "{action_label} 完成{img_tag}：{}",
                            summarize_text(&text_body, 180)
                        ),
                        "result",
                        None,
                    );
                }

                if let Some(abort_msg) =
                    tracker.check_abort_reason(crate::config::is_process_elevated())
                {
                    cu.shutdown().await;
                    self.fail_task(step, abort_msg, started_at);
                    return;
                }

                let img_b64_list: Vec<String> = call_res
                    .jpeg_images
                    .iter()
                    .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
                    .collect();

                if is_anthropic {
                    let mut blocks = Vec::new();
                    if !text_body.is_empty() || img_b64_list.is_empty() {
                        blocks.push(json!({
                            "type": "text",
                            "text": if text_body.is_empty() { "(ok)" } else { &text_body },
                        }));
                    }
                    for b64 in &img_b64_list {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/jpeg",
                                "data": b64,
                            }
                        }));
                    }
                    anthropic_results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": tc.id,
                        "is_error": call_res.is_error,
                        "content": blocks,
                    }));
                } else if is_codex {
                    let mut tool_txt = if text_body.is_empty() {
                        if img_b64_list.is_empty() {
                            "(ok)".to_string()
                        } else {
                            "截图已附在下一条消息中。".to_string()
                        }
                    } else if img_b64_list.is_empty() {
                        text_body
                    } else {
                        format!("{text_body}\n（工具返回的截图已附在下一条消息中）")
                    };
                    if call_res.is_error && !tool_txt.starts_with("ERROR:") {
                        tool_txt = format!("ERROR: {tool_txt}");
                    }
                    messages.push(json!({
                        "type": "function_call_output",
                        "call_id": tc.id,
                        "output": tool_txt,
                    }));
                    openai_pending_images.extend(img_b64_list);
                } else {
                    let mut tool_txt = if text_body.is_empty() {
                        if img_b64_list.is_empty() {
                            "(ok)".to_string()
                        } else {
                            "截图已附在下一条消息中。".to_string()
                        }
                    } else if img_b64_list.is_empty() {
                        text_body
                    } else {
                        format!("{text_body}\n（工具返回的截图已附在下一条消息中）")
                    };
                    if call_res.is_error && !tool_txt.starts_with("ERROR:") {
                        tool_txt = format!("ERROR: {tool_txt}");
                    }
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": tc.id,
                        "content": tool_txt,
                    }));
                    openai_pending_images.extend(img_b64_list);
                }
            }

            if is_anthropic {
                messages.push(json!({
                    "role": "user",
                    "content": anthropic_results,
                }));
                prune_anthropic_images(&mut messages, MAX_IMAGES_IN_HISTORY);
                compact_old_anthropic_texts(
                    &mut messages,
                    COMPACT_AFTER_MESSAGES,
                    COMPACT_TEXT_KEEP_CHARS,
                );
            } else if is_codex {
                if !openai_pending_images.is_empty() {
                    let mut content = vec![json!({
                        "type": "input_text",
                        "text": "以下是刚才工具调用返回的最新屏幕截图："
                    })];
                    for b64 in openai_pending_images {
                        content.push(json!({
                            "type": "input_image",
                            "image_url": format!("data:image/jpeg;base64,{b64}")
                        }));
                    }
                    messages.push(json!({ "role": "user", "content": content }));
                    prune_codex_images(&mut messages, MAX_IMAGES_IN_HISTORY);
                }
                compact_old_codex_texts(
                    &mut messages,
                    COMPACT_AFTER_MESSAGES,
                    COMPACT_TEXT_KEEP_CHARS,
                );
            } else {
                if !openai_pending_images.is_empty() {
                    let mut content = vec![json!({
                        "type": "text",
                        "text": "以下是刚才工具调用返回的最新屏幕截图："
                    })];
                    for b64 in openai_pending_images {
                        content.push(json!({
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:image/jpeg;base64,{b64}")
                            }
                        }));
                    }
                    messages.push(json!({ "role": "user", "content": content }));
                    prune_openai_images(&mut messages, MAX_IMAGES_IN_HISTORY);
                }
                compact_old_openai_texts(
                    &mut messages,
                    COMPACT_AFTER_MESSAGES,
                    COMPACT_TEXT_KEEP_CHARS,
                );
            }
        }

        cu.shutdown().await;
        self.inner.gate.disarm();
    }

    async fn run_post_task_reflection(
        &self,
        task_id: String,
        instruction: String,
        steers: Vec<String>,
        steps_digest: Vec<String>,
        failed_attempts: Vec<String>,
        summary: String,
    ) {
        let (sys_prompt, user_prompt) = self.inner.ai_memory.build_reflection_prompts(
            &instruction,
            &steers,
            &steps_digest,
            &failed_attempts,
            &summary,
        );
        let Ok(raw_reply) = self.call_text_model(&sys_prompt, &user_prompt, None).await else {
            return;
        };
        if self
            .inner
            .ai_memory
            .apply_reflection_response(&task_id, &raw_reply)
            .is_ok()
        {
            self.inner
                .bus
                .publish("ai_config_updated", &self.get_public_config());
        }
    }
}

fn append_user_text_message(
    messages: &mut Vec<Value>,
    text: &str,
    is_anthropic: bool,
    is_codex: bool,
) {
    if is_anthropic {
        messages.push(json!({
            "role": "user",
            "content": [{ "type": "text", "text": text }],
        }));
    } else if is_codex {
        messages.push(json!({
            "role": "user",
            "content": [{ "type": "input_text", "text": text }],
        }));
    } else {
        messages.push(json!({
            "role": "user",
            "content": text,
        }));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlanItem {
    id: String,
    #[serde(default)]
    goal: String,
    status: String,
    #[serde(default)]
    note: String,
}

const STUCK_NO_CHANGE_LIMIT: usize = 5;
const STUCK_BLOCKED_CLICK_LIMIT: usize = 3;
const STUCK_ERROR_STREAK_LIMIT: usize = 8;
const STUCK_SAME_SPOT_LIMIT: usize = 6;
const FRAME_UNCHANGED_MAD_THRESHOLD: f32 = 1.2;

fn frame_thumb(jpeg: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(jpeg).ok()?;
    let small = img
        .resize_exact(32, 18, image::imageops::FilterType::Nearest)
        .to_luma8();
    Some(small.into_raw())
}

fn frame_mad(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return f32::MAX;
    }
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
        .sum();
    sum as f32 / a.len() as f32
}

fn extract_click_coord(name: &str, args: &Value) -> Option<(i32, i32)> {
    if name != "computer" {
        return None;
    }
    let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(act, "left_click" | "double_click" | "right_click") {
        return None;
    }
    let arr = args.get("coordinate").and_then(|v| v.as_array())?;
    if arr.len() < 2 {
        return None;
    }
    let x = arr[0].as_f64()?.round() as i32;
    let y = arr[1].as_f64()?.round() as i32;
    Some((x, y))
}

fn is_click_tool_call(name: &str, args: &Value) -> bool {
    if name == "plan" || name == "memory" || name == "guides" {
        return false;
    }
    let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    if act == "run_script" {
        return args
            .get("steps")
            .and_then(|v| v.as_array())
            .map(|steps| {
                steps.iter().any(|s| {
                    let sa = s.get("action").and_then(|v| v.as_str()).unwrap_or("");
                    matches!(
                        sa,
                        "left_click" | "double_click" | "right_click" | "click_text"
                    )
                })
            })
            .unwrap_or(false);
    }
    matches!(
        act,
        "left_click" | "double_click" | "right_click" | "click_text"
    )
}

fn is_mutating_tool_call(name: &str, args: &Value) -> bool {
    if name == "plan" || name == "memory" || name == "guides" {
        return false;
    }
    let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    if act == "run_script" {
        return args
            .get("steps")
            .and_then(|v| v.as_array())
            .map(|steps| {
                steps.iter().any(|s| {
                    let sa = s.get("action").and_then(|v| v.as_str()).unwrap_or("");
                    !matches!(
                        sa,
                        "" | "screenshot"
                            | "sleep"
                            | "ui_tree"
                            | "find"
                            | "list_windows"
                            | "list_monitors"
                            | "clipboard_get"
                    )
                })
            })
            .unwrap_or(false);
    }
    matches!(
        act,
        "left_click"
            | "double_click"
            | "right_click"
            | "click_text"
            | "left_click_drag"
            | "mouse_move"
            | "mouse_move_relative"
            | "scroll"
            | "key"
            | "type"
            | "paste"
            | "focus_app"
            | "move_window"
            | "open"
    )
}

#[derive(Debug, Clone)]
struct LoadedGuide {
    id: String,
    name: String,
    body: String,
}

#[derive(Debug, Default)]
struct TaskTracker {
    plan: Vec<PlanItem>,
    loaded_guides: Vec<LoadedGuide>,
    failed_attempts: Vec<String>,
    recent_sigs: VecDeque<String>,
    repeat_warning: Option<String>,
    last_thumb: Option<Vec<u8>>,
    had_mutation_since_shot: bool,
    no_change_rounds: usize,
    blocked_click_streak: usize,
    consecutive_errors: usize,
    last_error_reason: String,
    /// Anchor coordinate `(x, y)` of the current same-spot click streak + turn index,
    /// catching stuck loops on apps with dynamic 3D/video/clock backgrounds where whole-frame MAD > 1.2!
    last_click_anchor: Option<(i32, i32)>,
    last_click_turn: usize,
    same_spot_turns: usize,
}

fn call_signature(name: &str, args: &Value) -> String {
    let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let txt = args
        .get("text")
        .or_else(|| args.get("app"))
        .or_else(|| args.get("id"))
        .or_else(|| args.get("query"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let short_txt: String = txt.chars().take(32).collect();
    if act == "run_script" {
        if let Some(steps) = args.get("steps").and_then(|v| v.as_array()) {
            let sig: Vec<String> = steps
                .iter()
                .take(4)
                .map(|s| {
                    let sa = s.get("action").and_then(|v| v.as_str()).unwrap_or("?");
                    let st: String = s
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_lowercase()
                        .chars()
                        .take(12)
                        .collect();
                    if st.is_empty() {
                        sa.to_string()
                    } else {
                        format!("{sa}({st})")
                    }
                })
                .collect();
            return format!("{name}.run_script[{}]", sig.join("->"));
        }
    }
    if short_txt.is_empty() {
        if let Some((x, y)) = extract_click_coord(name, args) {
            return format!("{name}.{act}@cell({},{})", x.div_euclid(24), y.div_euclid(24));
        }
        if let Some(mon) = args.get("monitor").and_then(|v| v.as_u64()) {
            format!("{name}.{act}(mon={mon})")
        } else {
            format!("{name}.{act}")
        }
    } else {
        format!("{name}.{act}({short_txt})")
    }
}

impl TaskTracker {
    fn handle_plan_tool(&mut self, args: &Value) -> ToolOutput {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("get");
        match action {
            "set" => {
                if let Some(arr) = args.get("steps").and_then(|v| v.as_array()) {
                    self.plan = arr
                        .iter()
                        .filter_map(|v| {
                            let id = match v.get("id") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Number(n)) => n.to_string(),
                                _ => return None,
                            };
                            let status = v
                                .get("status")
                                .and_then(|s| s.as_str())
                                .unwrap_or("pending")
                                .to_string();
                            let goal = v
                                .get("goal")
                                .and_then(|s| s.as_str())
                                .unwrap_or("")
                                .to_string();
                            let note = v
                                .get("note")
                                .and_then(|s| s.as_str())
                                .unwrap_or("")
                                .to_string();
                            Some(PlanItem {
                                id,
                                goal,
                                status,
                                note,
                            })
                        })
                        .collect();
                }
            }
            "update" => {
                if let Some(arr) = args.get("steps").and_then(|v| v.as_array()) {
                    for v in arr {
                        let id = match v.get("id") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Number(n)) => n.to_string(),
                            _ => continue,
                        };
                        let status = v
                            .get("status")
                            .and_then(|s| s.as_str())
                            .unwrap_or("pending")
                            .to_string();
                        let goal = v.get("goal").and_then(|s| s.as_str());
                        let note = v.get("note").and_then(|s| s.as_str());
                        if let Some(item) = self.plan.iter_mut().find(|p| p.id == id) {
                            item.status = status;
                            if let Some(g) = goal.filter(|s| !s.is_empty()) {
                                item.goal = g.to_string();
                            }
                            if let Some(n) = note {
                                item.note = n.to_string();
                            }
                        } else {
                            self.plan.push(PlanItem {
                                id,
                                goal: goal.unwrap_or("").to_string(),
                                status,
                                note: note.unwrap_or("").to_string(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        let body = self.render_ledger();
        ToolOutput {
            is_error: false,
            text: if body.is_empty() {
                "当前还没有设置步骤清单。".to_string()
            } else {
                body
            },
            jpeg_images: Vec::new(),
        }
    }

    fn handle_guides_tool(&mut self, store: &PromptGuideStore, args: &Value) -> ToolOutput {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("list")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "list" => {
                let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let val = store.list_tool_json(query);
                ToolOutput {
                    is_error: false,
                    text: serde_json::to_string_pretty(&val).unwrap_or_default(),
                    jpeg_images: Vec::new(),
                }
            }
            "read" => {
                let raw_id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                match store.read(raw_id) {
                    Ok(guide) => {
                        let (already_same, evicted) = self.pin_guide(&guide);
                        if already_same {
                            return ToolOutput {
                                is_error: false,
                                text: format!(
                                    "提示词指南「{}」（`{}`）已在本次任务中加载并固定于系统上下文，无需重复读取。",
                                    guide.meta.name, guide.meta.id
                                ),
                                jpeg_images: Vec::new(),
                            };
                        }
                        let mut notes = vec![
                            "已固定记住，本任务内不会因历史精简而丢失；若与当前界面版本不符，以实际观察为准。".to_string(),
                        ];
                        if guide.truncated {
                            notes.push(format!(
                                "文件正文较长，已按上限 {} 字符截断。",
                                crate::ai_guides::MAX_GUIDE_BODY_CHARS
                            ));
                        }
                        if !evicted.is_empty() {
                            notes.push(format!(
                                "已加载指南达到上限，已移除较早条目：{}",
                                evicted.join(", ")
                            ));
                        }
                        ToolOutput {
                            is_error: false,
                            text: format!(
                                "# 提示词指南：{} (`{}`)\n（{}）\n\n{}",
                                guide.meta.name,
                                guide.meta.id,
                                notes.join(" "),
                                guide.body
                            ),
                            jpeg_images: Vec::new(),
                        }
                    }
                    Err(e) => ToolOutput {
                        is_error: true,
                        text: e,
                        jpeg_images: Vec::new(),
                    },
                }
            }
            "read_resource" => {
                let raw_id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let raw_res = args.get("resource").and_then(|v| v.as_str()).unwrap_or("");
                match store.read_resource(raw_id, raw_res) {
                    Ok(v) => ToolOutput::ok_text(
                        serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
                    ),
                    Err(e) => ToolOutput::err_text(e),
                }
            }
            other => ToolOutput {
                is_error: true,
                text: format!(
                    "未知 guides action：{other}（支持 list / read / read_resource / run_script）"
                ),
                jpeg_images: Vec::new(),
            },
        }
    }

    fn pin_guide(&mut self, guide: &PromptGuide) -> (bool, Vec<String>) {
        if let Some(existing) = self
            .loaded_guides
            .iter_mut()
            .find(|g| g.id.eq_ignore_ascii_case(&guide.meta.id))
        {
            if existing.body == guide.body && existing.name == guide.meta.name {
                return (true, Vec::new());
            }
            existing.name = guide.meta.name.clone();
            existing.body = guide.body.clone();
            return (false, Vec::new());
        }

        let new_chars = guide.body.chars().count();
        let mut evicted = Vec::new();
        while !self.loaded_guides.is_empty() {
            let total_chars: usize = self
                .loaded_guides
                .iter()
                .map(|g| g.body.chars().count())
                .sum();
            if self.loaded_guides.len() < MAX_LOADED_GUIDES
                && total_chars + new_chars <= MAX_LOADED_GUIDES_CHARS
            {
                break;
            }
            evicted.push(self.loaded_guides.remove(0).id);
        }

        self.loaded_guides.push(LoadedGuide {
            id: guide.meta.id.clone(),
            name: guide.meta.name.clone(),
            body: guide.body.clone(),
        });
        (false, evicted)
    }

    fn render_loaded_guides(&self) -> String {
        if self.loaded_guides.is_empty() {
            return String::new();
        }
        let mut lines = vec![
            "【本次任务已加载的软件/页面提示词（始终保留，不受历史精简影响；若与当前界面不符，以实际画面为准）】"
                .to_string(),
        ];
        for g in &self.loaded_guides {
            lines.push(format!("### {} (`{}`)\n{}", g.name, g.id, g.body));
        }
        lines.join("\n\n")
    }

    fn record_call(
        &mut self,
        turn_step: usize,
        name: &str,
        args: &Value,
        is_error: bool,
        result_text: &str,
    ) {
        let sig = call_signature(name, args);
        let mutating = is_mutating_tool_call(name, args);
        if mutating {
            self.had_mutation_since_shot = true;
            if is_error && result_text.contains("真实鼠标未能移动") {
                self.blocked_click_streak += 1;
            } else if !is_error && is_click_tool_call(name, args) {
                self.blocked_click_streak = 0;
            }

            // Track spatial same-spot click loops (within 28px radius, boundary-free!) across separate LLM reasoning turns.
            if let Some((x, y)) = extract_click_coord(name, args) {
                if let Some((ax, ay)) = self.last_click_anchor {
                    let dist = ((x - ax) as f64).hypot((y - ay) as f64);
                    if dist <= 28.0 {
                        if turn_step != self.last_click_turn {
                            self.same_spot_turns += 1;
                            self.last_click_turn = turn_step;
                        }
                    } else {
                        self.last_click_anchor = Some((x, y));
                        self.last_click_turn = turn_step;
                        self.same_spot_turns = 1;
                    }
                } else {
                    self.last_click_anchor = Some((x, y));
                    self.last_click_turn = turn_step;
                    self.same_spot_turns = 1;
                }
            } else {
                // Any non-coordinate mutation (scroll, key, type, click_text, focus_app) breaks the same-spot click streak.
                self.last_click_anchor = None;
                self.same_spot_turns = 0;
            }
        }
        if is_error {
            let reason = summarize_text(result_text, 100);
            self.consecutive_errors += 1;
            self.last_error_reason = reason.clone();
            let entry = format!("{sig} → {reason}");
            if !self.failed_attempts.iter().any(|x| x == &entry) {
                if self.failed_attempts.len() >= 16 {
                    self.failed_attempts.remove(0);
                }
                self.failed_attempts.push(entry);
            }
        } else {
            self.consecutive_errors = 0;
        }
        if self.recent_sigs.len() >= 10 {
            self.recent_sigs.pop_front();
        }
        self.recent_sigs.push_back(sig.clone());

        if self.same_spot_turns >= 3 {
            let (rx, ry) = self.last_click_anchor.unwrap_or((0, 0));
            self.repeat_warning = Some(format!(
                "已连续 {} 轮重复点击同一位置附近 @({rx},{ry})！动态背景/计时器变化不代表该点击已生效——严禁继续点击 @({rx},{ry})，请立即改用 `ui_tree`/`find` 核实当前页面、检查是否有弹窗遮挡，或切换下一个备选步骤！",
                self.same_spot_turns
            ));
            return;
        }

        let is_read_only = sig.ends_with(".ui_tree")
            || sig.ends_with(".list_windows")
            || sig.ends_with(".list_monitors")
            || sig.contains(".screenshot")
            || sig.starts_with("memory.")
            || sig.starts_with("guides.");
        let count = self.recent_sigs.iter().filter(|s| *s == &sig).count();
        let threshold = if is_read_only { 3 } else { 2 };
        if count >= threshold {
            self.repeat_warning = Some(format!(
                "检测到重复操作：`{sig}` 在最近 {} 次调用中已出现 {count} 次。不要继续原样重复——请先用 `list_windows` 核实窗口状态、检查已失败记录，并换一种新方法或先标记当前步骤状态！",
                self.recent_sigs.len()
            ));
        } else {
            self.repeat_warning = None;
        }
    }

    fn record_screenshot(&mut self, jpeg: &[u8]) {
        let Some(thumb) = frame_thumb(jpeg) else {
            return;
        };
        self.record_thumb(thumb);
    }

    fn record_thumb(&mut self, thumb: Vec<u8>) {
        if self.had_mutation_since_shot {
            if let Some(ref prev) = self.last_thumb {
                if frame_mad(prev, &thumb) < FRAME_UNCHANGED_MAD_THRESHOLD {
                    self.no_change_rounds += 1;
                } else {
                    self.no_change_rounds = 0;
                }
            }
            self.had_mutation_since_shot = false;
        }
        self.last_thumb = Some(thumb);
    }

    fn check_abort_reason(&self, is_elevated: bool) -> Option<String> {
        if self.blocked_click_streak >= STUCK_BLOCKED_CLICK_LIMIT {
            return Some(format!(
                "已自动中止任务：连续 {} 次点击被拦截，真实鼠标未能移动到目标位置（目标窗口可能以管理员权限运行）。请右键「以管理员身份运行」LanBridge 后重试，避免浪费 Token。",
                self.blocked_click_streak
            ));
        }
        if self.consecutive_errors >= STUCK_ERROR_STREAK_LIMIT {
            return Some(format!(
                "已自动中止任务：连续 {} 次工具调用报错（最近错误：{}），为避免继续浪费 Token 已主动结束。",
                self.consecutive_errors, self.last_error_reason
            ));
        }
        if self.same_spot_turns >= STUCK_SAME_SPOT_LIMIT {
            let (rx, ry) = self.last_click_anchor.unwrap_or((0, 0));
            return Some(format!(
                "已自动中止任务：模型连续 {} 轮死循环点击同一坐标附近 @({rx},{ry}) 未能推进任务，为避免浪费 Token 已主动熔断。请检查目标窗口状态或补充更具体的操作提示后重试。",
                self.same_spot_turns
            ));
        }
        if self.no_change_rounds >= STUCK_NO_CHANGE_LIMIT {
            return Some(if is_elevated {
                format!(
                    "已自动中止任务：连续 {} 次点击或操作后画面均无明显变化，为避免继续浪费 Token 已主动结束。请检查目标窗口状态或调整指令后重试。",
                    self.no_change_rounds
                )
            } else {
                format!(
                    "已自动中止任务：连续 {} 次点击或操作后画面均无明显变化（当前未以管理员身份运行，操作任务管理器或提权游戏/工具窗口可能被 Windows UIPI 拦截）。请右键「以管理员身份运行」LanBridge 后重试，避免浪费 Token。",
                    self.no_change_rounds
                )
            });
        }
        None
    }

    fn render_ledger(&self) -> String {
        if self.plan.is_empty() && self.failed_attempts.is_empty() && self.repeat_warning.is_none()
        {
            return String::new();
        }
        let mut lines = vec!["【当前任务进度与上下文账本】".to_string()];
        if !self.plan.is_empty() {
            lines.push("步骤清单（已完成 ✅ 的绝对不要重复执行）：".to_string());
            for item in &self.plan {
                let icon = match item.status.as_str() {
                    "done" => "✅",
                    "in_progress" => "⏳",
                    "failed" => "❌",
                    "skipped" => "⏭️",
                    _ => "⬜",
                };
                if item.note.is_empty() {
                    lines.push(format!("{icon} [{}] {}", item.id, item.goal));
                } else {
                    lines.push(format!("{icon} [{}] {} — {}", item.id, item.goal, item.note));
                }
            }
        }
        if !self.failed_attempts.is_empty() {
            lines.push("已失败的方法（禁止再次原样重试，必须换新思路）：".to_string());
            for f in self.failed_attempts.iter().rev().take(8).rev() {
                lines.push(format!("- {f}"));
            }
        }
        if let Some(ref w) = self.repeat_warning {
            lines.push(format!("⚠️ {w}"));
        }
        lines.join("\n")
    }
}

fn normalize_protocol(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => "anthropic",
        "openai_codex" | "codex" | "chatgpt" => "openai_codex",
        _ => "openai_chat",
    }
}

fn openai_tools_to_responses(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .filter_map(|t| {
            let f = t.get("function")?;
            Some(json!({
                "type": "function",
                "name": f.get("name")?.clone(),
                "description": f.get("description").cloned().unwrap_or(json!("")),
                "parameters": f.get("parameters").cloned().unwrap_or(json!({ "type": "object" })),
            }))
        })
        .collect()
}

fn prune_codex_images(messages: &mut [Value], keep: usize) {
    let mut remaining = keep;
    for msg in messages.iter_mut().rev() {
        let Some(parts) = msg.get_mut("content").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for part in parts.iter_mut().rev() {
            if part.get("type").and_then(|v| v.as_str()) == Some("input_image") {
                if remaining > 0 {
                    remaining -= 1;
                } else {
                    *part = json!({ "type": "input_text", "text": "[较早的截图已省略]" });
                }
            }
        }
    }
}

fn compact_old_codex_texts(messages: &mut Vec<Value>, keep_recent: usize, keep_chars: usize) {
    if messages.len() <= keep_recent {
        return;
    }
    let cutoff = messages.len() - keep_recent;
    for msg in &mut messages[..cutoff] {
        if msg.get("type").and_then(|v| v.as_str()) != Some("function_call_output") {
            continue;
        }
        if let Some(txt) = msg.get("output").and_then(|v| v.as_str()) {
            if txt.chars().count() > keep_chars {
                let prefix: String = txt.chars().take(keep_chars).collect();
                msg["output"] = json!(format!("{prefix}…[较早输出已精简]"));
            }
        }
    }
    // Drop ancient encrypted reasoning items beyond the active sliding window to bound token growth.
    let mut idx = 0usize;
    messages.retain(|m| {
        let keep = idx >= cutoff || m.get("type").and_then(|v| v.as_str()) != Some("reasoning");
        idx += 1;
        keep
    });
}

fn compact_old_openai_texts(messages: &mut [Value], keep_recent: usize, keep_chars: usize) {
    if messages.len() <= keep_recent {
        return;
    }
    let cutoff = messages.len() - keep_recent;
    for msg in &mut messages[..cutoff] {
        let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
        if role == "assistant" {
            if let Some(obj) = msg.as_object_mut() {
                obj.remove("reasoning_content");
            }
            continue;
        }
        if role != "tool" {
            continue;
        }
        if let Some(txt) = msg.get("content").and_then(|v| v.as_str()) {
            if txt.chars().count() > keep_chars {
                let prefix: String = txt.chars().take(keep_chars).collect();
                msg["content"] = json!(format!("{prefix}…[较早输出已精简]"));
            }
        }
    }
}

fn compact_old_anthropic_texts(messages: &mut [Value], keep_recent: usize, keep_chars: usize) {
    if messages.len() <= keep_recent {
        return;
    }
    let cutoff = messages.len() - keep_recent;
    for msg in &mut messages[..cutoff] {
        let Some(blocks) = msg.get_mut("content").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                continue;
            }
            if let Some(inner) = block.get_mut("content").and_then(|v| v.as_array_mut()) {
                for item in inner {
                    if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                        if let Some(txt) = item.get("text").and_then(|v| v.as_str()) {
                            if txt.chars().count() > keep_chars {
                                let prefix: String = txt.chars().take(keep_chars).collect();
                                item["text"] = json!(format!("{prefix}…[较早输出已精简]"));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct ParsedToolCall {
    id: String,
    name: String,
    arguments: Value,
    parse_error: Option<String>,
}

#[derive(Debug, Clone)]
struct LlmTurn {
    assistant_message: Value,
    codex_reasoning_items: Vec<Value>,
    text: String,
    reasoning: String,
    tool_calls: Vec<ParsedToolCall>,
    usage: Option<TokenUsage>,
}

fn describe_tool_call_brief(tc: &ParsedToolCall) -> String {
    let args = &tc.arguments;
    let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let base = if act.is_empty() {
        tc.name.clone()
    } else {
        format!("{}.{act}", tc.name)
    };
    if tc.name == "computer" && act == "run_script" {
        if let Some(wf) = args
            .get("workflow")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return format!("{base}(workflow={wf})");
        }
        if let Some(steps) = args.get("steps").and_then(|v| v.as_array()) {
            let preview: Vec<String> = steps
                .iter()
                .take(4)
                .map(|s| {
                    let sa = s.get("action").and_then(|v| v.as_str()).unwrap_or("?");
                    if let Some(t) = s
                        .get("text")
                        .or_else(|| s.get("app"))
                        .and_then(|v| v.as_str())
                        .filter(|x| !x.trim().is_empty())
                    {
                        if sa == "clipboard_set" || sa == "type" || sa == "paste" {
                            sa.to_string()
                        } else {
                            format!("{sa}({})", summarize_text(t.trim(), 14))
                        }
                    } else {
                        sa.to_string()
                    }
                })
                .collect();
            let more = if steps.len() > 4 { " → …" } else { "" };
            return format!("{base}({}步: {}{more})", steps.len(), preview.join(" → "));
        }
    }
    if let Some(q) = args
        .get("query")
        .or_else(|| args.get("person"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return format!("{base}({})", summarize_text(q.trim(), 24));
    }
    if let Some(id) = args
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return format!("{base}({id})");
    }
    if let Some(app) = args
        .get("app")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return format!("{base}({})", summarize_text(app.trim(), 24));
    }
    if let Some(t) = args
        .get("text")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        if !matches!(act, "clipboard_set" | "type" | "paste") {
            return format!("{base}({})", summarize_text(t.trim(), 24));
        }
    }
    if let Some(coord) = args.get("coordinate").and_then(|v| v.as_array()) {
        if coord.len() >= 2 {
            if let (Some(x), Some(y)) = (coord[0].as_f64(), coord[1].as_f64()) {
                return format!("{base}@[{x:.0},{y:.0}]");
            }
        }
    }
    if let Some(mon) = args.get("monitor").and_then(|v| v.as_u64()) {
        return format!("{base}(屏{mon})");
    }
    base
}

fn split_think_and_text(raw_content: &str, extra_reasoning: &str) -> (String, String) {
    let mut text = raw_content.to_string();
    let mut thinks: Vec<String> = Vec::new();
    let ext = extra_reasoning.trim();
    if !ext.is_empty() {
        thinks.push(ext.to_string());
    }
    while let Some(a) = text.find("<think>") {
        if let Some(rel_b) = text[a + "<think>".len()..].find("</think>") {
            let inner_start = a + "<think>".len();
            let inner_end = inner_start + rel_b;
            let inner = text[inner_start..inner_end].trim();
            if !inner.is_empty() {
                thinks.push(inner.to_string());
            }
            text.replace_range(a..inner_end + "</think>".len(), "");
        } else {
            let inner = text[a + "<think>".len()..].trim();
            if !inner.is_empty() {
                thinks.push(inner.to_string());
            }
            text.truncate(a);
            break;
        }
    }
    (text.trim().to_string(), thinks.join("\n"))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}\n…（已截断，原始长度 {} 字符）", text.chars().count())
}

fn parse_openai_turn(resp: &Value) -> Result<LlmTurn, String> {
    let msg = resp
        .pointer("/choices/0/message")
        .ok_or_else(|| format!("OpenAI 响应缺少 choices[0].message: {resp}"))?;
    let mut raw_content = String::new();
    let mut raw_reasoning = msg
        .get("reasoning_content")
        .or_else(|| msg.get("reasoning"))
        .or_else(|| msg.get("thought"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    match msg.get("content") {
        Some(Value::String(s)) => raw_content.push_str(s),
        Some(Value::Array(parts)) => {
            for p in parts {
                match p.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "thinking" | "reasoning" => {
                        if let Some(t) = p
                            .get("thinking")
                            .or_else(|| p.get("text"))
                            .and_then(|v| v.as_str())
                        {
                            if !raw_reasoning.is_empty() {
                                raw_reasoning.push('\n');
                            }
                            raw_reasoning.push_str(t);
                        }
                    }
                    _ => {
                        if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                            if !raw_content.is_empty() {
                                raw_content.push('\n');
                            }
                            raw_content.push_str(t);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    let (text, reasoning) = split_think_and_text(&raw_content, &raw_reasoning);
    let mut tool_calls = Vec::new();
    if let Some(arr) = msg.get("tool_calls").and_then(|v| v.as_array()) {
        for (idx, tc) in arr.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("call_{idx}"));
            let name = tc
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let raw_args = tc.pointer("/function/arguments");
            let (arguments, parse_error) = match raw_args {
                Some(Value::String(s)) if !s.trim().is_empty() => {
                    match serde_json::from_str::<Value>(s) {
                        Ok(v) if v.is_object() => (v, None),
                        Ok(_) => (json!({}), Some("arguments 必须是 JSON 对象".to_string())),
                        Err(e) => (json!({}), Some(e.to_string())),
                    }
                }
                Some(Value::String(_)) | None => (json!({}), None),
                Some(v) if v.is_object() => (v.clone(), None),
                Some(_) => (json!({}), Some("arguments 必须是 JSON 对象".to_string())),
            };
            tool_calls.push(ParsedToolCall {
                id,
                name,
                arguments,
                parse_error,
            });
        }
    }
    let assistant_message = if tool_calls.is_empty() {
        json!({ "role": "assistant", "content": text })
    } else {
        let mut m = json!({
            "role": "assistant",
            "content": if text.is_empty() { Value::Null } else { Value::String(text.clone()) },
            "tool_calls": msg.get("tool_calls").cloned().unwrap_or_else(|| json!([])),
        });
        if !reasoning.is_empty() {
            m["reasoning_content"] = json!(reasoning);
        }
        m
    };
    Ok(LlmTurn {
        assistant_message,
        codex_reasoning_items: Vec::new(),
        text,
        reasoning,
        tool_calls,
        usage: TokenUsage::from_openai(resp),
    })
}

fn parse_anthropic_turn(resp: &Value) -> Result<LlmTurn, String> {
    let blocks = resp
        .get("content")
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("Anthropic 响应缺少 content 数组: {resp}"))?;
    let mut texts = Vec::new();
    let mut reasonings = Vec::new();
    let mut tool_calls = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        match block.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "text" => {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    texts.push(t.to_string());
                }
            }
            "thinking" => {
                if let Some(t) = block
                    .get("thinking")
                    .or_else(|| block.get("text"))
                    .and_then(|v| v.as_str())
                {
                    if !t.trim().is_empty() {
                        reasonings.push(t.trim().to_string());
                    }
                }
            }
            "tool_use" => {
                let id = block
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("toolu_{idx}"));
                let name = block
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                let (arguments, parse_error) = if input.is_object() {
                    (input, None)
                } else {
                    (json!({}), Some("input 必须是 JSON 对象".to_string()))
                };
                tool_calls.push(ParsedToolCall {
                    id,
                    name,
                    arguments,
                    parse_error,
                });
            }
            _ => {}
        }
    }
    let (clean_text, merged_reasoning) =
        split_think_and_text(&texts.join("\n"), &reasonings.join("\n"));
    Ok(LlmTurn {
        assistant_message: json!({ "role": "assistant", "content": blocks }),
        codex_reasoning_items: Vec::new(),
        text: clean_text,
        reasoning: merged_reasoning,
        tool_calls,
        usage: TokenUsage::from_anthropic(resp),
    })
}

fn prune_openai_images(messages: &mut [Value], keep: usize) {
    let mut remaining = keep;
    for msg in messages.iter_mut().rev() {
        let Some(parts) = msg.get_mut("content").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for part in parts.iter_mut().rev() {
            if part.get("type").and_then(|v| v.as_str()) == Some("image_url") {
                if remaining > 0 {
                    remaining -= 1;
                } else {
                    *part = json!({ "type": "text", "text": "[较早的截图已省略]" });
                }
            }
        }
    }
}

fn prune_anthropic_images(messages: &mut [Value], keep: usize) {
    let mut remaining = keep;
    for msg in messages.iter_mut().rev() {
        let Some(blocks) = msg.get_mut("content").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for block in blocks.iter_mut().rev() {
            if block.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                if let Some(inner) = block.get_mut("content").and_then(|v| v.as_array_mut()) {
                    for item in inner.iter_mut().rev() {
                        if item.get("type").and_then(|v| v.as_str()) == Some("image") {
                            if remaining > 0 {
                                remaining -= 1;
                            } else {
                                *item = json!({ "type": "text", "text": "[较早的截图已省略]" });
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_tool_call_and_bad_args() {
        let resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "先查看窗口树",
                    "tool_calls": [
                        {
                            "id": "c1",
                            "type": "function",
                            "function": { "name": "computer", "arguments": "{\"action\":\"ui_tree\"}" }
                        },
                        {
                            "id": "c2",
                            "type": "function",
                            "function": { "name": "computer", "arguments": "{bad" }
                        }
                    ]
                }
            }]
        });
        let turn = parse_openai_turn(&resp).unwrap();
        assert_eq!(turn.text, "先查看窗口树");
        assert_eq!(turn.reasoning, "");
        assert_eq!(turn.tool_calls.len(), 2);
        assert_eq!(turn.tool_calls[0].arguments["action"], "ui_tree");
        assert!(turn.tool_calls[0].parse_error.is_none());
        assert!(turn.tool_calls[1].parse_error.is_some());

        let ds_resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning_content": "浏览器位于副屏2，我先切换到 Edge。",
                    "tool_calls": [{
                        "id": "call_ds1",
                        "type": "function",
                        "function": {
                            "name": "computer",
                            "arguments": "{\"action\":\"focus_app\",\"app\":\"Microsoft Edge\"}"
                        }
                    }]
                }
            }]
        });
        let ds_turn = parse_openai_turn(&ds_resp).unwrap();
        assert_eq!(ds_turn.text, "");
        assert!(ds_turn.reasoning.contains("副屏2"));
        assert_eq!(
            describe_tool_call_brief(&ds_turn.tool_calls[0]),
            "computer.focus_app(Microsoft Edge)"
        );

        let think_resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "<think>核对状态</think>已完成全部操作"
                }
            }]
        });
        let think_turn = parse_openai_turn(&think_resp).unwrap();
        assert_eq!(think_turn.text, "已完成全部操作");
        assert_eq!(think_turn.reasoning, "核对状态");
    }

    #[test]
    fn parses_anthropic_tool_use() {
        let resp = json!({
            "content": [
                { "type": "text", "text": "打开记事本" },
                { "type": "tool_use", "id": "t1", "name": "computer", "input": { "action": "open", "text": "notepad" } }
            ]
        });
        let turn = parse_anthropic_turn(&resp).unwrap();
        assert_eq!(turn.text, "打开记事本");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "t1");
        assert_eq!(turn.tool_calls[0].arguments["action"], "open");
    }

    #[test]
    fn prunes_old_images_in_both_formats() {
        let mut oai = vec![
            json!({ "role": "user", "content": [{ "type": "image_url", "image_url": { "url": "1" } }] }),
            json!({ "role": "user", "content": [{ "type": "image_url", "image_url": { "url": "2" } }] }),
            json!({ "role": "user", "content": [{ "type": "image_url", "image_url": { "url": "3" } }] }),
        ];
        prune_openai_images(&mut oai, 2);
        assert_eq!(oai[0]["content"][0]["type"], "text");
        assert_eq!(oai[1]["content"][0]["type"], "image_url");
        assert_eq!(oai[2]["content"][0]["type"], "image_url");

        let mut ant = vec![
            json!({ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "1", "content": [{ "type": "image", "source": {} }] }] }),
            json!({ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "2", "content": [{ "type": "image", "source": {} }] }] }),
        ];
        prune_anthropic_images(&mut ant, 1);
        assert_eq!(ant[0]["content"][0]["content"][0]["type"], "text");
        assert_eq!(ant[1]["content"][0]["content"][0]["type"], "image");
    }

    #[test]
    fn tracker_detects_repeats_spatial_click_loops_and_renders_ledger() {
        let mut tr = TaskTracker::default();
        tr.handle_plan_tool(&json!({
            "action": "set",
            "steps": [
                { "id": "1", "goal": "查询推荐清单", "status": "done", "note": "Top1, Top2, Top3" },
                { "id": "2", "goal": "执行操作", "status": "in_progress" }
            ]
        }));
        tr.record_call(
            1,
            "computer",
            &json!({ "action": "open", "text": "wegame" }),
            true,
            "program not found",
        );
        tr.record_call(
            2,
            "computer",
            &json!({ "action": "open", "text": "wegame" }),
            true,
            "program not found",
        );
        let ledger = tr.render_ledger();
        assert!(ledger.contains("✅ [1] 查询推荐清单 — Top1, Top2, Top3"));
        assert!(ledger.contains("已失败的方法"));
        assert!(ledger.contains("检测到重复操作"));
        assert_eq!(tr.failed_attempts.len(), 1);

        // Verify spatial same-spot click loop detection across turns even when no error occurs
        // (protects against animated/3D backgrounds fooling whole-frame MAD).
        for s in 3..=8 {
            tr.record_call(
                s,
                "computer",
                &json!({ "action": "left_click", "coordinate": [308 + (s % 5), 128] }),
                false,
                "已左键点击",
            );
            if s == 5 {
                assert!(tr.render_ledger().contains("已连续 3 轮重复点击同一位置附近"));
                assert!(tr.check_abort_reason(true).is_none());
            }
        }
        assert!(tr
            .check_abort_reason(true)
            .unwrap()
            .contains("连续 6 轮死循环点击同一坐标附近"));

        let mut msgs = vec![
            json!({ "role": "tool", "content": "x".repeat(500) }),
            json!({ "role": "tool", "content": "y".repeat(500) }),
        ];
        compact_old_openai_texts(&mut msgs, 1, 20);
        assert!(msgs[0]["content"].as_str().unwrap().contains("已精简"));
        assert_eq!(msgs[1]["content"].as_str().unwrap().len(), 500);
    }

    #[test]
    fn multi_profile_preserves_keys_switches_and_isolates_draft() {
        let tmp =
            std::env::temp_dir().join(format!("lanbridge_ai_prof_{}", Uuid::new_v4().simple()));
        let db = Database::open(tmp.clone()).expect("open temp db");
        let bus = EventBus::new(16);
        let clip = crate::clipboard::ClipboardService::new(false, db.clone(), bus.clone());
        let remote = RemoteDesktopService::new(db.clone(), clip, false);
        let svc = AiAgentService::new(db, remote, bus);

        let pub1 = svc
            .update_config(&json!({
                "active_profile_id": "prof_a",
                "profiles": [
                    {
                        "id": "prof_a",
                        "name": "Provider A",
                        "protocol": "openai_chat",
                        "base_url": "https://a.example/v1",
                        "model": "model-a",
                        "api_key": "sk-alpha-11112222"
                    },
                    {
                        "id": "prof_b",
                        "name": "Provider B",
                        "protocol": "anthropic",
                        "base_url": "https://b.example/v1",
                        "model": "model-b",
                        "api_key": "sk-bravo-33334444"
                    }
                ]
            }))
            .expect("save two profiles");
        assert_eq!(pub1["active_profile_id"], "prof_a");
        assert_eq!(pub1["profiles"].as_array().unwrap().len(), 2);

        assert!(svc.profile_for_request(Some("prof_unsaved")).is_none());
        assert_eq!(
            svc.profile_for_request(Some("prof_b")).unwrap().api_key,
            "sk-bravo-33334444"
        );
        assert_eq!(
            svc.profile_for_request(None).unwrap().api_key,
            "sk-alpha-11112222"
        );

        let pub2 = svc
            .update_config(&json!({ "active_profile_id": "prof_b" }))
            .expect("switch active");
        assert_eq!(pub2["active_profile_id"], "prof_b");
        assert_eq!(svc.get_active_profile().api_key, "sk-bravo-33334444");

        let mask_a = pub2["profiles"][0]["api_key_masked"]
            .as_str()
            .unwrap()
            .to_string();
        let pub3 = svc
            .update_config(&json!({
                "active_profile_id": "prof_b",
                "profiles": [
                    {
                        "id": "prof_a",
                        "name": "Provider A",
                        "protocol": "openai_chat",
                        "base_url": "https://a.example/v1",
                        "model": "model-a",
                        "api_key": mask_a
                    },
                    {
                        "id": "prof_b",
                        "name": "Provider B2",
                        "protocol": "anthropic",
                        "base_url": "https://b.example/v1",
                        "model": "model-b2",
                        "api_key": ""
                    }
                ]
            }))
            .expect("update prof_b keeping prof_a key");
        assert_eq!(pub3["profiles"][0]["has_key"], true);
        assert_eq!(
            svc.profile_for_request(Some("prof_a")).unwrap().api_key,
            "sk-alpha-11112222"
        );
        assert_eq!(
            svc.profile_for_request(Some("prof_b")).unwrap().api_key,
            "sk-bravo-33334444"
        );

        let pub4 = svc
            .update_config(&json!({
                "active_profile_id": "prof_b",
                "profiles": [
                    {
                        "id": "prof_a",
                        "name": "Provider A",
                        "protocol": "openai_chat",
                        "base_url": "https://a.example/v1",
                        "model": "model-a",
                        "api_key": mask_a
                    }
                ]
            }))
            .expect("delete active");
        assert_eq!(pub4["active_profile_id"], "prof_a");
        assert_eq!(pub4["profiles"].as_array().unwrap().len(), 1);
        assert_eq!(svc.get_active_profile().api_key, "sk-alpha-11112222");

        assert_eq!(svc.get_system_prompt(), DEFAULT_AI_SYSTEM_PROMPT);
        assert_eq!(pub4["system_prompt"], DEFAULT_AI_SYSTEM_PROMPT);
        let pub5 = svc
            .update_config(&json!({ "system_prompt": "  优先使用快捷键  " }))
            .expect("save custom system prompt");
        assert_eq!(pub5["system_prompt"], "优先使用快捷键");
        let _ = svc
            .update_config(&json!({ "active_profile_id": "prof_a" }))
            .expect("switch without touching prompt");
        assert_eq!(svc.get_system_prompt(), "优先使用快捷键");
        let composed = compose_initial_task_prompt(&svc.get_system_prompt(), "打开记事本");
        assert!(composed.contains("优先使用快捷键"));
        assert!(composed.contains("打开记事本"));
        let _ = svc
            .update_config(&json!({ "system_prompt": "" }))
            .expect("clear system prompt");
        assert_eq!(svc.get_system_prompt(), "");
        assert_eq!(compose_initial_task_prompt("", "打开记事本"), "打开记事本");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn guides_tool_pins_loaded_guides_in_system_prompt_without_duplication() {
        let tmp = std::env::temp_dir().join(format!("lanbridge_agent_guides_{}", Uuid::new_v4()));
        let store = PromptGuideStore::open(&tmp);
        std::fs::write(
            store.dir().join("wechat.md"),
            "---\nname: 微信 PC 版\nmatch: 微信, wechat\ndescription: 微信操作要点\n---\n\n1. 先点托盘唤醒微信\n2. 发消息前核对会话标题",
        )
        .unwrap();
        std::fs::write(
            store.dir().join("excel.md"),
            "---\nname: Excel\nmatch: excel, 表格\ndescription: 表格编辑要点\n---\n\n保存前检查公式计算结果",
        )
        .unwrap();

        let mut tr = TaskTracker::default();
        let list_out = tr.handle_guides_tool(&store, &json!({ "action": "list", "query": "微信" }));
        assert!(!list_out.is_error);
        assert!(list_out.text.contains("wechat"));

        let read_out = tr.handle_guides_tool(&store, &json!({ "action": "read", "id": "wechat" }));
        assert!(!read_out.is_error);
        assert!(read_out.text.contains("先点托盘唤醒微信"));

        let dup_out = tr.handle_guides_tool(&store, &json!({ "action": "read", "id": "wechat" }));
        assert!(!dup_out.is_error);
        assert!(dup_out.text.contains("无需重复读取"));
        assert_eq!(tr.loaded_guides.len(), 1);

        let sys = compose_system_prompt(
            "BASE_PROMPT",
            "【人物关系】- **老张**：微信张伟",
            "【MCP服务】fetch",
            &store.render_index(),
            &tr.render_loaded_guides(),
            &tr.render_ledger(),
        );
        assert!(sys.contains("BASE_PROMPT"));
        assert!(sys.contains("老张"));
        assert!(sys.contains("MCP服务"));
        assert!(sys.contains("先点托盘唤醒微信"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn interleaved_thinking_preserves_reasoning_content_across_tool_turns_and_compacts_ancient() {
        // 1. Third-party OpenAI-compatible gateway response (e.g. flyrouter / local qwen) with reasoning_content + tool_calls
        let resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning_content": "先检查当前窗口焦点是否在 WeGame，不能盲点。",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "computer",
                            "arguments": "{\"action\":\"list_windows\"}"
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 45, "total_tokens": 165 }
        });
        let turn = parse_openai_turn(&resp).unwrap();
        assert_eq!(turn.reasoning, "先检查当前窗口焦点是否在 WeGame，不能盲点。");
        assert_eq!(
            turn.assistant_message["reasoning_content"],
            "先检查当前窗口焦点是否在 WeGame，不能盲点。"
        );

        // 2. Inline <think>...</think> from local GGUF / Qwen / DeepSeek also preserved on tool turns!
        let resp_inline = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "<think>发现弹窗遮挡，应先按 Esc 关闭</think>准备关闭遮挡弹窗",
                    "tool_calls": [{
                        "id": "call_2",
                        "type": "function",
                        "function": {
                            "name": "computer",
                            "arguments": "{\"action\":\"key\",\"text\":\"esc\"}"
                        }
                    }]
                }
            }]
        });
        let turn2 = parse_openai_turn(&resp_inline).unwrap();
        assert_eq!(turn2.text, "准备关闭遮挡弹窗");
        assert_eq!(turn2.reasoning, "发现弹窗遮挡，应先按 Esc 关闭");
        assert_eq!(
            turn2.assistant_message["reasoning_content"],
            "发现弹窗遮挡，应先按 Esc 关闭"
        );

        // 3. Sliding compaction drops ancient `reasoning_content` while keeping recent active turns intact!
        let mut history = vec![
            turn.assistant_message.clone(),
            json!({ "role": "tool", "tool_call_id": "call_1", "content": "window list..." }),
            turn2.assistant_message.clone(),
            json!({ "role": "tool", "tool_call_id": "call_2", "content": "pressed esc" }),
        ];
        compact_old_openai_texts(&mut history, 2, 20);
        assert!(history[0].get("reasoning_content").is_none());
        assert_eq!(
            history[2]["reasoning_content"],
            "发现弹窗遮挡，应先按 Esc 关闭"
        );
    }

    #[tokio::test]
    async fn adaptive_thinking_fallback_recovers_from_400_and_caches_working_style() {
        use axum::{extract::State as AxState, http::StatusCode as AxStatus, routing::post, Json, Router};

        #[derive(Clone, Default)]
        struct GateMock {
            reqs: Arc<Mutex<Vec<Value>>>,
        }

        async fn handler(
            AxState(st): AxState<GateMock>,
            Json(body): Json<Value>,
        ) -> (AxStatus, Json<Value>) {
            st.reqs.lock().unwrap().push(body.clone());
            // Simulate a gateway that rejects `reasoning_effort` with 400, but accepts `thinking: {"type": "enabled"}`!
            if body.get("reasoning_effort").is_some() {
                return (
                    AxStatus::BAD_REQUEST,
                    Json(json!({ "error": "unknown field reasoning_effort" })),
                );
            }
            (
                AxStatus::OK,
                Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "完成",
                            "reasoning_content": "通过 thinking 对象成功开启深度思考"
                        }
                    }]
                })),
            )
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock_state = GateMock::default();
        let app = Router::new()
            .route("/v1/chat/completions", post(handler))
            .with_state(mock_state.clone());
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp = std::env::temp_dir().join(format!("lanbridge_think_fb_{}", Uuid::new_v4().simple()));
        let db = Database::open(tmp.clone()).unwrap();
        let bus = EventBus::new(16);
        let clip = crate::clipboard::ClipboardService::new(false, db.clone(), bus.clone());
        let remote = RemoteDesktopService::new(db.clone(), clip, false);
        let svc = AiAgentService::new(db, remote, bus);

        let prof = AiProfile {
            id: "p1".to_string(),
            name: "FlyRouter DeepSeek".to_string(),
            protocol: "openai_chat".to_string(),
            base_url: format!("http://{addr}/v1"),
            model: "deepseek-v4.1-flash".to_string(),
            api_key: "sk-test".to_string(),
            codex_account: String::new(),
            coord_mode: "auto".to_string(),
            reasoning_effort: "high".to_string(),
        };

        // Call 1: probes `reasoning_effort` (400) -> falls back to `deepseek_thinking` (200) and caches!
        let t1 = svc
            .call_llm_tools(&prof, "sys", &[json!({"role":"user","content":"hi"})], &[])
            .await
            .unwrap();
        assert_eq!(t1.reasoning, "通过 thinking 对象成功开启深度思考");
        assert_eq!(mock_state.reqs.lock().unwrap().len(), 2);

        // Call 2: hits cached `deepseek_thinking` directly in 1 single request!
        let _t2 = svc
            .call_llm_tools(&prof, "sys", &[json!({"role":"user","content":"hi2"})], &[])
            .await
            .unwrap();
        assert_eq!(mock_state.reqs.lock().unwrap().len(), 3);
        assert_eq!(
            mock_state.reqs.lock().unwrap()[2]["thinking"]["type"],
            "enabled"
        );
        assert_eq!(mock_state.reqs.lock().unwrap()[2]["max_tokens"], 12288);

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
