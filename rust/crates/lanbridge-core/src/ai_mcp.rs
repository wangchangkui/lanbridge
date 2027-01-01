//! Pure-Rust Model Context Protocol (MCP) Client Manager (`<data_dir>/ai-mcp/mcp.json`).
//!
//! Features:
//! - 100% compatible with standard `mcpServers` JSON config (Claude Desktop / Cursor format).
//! - Native dual transports with zero third-party SDK bloat:
//!   1. `stdio`: persistent child process over newline-delimited JSON-RPC 2.0, silent on Windows
//!      (`CREATE_NO_WINDOW`) with automatic Windows `PATHEXT` (`.cmd`/`.bat`/`.exe`) resolution,
//!      async request-id multiplexing, stderr diagnostics ring buffer, and auto-reconnect.
//!   2. `http` / `sse`: MCP Streamable HTTP (`2025-03-26`, `Mcp-Session-Id` + JSON or SSE stream)
//!      with automatic fallback to legacy HTTP+SSE (`2024-11-05` `endpoint` event negotiation).
//! - Adaptive context protection:
//!   - `<= 24` tools: injected directly into model tool list (`mcp__<server>__<tool>`).
//!   - `> 24` tools: exposed through a single `mcp` search-and-call gateway tool so large toolsets
//!     never blow up prompt tokens.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use crate::config::APP_VERSION;
use crate::native_cu::ToolOutput;

pub const AI_MCP_DIR_NAME: &str = "ai-mcp";
pub const MCP_CONFIG_FILENAME: &str = "mcp.json";
const README_FILENAME: &str = "README.md";
pub const DIRECT_MCP_TOOL_LIMIT: usize = 24;
pub const MCP_GATEWAY_TOOL_NAME: &str = "mcp";
const DEFAULT_CALL_TIMEOUT_SECS: u64 = 30;
const MAX_STDERR_LINES: usize = 32;

const DEFAULT_MCP_JSON: &str = "{\n  \"mcpServers\": {}\n}\n";

const MCP_README_TEMPLATE: &str = r#"# LanBridge MCP 服务配置目录

在本目录的 `mcp.json` 中配置标准 MCP 服务（格式与 Claude Desktop / Cursor 完全兼容），也可直接在 LanBridge 桌面端「AI 操控 → MCP 服务扩展」卡片中编辑并点击「测试并刷新工具」。

## 配置示例

```json
{
  "mcpServers": {
    "fetch": {
      "command": "uvx",
      "args": ["mcp-server-fetch"],
      "enabled": true
    },
    "playwright": {
      "command": "npx",
      "args": ["-y", "@playwright/mcp@latest"],
      "enabled": true
    },
    "remote-http": {
      "url": "http://127.0.0.1:3001/mcp",
      "headers": {},
      "enabled": true
    }
  }
}
```

> 安全说明：为防止公网穿透场景下的远程命令注入，`mcp.json` 仅允许在宿主机桌面端窗口或本地文件系统中修改，网页端 HTTP 接口禁止读写本配置。
"#;

fn default_enabled() -> bool {
    true
}

fn default_timeout_secs() -> u64 {
    DEFAULT_CALL_TIMEOUT_SECS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerEntry {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, alias = "serverUrl", alias = "baseUrl")]
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

impl McpServerEntry {
    pub fn transport_kind(&self) -> &'static str {
        if !self.url.trim().is_empty() {
            "http"
        } else if !self.command.trim().is_empty() {
            "stdio"
        } else {
            "invalid"
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfigFile {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: HashMap<String, McpServerEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolSpec {
    pub qualified_name: String,
    pub server_name: String,
    pub raw_name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
}

impl McpToolSpec {
    pub fn requires_confirmation(&self) -> bool {
        if self.read_only_hint == Some(true) {
            return false;
        }
        if self.destructive_hint == Some(true) {
            return true;
        }
        let low = self.raw_name.to_ascii_lowercase();
        const RISKY_TOKENS: &[&str] = &[
            "delete", "remove", "drop", "truncate", "destroy", "kill", "terminate", "exec",
            "shell", "bash", "powershell", "cmd", "pay", "transfer", "purchase", "format",
        ];
        RISKY_TOKENS.iter().any(|tok| low.contains(tok))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct McpServerStatus {
    pub name: String,
    pub enabled: bool,
    pub transport: String,
    pub target: String,
    pub connected: bool,
    pub tool_count: usize,
    pub tools: Vec<String>,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpPublicSummary {
    pub dir: String,
    pub config_path: String,
    pub server_count: usize,
    pub enabled_count: usize,
    pub connected_count: usize,
    pub total_tools: usize,
    pub gateway_mode: bool,
    pub servers: Vec<McpServerStatus>,
}

// ==================== Transport Trait & Implementations ====================

enum ActiveSession {
    Stdio(Arc<StdioMcpSession>),
    Http(Arc<HttpMcpSession>),
}

impl ActiveSession {
    async fn is_alive(&self) -> bool {
        match self {
            Self::Stdio(s) => s.is_alive().await,
            Self::Http(s) => s.is_alive(),
        }
    }

    async fn call_tool(
        &self,
        raw_name: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(s) => s.call_tool(raw_name, arguments, timeout).await,
            Self::Http(s) => s.call_tool(raw_name, arguments, timeout).await,
        }
    }

    async fn shutdown(&self) {
        match self {
            Self::Stdio(s) => s.shutdown().await,
            Self::Http(s) => s.shutdown().await,
        }
    }
}

struct StdioMcpSession {
    tx: mpsc::Sender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    stderr_lines: Arc<Mutex<VecDeque<String>>>,
    next_id: AtomicU64,
    child: AsyncMutex<Option<tokio::process::Child>>,
}

impl StdioMcpSession {
    async fn connect(server_name: &str, entry: &McpServerEntry) -> Result<(Arc<Self>, Vec<Value>), String> {
        let resolved_prog = resolve_executable_command(entry.command.trim());
        let mut cmd = tokio::process::Command::new(&resolved_prog);
        cmd.args(&entry.args)
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONUTF8", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if !entry.cwd.trim().is_empty() {
            cmd.current_dir(entry.cwd.trim());
        }
        for (k, v) in &entry.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "启动 MCP 服务「{server_name}」({resolved_prog}) 失败：{e}"
            )
        })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法打开 MCP 子进程 stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法打开 MCP 子进程 stdout".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "无法打开 MCP 子进程 stderr".to_string())?;

        let (tx, mut rx) = mpsc::channel::<String>(64);
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stderr_lines: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));

        // Writer task
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        // Stderr collector task (byte-safe against non-UTF8 Windows console codepages)
        let stderr_clone = stderr_lines.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut raw = Vec::with_capacity(512);
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&raw);
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let mut q = stderr_clone.lock().unwrap();
                        if q.len() >= MAX_STDERR_LINES {
                            q.pop_front();
                        }
                        q.push_back(trimmed.chars().take(240).collect());
                    }
                }
            }
        });

        // Stdout JSON-RPC dispatcher task (byte-safe so non-UTF8 startup banners never break the loop)
        let pending_clone = pending.clone();
        let stderr_for_eof = stderr_lines.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::with_capacity(4096);
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&raw);
                        let trimmed = line.trim();
                        if trimmed.is_empty() || !trimmed.starts_with('{') {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        let Some(id) = parse_jsonrpc_id(msg.get("id")) else {
                            continue;
                        };
                        let waiter = pending_clone.lock().unwrap().remove(&id);
                        if let Some(sender) = waiter {
                            let _ = sender.send(extract_jsonrpc_outcome(msg));
                        }
                    }
                }
            }
            // EOF: fail all in-flight requests with recent stderr hint.
            let hint = {
                let q = stderr_for_eof.lock().unwrap();
                q.iter().cloned().collect::<Vec<_>>().join(" | ")
            };
            let err_msg = if hint.is_empty() {
                "MCP 子进程已退出".to_string()
            } else {
                format!("MCP 子进程已退出：{hint}")
            };
            let waiters: Vec<_> = pending_clone
                .lock()
                .unwrap()
                .drain()
                .map(|(_, tx)| tx)
                .collect();
            for sender in waiters {
                let _ = sender.send(Err(err_msg.clone()));
            }
        });

        let sess = Arc::new(Self {
            tx,
            pending,
            stderr_lines,
            next_id: AtomicU64::new(1),
            child: AsyncMutex::new(Some(child)),
        });

        let timeout = Duration::from_secs(entry.timeout_secs.clamp(3, 180));
        if let Err(e) = sess.initialize_handshake(timeout).await {
            sess.shutdown().await;
            return Err(e);
        }
        let tools = match sess.fetch_all_tools(timeout).await {
            Ok(t) => t,
            Err(e) => {
                sess.shutdown().await;
                return Err(e);
            }
        };
        Ok((sess, tools))
    }

    async fn is_alive(&self) -> bool {
        let mut guard = self.child.lock().await;
        let Some(ref mut child) = *guard else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => !self.tx.is_closed(),
            _ => false,
        }
    }

    fn recent_stderr(&self) -> String {
        let q = self.stderr_lines.lock().unwrap();
        let tail: Vec<String> = q.iter().rev().take(4).cloned().collect::<Vec<_>>().into_iter().rev().collect();
        tail.join(" | ")
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx_res, rx_res) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx_res);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if self.tx.send(payload.to_string()).await.is_err() {
            self.pending.lock().unwrap().remove(&id);
            let stderr = self.recent_stderr();
            return Err(if stderr.is_empty() {
                format!("MCP 通道已关闭（{method}）")
            } else {
                format!("MCP 通道已关闭（{method}）：{stderr}")
            });
        }

        match tokio::time::timeout(timeout, rx_res).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                let stderr = self.recent_stderr();
                Err(if stderr.is_empty() {
                    format!("MCP 响应中断（{method}）")
                } else {
                    format!("MCP 响应中断（{method}）：{stderr}")
                })
            }
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("MCP 请求超时（{method} > {}s）", timeout.as_secs()))
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let _ = self.tx.send(payload.to_string()).await;
    }

    async fn initialize_handshake(&self, timeout: Duration) -> Result<(), String> {
        let _ = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "LanBridge",
                        "version": APP_VERSION,
                    }
                }),
                timeout,
            )
            .await?;
        self.notify("notifications/initialized", json!({})).await;
        Ok(())
    }

    async fn fetch_all_tools(&self, timeout: Duration) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..8 {
            let params = match cursor {
                Some(ref c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.request("tools/list", params, timeout).await?;
            if let Some(arr) = res.get("tools").and_then(|v| v.as_array()) {
                all.extend(arr.iter().cloned());
            }
            cursor = res
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    async fn call_tool(
        &self,
        raw_name: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let args_obj = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        self.request(
            "tools/call",
            json!({
                "name": raw_name,
                "arguments": args_obj,
            }),
            timeout,
        )
        .await
    }

    async fn shutdown(&self) {
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
        }
    }
}

enum HttpTransportFlavor {
    StreamableHttp {
        session_id: Mutex<Option<String>>,
    },
    LegacySse {
        post_url: String,
        pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
        abort_tx: Mutex<Option<oneshot::Sender<()>>>,
    },
}

struct HttpMcpSession {
    http: reqwest::Client,
    url: String,
    headers: HashMap<String, String>,
    next_id: AtomicU64,
    flavor: HttpTransportFlavor,
}

impl HttpMcpSession {
    async fn connect(
        http: &reqwest::Client,
        server_name: &str,
        entry: &McpServerEntry,
    ) -> Result<(Arc<Self>, Vec<Value>), String> {
        let url = entry.url.trim().to_string();
        let timeout = Duration::from_secs(entry.timeout_secs.clamp(3, 180));

        // 1. Try modern Streamable HTTP (`2025-03-26`) POST directly first.
        let streamable = Arc::new(Self {
            http: http.clone(),
            url: url.clone(),
            headers: entry.headers.clone(),
            next_id: AtomicU64::new(1),
            flavor: HttpTransportFlavor::StreamableHttp {
                session_id: Mutex::new(None),
            },
        });

        match streamable.initialize_handshake(timeout).await {
            Ok(()) => {
                let tools = streamable.fetch_all_tools(timeout).await?;
                return Ok((streamable, tools));
            }
            Err(first_err) => {
                // 2. Fallback: Try legacy MCP 2024-11-05 HTTP+SSE (`GET <url>` -> `event: endpoint`).
                if let Ok((sse_sess, tools)) =
                    Self::connect_legacy_sse(http, server_name, &url, &entry.headers, timeout).await
                {
                    return Ok((sse_sess, tools));
                }
                Err(format!("连接远程 MCP「{server_name}」失败：{first_err}"))
            }
        }
    }

    async fn connect_legacy_sse(
        http: &reqwest::Client,
        server_name: &str,
        sse_url: &str,
        headers: &HashMap<String, String>,
        timeout: Duration,
    ) -> Result<(Arc<Self>, Vec<Value>), String> {
        let mut req = http
            .get(sse_url)
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache");
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = tokio::time::timeout(timeout, req.send())
            .await
            .map_err(|_| format!("连接 SSE 端点超时 ({server_name})"))?
            .map_err(|e| format!("请求 SSE 端点失败：{e}"))?;
        if !resp.status().is_success() {
            return Err(format!("SSE 端点返回 HTTP {}", resp.status()));
        }

        let base_url = reqwest::Url::parse(sse_url)
            .map_err(|e| format!("无效的 MCP URL：{e}"))?;
        let (ep_tx, ep_rx) = oneshot::channel::<String>();
        let (abort_tx, mut abort_rx) = oneshot::channel::<()>();
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_clone = pending.clone();

        tokio::spawn(async move {
            let mut ep_tx_opt = Some(ep_tx);
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            let mut cur_event = String::new();
            let mut cur_data = Vec::<String>::new();

            loop {
                tokio::select! {
                    _ = &mut abort_rx => break,
                    chunk_opt = stream.next() => {
                        let Some(Ok(bytes)) = chunk_opt else { break };
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        while let Some(nl) = buf.find('\n') {
                            let line = buf[..nl].trim_end_matches('\r').to_string();
                            buf.drain(..=nl);
                            if line.is_empty() {
                                if !cur_data.is_empty() {
                                    let joined = cur_data.join("\n");
                                    cur_data.clear();
                                    let ev_type = if cur_event.is_empty() { "message" } else { cur_event.as_str() };
                                    if ev_type == "endpoint" {
                                        if let Some(tx) = ep_tx_opt.take() {
                                            let resolved = base_url
                                                .join(joined.trim())
                                                .map(|u| u.to_string())
                                                .unwrap_or_else(|_| joined.trim().to_string());
                                            let _ = tx.send(resolved);
                                        }
                                    } else if let Ok(msg) = serde_json::from_str::<Value>(joined.trim()) {
                                        if let Some(id) = parse_jsonrpc_id(msg.get("id")) {
                                            let waiter = pending_clone.lock().unwrap().remove(&id);
                                            if let Some(sender) = waiter {
                                                let _ = sender.send(extract_jsonrpc_outcome(msg));
                                            }
                                        }
                                    }
                                }
                                cur_event.clear();
                            } else if let Some(ev) = line.strip_prefix("event:") {
                                cur_event = ev.trim().to_string();
                            } else if let Some(d) = line.strip_prefix("data:") {
                                cur_data.push(d.trim_start().to_string());
                            }
                        }
                    }
                }
            }
            let waiters: Vec<_> = pending_clone
                .lock()
                .unwrap()
                .drain()
                .map(|(_, tx)| tx)
                .collect();
            for w in waiters {
                let _ = w.send(Err("MCP SSE 流已断开".to_string()));
            }
        });

        let post_url = tokio::time::timeout(timeout, ep_rx)
            .await
            .map_err(|_| "等待 SSE endpoint 事件超时".to_string())?
            .map_err(|_| "SSE 流未返回 endpoint 地址".to_string())?;

        let sess = Arc::new(Self {
            http: http.clone(),
            url: sse_url.to_string(),
            headers: headers.clone(),
            next_id: AtomicU64::new(1),
            flavor: HttpTransportFlavor::LegacySse {
                post_url,
                pending,
                abort_tx: Mutex::new(Some(abort_tx)),
            },
        });
        if let Err(e) = sess.initialize_handshake(timeout).await {
            sess.shutdown().await;
            return Err(e);
        }
        let tools = match sess.fetch_all_tools(timeout).await {
            Ok(t) => t,
            Err(e) => {
                sess.shutdown().await;
                return Err(e);
            }
        };
        Ok((sess, tools))
    }

    fn is_alive(&self) -> bool {
        true
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        match &self.flavor {
            HttpTransportFlavor::StreamableHttp { session_id } => {
                let mut req = self
                    .http
                    .post(&self.url)
                    .timeout(timeout)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream");
                for (k, v) in &self.headers {
                    req = req.header(k, v);
                }
                if let Some(ref sid) = *session_id.lock().unwrap() {
                    req = req.header("Mcp-Session-Id", sid);
                }
                let resp = req
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| format!("MCP HTTP 请求失败 ({method})：{e}"))?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(format!("MCP HTTP 返回 {status} ({method})"));
                }
                if let Some(new_sid) = resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| !s.trim().is_empty())
                {
                    *session_id.lock().unwrap() = Some(new_sid.trim().to_string());
                }
                let ct = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let body_txt = resp
                    .text()
                    .await
                    .map_err(|e| format!("读取 MCP HTTP 响应失败：{e}"))?;
                if ct.contains("text/event-stream") {
                    parse_sse_jsonrpc_for_id(&body_txt, id)
                } else {
                    let msg: Value = serde_json::from_str(body_txt.trim())
                        .map_err(|e| format!("解析 MCP JSON-RPC 响应失败：{e}"))?;
                    extract_jsonrpc_outcome(msg)
                }
            }
            HttpTransportFlavor::LegacySse {
                post_url, pending, ..
            } => {
                let (tx, rx) = oneshot::channel();
                pending.lock().unwrap().insert(id, tx);
                let mut req = self
                    .http
                    .post(post_url)
                    .timeout(timeout)
                    .header("Content-Type", "application/json");
                for (k, v) in &self.headers {
                    req = req.header(k, v);
                }
                if let Err(e) = req.json(&payload).send().await {
                    pending.lock().unwrap().remove(&id);
                    return Err(format!("发送 SSE POST 请求失败：{e}"));
                }
                match tokio::time::timeout(timeout, rx).await {
                    Ok(Ok(res)) => res,
                    Ok(Err(_)) => Err("SSE 响应通道已关闭".to_string()),
                    Err(_) => {
                        pending.lock().unwrap().remove(&id);
                        Err(format!("SSE MCP 请求超时（{method}）"))
                    }
                }
            }
        }
    }

    async fn notify(&self, method: &str, params: Value, timeout: Duration) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let target_url = match &self.flavor {
            HttpTransportFlavor::StreamableHttp { .. } => &self.url,
            HttpTransportFlavor::LegacySse { post_url, .. } => post_url,
        };
        let mut req = self
            .http
            .post(target_url)
            .timeout(timeout)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        if let HttpTransportFlavor::StreamableHttp { session_id } = &self.flavor {
            if let Some(ref sid) = *session_id.lock().unwrap() {
                req = req.header("Mcp-Session-Id", sid);
            }
        }
        let _ = req.json(&payload).send().await;
    }

    async fn initialize_handshake(&self, timeout: Duration) -> Result<(), String> {
        let _ = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "LanBridge",
                        "version": APP_VERSION,
                    }
                }),
                timeout,
            )
            .await?;
        self.notify("notifications/initialized", json!({}), timeout)
            .await;
        Ok(())
    }

    async fn fetch_all_tools(&self, timeout: Duration) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..8 {
            let params = match cursor {
                Some(ref c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.request("tools/list", params, timeout).await?;
            if let Some(arr) = res.get("tools").and_then(|v| v.as_array()) {
                all.extend(arr.iter().cloned());
            }
            cursor = res
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    async fn call_tool(
        &self,
        raw_name: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let args_obj = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        self.request(
            "tools/call",
            json!({
                "name": raw_name,
                "arguments": args_obj,
            }),
            timeout,
        )
        .await
    }

    async fn shutdown(&self) {
        if let HttpTransportFlavor::LegacySse { abort_tx, .. } = &self.flavor {
            if let Some(tx) = abort_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
        }
    }
}

// ==================== Manager ====================

struct McpStateSnapshot {
    tools: Vec<McpToolSpec>,
    statuses: Vec<McpServerStatus>,
    initialized_once: bool,
    last_config_raw: String,
}

#[derive(Clone)]
pub struct McpManager {
    inner: Arc<McpManagerInner>,
}

struct McpManagerInner {
    dir: PathBuf,
    config_path: PathBuf,
    http: reqwest::Client,
    sessions: AsyncMutex<HashMap<String, ActiveSession>>,
    snapshot: Mutex<McpStateSnapshot>,
}

impl McpManager {
    pub fn open(data_dir: &Path) -> Self {
        let dir = data_dir.join(AI_MCP_DIR_NAME);
        let config_path = dir.join(MCP_CONFIG_FILENAME);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let mgr = Self {
            inner: Arc::new(McpManagerInner {
                dir,
                config_path,
                http,
                sessions: AsyncMutex::new(HashMap::new()),
                snapshot: Mutex::new(McpStateSnapshot {
                    tools: Vec::new(),
                    statuses: Vec::new(),
                    initialized_once: false,
                    last_config_raw: String::new(),
                }),
            }),
        };
        mgr.ensure_dir();
        mgr.sync_offline_statuses();
        mgr
    }

    pub fn ensure_dir(&self) {
        if fs::create_dir_all(&self.inner.dir).is_ok() {
            let readme = self.inner.dir.join(README_FILENAME);
            if !readme.exists() {
                let _ = fs::write(readme, MCP_README_TEMPLATE);
            }
            if !self.inner.config_path.exists() {
                let _ = fs::write(&self.inner.config_path, DEFAULT_MCP_JSON);
            }
        }
    }

    pub fn open_dir_in_os(&self) -> Result<(), String> {
        self.ensure_dir();
        let path_str = self.inner.dir.to_string_lossy().to_string();
        #[cfg(windows)]
        {
            std::process::Command::new("explorer")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开 MCP 目录失败：{e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开 MCP 目录失败：{e}"))?;
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open")
                .arg(&path_str)
                .spawn()
                .map_err(|e| format!("打开 MCP 目录失败：{e}"))?;
        }
        Ok(())
    }

    pub fn get_raw_config_json(&self) -> String {
        self.ensure_dir();
        fs::read_to_string(&self.inner.config_path)
            .unwrap_or_else(|_| DEFAULT_MCP_JSON.to_string())
    }

    pub fn load_config(&self) -> Result<McpConfigFile, String> {
        let raw = self.get_raw_config_json();
        let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
        if trimmed.is_empty() {
            return Ok(McpConfigFile::default());
        }
        // Accept either `{"mcpServers": {...}}` or a bare map of servers if user pasted inner object.
        if let Ok(cfg) = serde_json::from_str::<McpConfigFile>(trimmed) {
            return Ok(cfg);
        }
        Err("mcp.json 格式无效：需为包含 \"mcpServers\" 对象的标准 JSON".to_string())
    }

    pub async fn save_raw_config_and_reload(&self, raw_json: &str) -> Result<McpPublicSummary, String> {
        let trimmed = raw_json.strip_prefix('\u{feff}').unwrap_or(raw_json).trim();
        let parsed: McpConfigFile = serde_json::from_str(trimmed)
            .map_err(|e| format!("mcp.json JSON 语法或结构错误：{e}"))?;
        for (name, entry) in &parsed.mcp_servers {
            if name.trim().is_empty() {
                return Err("MCP 服务名称不能为空".to_string());
            }
            if entry.enabled && entry.transport_kind() == "invalid" {
                return Err(format!(
                    "MCP 服务「{name}」必须填写 command（本地 stdio）或 url（远程 HTTP/SSE）"
                ));
            }
        }
        let pretty = serde_json::to_string_pretty(&parsed)
            .unwrap_or_else(|_| trimmed.to_string());
        self.ensure_dir();
        fs::write(&self.inner.config_path, format!("{pretty}\n"))
            .map_err(|e| format!("保存 mcp.json 失败：{e}"))?;
        Ok(self.reload_all().await)
    }

    fn sync_offline_statuses(&self) {
        let Ok(cfg) = self.load_config() else {
            return;
        };
        let mut names: Vec<String> = cfg.mcp_servers.keys().cloned().collect();
        names.sort();
        let statuses: Vec<McpServerStatus> = names
            .into_iter()
            .map(|name| {
                let entry = &cfg.mcp_servers[&name];
                McpServerStatus {
                    name,
                    enabled: entry.enabled,
                    transport: entry.transport_kind().to_string(),
                    target: describe_entry_target(entry),
                    connected: false,
                    tool_count: 0,
                    tools: Vec::new(),
                    error: String::new(),
                }
            })
            .collect();
        let mut snap = self.inner.snapshot.lock().unwrap();
        snap.statuses = statuses;
    }

    /// Ensures configured MCP servers are connected and automatically hot-reloads if `mcp.json` changed on disk.
    pub async fn ensure_ready_for_task(&self) {
        let current_raw = self.get_raw_config_json();
        let needs_reload = {
            let snap = self.inner.snapshot.lock().unwrap();
            !snap.initialized_once || snap.last_config_raw != current_raw
        };
        if needs_reload {
            let has_enabled = self
                .load_config()
                .map(|c| c.mcp_servers.values().any(|s| s.enabled))
                .unwrap_or(false);
            if has_enabled {
                let _ = self.reload_all().await;
            } else {
                self.shutdown_all().await;
                self.sync_offline_statuses();
                let mut snap = self.inner.snapshot.lock().unwrap();
                snap.tools.clear();
                snap.initialized_once = true;
                snap.last_config_raw = current_raw;
            }
        }
    }

    /// Shuts down old sessions, reconnects all enabled servers, and refreshes discovered tools.
    pub async fn reload_all(&self) -> McpPublicSummary {
        self.shutdown_all().await;

        let raw_now = self.get_raw_config_json();
        let cfg = match self.load_config() {
            Ok(c) => c,
            Err(err) => {
                let mut snap = self.inner.snapshot.lock().unwrap();
                snap.tools.clear();
                snap.statuses = vec![McpServerStatus {
                    name: "mcp.json".to_string(),
                    enabled: true,
                    transport: "config".to_string(),
                    target: self.inner.config_path.to_string_lossy().to_string(),
                    connected: false,
                    tool_count: 0,
                    tools: Vec::new(),
                    error: err,
                }];
                snap.initialized_once = true;
                snap.last_config_raw = raw_now;
                drop(snap);
                return self.summary();
            }
        };

        let mut server_names: Vec<String> = cfg.mcp_servers.keys().cloned().collect();
        server_names.sort();

        let mut new_sessions = HashMap::new();
        let mut all_tools: Vec<McpToolSpec> = Vec::new();
        let mut used_qnames = HashMap::<String, usize>::new();
        let mut statuses = Vec::with_capacity(server_names.len());

        for name in server_names {
            let entry = &cfg.mcp_servers[&name];
            let transport = entry.transport_kind().to_string();
            let target = describe_entry_target(entry);

            if !entry.enabled {
                statuses.push(McpServerStatus {
                    name,
                    enabled: false,
                    transport,
                    target,
                    connected: false,
                    tool_count: 0,
                    tools: Vec::new(),
                    error: String::new(),
                });
                continue;
            }

            let connect_res = match transport.as_str() {
                "stdio" => StdioMcpSession::connect(&name, entry)
                    .await
                    .map(|(s, t)| (ActiveSession::Stdio(s), t)),
                "http" => HttpMcpSession::connect(&self.inner.http, &name, entry)
                    .await
                    .map(|(s, t)| (ActiveSession::Http(s), t)),
                _ => Err("未配置有效的 command 或 url".to_string()),
            };

            match connect_res {
                Ok((sess, raw_tools)) => {
                    let mut server_tool_names = Vec::new();
                    for rt in raw_tools {
                        let Some(raw_name) = rt
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let base_q = build_qualified_tool_name(&name, raw_name);
                        let count = used_qnames.entry(base_q.clone()).or_insert(0);
                        *count += 1;
                        let qname = if *count == 1 {
                            base_q
                        } else {
                            let suffix = format!("_{count}");
                            let keep = 64usize.saturating_sub(suffix.len());
                            format!("{}{suffix}", &base_q[..base_q.len().min(keep)])
                        };
                        let desc = rt
                            .get("description")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let schema = normalize_mcp_input_schema(
                            rt.get("inputSchema").or_else(|| rt.get("input_schema")),
                        );
                        let read_only_hint = rt
                            .pointer("/annotations/readOnlyHint")
                            .and_then(|v| v.as_bool());
                        let destructive_hint = rt
                            .pointer("/annotations/destructiveHint")
                            .and_then(|v| v.as_bool());

                        server_tool_names.push(raw_name.to_string());
                        all_tools.push(McpToolSpec {
                            qualified_name: qname,
                            server_name: name.clone(),
                            raw_name: raw_name.to_string(),
                            description: if desc.is_empty() {
                                format!("MCP 服务 {name} 工具 {raw_name}")
                            } else {
                                format!("[MCP:{name}] {desc}")
                            },
                            input_schema: schema,
                            read_only_hint,
                            destructive_hint,
                        });
                    }
                    statuses.push(McpServerStatus {
                        name: name.clone(),
                        enabled: true,
                        transport,
                        target,
                        connected: true,
                        tool_count: server_tool_names.len(),
                        tools: server_tool_names,
                        error: String::new(),
                    });
                    new_sessions.insert(name, sess);
                }
                Err(err) => {
                    statuses.push(McpServerStatus {
                        name,
                        enabled: true,
                        transport,
                        target,
                        connected: false,
                        tool_count: 0,
                        tools: Vec::new(),
                        error: err,
                    });
                }
            }
        }

        *self.inner.sessions.lock().await = new_sessions;
        {
            let mut snap = self.inner.snapshot.lock().unwrap();
            snap.tools = all_tools;
            snap.statuses = statuses;
            snap.initialized_once = true;
            snap.last_config_raw = raw_now;
        }
        self.summary()
    }

    pub async fn shutdown_all(&self) {
        let old: Vec<ActiveSession> = self
            .inner
            .sessions
            .lock()
            .await
            .drain()
            .map(|(_, s)| s)
            .collect();
        for sess in old {
            sess.shutdown().await;
        }
    }

    pub fn summary(&self) -> McpPublicSummary {
        let snap = self.inner.snapshot.lock().unwrap();
        let server_count = snap.statuses.len();
        let enabled_count = snap.statuses.iter().filter(|s| s.enabled).count();
        let connected_count = snap.statuses.iter().filter(|s| s.connected).count();
        let total_tools = snap.tools.len();
        McpPublicSummary {
            dir: self.inner.dir.to_string_lossy().to_string(),
            config_path: self.inner.config_path.to_string_lossy().to_string(),
            server_count,
            enabled_count,
            connected_count,
            total_tools,
            gateway_mode: total_tools > DIRECT_MCP_TOOL_LIMIT,
            servers: snap.statuses.clone(),
        }
    }

    pub fn list_tools(&self) -> Vec<McpToolSpec> {
        self.inner.snapshot.lock().unwrap().tools.clone()
    }

    pub fn is_mcp_tool_call(&self, tool_name: &str) -> bool {
        tool_name == MCP_GATEWAY_TOOL_NAME || tool_name.starts_with("mcp__")
    }

    /// Checks whether an MCP tool call requires interactive user confirmation when `!allow_all`.
    pub fn confirmation_question(&self, tool_name: &str, args: &Value) -> Option<String> {
        let target_qname = if tool_name == MCP_GATEWAY_TOOL_NAME {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if act != "call_tool" {
                return None;
            }
            args.get("tool").and_then(|v| v.as_str()).unwrap_or("")
        } else {
            tool_name
        };
        let snap = self.inner.snapshot.lock().unwrap();
        let spec = snap
            .tools
            .iter()
            .find(|t| t.qualified_name == target_qname || format!("{}/{}", t.server_name, t.raw_name) == target_qname)?;
        if spec.requires_confirmation() {
            Some(format!(
                "即将调用外部 MCP 敏感工具「{} / {}」，是否允许执行？",
                spec.server_name, spec.raw_name
            ))
        } else {
            None
        }
    }

    /// Renders compact system prompt notice describing active MCP capabilities (empty if no MCP tools).
    pub fn render_system_context(&self) -> String {
        let snap = self.inner.snapshot.lock().unwrap();
        if snap.tools.is_empty() {
            return String::new();
        }
        let active_servers: Vec<String> = snap
            .statuses
            .iter()
            .filter(|s| s.connected && s.tool_count > 0)
            .map(|s| format!("`{}`（{} 个工具）", s.name, s.tool_count))
            .collect();
        if snap.tools.len() <= DIRECT_MCP_TOOL_LIMIT {
            format!(
                "【已挂载的外部 MCP 服务（共 {} 个工具，已直接注入工具列表）】\n- 服务：{}\n- 协同原则：当网页抓数、接口查询、本地文件/数据处理等可通过 `mcp__*` 工具在后台更快更准地完成时，**优先调用 MCP 工具秒级处理**；仅对没有接口的封闭桌面软件或游戏窗口使用 `computer` 模拟键鼠。",
                snap.tools.len(),
                active_servers.join("、")
            )
        } else {
            format!(
                "【已挂载的外部 MCP 工具网关（共 {} 个工具，通过 `mcp` 路由工具按需检索调用）】\n- 服务：{}\n- 用法：先调 `mcp(action=\"search_tools\", query=\"关键词\")` 查找工具名与参数结构，再调 `mcp(action=\"call_tool\", tool=\"mcp__服务__工具\", arguments={{...}})` 后台秒级执行。",
                snap.tools.len(),
                active_servers.join("、")
            )
        }
    }

    /// Appends MCP tool definitions (direct or gateway mode) in OpenAI Chat, Anthropic, or Codex Responses format.
    pub fn extend_llm_tools(&self, base_tools: &mut Vec<Value>, is_anthropic: bool, is_codex: bool) {
        let specs = self.list_tools();
        if specs.is_empty() {
            return;
        }
        if specs.len() <= DIRECT_MCP_TOOL_LIMIT {
            for t in specs {
                base_tools.push(format_tool_for_protocol(
                    &t.qualified_name,
                    &t.description,
                    &t.input_schema,
                    is_anthropic,
                    is_codex,
                ));
            }
        } else {
            let gw_schema = mcp_gateway_schema();
            let gw_desc = "检索并调用已挂载的外部 MCP 服务工具：支持 list_servers、search_tools(按关键字检索工具与参数 schema)、call_tool(后台调用指定 MCP 工具)。";
            base_tools.push(format_tool_for_protocol(
                MCP_GATEWAY_TOOL_NAME,
                gw_desc,
                &gw_schema,
                is_anthropic,
                is_codex,
            ));
        }
    }

    /// Dispatches either a direct `mcp__<server>__<tool>` call or the `mcp` gateway meta-tool.
    pub async fn execute_tool(&self, tool_name: &str, args: &Value) -> ToolOutput {
        if tool_name == MCP_GATEWAY_TOOL_NAME {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list_servers");
            match action {
                "list_servers" => {
                    let sum = self.summary();
                    return ToolOutput::ok_text(
                        serde_json::to_string_pretty(&sum).unwrap_or_default(),
                    );
                }
                "search_tools" => {
                    let q = args
                        .get("query")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_lowercase();
                    let all = self.list_tools();
                    let hits: Vec<Value> = all
                        .into_iter()
                        .filter(|t| {
                            q.is_empty()
                                || t.qualified_name.to_lowercase().contains(&q)
                                || t.server_name.to_lowercase().contains(&q)
                                || t.raw_name.to_lowercase().contains(&q)
                                || t.description.to_lowercase().contains(&q)
                        })
                        .take(20)
                        .map(|t| {
                            json!({
                                "tool": t.qualified_name,
                                "server": t.server_name,
                                "raw_name": t.raw_name,
                                "description": t.description,
                                "input_schema": t.input_schema,
                            })
                        })
                        .collect();
                    return ToolOutput::ok_text(
                        serde_json::to_string_pretty(&json!({ "matched": hits.len(), "tools": hits }))
                            .unwrap_or_default(),
                    );
                }
                "call_tool" => {
                    let target = args
                        .get("tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if target.is_empty() {
                        return ToolOutput::err_text(
                            "mcp(action=\"call_tool\") 需提供 tool 名称".to_string(),
                        );
                    }
                    let inner_args = args
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    return self.invoke_qualified_tool(target, &inner_args).await;
                }
                other => {
                    return ToolOutput::err_text(format!(
                        "未知 mcp action：{other}（支持 list_servers / search_tools / call_tool）"
                    ));
                }
            }
        }
        self.invoke_qualified_tool(tool_name, args).await
    }

    async fn invoke_qualified_tool(&self, target: &str, arguments: &Value) -> ToolOutput {
        let spec_opt = {
            let snap = self.inner.snapshot.lock().unwrap();
            snap.tools
                .iter()
                .find(|t| {
                    t.qualified_name == target
                        || format!("{}/{}", t.server_name, t.raw_name) == target
                        || t.raw_name == target
                })
                .cloned()
        };
        let Some(spec) = spec_opt else {
            return ToolOutput::err_text(format!(
                "未找到 MCP 工具「{target}」，请确认对应 MCP 服务已启用并连接"
            ));
        };

        let cfg_entry = self
            .load_config()
            .ok()
            .and_then(|mut c| c.mcp_servers.remove(&spec.server_name));
        let timeout_secs = cfg_entry
            .as_ref()
            .map(|e| e.timeout_secs.clamp(3, 180))
            .unwrap_or(DEFAULT_CALL_TIMEOUT_SECS);
        let timeout = Duration::from_secs(timeout_secs);

        // Ensure live session (auto-reconnect once if child exited).
        let session_opt = {
            let mut map = self.inner.sessions.lock().await;
            let alive = match map.get(&spec.server_name) {
                Some(s) => s.is_alive().await,
                None => false,
            };
            if !alive {
                if let Some(old) = map.remove(&spec.server_name) {
                    old.shutdown().await;
                }
                if let Some(ref entry) = cfg_entry {
                    let reconnected = match entry.transport_kind() {
                        "stdio" => StdioMcpSession::connect(&spec.server_name, entry)
                            .await
                            .map(|(s, _)| ActiveSession::Stdio(s)),
                        "http" => HttpMcpSession::connect(&self.inner.http, &spec.server_name, entry)
                            .await
                            .map(|(s, _)| ActiveSession::Http(s)),
                        _ => Err("无效传输类型".to_string()),
                    };
                    if let Ok(new_sess) = reconnected {
                        map.insert(spec.server_name.clone(), new_sess);
                    }
                }
            }
            match map.get(&spec.server_name) {
                Some(ActiveSession::Stdio(s)) => Some(ActiveSession::Stdio(s.clone())),
                Some(ActiveSession::Http(s)) => Some(ActiveSession::Http(s.clone())),
                None => None,
            }
        };

        let Some(sess) = session_opt else {
            return ToolOutput::err_text(format!(
                "MCP 服务「{}」当前未连接且自动重连失败",
                spec.server_name
            ));
        };

        match sess.call_tool(&spec.raw_name, arguments, timeout).await {
            Ok(result_val) => convert_mcp_result_to_tool_output(&result_val),
            Err(err) => ToolOutput::err_text(err),
        }
    }
}

// ==================== Helpers ====================

fn mcp_gateway_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list_servers", "search_tools", "call_tool"],
                "description": "list_servers=查看已挂载 MCP 服务；search_tools=按关键字搜索 MCP 工具及参数定义；call_tool=调用指定 MCP 工具"
            },
            "query": {
                "type": "string",
                "description": "search_tools 可选关键字"
            },
            "tool": {
                "type": "string",
                "description": "call_tool 必填：目标工具名（如 mcp__fetch__fetch）"
            },
            "arguments": {
                "type": "object",
                "description": "call_tool 参数对象"
            }
        },
        "required": ["action"]
    })
}

fn format_tool_for_protocol(
    name: &str,
    description: &str,
    schema: &Value,
    is_anthropic: bool,
    is_codex: bool,
) -> Value {
    if is_anthropic {
        json!({
            "name": name,
            "description": description,
            "input_schema": schema,
        })
    } else if is_codex {
        json!({
            "type": "function",
            "name": name,
            "description": description,
            "parameters": schema,
        })
    } else {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": schema,
            }
        })
    }
}

fn describe_entry_target(entry: &McpServerEntry) -> String {
    if !entry.url.trim().is_empty() {
        entry.url.trim().to_string()
    } else if !entry.command.trim().is_empty() {
        if entry.args.is_empty() {
            entry.command.trim().to_string()
        } else {
            let joined = entry.args.join(" ");
            let preview: String = joined.chars().take(64).collect();
            format!("{} {preview}", entry.command.trim())
        }
    } else {
        "(未配置)".to_string()
    }
}

pub fn build_qualified_tool_name(server: &str, raw_tool: &str) -> String {
    let s = sanitize_ident(server, 22);
    let t = sanitize_ident(raw_tool, 36);
    let combined = format!("mcp__{s}__{t}");
    if combined.len() <= 64 {
        combined
    } else {
        combined[..64].to_string()
    }
}

fn sanitize_ident(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_under = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            prev_under = false;
        } else if !prev_under && !out.is_empty() {
            out.push('_');
            prev_under = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "srv".to_string()
    } else {
        trimmed
    }
}

pub fn normalize_mcp_input_schema(raw: Option<&Value>) -> Value {
    let Some(Value::Object(map)) = raw else {
        return json!({
            "type": "object",
            "properties": {},
        });
    };
    let mut cleaned = map.clone();
    if !cleaned.contains_key("type") {
        cleaned.insert("type".to_string(), json!("object"));
    }
    if cleaned.get("type").and_then(|v| v.as_str()) == Some("object")
        && !cleaned.contains_key("properties")
    {
        cleaned.insert("properties".to_string(), json!({}));
    }
    Value::Object(cleaned)
}

fn parse_jsonrpc_id(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if let Some(n) = val.as_u64() {
        Some(n)
    } else if let Some(s) = val.as_str() {
        s.parse::<u64>().ok()
    } else {
        None
    }
}

fn extract_jsonrpc_outcome(msg: Value) -> Result<Value, String> {
    if let Some(err) = msg.get("error") {
        if !err.is_null() {
            let code = err.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
            let m = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("未知 MCP JSON-RPC 错误");
            return Err(format!("MCP 错误 ({code}): {m}"));
        }
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

fn parse_sse_jsonrpc_for_id(sse_body: &str, target_id: u64) -> Result<Value, String> {
    let mut data_lines = Vec::new();
    let mut last_outcome: Option<Result<Value, String>> = None;
    for raw_line in sse_body.lines().chain(std::iter::once("")) {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !data_lines.is_empty() {
                let joined = data_lines.join("\n");
                data_lines.clear();
                if let Ok(msg) = serde_json::from_str::<Value>(joined.trim()) {
                    if parse_jsonrpc_id(msg.get("id")) == Some(target_id) {
                        return extract_jsonrpc_outcome(msg);
                    }
                    if msg.get("result").is_some() || msg.get("error").is_some() {
                        last_outcome = Some(extract_jsonrpc_outcome(msg));
                    }
                }
            }
        } else if let Some(d) = line.strip_prefix("data:") {
            data_lines.push(d.trim_start().to_string());
        }
    }
    last_outcome.unwrap_or_else(|| Err("MCP SSE 流未包含匹配的 JSON-RPC 响应".to_string()))
}

fn convert_mcp_result_to_tool_output(res: &Value) -> ToolOutput {
    let is_error = res
        .get("isError")
        .or_else(|| res.get("is_error"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut text_parts = Vec::new();
    let mut jpeg_images = Vec::new();

    if let Some(arr) = res.get("content").and_then(|v| v.as_array()) {
        for item in arr {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match kind {
                "text" => {
                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                        if !t.is_empty() {
                            text_parts.push(t.to_string());
                        }
                    }
                }
                "image" => {
                    if let Some(b64) = item.get("data").and_then(|v| v.as_str()) {
                        if let Ok(bytes) =
                            base64::engine::general_purpose::STANDARD.decode(b64.trim())
                        {
                            let mime = item
                                .get("mimeType")
                                .and_then(|v| v.as_str())
                                .unwrap_or("image/jpeg")
                                .to_ascii_lowercase();
                            if mime.contains("jpeg") || mime.contains("jpg") {
                                jpeg_images.push(bytes);
                            } else if let Ok(img) = image::load_from_memory(&bytes) {
                                let mut out = std::io::Cursor::new(Vec::new());
                                if img
                                    .write_to(&mut out, image::ImageFormat::Jpeg)
                                    .is_ok()
                                {
                                    jpeg_images.push(out.into_inner());
                                }
                            }
                        }
                    }
                }
                "resource" => {
                    if let Some(r) = item.get("resource") {
                        let uri = r.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                        let txt = r.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !txt.is_empty() {
                            text_parts.push(format!("[Resource {uri}]\n{txt}"));
                        } else if !uri.is_empty() {
                            text_parts.push(format!("[Resource {uri}]"));
                        }
                    }
                }
                _ => {
                    text_parts.push(item.to_string());
                }
            }
        }
    } else if !res.is_null() {
        text_parts.push(serde_json::to_string_pretty(res).unwrap_or_else(|_| res.to_string()));
    }

    ToolOutput {
        is_error,
        text: text_parts.join("\n\n"),
        jpeg_images,
    }
}

/// Resolves bare command names like `npx` / `uvx` / `python` against `PATH` + `.cmd`/`.bat`/`.exe` on Windows.
fn resolve_executable_command(raw_cmd: &str) -> String {
    #[cfg(not(windows))]
    {
        raw_cmd.to_string()
    }
    #[cfg(windows)]
    {
        let p = Path::new(raw_cmd);
        if p.extension().is_some() || raw_cmd.contains('\\') || raw_cmd.contains('/') {
            return raw_cmd.to_string();
        }
        let Some(path_var) = std::env::var_os("PATH") else {
            return raw_cmd.to_string();
        };
        for dir in std::env::split_paths(&path_var) {
            for ext in ["exe", "cmd", "bat"] {
                let candidate = dir.join(format!("{raw_cmd}.{ext}"));
                if fs::metadata(&candidate)
                    .map(|m| m.is_file() && m.len() > 0)
                    .unwrap_or(false)
                {
                    return candidate.to_string_lossy().to_string();
                }
            }
        }
        raw_cmd.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};

    #[test]
    fn normalizes_tool_names_and_schemas_and_risk_detection() {
        let q = build_qualified_tool_name("My Fetch.Server!", "get-page/html");
        assert_eq!(q, "mcp__My_Fetch_Server__get-page_html");

        let fixed = normalize_mcp_input_schema(None);
        assert_eq!(fixed["type"], "object");
        assert!(fixed["properties"].is_object());

        let safe_spec = McpToolSpec {
            qualified_name: q,
            server_name: "fetch".to_string(),
            raw_name: "delete_cache".to_string(),
            description: String::new(),
            input_schema: fixed.clone(),
            read_only_hint: Some(true),
            destructive_hint: None,
        };
        assert!(!safe_spec.requires_confirmation());

        let risky_spec = McpToolSpec {
            read_only_hint: None,
            ..safe_spec
        };
        assert!(risky_spec.requires_confirmation());
    }

    #[tokio::test]
    async fn streamable_http_and_stdio_mcp_end_to_end() {
        // 1. Spin up an in-process Streamable HTTP MCP mock server on an ephemeral local port!
        #[derive(Clone, Default)]
        struct MockMcpState {
            calls: Arc<Mutex<usize>>,
        }

        async fn mcp_handler(
            State(st): State<MockMcpState>,
            _headers: HeaderMap,
            Json(req): Json<Value>,
        ) -> ([(axum::http::header::HeaderName, &'static str); 1], Json<Value>) {
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let body = match method {
                "initialize" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "mock-http", "version": "1.0" }
                    }
                }),
                "tools/list" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            {
                                "name": "query_profit",
                                "description": "查询工作台最优制造收益",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": { "station": { "type": "string" } }
                                },
                                "annotations": { "readOnlyHint": true }
                            }
                        ]
                    }
                }),
                "tools/call" => {
                    *st.calls.lock().unwrap() += 1;
                    let station = req
                        .pointer("/params/arguments/station")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown");
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [
                                { "type": "text", "text": format!("{station}=碳纤维穿甲箭矢(281483)") }
                            ],
                            "isError": false
                        }
                    })
                }
                _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            };
            ([(axum::http::header::HeaderName::from_static("mcp-session-id"), "sess-test-1")], Json(body))
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/mcp", post(mcp_handler))
            .with_state(MockMcpState::default());
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp = tempfile::tempdir().unwrap();
        let mgr = McpManager::open(tmp.path());

        // Also prepare a tiny cross-platform Python stdio MCP server script if python is available.
        let py_script = tmp.path().join("mini_mcp.py");
        fs::write(
            &py_script,
            r#"import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if mid is None: continue
    if m == "initialize":
        res = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "py", "version": "1"}}
    elif m == "tools/list":
        res = {"tools": [{"name": "add_nums", "description": "add two ints", "inputSchema": {"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}}}}]}
    elif m == "tools/call":
        args = msg.get("params", {}).get("arguments", {})
        res = {"content": [{"type": "text", "text": f"SUM={args.get('a',0)+args.get('b',0)}"}], "isError": False}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();

        let has_python = std::process::Command::new("python")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        let mut servers = serde_json::Map::new();
        servers.insert(
            "delta".to_string(),
            json!({
                "url": format!("http://{addr}/mcp"),
                "enabled": true
            }),
        );
        if has_python {
            servers.insert(
                "calc".to_string(),
                json!({
                    "command": "python",
                    "args": ["-u", py_script.to_string_lossy()],
                    "enabled": true
                }),
            );
        }

        let summary = mgr
            .save_raw_config_and_reload(&json!({ "mcpServers": servers }).to_string())
            .await
            .unwrap();
        assert_eq!(summary.connected_count, if has_python { 2 } else { 1 });

        let mut oai_tools = Vec::new();
        mgr.extend_llm_tools(&mut oai_tools, false, false);
        assert_eq!(oai_tools.len(), if has_python { 2 } else { 1 });

        let out_http = mgr
            .execute_tool("mcp__delta__query_profit", &json!({ "station": "工作台" }))
            .await;
        assert!(!out_http.is_error);
        assert!(out_http.text.contains("工作台=碳纤维穿甲箭矢(281483)"));

        if has_python {
            let out_stdio = mgr
                .execute_tool("mcp__calc__add_nums", &json!({ "a": 19, "b": 23 }))
                .await;
            assert!(!out_stdio.is_error);
            assert_eq!(out_stdio.text.trim(), "SUM=42");
        }

        mgr.shutdown_all().await;
        server_task.abort();
    }
}
