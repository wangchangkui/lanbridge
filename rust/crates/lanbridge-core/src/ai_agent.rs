use std::collections::HashMap;
use std::io::Cursor;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use image::{ImageEncoder, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db::Database;
use crate::events::EventBus;
use crate::remote::RemoteDesktopService;

pub const AI_CONFIG_DB_KEY: &str = "ai_harness_config_v1";
pub const AI_PERMISSION_DB_KEY: &str = "ai_operation_permission_v1";
const MAX_STEPS: usize = 24;

const AGENT_SYSTEM_PROMPT: &str = r#"你是 LanBridge 电脑操控代理（Rust v2）。每次你会收到当前屏幕截图和用户的任务目标。
请你只输出一个合法 JSON 对象（不要输出 Markdown 代码块），字段如下：
{
  "thought": "简短中文分析当前画面与下一步计划",
  "action": "click | double_click | right_click | move | scroll | type | hotkey | wait | done",
  "x": 0.5,
  "y": 0.5,
  "text": "当 action=type 时填入要输入的文字",
  "hotkey": "当 action=hotkey 时填入 ctrl_c|ctrl_v|ctrl_a|ctrl_z|alt_tab|win|win_d|esc|enter|task_mgr|alt_f4",
  "scroll_y": -4,
  "done_summary": "当 action=done 时填入完成总结"
}
规则：x 和 y 是归一化坐标（0.0 到 1.0，左上角为 (0,0)，右下角为 (1,1)）。每次只执行一个原子动作。"#;

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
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
    #[serde(default = "default_coord_mode")]
    pub coord_mode: String,
}

fn default_proto() -> String {
    "openai_chat".to_string()
}

fn default_coord_mode() -> String {
    "auto".to_string()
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
            coord_mode: "auto".to_string(),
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
    kind: String,
    ts: f64,
}

#[derive(Debug, Clone, Serialize)]
struct TaskState {
    task_id: String,
    instruction: String,
    state: String,
    active: bool,
    step: usize,
    max_steps: usize,
    summary: String,
    error: String,
    allow_all: bool,
    logs: Vec<StepEntry>,
    updated_at: f64,
    monitor_id: i64,
    pending_confirm: Option<Value>,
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
            summary: String::new(),
            error: String::new(),
            allow_all: false,
            logs: Vec::new(),
            updated_at: now_f64(),
            monitor_id: 0,
            pending_confirm: None,
        }
    }
}

#[derive(Clone)]
pub struct AiAgentService {
    db: Database,
    remote: RemoteDesktopService,
    bus: EventBus,
    http: reqwest::Client,
    state: Arc<Mutex<TaskState>>,
    frames: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
}

pub fn extract_json_object(raw: &str) -> Result<Value, String> {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return Err("AI 未返回任何内容".to_string());
    }
    // Strip <think>...</think> blocks from reasoning models.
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
        let allow_all = db.get_kv(AI_PERMISSION_DB_KEY, "ask") == "all";
        let mut init = TaskState::default();
        init.allow_all = allow_all;
        Self {
            db,
            remote,
            bus,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap_or_default(),
            state: Arc::new(Mutex::new(init)),
            frames: Arc::new(Mutex::new(HashMap::new())),
            stop_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    fn load_raw_config(&self) -> RawAiConfig {
        let raw = self.db.get_kv(AI_CONFIG_DB_KEY, "");
        if raw.trim().is_empty() {
            return RawAiConfig::default();
        }
        serde_json::from_str::<RawAiConfig>(&raw).unwrap_or_default()
    }

    fn save_raw_config(&self, cfg: &RawAiConfig) {
        if let Ok(json) = serde_json::to_string(cfg) {
            self.db.set_kv(AI_CONFIG_DB_KEY, &json);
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

    pub fn get_public_config(&self) -> Value {
        let cfg = self.load_raw_config();
        let profiles: Vec<Value> = cfg
            .profiles
            .iter()
            .map(|p| {
                let proto = if p.protocol.eq_ignore_ascii_case("anthropic") {
                    "anthropic"
                } else {
                    "openai_chat"
                };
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
                    "api_key_masked": mask_secret(&p.api_key),
                    "has_key": !p.api_key.trim().is_empty(),
                })
            })
            .collect();
        json!({
            "active_profile_id": cfg.active_profile_id,
            "profiles": profiles,
        })
    }

    pub fn update_config(&self, payload: &Value) -> Result<Value, String> {
        let existing = self.load_raw_config();
        let old_keys: HashMap<String, String> = existing
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.api_key.clone()))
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
                let proto = match item
                    .get("protocol")
                    .and_then(|v| v.as_str())
                    .unwrap_or("openai_chat")
                    .trim()
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "anthropic" => "anthropic",
                    _ => "openai_chat",
                }
                .to_string();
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

                list.push(AiProfile {
                    id,
                    name,
                    protocol: proto,
                    base_url,
                    model,
                    api_key,
                    coord_mode,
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
        self.save_raw_config(&next);
        Ok(self.get_public_config())
    }

    pub fn get_status(&self) -> Value {
        let guard = self.state.lock().unwrap();
        serde_json::to_value(&*guard).unwrap_or_default()
    }

    pub fn is_active(&self) -> bool {
        let guard = self.state.lock().unwrap();
        guard.active
    }

    pub fn get_capabilities(&self) -> Value {
        json!({
            "computer_use": true,
            "native_screen_capture": cfg!(windows),
            "native_input": cfg!(windows),
            "protocols": ["openai_chat", "anthropic"],
            "voice_transcription": true,
            "engine": "rust-v2",
        })
    }

    pub fn get_frame(&self, task_id: &str, step: usize, kind: &str, revision: usize) -> Option<Vec<u8>> {
        let key = format!("{task_id}:{step}:{kind}:{revision}");
        self.frames.lock().unwrap().get(&key).cloned()
    }

    pub async fn call_text_model(
        &self,
        sys_prompt: &str,
        user_prompt: &str,
        jpeg_bytes: Option<&[u8]>,
    ) -> Result<String, String> {
        let prof = self.get_active_profile();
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

        // OpenAI Chat Completions compatible (OpenAI / Ollama / vLLM / Strata / DeepSeek)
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
        let base_url = payload
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
        let api_key = payload
            .get("api_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if base_url.is_empty() {
            return Err("请先填写 Base URL".to_string());
        }
        let url = format!("{base_url}/models");
        let mut req = self.http.get(url).timeout(Duration::from_secs(10));
        if !api_key.is_empty() && !api_key.contains("••••") {
            req = req.bearer_auth(api_key);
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
        let orig = self.get_active_profile();
        let proto = payload
            .get("protocol")
            .and_then(|v| v.as_str())
            .unwrap_or(&orig.protocol);
        let base_url = payload
            .get("base_url")
            .and_then(|v| v.as_str())
            .unwrap_or(&orig.base_url)
            .trim()
            .trim_end_matches('/');
        let model = payload
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(&orig.model)
            .trim();
        let submitted_key = payload.get("api_key").and_then(|v| v.as_str());
        let api_key = if is_masked_or_keep(submitted_key, &orig.api_key) {
            orig.api_key.clone()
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
            self.http
                .post(url)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": 16,
                    "messages": [{ "role": "user", "content": "Reply OK" }],
                }))
        } else {
            self.http.post(url).json(&json!({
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
        let mut req = self.http.post(url).multipart(form);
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
        self.db
            .set_kv(AI_PERMISSION_DB_KEY, if allow_all { "all" } else { "ask" });
        let mut guard = self.state.lock().unwrap();
        guard.allow_all = allow_all;
        guard.updated_at = now_f64();
        let snap = serde_json::to_value(&*guard).unwrap_or_default();
        drop(guard);
        self.bus.publish("ai_status", &snap);
    }

    pub fn stop_task(&self, reason: &str) -> Value {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.pause_flag.store(false, Ordering::SeqCst);
        let mut guard = self.state.lock().unwrap();
        if guard.active {
            guard.active = false;
            guard.state = "stopped".to_string();
            guard.summary = reason.to_string();
            guard.updated_at = now_f64();
            let step = guard.step;
            guard.logs.push(StepEntry {
                step,
                text: reason.to_string(),
                kind: "stopped".to_string(),
                ts: now_f64(),
            });
        }
        let snap = serde_json::to_value(&*guard).unwrap_or_default();
        drop(guard);
        self.bus.publish("ai_status", &snap);
        snap
    }

    pub fn set_paused(&self, paused: bool) -> Value {
        self.pause_flag.store(paused, Ordering::SeqCst);
        let mut guard = self.state.lock().unwrap();
        if guard.active {
            guard.state = if paused {
                "paused".to_string()
            } else {
                "thinking".to_string()
            };
            guard.updated_at = now_f64();
        }
        let snap = serde_json::to_value(&*guard).unwrap_or_default();
        drop(guard);
        self.bus.publish("ai_status", &snap);
        snap
    }

    fn emit_state(&self) {
        let snap = self.get_status();
        self.bus.publish("ai_status", &snap);
    }

    pub fn start_task(&self, instruction: &str, monitor_id: i64) -> Result<Value, String> {
        let clean = instruction.trim();
        if clean.is_empty() {
            return Err("请输入或说出要执行的操控指令".to_string());
        }
        if clean.len() > 6000 {
            return Err("指令长度超过限制（最大 6000 字符）".to_string());
        }
        let task_id = format!("ai_{}", &Uuid::new_v4().simple().to_string()[..12]);
        {
            let mut guard = self.state.lock().unwrap();
            if guard.active {
                return Err("当前已有 AI 任务正在执行，请先停止或等待完成".to_string());
            }
            self.stop_flag.store(false, Ordering::SeqCst);
            self.pause_flag.store(false, Ordering::SeqCst);
            guard.task_id = task_id.clone();
            guard.instruction = clean.to_string();
            guard.state = "thinking".to_string();
            guard.active = true;
            guard.step = 0;
            guard.summary.clear();
            guard.error.clear();
            guard.monitor_id = monitor_id;
            guard.pending_confirm = None;
            guard.logs = vec![StepEntry {
                step: 0,
                text: format!("收到任务：{clean}"),
                kind: "start".to_string(),
                ts: now_f64(),
            }];
            guard.updated_at = now_f64();
        }
        self.emit_state();

        let svc = self.clone();
        let inst = clean.to_string();
        tokio::spawn(async move {
            svc.run_agent_loop(task_id, inst).await;
        });

        Ok(self.get_status())
    }

    async fn run_agent_loop(&self, task_id: String, instruction: String) {
        let mut history = Vec::<String>::new();
        for step in 1..=MAX_STEPS {
            if self.stop_flag.load(Ordering::SeqCst) {
                return;
            }
            while self.pause_flag.load(Ordering::SeqCst) {
                if self.stop_flag.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }

            {
                let mut g = self.state.lock().unwrap();
                g.step = step;
                g.state = "thinking".to_string();
                g.updated_at = now_f64();
            }
            self.emit_state();

            let jpeg = capture_screen_jpeg(1280);
            if let Some(ref bytes) = jpeg {
                let mut fm = self.frames.lock().unwrap();
                fm.insert(format!("{task_id}:{step}:before:1"), bytes.clone());
                if fm.len() > 24 {
                    fm.clear();
                    fm.insert(format!("{task_id}:{step}:before:1"), bytes.clone());
                }
            }

            let user_prompt = format!(
                "任务目标：{instruction}\n当前步骤：{step}/{MAX_STEPS}\n最近动作：{}\n请根据当前屏幕决定下一步动作。",
                if history.is_empty() {
                    "无".to_string()
                } else {
                    history.iter().rev().take(6).cloned().collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" -> ")
                }
            );
            let raw = match self
                .call_text_model(AGENT_SYSTEM_PROMPT, &user_prompt, jpeg.as_deref())
                .await
            {
                Ok(t) => t,
                Err(e) => {
                    let mut g = self.state.lock().unwrap();
                    g.active = false;
                    g.state = "failed".to_string();
                    g.error = e.clone();
                    g.logs.push(StepEntry {
                        step,
                        text: e,
                        kind: "error".to_string(),
                        ts: now_f64(),
                    });
                    g.updated_at = now_f64();
                    drop(g);
                    self.emit_state();
                    return;
                }
            };

            let action_obj = match extract_json_object(&raw) {
                Ok(v) => v,
                Err(e) => {
                    history.push(format!("步骤{step}解析失败: {e}"));
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    continue;
                }
            };

            let thought = action_obj["thought"].as_str().unwrap_or("").to_string();
            let action = action_obj["action"].as_str().unwrap_or("wait").to_ascii_lowercase();
            {
                let mut g = self.state.lock().unwrap();
                g.state = "acting".to_string();
                g.logs.push(StepEntry {
                    step,
                    text: if thought.is_empty() {
                        format!("执行动作: {action}")
                    } else {
                        format!("{thought} [{action}]")
                    },
                    kind: "action".to_string(),
                    ts: now_f64(),
                });
                g.updated_at = now_f64();
            }
            self.emit_state();

            match action.as_str() {
                "done" => {
                    let summary = action_obj["done_summary"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&thought)
                        .to_string();
                    let mut g = self.state.lock().unwrap();
                    g.active = false;
                    g.state = "done".to_string();
                    g.summary = summary;
                    g.updated_at = now_f64();
                    drop(g);
                    self.emit_state();
                    return;
                }
                "click" => {
                    let x = action_obj["x"].as_f64().unwrap_or(0.5);
                    let y = action_obj["y"].as_f64().unwrap_or(0.5);
                    self.remote.inject_click(x, y, "left", 1);
                    history.push(format!("click({x:.2},{y:.2})"));
                }
                "double_click" => {
                    let x = action_obj["x"].as_f64().unwrap_or(0.5);
                    let y = action_obj["y"].as_f64().unwrap_or(0.5);
                    self.remote.inject_click(x, y, "left", 2);
                    history.push(format!("double_click({x:.2},{y:.2})"));
                }
                "right_click" => {
                    let x = action_obj["x"].as_f64().unwrap_or(0.5);
                    let y = action_obj["y"].as_f64().unwrap_or(0.5);
                    self.remote.inject_click(x, y, "right", 1);
                    history.push(format!("right_click({x:.2},{y:.2})"));
                }
                "move" => {
                    let x = action_obj["x"].as_f64().unwrap_or(0.5);
                    let y = action_obj["y"].as_f64().unwrap_or(0.5);
                    self.remote.inject_move(x, y);
                    history.push(format!("move({x:.2},{y:.2})"));
                }
                "scroll" => {
                    let dy = action_obj["scroll_y"].as_i64().unwrap_or(-3) as i32;
                    self.remote.inject_scroll(dy);
                    history.push(format!("scroll({dy})"));
                }
                "type" => {
                    let txt = action_obj["text"].as_str().unwrap_or("");
                    self.remote.paste_text(txt);
                    history.push(format!("type({} chars)", txt.chars().count()));
                }
                "hotkey" => {
                    let hk = action_obj["hotkey"].as_str().unwrap_or("");
                    self.remote.inject_hotkey(hk);
                    history.push(format!("hotkey({hk})"));
                }
                _ => {
                    history.push("wait".to_string());
                }
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }

        let mut g = self.state.lock().unwrap();
        if g.active {
            g.active = false;
            g.state = "done".to_string();
            g.summary = format!("已达到最大步数（{MAX_STEPS} 步），自动结束。");
            g.updated_at = now_f64();
        }
        drop(g);
        self.emit_state();
    }
}

/// Capture primary screen as resized JPEG bytes for vision LLM requests (Windows GDI fast path).
pub fn capture_screen_jpeg(max_width: u32) -> Option<Vec<u8>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::{
            BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
            ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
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
            let hdc_mem = CreateCompatibleDC(hdc_scr);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: sw,
                    biHeight: -sh, // top-down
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
            let hbm = CreateDIBSection(hdc_scr, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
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
            let img = RgbaImage::from_raw(sw as u32, sh as u32, rgba)?;
            let dyn_img = image::DynamicImage::ImageRgba8(img);
            let out_img = if dyn_img.width() > max_width {
                let nh = (dyn_img.height() as f64 * max_width as f64 / dyn_img.width() as f64).round() as u32;
                dyn_img.resize(max_width, nh.max(1), image::imageops::FilterType::Triangle)
            } else {
                dyn_img
            };
            let rgb = out_img.to_rgb8();
            let mut out = Vec::new();
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut out), 78);
            enc.write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8).ok()?;
            Some(out)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = max_width;
        None
    }
}
