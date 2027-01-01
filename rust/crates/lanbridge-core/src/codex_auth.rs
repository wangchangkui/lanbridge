//! OpenAI Codex OAuth (PKCE) & stateless Responses API client ported from Python `chatgpt_auth.py`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const REVOKE_URL: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
const REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
const MODELS_URL: &str = "https://chatgpt.com/backend-api/codex/models?client_version=0.180.0";
const RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const LOGIN_REQUIRED: &str = "请先在电脑端「AI 操控」中点击 Codex 登录";

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

fn rand_urlsafe(byte_len: usize) -> String {
    let mut bytes = vec![0u8; byte_len];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&bytes)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexSession {
    pub id: String,
    pub subject: String,
    pub workspace: String,
    pub plan: String,
    pub label: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexAccountSummary {
    pub id: String,
    pub label: String,
    pub plan: String,
}

#[derive(Clone)]
pub struct CodexAuthService {
    dir: PathBuf,
    http: reqwest::Client,
    cancel_flag: Arc<AtomicBool>,
    login_busy: Arc<AtomicBool>,
}

impl CodexAuthService {
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join("codex_oauth");
        let _ = std::fs::create_dir_all(&dir);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(110))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            dir,
            http,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            login_busy: Arc::new(AtomicBool::new(false)),
        }
    }

    fn session_path(&self, id: &str) -> Result<PathBuf, String> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(LOGIN_REQUIRED.to_string());
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn read_session(&self, id: &str) -> Result<CodexSession, String> {
        let path = self.session_path(id)?;
        let raw = std::fs::read_to_string(&path).map_err(|_| LOGIN_REQUIRED.to_string())?;
        serde_json::from_str::<CodexSession>(&raw)
            .map_err(|_| "无法读取 Codex 登录信息，请重新登录".to_string())
    }

    fn save_session(&self, s: &CodexSession) -> Result<(), String> {
        let _ = std::fs::create_dir_all(&self.dir);
        let path = self.session_path(&s.id)?;
        let tmp = path.with_extension("tmp");
        let body = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, body).map_err(|e| format!("保存 Codex 登录态失败: {e}"))?;
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::rename(&tmp, &path).map_err(|e| format!("保存 Codex 登录态失败: {e}"))
    }

    pub fn list_accounts(&self) -> Vec<CodexAccountSummary> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return out;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(s) = self.read_session(stem) {
                out.push(CodexAccountSummary {
                    id: s.id,
                    label: s.label,
                    plan: s.plan,
                });
            }
        }
        out.sort_by(|a, b| a.label.cmp(&b.label));
        out
    }

    pub fn cancel_login(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub async fn login(&self) -> Result<CodexAccountSummary, String> {
        if self.login_busy.swap(true, Ordering::SeqCst) {
            return Err("已有 Codex 登录正在进行中，请先完成或取消".to_string());
        }
        self.cancel_flag.store(false, Ordering::SeqCst);
        let res = self.login_inner().await;
        self.login_busy.store(false, Ordering::SeqCst);
        res
    }

    async fn login_inner(&self) -> Result<CodexAccountSummary, String> {
        let verifier = rand_urlsafe(64);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let state = rand_urlsafe(32);

        let listener = TcpListener::bind("127.0.0.1:1455")
            .await
            .map_err(|_| "本机 1455 端口不可用，请关闭其他登录窗口后重试".to_string())?;

        let auth_url = format!(
            "{AUTHORIZE_URL}?client_id={}&response_type=code&redirect_uri={}&scope={}&id_token_add_organizations=true&state={}&code_challenge_method=S256&code_challenge={}",
            url_enc(CLIENT_ID),
            url_enc(REDIRECT_URI),
            url_enc("openid profile email offline_access"),
            url_enc(&state),
            url_enc(&challenge),
        );
        open_system_browser(&auth_url)?;

        let code = wait_for_oauth_callback(&listener, &state, &self.cancel_flag).await?;
        if self.cancel_flag.load(Ordering::SeqCst) {
            return Err("已取消 Codex 登录".to_string());
        }

        let resp = self
            .http
            .post(TOKEN_URL)
            .header("Accept", "application/json")
            .header("User-Agent", format!("LanBridge-Rust/{}", crate::config::APP_VERSION))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("code_verifier", verifier.as_str()),
                ("client_id", CLIENT_ID),
                ("redirect_uri", REDIRECT_URI),
            ])
            .send()
            .await
            .map_err(|e| format!("无法连接 OpenAI 授权接口: {e}"))?;
        let status = resp.status();
        let reply: Value = resp
            .json()
            .await
            .map_err(|_| "OpenAI 返回的令牌数据格式异常".to_string())?;
        if !status.is_success() {
            return Err(format!("Codex 授权交换失败（HTTP {status}）: {reply}"));
        }

        let id = Uuid::new_v4().simple().to_string();
        let session = build_session_from_reply(&id, &reply, None)?;
        if self.cancel_flag.load(Ordering::SeqCst) {
            return Err("已取消 Codex 登录".to_string());
        }
        self.save_session(&session)?;
        Ok(CodexAccountSummary {
            id: session.id,
            label: session.label,
            plan: session.plan,
        })
    }

    pub async fn logout(&self, id: &str) -> Result<bool, String> {
        let path = self.session_path(id)?;
        let session = self.read_session(id)?;
        let _ = std::fs::remove_file(&path);
        let ok = self
            .http
            .post(REVOKE_URL)
            .timeout(Duration::from_secs(6))
            .form(&[
                ("client_id", CLIENT_ID),
                ("token", session.refresh_token.as_str()),
                ("token_type_hint", "refresh_token"),
            ])
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        Ok(ok)
    }

    async fn ensure_valid_session(&self, id: &str, force_refresh: bool) -> Result<CodexSession, String> {
        let row = self.read_session(id)?;
        if !force_refresh && row.expires > now_unix() + 120.0 {
            return Ok(row);
        }
        let resp = self
            .http
            .post(TOKEN_URL)
            .header("Accept", "application/json")
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", row.refresh_token.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("无法连接 OpenAI 刷新令牌: {e}"))?;
        let status = resp.status();
        let reply: Value = resp
            .json()
            .await
            .map_err(|_| "Codex 刷新令牌返回格式异常".to_string())?;
        if !status.is_success() {
            return Err(match status.as_u16() {
                401 => "Codex 登录已过期，请重新登录".to_string(),
                _ => format!("Codex 刷新令牌失败（HTTP {status}）"),
            });
        }
        let updated = build_session_from_reply(id, &reply, Some(&row))?;
        self.save_session(&updated)?;
        Ok(updated)
    }

    pub async fn bearer_and_workspace(&self, id: &str) -> Result<(String, String), String> {
        let sess = self.ensure_valid_session(id, false).await?;
        Ok((sess.access_token, sess.workspace))
    }

    pub async fn fetch_models(&self, id: &str) -> Result<Vec<String>, String> {
        for attempt in 0..2 {
            let sess = self.ensure_valid_session(id, attempt > 0).await?;
            let resp = self
                .http
                .get(MODELS_URL)
                .timeout(Duration::from_secs(20))
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {}", sess.access_token))
                .header("ChatGPT-Account-ID", &sess.workspace)
                .header("originator", "lanbridge")
                .send()
                .await
                .map_err(|e| format!("无法连接 Codex 模型接口: {e}"))?;
            let status = resp.status();
            if status.as_u16() == 401 && attempt == 0 {
                continue;
            }
            if !status.is_success() {
                return Err(format_codex_http_error(status.as_u16()));
            }
            let data: Value = resp
                .json()
                .await
                .map_err(|_| "Codex 模型列表格式异常".to_string())?;
            let list: Vec<String> = data
                .get("models")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|m| {
                            m.get("visibility").and_then(|v| v.as_str()) == Some("list")
                                && m.get("slug").and_then(|v| v.as_str()).is_some()
                        })
                        .filter_map(|m| m.get("slug").and_then(|v| v.as_str()).map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            return Ok(list);
        }
        Err(LOGIN_REQUIRED.to_string())
    }

    /// Calls `https://chatgpt.com/backend-api/codex/responses` (`stream: true`, `store: false`)
    /// and collects the SSE stream into raw parsed events.
    pub async fn call_responses(&self, id: &str, body: &Value) -> Result<CodexResponseResult, String> {
        let mut payload = body.clone();
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("store".to_string(), json!(false));
            obj.insert("stream".to_string(), json!(true));
        }
        for attempt in 0..2 {
            let sess = self.ensure_valid_session(id, attempt > 0).await?;
            let resp = self
                .http
                .post(RESPONSES_URL)
                .header("Content-Type", "application/json")
                .header("Accept", "text/event-stream")
                .header("Authorization", format!("Bearer {}", sess.access_token))
                .header("ChatGPT-Account-ID", &sess.workspace)
                .header("originator", "lanbridge")
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("请求 Codex 接口失败: {e}"))?;
            let status = resp.status();
            if status.as_u16() == 401 && attempt == 0 {
                continue;
            }
            if !status.is_success() {
                let err_txt = resp.text().await.unwrap_or_default();
                let base = format_codex_http_error(status.as_u16());
                return Err(if err_txt.trim().is_empty() {
                    base
                } else {
                    format!("{base}: {}", err_txt.chars().take(240).collect::<String>())
                });
            }
            let sse_text = resp
                .text()
                .await
                .map_err(|e| format!("读取 Codex 流式响应失败: {e}"))?;
            return parse_codex_sse(&sse_text);
        }
        Err(LOGIN_REQUIRED.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct CodexToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct CodexResponseResult {
    pub text: String,
    pub reasoning: String,
    pub reasoning_items: Vec<Value>,
    pub tool_calls: Vec<CodexToolCall>,
    pub usage: Option<CodexUsage>,
}

pub fn parse_codex_sse(sse: &str) -> Result<CodexResponseResult, String> {
    let mut text_deltas = String::new();
    let mut final_output_text = String::new();
    let mut reasoning_deltas = String::new();
    let mut final_reasoning = String::new();
    let mut reasoning_items: Vec<Value> = Vec::new();
    let mut seen_reasoning_ids: Vec<String> = Vec::new();
    let mut tool_calls: Vec<CodexToolCall> = Vec::new();
    let mut seen_call_ids = Vec::<String>::new();
    let mut usage: Option<CodexUsage> = None;

    for line in sse.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        let kind = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "error" | "response.failed" => {
                let msg = ev
                    .pointer("/error/message")
                    .or_else(|| ev.pointer("/response/error/message"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Codex 响应失败");
                return Err(msg.to_string());
            }
            "response.output_text.delta" => {
                if let Some(d) = ev.get("delta").and_then(|v| v.as_str()) {
                    text_deltas.push_str(d);
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(d) = ev.get("delta").and_then(|v| v.as_str()) {
                    reasoning_deltas.push_str(d);
                }
            }
            "response.output_item.done" => {
                if let Some(item) = ev.get("item") {
                    match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                        "function_call" => {
                            let call_id = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if !call_id.is_empty() && !seen_call_ids.contains(&call_id) {
                                seen_call_ids.push(call_id.clone());
                                tool_calls.push(CodexToolCall {
                                    call_id,
                                    name: item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                    arguments: item.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}").to_string(),
                                });
                            }
                        }
                        "reasoning" => {
                            let rid = item
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if rid.is_empty() || !seen_reasoning_ids.contains(&rid) {
                                if !rid.is_empty() {
                                    seen_reasoning_ids.push(rid);
                                }
                                reasoning_items.push(item.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
            "response.completed" => {
                if let Some(u) = ev.pointer("/response/usage") {
                    let input_tokens = u
                        .get("input_tokens")
                        .or_else(|| u.get("prompt_tokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let output_tokens = u
                        .get("output_tokens")
                        .or_else(|| u.get("completion_tokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let raw_total = u
                        .get("total_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let total_tokens = if raw_total > 0 {
                        raw_total
                    } else {
                        input_tokens.saturating_add(output_tokens)
                    };
                    if input_tokens > 0 || output_tokens > 0 || total_tokens > 0 {
                        usage = Some(CodexUsage {
                            input_tokens,
                            output_tokens,
                            total_tokens,
                        });
                    }
                }
                if let Some(outputs) = ev.pointer("/response/output").and_then(|v| v.as_array()) {
                    for item in outputs {
                        match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "message" => {
                                if let Some(parts) = item.get("content").and_then(|v| v.as_array()) {
                                    for p in parts {
                                        if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                                            if !final_output_text.is_empty() {
                                                final_output_text.push('\n');
                                            }
                                            final_output_text.push_str(t);
                                        }
                                    }
                                }
                            }
                            "reasoning" => {
                                let rid = item
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if rid.is_empty() || !seen_reasoning_ids.contains(&rid) {
                                    if !rid.is_empty() {
                                        seen_reasoning_ids.push(rid);
                                    }
                                    reasoning_items.push(item.clone());
                                }
                                if let Some(parts) = item.get("summary").and_then(|v| v.as_array()) {
                                    for p in parts {
                                        if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                                            if !final_reasoning.is_empty() {
                                                final_reasoning.push('\n');
                                            }
                                            final_reasoning.push_str(t);
                                        }
                                    }
                                }
                            }
                            "function_call" => {
                                let call_id = item
                                    .get("call_id")
                                    .or_else(|| item.get("id"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if !call_id.is_empty() && !seen_call_ids.contains(&call_id) {
                                    seen_call_ids.push(call_id.clone());
                                    tool_calls.push(CodexToolCall {
                                        call_id,
                                        name: item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                        arguments: item.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}").to_string(),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let text = if !final_output_text.trim().is_empty() {
        final_output_text
    } else {
        text_deltas
    };
    let reasoning = if !final_reasoning.trim().is_empty() {
        final_reasoning
    } else {
        reasoning_deltas
    };
    Ok(CodexResponseResult {
        text,
        reasoning,
        reasoning_items,
        tool_calls,
        usage,
    })
}

fn format_codex_http_error(status: u16) -> String {
    match status {
        401 => LOGIN_REQUIRED.to_string(),
        403 => "Codex 拒绝访问，请检查所选工作区的权限和可用地区".to_string(),
        429 => "Codex 用量已达上限，请检查个人或工作区额度".to_string(),
        _ => format!("Codex 请求失败（HTTP {status}）"),
    }
}

fn url_enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn open_system_browser(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开默认浏览器: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开默认浏览器: {e}"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开默认浏览器: {e}"))
    }
}

async fn wait_for_oauth_callback(
    listener: &TcpListener,
    expected_state: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Codex 登录已取消".to_string());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("Codex 登录超时，请重试".to_string());
        }
        let accept = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        let Ok(Ok((mut stream, _))) = accept else {
            continue;
        };
        let mut buf = vec![0u8; 4096];
        let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await else {
            continue;
        };
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let first_line = req_text.lines().next().unwrap_or("");
        let target = first_line.split_whitespace().nth(1).unwrap_or("");
        let full_url = format!("http://localhost:1455{target}");
        let Ok(parsed) = reqwest::Url::parse(&full_url) else {
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
            continue;
        };
        if parsed.path() != "/auth/callback" {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
            continue;
        }
        let mut got_state = String::new();
        let mut got_code = String::new();
        let mut has_error = false;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "state" => got_state = v.into_owned(),
                "code" => got_code = v.into_owned(),
                "error" => has_error = true,
                _ => {}
            }
        }
        if !constant_time_eq(got_state.as_bytes(), expected_state.as_bytes()) {
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
            continue;
        }
        let body = "<title>LanBridge</title><h2>LanBridge</h2>请返回 LanBridge 查看授权结果，现可关闭此页面。";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
        if has_error || got_code.is_empty() {
            return Err("Codex 授权未完成，请检查所选工作区是否允许 Codex".to_string());
        }
        return Ok(got_code);
    }
}

fn decode_jwt_payload(token: &str) -> Option<Value> {
    let part = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(part.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn build_session_from_reply(
    id: &str,
    reply: &Value,
    old: Option<&CodexSession>,
) -> Result<CodexSession, String> {
    let access_token = reply
        .get("access_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Codex 未返回有效的访问令牌".to_string())?
        .to_string();
    let refresh_token = reply
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| old.map(|o| o.refresh_token.clone()))
        .ok_or_else(|| "Codex 未授予离线续期权限，请重新登录".to_string())?;

    let (subject, workspace, plan, label) = if let Some(id_tok) = reply.get("id_token").and_then(|v| v.as_str()) {
        let claims = decode_jwt_payload(id_tok)
            .ok_or_else(|| "无法解析 Codex 身份信息，请重新登录".to_string())?;
        let iss = claims.get("iss").and_then(|v| v.as_str()).unwrap_or("");
        if !iss.starts_with(ISSUER) {
            return Err("Codex 签发者校验失败，请重新登录".to_string());
        }
        let sub = claims
            .get("sub")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Codex 缺少用户标识".to_string())?
            .to_string();
        let org = claims
            .get("https://api.openai.com/auth")
            .ok_or_else(|| "Codex 缺少工作区信息".to_string())?;
        let ws = org
            .get("chatgpt_account_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Codex 缺少工作区 ID".to_string())?
            .to_string();
        let raw_plan = org
            .get("chatgpt_plan_type")
            .and_then(|v| v.as_str())
            .unwrap_or("ChatGPT");
        let plan = if raw_plan.eq_ignore_ascii_case("team")
            || raw_plan.eq_ignore_ascii_case("business")
            || raw_plan.starts_with("self_serve_business")
        {
            "Team / Business".to_string()
        } else {
            raw_plan.to_string()
        };
        let email = claims.get("email").and_then(|v| v.as_str()).unwrap_or("ChatGPT");
        let suffix: String = ws.chars().rev().take(6).collect::<String>().chars().rev().collect();
        (sub, ws, plan, format!("{email} · {suffix}"))
    } else if let Some(prev) = old {
        (prev.subject.clone(), prev.workspace.clone(), prev.plan.clone(), prev.label.clone())
    } else {
        return Err("Codex 未返回身份凭据，请重新登录".to_string());
    };

    let expires_in = reply.get("expires_in").and_then(|v| v.as_f64()).unwrap_or(3600.0);
    let mut expires = now_unix() + expires_in;
    if let Some(claims) = decode_jwt_payload(&access_token) {
        if let Some(exp) = claims.get("exp").and_then(|v| v.as_f64()) {
            expires = expires.min(exp);
        }
    }

    Ok(CodexSession {
        id: id.to_string(),
        subject,
        workspace,
        plan,
        label,
        access_token,
        refresh_token,
        expires,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_sse_text_and_tool_calls() {
        let sse = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"先看\"}\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"窗口\"}\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"computer\",\"arguments\":\"{\\\"action\\\":\\\"list_windows\\\"}\"}}\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"computer\",\"arguments\":\"{\\\"action\\\":\\\"list_windows\\\"}\"}],\"usage\":{\"input_tokens\":1200,\"output_tokens\":85,\"total_tokens\":1285}}}\n",
            "data: [DONE]\n",
        );
        let parsed = parse_codex_sse(sse).unwrap();
        assert_eq!(parsed.text, "先看窗口");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].call_id, "fc_1");
        assert_eq!(parsed.tool_calls[0].name, "computer");
        assert_eq!(
            parsed.usage,
            Some(CodexUsage {
                input_tokens: 1200,
                output_tokens: 85,
                total_tokens: 1285,
            })
        );
    }

    #[test]
    fn decodes_id_token_and_builds_session() {
        let claims = json!({
            "iss": "https://auth.openai.com",
            "sub": "user_abc",
            "email": "test@example.com",
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_1234567890",
                "chatgpt_plan_type": "plus"
            }
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(claims.to_string().as_bytes());
        let id_tok = format!("hdr.{payload_b64}.sig");
        let reply = json!({
            "access_token": "at_xyz",
            "refresh_token": "rt_xyz",
            "id_token": id_tok,
            "expires_in": 3600
        });
        let sess = build_session_from_reply("0123456789abcdef0123456789abcdef", &reply, None).unwrap();
        assert_eq!(sess.label, "test@example.com · 567890");
        assert_eq!(sess.plan, "plus");
        assert_eq!(sess.workspace, "acct_1234567890");
    }

    #[test]
    fn parses_reasoning_items_and_encrypted_content_without_duplicates() {
        let sse = concat!(
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"先核对焦点窗口\"}],\"encrypted_content\":\"enc_abc\"}}\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"先核对焦点窗口\"}],\"encrypted_content\":\"enc_abc\"}]}}\n",
            "data: [DONE]\n",
        );
        let parsed = parse_codex_sse(sse).unwrap();
        assert_eq!(parsed.reasoning, "先核对焦点窗口");
        assert_eq!(parsed.reasoning_items.len(), 1);
        assert_eq!(parsed.reasoning_items[0]["encrypted_content"], "enc_abc");
    }
}
