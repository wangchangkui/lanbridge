use std::collections::HashMap;
use std::convert::Infallible;
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Multipart, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as AxumSseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use chrono::Local;
use futures_util::Stream;
use image::ImageEncoder;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::ai_agent::AiAgentService;
use crate::ai_scheduler::AiSchedulerService;
use crate::clipboard::ClipboardService;
use crate::config::{host_platform_id, APP_VERSION, DEFAULT_CHUNK_SIZE, MAX_CLIPBOARD_ITEMS};
use crate::db::Database;
use crate::events::EventBus;
use crate::net::{get_lan_addresses, get_tailscale_info};
use crate::remote::RemoteDesktopService;
use crate::uploads::ResumableUploadManager;
use crate::web_auth::WebAuthService;

#[derive(RustEmbed)]
#[folder = "../../../web"]
struct EmbeddedWebAssets;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub bus: EventBus,
    pub uploader: ResumableUploadManager,
    pub clipboard: ClipboardService,
    pub remote: RemoteDesktopService,
    pub ai: AiAgentService,
    pub scheduler: AiSchedulerService,
    pub web_auth: WebAuthService,
    pub proxy_peers: Arc<std::sync::Mutex<HashMap<SocketAddr, SocketAddr>>>,
    pub port: u16,
    pub https_port: Option<u16>,
    pub ca_cert_path: Option<PathBuf>,
    pub web_dir_override: Option<PathBuf>,
}

impl AppState {
    pub fn resolve_client_ip(&self, ext: &axum::http::Extensions) -> String {
        if let Some(ConnectInfo(raw_addr)) = ext.get::<ConnectInfo<SocketAddr>>() {
            if raw_addr.ip().is_loopback() {
                if let Ok(guard) = self.proxy_peers.lock() {
                    if let Some(real_addr) = guard.get(raw_addr) {
                        return real_addr.ip().to_string();
                    }
                }
            }
            return raw_addr.ip().to_string();
        }
        "127.0.0.1".to_string()
    }
}

fn detect_client_label(user_agent: &str) -> &'static str {
    let ua = user_agent.to_ascii_lowercase();
    if ua.contains("iphone") {
        "iPhone 网页"
    } else if ua.contains("ipad") {
        "iPad 网页"
    } else if ua.contains("macintosh") || ua.contains("mac os x") {
        "Mac 网页"
    } else if ua.contains("android") {
        "Android 网页"
    } else if ua.contains("windows") {
        "Windows 网页"
    } else {
        "浏览器"
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: header::HeaderName) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

fn err_json(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn ok_no_cache_html(bytes: Vec<u8>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(
            header::CACHE_CONTROL,
            "no-store, no-cache, must-revalidate, max-age=0",
        )
        .body(Body::from(bytes))
        .unwrap()
}

fn read_web_asset(state: &AppState, rel: &str) -> Option<Vec<u8>> {
    if let Some(ref dir) = state.web_dir_override {
        let p = dir.join(rel);
        if p.is_file() {
            if let Ok(b) = std::fs::read(&p) {
                return Some(b);
            }
        }
    }
    EmbeddedWebAssets::get(rel).map(|f| f.data.into_owned())
}

async fn no_cache_middleware(req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    if path == "/"
        || path.starts_with("/static/")
        || path.starts_with("/api/auth/")
        || path.starts_with("/api/ai/")
        || path.starts_with("/api/info")
    {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
        );
        h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        h.insert(header::EXPIRES, HeaderValue::from_static("0"));
    }
    resp
}

fn extract_url_authority(raw_url: &str) -> Option<&str> {
    let trimmed = raw_url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .or_else(|| trimmed.strip_prefix("wss://"))?;
    let host_port = rest.split('/').next()?.trim();
    if host_port.is_empty() {
        None
    } else {
        Some(host_port)
    }
}

fn verify_same_origin_request(req: &Request<Body>) -> bool {
    let is_ws_upgrade = header_str(req.headers(), header::UPGRADE).eq_ignore_ascii_case("websocket");
    let is_safe_method = matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    if is_safe_method && !is_ws_upgrade {
        return true;
    }

    let sec_fetch_site = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !sec_fetch_site.is_empty() && sec_fetch_site != "same-origin" && sec_fetch_site != "none" {
        return false;
    }

    let host = header_str(req.headers(), header::HOST).trim();
    let origin = header_str(req.headers(), header::ORIGIN).trim();
    if !origin.is_empty() {
        if origin.eq_ignore_ascii_case("null") {
            return false;
        }
        let Some(origin_auth) = extract_url_authority(origin) else {
            return false;
        };
        if !host.is_empty() && !origin_auth.eq_ignore_ascii_case(host) {
            return false;
        }
        return true;
    }

    let referer = header_str(req.headers(), header::REFERER).trim();
    if !referer.is_empty() && !host.is_empty() {
        let Some(ref_auth) = extract_url_authority(referer) else {
            return false;
        };
        if !ref_auth.eq_ignore_ascii_case(host) {
            return false;
        }
    }

    true
}

fn request_is_https(headers: &HeaderMap) -> bool {
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
    {
        if proto
            .split(',')
            .next()
            .map(|s| s.trim().eq_ignore_ascii_case("https"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    header_str(headers, header::ORIGIN)
        .trim()
        .to_ascii_lowercase()
        .starts_with("https://")
}

fn is_public_unauthed_path(path: &str) -> bool {
    matches!(
        path,
        "/"
            | "/favicon.ico"
            | "/static/lanbridge.ico"
            | "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/status"
    )
}

async fn web_auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if !verify_same_origin_request(&req) {
        return (
            StatusCode::FORBIDDEN,
            [(
                header::CACHE_CONTROL,
                "no-store, no-cache, must-revalidate, max-age=0",
            )],
            Json(json!({
                "ok": false,
                "error": "跨源请求已被安全策略拦截 (CSRF Protection)",
            })),
        )
            .into_response();
    }

    let path = req.uri().path();
    if is_public_unauthed_path(path) || state.web_auth.is_authenticated(req.headers()) {
        return next.run(req).await;
    }

    if !path.starts_with("/api/")
        && header_str(req.headers(), header::ACCEPT).contains("text/html")
    {
        return Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, "/")
            .header(
                header::CACHE_CONTROL,
                "no-store, no-cache, must-revalidate, max-age=0",
            )
            .body(Body::empty())
            .unwrap();
    }

    (
        StatusCode::UNAUTHORIZED,
        [(
            header::CACHE_CONTROL,
            "no-store, no-cache, must-revalidate, max-age=0",
        )],
        Json(json!({
            "ok": false,
            "error": "未授权访问，请先输入访问密码",
            "auth_required": true,
        })),
    )
        .into_response()
}

pub fn build_router(state: AppState) -> Router {
    let state = Arc::new(state);
    Router::new()
        // Pages & embedded web/static assets
        .route("/", get(index_handler))
        .route("/favicon.ico", get(favicon_handler))
        .route("/static/*path", get(static_handler))
        // Web page entry authentication
        .route("/api/auth/status", get(api_auth_status))
        .route("/api/auth/login", post(api_auth_login))
        .route("/api/auth/logout", post(api_auth_logout))
        // Info & settings
        .route("/api/info", get(api_info))
        .route("/api/tls/root-ca.crt", get(api_tls_root_ca))
        .route("/api/tailscale", get(api_tailscale))
        .route("/api/settings", post(api_update_settings))
        // Remote desktop control (Phase 2: in-process rust-rtc + HMAC PIN auth + WS fallback)
        .route("/api/remote/status", get(api_remote_status))
        .route("/api/remote/auth", post(api_remote_auth))
        .route("/api/remote/webrtc/offer", post(api_remote_webrtc_offer))
        .route("/api/remote/paste", post(api_remote_paste))
        .route("/api/remote/hotkey", post(api_remote_hotkey))
        .route("/api/remote/ws", get(api_remote_ws))
        // AI computer-use agent & voice transcription (Phase 4)
        .route("/api/ai/config", get(api_ai_config_get).post(api_ai_config_post))
        .route("/api/ai/guides", get(api_ai_guides_get))
        .route("/api/ai/guides/open", post(api_ai_guides_open))
        .route("/api/ai/skills", get(api_ai_guides_get))
        .route("/api/ai/skills/open", post(api_ai_guides_open))
        .route("/api/ai/mcp", get(api_ai_mcp_locked).post(api_ai_mcp_locked))
        .route("/api/ai/mcp/*path", get(api_ai_mcp_locked).post(api_ai_mcp_locked))
        .route("/api/ai/models", post(api_ai_models))
        .route("/api/ai/test", post(api_ai_test))
        .route("/api/ai/status", get(api_ai_status))
        .route("/api/ai/history", get(api_ai_history))
        .route("/api/ai/capabilities", get(api_ai_capabilities))
        .route("/api/ai/frame/:task_id/:step/:kind/:revision", get(api_ai_frame))
        .route("/api/ai/start", post(api_ai_start))
        .route("/api/ai/stop", post(api_ai_stop))
        .route("/api/ai/control", post(api_ai_control))
        .route("/api/ai/permission", post(api_ai_permission))
        .route("/api/ai/confirm", post(api_ai_confirm))
        .route(
            "/api/ai/transcribe",
            post(api_ai_transcribe).layer(DefaultBodyLimit::disable()),
        )
        // AI scheduled automation tasks (Phase 4)
        .route("/api/ai/schedules", get(api_ai_schedules_list))
        .route("/api/ai/schedules/from-nl", post(api_ai_schedules_create_nl))
        .route("/api/ai/schedules/:schedule_id/modify-nl", post(api_ai_schedules_modify_nl))
        .route("/api/ai/schedules/:schedule_id/toggle", post(api_ai_schedules_toggle))
        .route("/api/ai/schedules/:schedule_id/run-now", post(api_ai_schedules_run_now))
        .route("/api/ai/schedules/:schedule_id/runs", get(api_ai_schedule_runs))
        .route(
            "/api/ai/schedules/:schedule_id",
            put(api_ai_schedules_update_manual).delete(api_ai_schedules_delete),
        )
        // SSE stream
        .route("/api/events", get(api_events))
        // Clipboard
        .route(
            "/api/clipboard",
            get(api_list_clipboard)
                .post(api_add_clipboard)
                .layer(DefaultBodyLimit::disable()),
        )
        .route("/api/clipboard/clear", post(api_clear_clipboard))
        .route("/api/clipboard/:id/sync-windows", post(api_sync_item))
        .route("/api/clipboard/:id/pin", post(api_pin_clipboard))
        .route("/api/clipboard/:id", delete(api_delete_clipboard))
        .route("/api/clipboard/image/*filename", get(api_clipboard_image))
        // Resumable uploads & files
        .route("/api/files", get(api_list_files))
        .route("/api/uploads/init", post(api_upload_init))
        .route("/api/uploads/:upload_id/status", get(api_upload_status))
        .route(
            "/api/uploads/:upload_id/chunk/:index",
            put(api_upload_chunk)
                .post(api_upload_chunk)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/uploads/:upload_id/complete",
            post(api_upload_complete),
        )
        .route("/api/uploads/:upload_id", delete(api_upload_cancel))
        .route("/api/files/batch-zip", post(api_batch_zip))
        .route("/api/files/:file_id/download", get(api_download_file))
        .route("/api/files/:file_id", delete(api_delete_file))
        .layer(middleware::from_fn(no_cache_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            web_auth_middleware,
        ))
        .with_state(state)
}

// ==================== Pages & Static ====================

async fn index_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.web_auth.is_authenticated(&headers) {
        return match read_web_asset(&state, "templates/login.html") {
            Some(bytes) => ok_no_cache_html(bytes),
            None => err_json(StatusCode::NOT_FOUND, "Missing templates/login.html"),
        };
    }
    match read_web_asset(&state, "templates/index.html") {
        Some(bytes) => ok_no_cache_html(bytes),
        None => err_json(StatusCode::NOT_FOUND, "Missing templates/index.html"),
    }
}

async fn favicon_handler(State(state): State<Arc<AppState>>) -> Response {
    match read_web_asset(&state, "static/lanbridge.ico") {
        Some(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/x-icon")
            .body(Body::from(bytes))
            .unwrap(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn api_auth_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "ok": true,
        "enabled": state.web_auth.is_enabled(),
        "authenticated": state.web_auth.is_authenticated(&headers),
    }))
}

async fn api_auth_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    req_ext: axum::http::Extensions,
    Json(data): Json<Value>,
) -> Response {
    let ip = state.resolve_client_ip(&req_ext);

    if let Err(wait_secs) = state.web_auth.check_rate_limit(&ip) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "ok": false,
                "error": format!("密码错误次数过多，请等待 {wait_secs} 秒后再试"),
                "retry_after": wait_secs,
            })),
        )
            .into_response();
    }

    let password = data.get("password").and_then(|v| v.as_str()).unwrap_or("");
    let remember = data
        .get("remember")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    if !state.web_auth.verify_password(password) {
        state.web_auth.record_failure(&ip);
        tokio::time::sleep(Duration::from_millis(350)).await;
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "访问密码错误",
            })),
        )
            .into_response();
    }

    state.web_auth.clear_failures(&ip);
    let is_https = request_is_https(&headers);
    let (token, expires_at, max_age) = state.web_auth.issue_session_token(remember);
    let cookie = WebAuthService::build_set_cookie_header(&token, max_age, is_https);

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::SET_COOKIE, cookie)
        .body(Body::from(
            json!({
                "ok": true,
                "expires_at": expires_at,
            })
            .to_string(),
        ))
        .unwrap()
}

async fn api_auth_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let all_devices = body
        .and_then(|j| j.0.get("all_devices").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    state.web_auth.revoke_request_token(&headers, all_devices);
    let clear_cookie = WebAuthService::build_clear_cookie_header(request_is_https(&headers));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::SET_COOKIE, clear_cookie)
        .body(Body::from(json!({ "ok": true }).to_string()))
        .unwrap()
}

async fn static_handler(
    State(state): State<Arc<AppState>>,
    AxumPath(rel): AxumPath<String>,
) -> Response {
    let cleaned = rel.trim_start_matches('/').replace('\\', "/");
    if cleaned.contains("..") {
        return err_json(StatusCode::FORBIDDEN, "Forbidden");
    }
    let asset_key = format!("static/{cleaned}");
    let Some(bytes) = read_web_asset(&state, &asset_key) else {
        return err_json(StatusCode::NOT_FOUND, "Not found");
    };
    let mime = mime_guess::from_path(&cleaned)
        .first_or_octet_stream()
        .to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from(bytes))
        .unwrap()
}

// ==================== Info & Settings ====================

async fn api_info(State(state): State<Arc<AppState>>) -> Json<Value> {
    let addrs = get_lan_addresses();
    let p = state.port;
    let hp = state.https_port;
    let urls: Vec<Value> = addrs
        .iter()
        .map(|a| {
            json!({
                "ip": a.ip,
                "adapter": a.adapter,
                "url": format!("http://{}:{p}", a.ip),
                "https_url": hp.map(|h| format!("https://{}:{h}", a.ip)).unwrap_or_default(),
            })
        })
        .collect();
    let primary_url = addrs
        .first()
        .map(|a| format!("http://{}:{p}", a.ip))
        .unwrap_or_else(|| format!("http://127.0.0.1:{p}"));
    let primary_https_url = match (hp, addrs.first()) {
        (Some(h), Some(a)) => format!("https://{}:{h}", a.ip),
        (Some(h), None) => format!("https://127.0.0.1:{h}"),
        (None, _) => String::new(),
    };
    let mut ts = get_tailscale_info(p, false);
    if ts.state == "running" && !ts.ip.is_empty() {
        if let Some(h) = hp {
            ts.https_url = Some(format!("https://{}:{h}", ts.ip));
            if !ts.dns_name.is_empty() {
                ts.https_magic_url = Some(format!("https://{}:{h}", ts.dns_name));
            }
        }
    }
    let active_prof = state.ai.get_active_profile();
    let hostname = gethostname::gethostname().to_string_lossy().to_string();
    Json(json!({
        "version": APP_VERSION,
        "hostname": hostname,
        "platform": host_platform_id(),
        "clipboard_backend": state.clipboard.backend_name(),
        "port": p,
        "https_port": hp,
        "tls_enabled": hp.is_some(),
        "ca_cert_url": if hp.is_some() { "/api/tls/root-ca.crt" } else { "" },
        "primary_url": primary_url,
        "primary_https_url": primary_https_url,
        "urls": urls,
        "tailscale": ts,
        "settings": state.db.get_settings(),
        "ai_active_profile": {
            "id": active_prof.id,
            "name": active_prof.name,
            "model": active_prof.model,
        },
        "max_clipboard_items": MAX_CLIPBOARD_ITEMS,
        "chunk_size": DEFAULT_CHUNK_SIZE,
        "web_password_enabled": state.web_auth.is_enabled(),
    }))
}

async fn api_tls_root_ca(State(state): State<Arc<AppState>>) -> Response {
    let Some(ref path) = state.ca_cert_path else {
        return err_json(StatusCode::NOT_FOUND, "本地 HTTPS 根证书尚未生成");
    };
    let Ok(pem) = tokio::fs::read(path).await else {
        return err_json(StatusCode::NOT_FOUND, "本地 HTTPS 根证书尚未生成");
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-x509-ca-cert")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"lanbridge-root-ca.crt\"",
        )
        .body(Body::from(pem))
        .unwrap()
}

async fn api_tailscale(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(serde_json::to_value(get_tailscale_info(state.port, true)).unwrap_or_default())
}

async fn api_update_settings(
    State(state): State<Arc<AppState>>,
    Json(data): Json<Value>,
) -> Response {
    if data.get("save_dir").is_some() {
        return err_json(
            StatusCode::FORBIDDEN,
            "安全限制：文件保存目录仅限在宿主机桌面端设置中修改",
        );
    }
    for key in ["auto_sync_to_windows", "watcher_enabled"] {
        if let Some(val) = data.get(key).and_then(|v| v.as_bool()) {
            let _ = state.db.set_setting_bool(key, val);
        }
    }
    let settings = state.db.get_settings();
    state.bus.publish("settings_updated", &settings);
    Json(settings).into_response()
}

// ==================== SSE Stream ====================

async fn api_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl Stream<Item = Result<AxumSseEvent, Infallible>>> {
    let rx = state.bus.subscribe();
    let stream = async_stream_events(rx);
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .event(AxumSseEvent::default().event("ping").data("{\"ok\": true}")),
    )
}

fn async_stream_events(
    rx: tokio::sync::broadcast::Receiver<crate::events::SseEvent>,
) -> impl Stream<Item = Result<AxumSseEvent, Infallible>> {
    futures_util::stream::unfold((Some(rx), false), |(mut rx_opt, sent_conn)| async move {
        if !sent_conn {
            let ev = AxumSseEvent::default()
                .event("connected")
                .data("{\"ok\": true}");
            return Some((Ok(ev), (rx_opt, true)));
        }
        let rx = rx_opt.as_mut()?;
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    let ev = AxumSseEvent::default().event(msg.event).data(msg.data);
                    return Some((Ok(ev), (rx_opt, true)));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}

// ==================== Clipboard ====================

#[derive(Deserialize, Default)]
struct ClipListQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    pinned: String,
}

async fn api_list_clipboard(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ClipListQuery>,
) -> Response {
    let pinned_only = query.pinned == "1";
    match state
        .db
        .list_clipboard_items(query.q.trim(), query.source.trim(), pinned_only, 200)
    {
        Ok(items) => Json(json!({ "items": items, "count": items.len() })).into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_add_clipboard(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Response {
    let ua = header_str(&headers, header::USER_AGENT).to_string();
    let source_label = detect_client_label(&ua);
    let content_type = header_str(&headers, header::CONTENT_TYPE).to_ascii_lowercase();
    let settings = state.db.get_settings();

    if content_type.starts_with("multipart/") {
        let Ok(mut mp) = Multipart::from_request(req, &state).await else {
            return err_json(StatusCode::BAD_REQUEST, "无法解析上传表单");
        };
        let mut raw_img: Option<Vec<u8>> = None;
        while let Ok(Some(field)) = mp.next_field().await {
            if field.name() == Some("image") {
                if let Ok(b) = field.bytes().await {
                    raw_img = Some(b.to_vec());
                    break;
                }
            }
        }
        let Some(raw) = raw_img else {
            return err_json(StatusCode::BAD_REQUEST, "图片内容为空");
        };
        if raw.is_empty() {
            return err_json(StatusCode::BAD_REQUEST, "图片内容为空");
        }
        let Ok(decoded) = image::load_from_memory(&raw) else {
            return err_json(StatusCode::BAD_REQUEST, "无法解析粘贴的图片");
        };
        let rgba = decoded.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut png_bytes = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(Cursor::new(&mut png_bytes));
        if encoder
            .write_image(rgba.as_raw(), w, h, image::ExtendedColorType::Rgba8)
            .is_err()
        {
            return err_json(StatusCode::BAD_REQUEST, "无法编码 PNG 图片");
        }
        let hash = Database::hash_bytes(&png_bytes);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let filename = format!("clip_{ts}_{}.png", &Uuid::new_v4().simple().to_string()[..8]);
        let full_path = state.db.clip_img_dir.join(&filename);
        if let Err(e) = std::fs::write(&full_path, &png_bytes) {
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("保存图片失败: {e}"));
        }
        let item = match state.db.add_clipboard_item(
            "image",
            &format!("截图 {w}×{h}"),
            &hash,
            "web",
            source_label,
            Some(&filename),
            w as i64,
            h as i64,
        ) {
            Ok(it) => it,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let synced = if settings.auto_sync_to_windows {
            if let Some(ref actual_name) = item.image_filename {
                state
                    .clipboard
                    .write_image_file(&state.db.clip_img_dir.join(actual_name))
            } else {
                false
            }
        } else {
            false
        };
        state.bus.publish("clipboard_added", &item);
        return (
            StatusCode::CREATED,
            Json(json!({ "item": item, "synced_to_windows": synced })),
        )
            .into_response();
    }

    let Ok(bytes) = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await else {
        return err_json(StatusCode::BAD_REQUEST, "请求体过大或无效");
    };
    let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let Some(text) = data.get("content").and_then(|v| v.as_str()) else {
        return err_json(StatusCode::BAD_REQUEST, "请输入或粘贴内容后再发送");
    };
    if text.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "请输入或粘贴内容后再发送");
    }
    let custom_label = data
        .get("source_label")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(source_label);
    let hash = Database::hash_text(text);
    let item = match state
        .db
        .add_clipboard_item("text", text, &hash, "web", custom_label, None, 0, 0)
    {
        Ok(it) => it,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let synced = if settings.auto_sync_to_windows {
        state.clipboard.write_text(text)
    } else {
        false
    };
    state.bus.publish("clipboard_added", &item);
    (
        StatusCode::CREATED,
        Json(json!({ "item": item, "synced_to_windows": synced })),
    )
        .into_response()
}

async fn api_sync_item(
    State(state): State<Arc<AppState>>,
    AxumPath(item_id): AxumPath<i64>,
) -> Response {
    let Ok(Some(item)) = state.db.get_clipboard_item(item_id) else {
        return err_json(StatusCode::NOT_FOUND, "记录不存在");
    };
    let ok = if item.content_type == "image" {
        if let Some(ref fname) = item.image_filename {
            state
                .clipboard
                .write_image_file(&state.db.clip_img_dir.join(fname))
        } else {
            false
        }
    } else {
        state.clipboard.write_text(&item.content)
    };
    if !ok {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "写入本机剪贴板失败，可能被其他程序占用，请重试",
        );
    }
    Json(json!({ "ok": true })).into_response()
}

async fn api_pin_clipboard(
    State(state): State<Arc<AppState>>,
    AxumPath(item_id): AxumPath<i64>,
) -> Response {
    match state.db.toggle_pin_clipboard(item_id) {
        Ok(Some(item)) => {
            state.bus.publish("clipboard_updated", &item);
            Json(json!({ "item": item })).into_response()
        }
        Ok(None) => err_json(StatusCode::NOT_FOUND, "记录不存在"),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_delete_clipboard(
    State(state): State<Arc<AppState>>,
    AxumPath(item_id): AxumPath<i64>,
) -> Response {
    match state.db.delete_clipboard_item(item_id) {
        Ok(true) => {
            state.bus.publish("clipboard_deleted", &json!({ "id": item_id }));
            Json(json!({ "ok": true })).into_response()
        }
        Ok(false) => err_json(StatusCode::NOT_FOUND, "记录不存在"),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_clear_clipboard(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let include_pinned = body
        .and_then(|j| j.0.get("include_pinned").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    match state.db.clear_clipboard(include_pinned) {
        Ok(deleted) => {
            state
                .bus
                .publish("clipboard_cleared", &json!({ "include_pinned": include_pinned }));
            Json(json!({ "deleted": deleted })).into_response()
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_clipboard_image(
    State(state): State<Arc<AppState>>,
    AxumPath(filename): AxumPath<String>,
) -> Response {
    let safe = Path::new(&filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if safe.is_empty() {
        return err_json(StatusCode::NOT_FOUND, "Not found");
    }
    let full = state.db.clip_img_dir.join(safe);
    let Ok(bytes) = tokio::fs::read(&full).await else {
        return err_json(StatusCode::NOT_FOUND, "Not found");
    };
    let mime = mime_guess::from_path(safe)
        .first_or_octet_stream()
        .to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from(bytes))
        .unwrap()
}

// ==================== Resumable Uploads & Files ====================

async fn api_list_files(State(state): State<Arc<AppState>>) -> Response {
    let st = state.clone();
    let Ok((files, pending)) = tokio::task::spawn_blocking(move || {
        let files = st.db.list_shared_files().unwrap_or_default();
        let pending = st.uploader.list_pending_uploads();
        (files, pending)
    })
    .await
    else {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "读取文件列表失败");
    };
    Json(json!({ "files": files, "pending": pending })).into_response()
}

async fn api_upload_init(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    let fp = data
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let filename = data
        .get("filename")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if fp.is_empty() || filename.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "缺少文件标识或文件名");
    }
    let total_size = data.get("total_size").and_then(|v| v.as_u64()).unwrap_or(0);
    let chunk_size = data
        .get("chunk_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_CHUNK_SIZE as u64) as usize;
    let mime_type = data
        .get("mime_type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let source = detect_client_label(header_str(&headers, header::USER_AGENT)).to_string();

    let uploader = state.uploader.clone();
    let res = tokio::task::spawn_blocking(move || {
        uploader.init_upload(&fp, &filename, total_size, chunk_size, &mime_type, &source)
    })
    .await;

    match res {
        Ok(Ok(init)) => Json(init).into_response(),
        Ok(Err(msg)) => err_json(StatusCode::INSUFFICIENT_STORAGE, msg),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("初始化上传失败: {e}")),
    }
}

async fn api_upload_status(
    State(state): State<Arc<AppState>>,
    AxumPath(upload_id): AxumPath<String>,
) -> Response {
    let uploader = state.uploader.clone();
    let Ok(st_opt) = tokio::task::spawn_blocking(move || uploader.get_upload_status(&upload_id)).await else {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "读取上传进度失败");
    };
    match st_opt {
        Some(st) => Json(st).into_response(),
        None => err_json(StatusCode::NOT_FOUND, "上传会话不存在"),
    }
}

async fn api_upload_chunk(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((upload_id, index)): AxumPath<(String, usize)>,
    req: Request<Body>,
) -> Response {
    let ct = header_str(&headers, header::CONTENT_TYPE).to_ascii_lowercase();
    let res = if ct.starts_with("multipart/") {
        let Ok(mut mp) = Multipart::from_request(req, &state).await else {
            return err_json(StatusCode::BAD_REQUEST, "无法解析分片表单");
        };
        let mut chunk_bytes: Option<Bytes> = None;
        while let Ok(Some(field)) = mp.next_field().await {
            if field.name() == Some("chunk") {
                if let Ok(b) = field.bytes().await {
                    chunk_bytes = Some(b);
                    break;
                }
            }
        }
        let Some(data) = chunk_bytes else {
            return err_json(StatusCode::BAD_REQUEST, "缺少分片数据");
        };
        state.uploader.save_chunk_bytes(&upload_id, index, data).await
    } else {
        // Zero-buffer streaming directly to `.lanbridge-part` file at `index * chunk_size`!
        let stream = req.into_body().into_data_stream();
        futures_util::pin_mut!(stream);
        state
            .uploader
            .save_chunk_stream(&upload_id, index, stream)
            .await
    };

    match res {
        Ok(written) => Json(json!({ "ok": true, "index": index, "bytes": written })).into_response(),
        Err(msg) => err_json(StatusCode::BAD_REQUEST, msg),
    }
}

async fn api_upload_complete(
    State(state): State<Arc<AppState>>,
    AxumPath(upload_id): AxumPath<String>,
) -> Response {
    let uploader = state.uploader.clone();
    let res = tokio::task::spawn_blocking(move || uploader.complete_upload(&upload_id)).await;
    match res {
        Ok(Ok(file)) => {
            state.bus.publish("file_added", &file);
            (StatusCode::CREATED, Json(json!({ "file": file }))).into_response()
        }
        Ok(Err(msg)) => err_json(StatusCode::BAD_REQUEST, msg),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("合并文件异常: {e}")),
    }
}

async fn api_upload_cancel(
    State(state): State<Arc<AppState>>,
    AxumPath(upload_id): AxumPath<String>,
) -> Json<Value> {
    let uploader = state.uploader.clone();
    let _ = tokio::task::spawn_blocking(move || uploader.cancel_upload(&upload_id)).await;
    Json(json!({ "ok": true }))
}

fn parse_byte_range(hdr: &str, file_size: u64) -> Option<Result<(u64, u64), ()>> {
    let s = hdr.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = s.split_once('-')?;
    if file_size == 0 {
        return Some(Err(()));
    }
    let (start, end) = if !start_s.is_empty() {
        let st = start_s.parse::<u64>().ok()?;
        let en = if end_s.is_empty() {
            file_size - 1
        } else {
            end_s.parse::<u64>().ok()?
        };
        (st, en)
    } else {
        let suffix = end_s.parse::<u64>().ok()?;
        let st = file_size.saturating_sub(suffix);
        (st, file_size - 1)
    };
    if start >= file_size || start > end {
        return Some(Err(()));
    }
    Some(Ok((start, end.min(file_size - 1))))
}

async fn api_download_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(file_id): AxumPath<String>,
) -> Response {
    let Ok(Some(rec)) = state.db.get_shared_file(&file_id) else {
        return err_json(StatusCode::NOT_FOUND, "文件不存在");
    };
    let full_path = PathBuf::from(&rec.file_path);
    let Ok(meta) = tokio::fs::metadata(&full_path).await else {
        return err_json(StatusCode::NOT_FOUND, "文件已从磁盘移除");
    };
    let file_size = meta.len();

    let mut start = 0u64;
    let mut end = file_size.saturating_sub(1);
    let mut status = StatusCode::OK;

    let range_hdr = header_str(&headers, header::RANGE);
    if !range_hdr.is_empty() && file_size > 0 {
        if let Some(parsed) = parse_byte_range(range_hdr, file_size) {
            match parsed {
                Ok((s, e)) => {
                    start = s;
                    end = e;
                    status = StatusCode::PARTIAL_CONTENT;
                }
                Err(()) => {
                    return Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .header(header::CONTENT_RANGE, format!("bytes */{file_size}"))
                        .body(Body::empty())
                        .unwrap();
                }
            }
        }
    }

    let length = if file_size > 0 { end - start + 1 } else { 0 };
    let Ok(mut file) = tokio::fs::File::open(&full_path).await else {
        return err_json(StatusCode::NOT_FOUND, "文件无法打开");
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "读取文件偏移失败");
    }

    let stream = futures_util::stream::unfold((file, length), |(mut f, rem)| async move {
        if rem == 0 {
            return None;
        }
        let want = (rem as usize).min(1024 * 1024);
        let mut buf = vec![0u8; want];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (f, rem - n as u64)))
            }
            Err(e) => Some((Err(e), (f, 0))),
        }
    });

    let encoded_name = utf8_percent_encode(&rec.original_name, NON_ALPHANUMERIC).to_string();
    let ascii_fallback: String = rec
        .original_name
        .chars()
        .map(|c| {
            if (' '..='~').contains(&c) && c != '"' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let disp = format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded_name}");

    let mut builder = Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            if rec.mime_type.is_empty() {
                "application/octet-stream"
            } else {
                &rec.mime_type
            },
        )
        .header(header::CONTENT_DISPOSITION, disp)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length.to_string())
        .header(header::CACHE_CONTROL, "no-store");

    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{file_size}"),
        );
    }

    builder.body(Body::from_stream(stream)).unwrap()
}

async fn api_batch_zip(
    State(state): State<Arc<AppState>>,
    Json(data): Json<Value>,
) -> Response {
    let ids: Vec<String> = data
        .get("ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "未选择文件");
    }

    let db = state.db.clone();
    let tmp_path = db
        .tmp_dir
        .join(format!("batch_{}.zip", Uuid::new_v4().simple()));
    let tmp_build = tmp_path.clone();

    let build_res = tokio::task::spawn_blocking(move || -> Result<u64, (StatusCode, String)> {
        let out = std::fs::File::create(&tmp_build)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("创建压缩包失败: {e}")))?;
        let mut zw = ZipWriter::new(out);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut used = HashMap::<String, usize>::new();
        let mut added = 0usize;

        for fid in ids {
            let Ok(Some(rec)) = db.get_shared_file(&fid) else {
                continue;
            };
            let fpath = PathBuf::from(&rec.file_path);
            if !fpath.is_file() {
                continue;
            }
            let arcname = match used.get_mut(&rec.original_name) {
                Some(cnt) => {
                    *cnt += 1;
                    let p = Path::new(&rec.original_name);
                    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(&rec.original_name);
                    let ext = p
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_default();
                    format!("{stem}_{cnt}{ext}")
                }
                None => {
                    used.insert(rec.original_name.clone(), 0);
                    rec.original_name.clone()
                }
            };
            zw.start_file(&arcname, opts)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("打包失败: {e}")))?;
            let mut inp = std::fs::File::open(&fpath)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("读取文件失败: {e}")))?;
            std::io::copy(&mut inp, &mut zw)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("写入压缩包失败: {e}")))?;
            added += 1;
        }
        if added == 0 {
            let _ = std::fs::remove_file(&tmp_build);
            return Err((StatusCode::NOT_FOUND, "没有找到可打包的文件".to_string()));
        }
        zw.finish()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("完成打包失败: {e}")))?;
        let size = std::fs::metadata(&tmp_build)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .len();
        Ok(size)
    })
    .await;

    let zip_size = match build_res {
        Ok(Ok(sz)) => sz,
        Ok(Err((code, msg))) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return err_json(code, msg);
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    };

    let Ok(file) = tokio::fs::File::open(&tmp_path).await else {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "无法读取生成的压缩包");
    };
    let cleanup_path = tmp_path.clone();
    let stream = futures_util::stream::unfold(
        (Some(file), cleanup_path),
        |(mut file_opt, path)| async move {
            let Some(f) = file_opt.as_mut() else {
                return None;
            };
            let mut buf = vec![0u8; 1024 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => {
                    drop(file_opt);
                    let _ = tokio::fs::remove_file(&path).await;
                    None
                }
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (file_opt, path)))
                }
                Err(e) => {
                    drop(file_opt);
                    let _ = tokio::fs::remove_file(&path).await;
                    Some((Err(e), (None, path)))
                }
            }
        },
    );

    let ts = Local::now().format("%Y%m%d_%H%M%S");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"lanbridge_{ts}.zip\""),
        )
        .header(header::CONTENT_LENGTH, zip_size.to_string())
        .body(Body::from_stream(stream))
        .unwrap()
}

async fn api_delete_file(
    State(state): State<Arc<AppState>>,
    AxumPath(file_id): AxumPath<String>,
) -> Response {
    match state.db.delete_shared_file(&file_id) {
        Ok(true) => {
            state.bus.publish("file_deleted", &json!({ "id": file_id }));
            Json(json!({ "ok": true })).into_response()
        }
        Ok(false) => err_json(StatusCode::NOT_FOUND, "文件不存在"),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ==================== Phase 2: Remote Desktop Control ====================

fn extract_bearer_or_query_token(headers: &HeaderMap, query_token: Option<&str>) -> String {
    if let Some(t) = query_token.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_string();
    }
    let auth = header_str(headers, header::AUTHORIZATION).trim();
    if let Some(rest) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) {
        return rest.trim().to_string();
    }
    String::new()
}

fn verify_ai_access(
    state: &AppState,
    _conn_info: Option<&ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    let token = extract_bearer_or_query_token(headers, query_token);
    state.remote.verify_token(&token)
}

#[derive(Deserialize, Default)]
struct TokenQuery {
    #[serde(default)]
    token: String,
}

async fn api_remote_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Json<Value> {
    let token = extract_bearer_or_query_token(&headers, Some(&q.token));
    Json(state.remote.get_public_status(&token).await)
}

async fn api_remote_auth(
    State(state): State<Arc<AppState>>,
    req_ext: axum::http::Extensions,
    Json(data): Json<Value>,
) -> Response {
    let ip = state.resolve_client_ip(&req_ext);
    let pin = data.get("pin").and_then(|v| v.as_str()).unwrap_or("");
    match state.remote.authenticate_pin(&ip, pin) {
        Ok(token) => Json(json!({ "ok": true, "token": token })).into_response(),
        Err((code, msg)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::UNAUTHORIZED);
            (status, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

async fn api_remote_webrtc_offer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    let token = extract_bearer_or_query_token(&headers, None);
    if !state.remote.verify_token(&token) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "远控会话未授权或已关闭" })),
        )
            .into_response();
    }
    let sdp = data.get("sdp").and_then(|v| v.as_str()).unwrap_or("").trim();
    if sdp.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺少 WebRTC SDP Offer" })),
        )
            .into_response();
    }
    let mut payload = json!({
        "sdp": sdp,
        "quality": data.get("quality").and_then(|v| v.as_str()).unwrap_or("hd"),
        "monitor": data.get("monitor").and_then(|v| v.as_i64()).unwrap_or(0),
    });
    if let Some(fps) = data.get("max_fps").and_then(|v| v.as_i64()) {
        payload["max_fps"] = json!(fps);
    }
    match state.remote.negotiate_offer(payload).await {
        Ok(ans) => Json(ans).into_response(),
        Err(msg) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": msg })),
        )
            .into_response(),
    }
}

async fn api_remote_paste(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    let token = extract_bearer_or_query_token(&headers, None);
    if !state.remote.verify_token(&token) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let ok = state.remote.paste_text(text);
    Json(json!({ "ok": ok })).into_response()
}

async fn api_remote_hotkey(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    let token = extract_bearer_or_query_token(&headers, None);
    if !state.remote.verify_token(&token) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let hid = data.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let ok = if hid.is_empty() {
        true
    } else {
        state.remote.inject_hotkey(hid)
    };
    Json(json!({ "ok": ok })).into_response()
}

async fn api_remote_ws(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if !state.remote.verify_token(q.token.trim()) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    ws.on_upgrade(move |socket| handle_remote_ws_session(socket, state))
}

fn resolve_ws_monitor(mons: &[Value], mid: i64) -> Value {
    mons.iter()
        .find(|m| m.get("id").and_then(|v| v.as_i64()) == Some(mid))
        .cloned()
        .or_else(|| mons.first().cloned())
        .unwrap_or_else(|| json!({ "id": 0, "name": "主屏", "x": 0, "y": 0, "w": 1920, "h": 1080, "hz": 60 }))
}

fn ws_quality_preset(quality: &str) -> (u32, u8, u64) {
    match quality {
        "original" => (1920, 80, 30),
        "smooth" => (1152, 56, 30),
        _ => (1440, 70, 30),
    }
}

async fn handle_remote_ws_session(socket: WebSocket, state: Arc<AppState>) {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering};
    use std::sync::Mutex;
    use std::time::Instant;

    struct SessionGuard {
        remote: crate::remote::RemoteDesktopService,
    }
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            self.remote.leave_session();
        }
    }

    state.remote.enter_session();
    let _guard = SessionGuard {
        remote: state.remote.clone(),
    };

    let (mut ws_tx, mut ws_rx) = socket.split();
    // Separate high-priority control channel (`hello`, `pong`, `error`) from droppable video frames
    // so a slow wireless link or burst of JPEGs can never delay `pong` or tear down the socket.
    let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::channel::<WsMessage>(32);
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<WsMessage>(2);

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                maybe_ctrl = ctrl_rx.recv() => match maybe_ctrl {
                    Some(msg) => {
                        if ws_tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                },
                maybe_frame = frame_rx.recv() => match maybe_frame {
                    Some(msg) => {
                        if ws_tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        // Drain remaining control frames if frame channel closed first.
                        continue;
                    }
                }
            }
        }
    });

    let init_mons = state.remote.list_monitors();
    let default_mid = init_mons
        .first()
        .and_then(|m| m.get("id").and_then(|v| v.as_i64()))
        .unwrap_or(0);
    let init_mon = resolve_ws_monitor(&init_mons, default_mid);
    let hello = json!({
        "type": "hello",
        "monitors": init_mons,
        "active_monitor": init_mon.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
        "screen_w": init_mon.get("w").and_then(|v| v.as_u64()).unwrap_or(1920),
        "screen_h": init_mon.get("h").and_then(|v| v.as_u64()).unwrap_or(1080),
        "target_fps": 30,
        "quality": "hd",
        "platform": host_platform_id(),
        "screen_permission": true,
        "input_permission": true,
        "webrtc_preferred": true,
    });
    if ctrl_tx.send(WsMessage::Text(hello.to_string())).await.is_err() {
        drop(ctrl_tx);
        drop(frame_tx);
        let _ = writer_task.await;
        return;
    }

    let monitor_id = Arc::new(AtomicI64::new(default_mid));
    let quality = Arc::new(Mutex::new("hd".to_string()));
    let fps_cfg = Arc::new(AtomicU16::new(30));
    let last_sent_seq = Arc::new(AtomicU16::new(0));
    let last_acked_seq = Arc::new(AtomicU16::new(0));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let cached_mons = Arc::new(Mutex::new(init_mons));

    let cap_state = state.clone();
    let cap_ctrl_tx = ctrl_tx.clone();
    let cap_frame_tx = frame_tx.clone();
    let cap_mid = monitor_id.clone();
    let cap_q = quality.clone();
    let cap_fps = fps_cfg.clone();
    let cap_sent = last_sent_seq.clone();
    let cap_acked = last_acked_seq.clone();
    let cap_kf = force_keyframe.clone();
    let cap_stop = stop_flag.clone();
    let cap_mons = cached_mons.clone();

    let cap_task = tokio::spawn(async move {
        let mut prev_sig: Option<u64> = None;
        let mut prev_mid = i64::MIN;
        let mut prev_q = String::new();
        let mut last_kf_at = Instant::now() - Duration::from_secs(10);
        let mut last_push_at = Instant::now() - Duration::from_secs(10);
        let mut last_mon_scan = Instant::now();

        while !cap_stop.load(Ordering::Relaxed) && !cap_ctrl_tx.is_closed() {
            if !cap_state.db.get_settings().remote_control_enabled {
                let err = json!({ "type": "error", "message": "宿主机已关闭远程控制" });
                let _ = cap_ctrl_tx.send(WsMessage::Text(err.to_string())).await;
                cap_stop.store(true, Ordering::Relaxed);
                break;
            }

            if last_mon_scan.elapsed() > Duration::from_secs(4) {
                let fresh = cap_state.remote.list_monitors();
                if !fresh.is_empty() {
                    *cap_mons.lock().unwrap() = fresh;
                }
                last_mon_scan = Instant::now();
            }

            let cur_mid = cap_mid.load(Ordering::Relaxed);
            let cur_q = cap_q.lock().unwrap().clone();
            let (max_w, jpeg_q, default_fps) = ws_quality_preset(&cur_q);
            let target_fps = cap_fps.load(Ordering::Relaxed).clamp(5, 60).min(default_fps.max(30) as u16);
            let frame_interval = Duration::from_millis((1000u64 / target_fps as u64).max(16));
            let t_start = Instant::now();

            let sent = cap_sent.load(Ordering::Relaxed);
            let acked = cap_acked.load(Ordering::Relaxed);
            let in_flight = sent.wrapping_sub(acked);
            if in_flight >= 10 && last_push_at.elapsed() < Duration::from_millis(450) {
                tokio::time::sleep(Duration::from_millis(12)).await;
                continue;
            }

            let cfg_changed = cur_mid != prev_mid || cur_q != prev_q;
            let force = cap_kf.swap(false, Ordering::AcqRel)
                || cfg_changed
                || last_kf_at.elapsed() >= Duration::from_secs(3);
            if cfg_changed {
                prev_mid = cur_mid;
                prev_q = cur_q.clone();
                prev_sig = None;
            }

            let active_mon = {
                let guard = cap_mons.lock().unwrap();
                resolve_ws_monitor(&guard, cur_mid)
            };
            let mx = active_mon.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let my = active_mon.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let mw = active_mon.get("w").and_then(|v| v.as_u64()).unwrap_or(1920).max(2) as u32;
            let mh = active_mon.get("h").and_then(|v| v.as_u64()).unwrap_or(1080).max(2) as u32;

            let remote_clone = cap_state.remote.clone();
            let cap_res = tokio::task::spawn_blocking(move || {
                remote_clone.capture_monitor_jpeg(mx, my, mw, mh, max_w, jpeg_q, prev_sig, force)
            })
            .await
            .ok()
            .flatten();

            if let Some((tw, th, sig, maybe_jpeg)) = cap_res {
                prev_sig = Some(sig);
                if let Some(jpeg) = maybe_jpeg {
                    let seq = sent.wrapping_add(1);
                    cap_sent.store(seq, Ordering::Relaxed);
                    // 20-byte big-endian header expected by web/static/js/remote.js
                    let mut pkt = Vec::with_capacity(20 + jpeg.len());
                    pkt.push(0x4B); // 'K'
                    pkt.push(0x01); // full JPEG keyframe
                    pkt.extend_from_slice(&seq.to_be_bytes());
                    pkt.extend_from_slice(&(mw.min(65535) as u16).to_be_bytes());
                    pkt.extend_from_slice(&(mh.min(65535) as u16).to_be_bytes());
                    pkt.extend_from_slice(&(tw.min(65535) as u16).to_be_bytes());
                    pkt.extend_from_slice(&(th.min(65535) as u16).to_be_bytes());
                    pkt.extend_from_slice(&0u16.to_be_bytes()); // rx
                    pkt.extend_from_slice(&0u16.to_be_bytes()); // ry
                    pkt.extend_from_slice(&(tw.min(65535) as u16).to_be_bytes()); // rw
                    pkt.extend_from_slice(&(th.min(65535) as u16).to_be_bytes()); // rh
                    pkt.extend_from_slice(&jpeg);

                    if cap_frame_tx.try_send(WsMessage::Binary(pkt)).is_ok() {
                        last_push_at = Instant::now();
                        last_kf_at = Instant::now();
                    }
                }
            } else {
                tokio::time::sleep(Duration::from_millis(80)).await;
                continue;
            }

            let elapsed = t_start.elapsed();
            if elapsed < frame_interval {
                tokio::time::sleep(frame_interval - elapsed).await;
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }
        match msg {
            WsMessage::Text(txt) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    // remote.js sends `t`; accept `type` as fallback for legacy callers
                    let mtype = v
                        .get("t")
                        .or_else(|| v.get("type"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    match mtype {
                        "ping" => {
                            let pong = json!({
                                "type": "pong",
                                "ts": v.get("ts").cloned().unwrap_or(json!(0)),
                            });
                            if matches!(
                                ctrl_tx.try_send(WsMessage::Text(pong.to_string())),
                                Err(tokio::sync::mpsc::error::TrySendError::Closed(_))
                            ) {
                                break;
                            }
                        }
                        "ack" => {
                            if let Some(s) = v.get("s").and_then(|x| x.as_u64()) {
                                last_acked_seq.store((s & 0xFFFF) as u16, Ordering::Relaxed);
                            }
                        }
                        "keyframe" => {
                            force_keyframe.store(true, Ordering::Release);
                        }
                        "mouse" => {
                            let active_mon = {
                                let guard = cached_mons.lock().unwrap();
                                resolve_ws_monitor(&guard, monitor_id.load(Ordering::Relaxed))
                            };
                            state.remote.inject_mouse_event(&active_mon, &v);
                        }
                        "key" => {
                            state.remote.inject_key_event(&v);
                        }
                        "text" => {
                            let text = v.get("v").and_then(|s| s.as_str()).unwrap_or("");
                            let paste = v.get("paste").and_then(|b| b.as_bool()).unwrap_or(false);
                            state.remote.inject_text_event(text, paste);
                        }
                        "hotkey" => {
                            if let Some(id) = v.get("id").and_then(|s| s.as_str()) {
                                state.remote.inject_hotkey(id);
                            }
                        }
                        "paste" => {
                            if let Some(t) = v.get("text").and_then(|s| s.as_str()) {
                                state.remote.paste_text(t);
                            }
                        }
                        "cfg" => {
                            let mons = state.remote.list_monitors();
                            if !mons.is_empty() {
                                *cached_mons.lock().unwrap() = mons.clone();
                            }
                            if let Some(mid) = v.get("monitor").and_then(|x| x.as_i64()) {
                                monitor_id.store(mid, Ordering::Relaxed);
                            }
                            if let Some(q_str) = v.get("quality").and_then(|x| x.as_str()) {
                                let norm = match q_str {
                                    "original" | "smooth" | "hd" => q_str,
                                    _ => "hd",
                                };
                                *quality.lock().unwrap() = norm.to_string();
                            }
                            if let Some(f) = v.get("fps").and_then(|x| x.as_u64()) {
                                fps_cfg.store(f.clamp(5, 60) as u16, Ordering::Relaxed);
                            }
                            force_keyframe.store(true, Ordering::Release);
                            let cur_mid = monitor_id.load(Ordering::Relaxed);
                            let cur_q = quality.lock().unwrap().clone();
                            let active_mon = resolve_ws_monitor(&mons, cur_mid);
                            let reply = json!({
                                "type": "hello",
                                "monitors": mons,
                                "active_monitor": active_mon.get("id").and_then(|x| x.as_i64()).unwrap_or(0),
                                "screen_w": active_mon.get("w").and_then(|x| x.as_u64()).unwrap_or(1920),
                                "screen_h": active_mon.get("h").and_then(|x| x.as_u64()).unwrap_or(1080),
                                "target_fps": fps_cfg.load(Ordering::Relaxed),
                                "quality": cur_q,
                                "platform": host_platform_id(),
                                "screen_permission": true,
                                "input_permission": true,
                                "webrtc_preferred": true,
                            });
                            let _ = ctrl_tx.try_send(WsMessage::Text(reply.to_string()));
                        }
                        _ => {}
                    }
                }
            }
            WsMessage::Ping(data) => {
                let _ = ctrl_tx.try_send(WsMessage::Pong(data));
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    drop(frame_tx);
    drop(ctrl_tx);
    let _ = cap_task.await;
    let _ = writer_task.await;
}

// ==================== Phase 4: AI Agent & Cron Scheduler ====================

fn desktop_only_forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "ok": false,
            "error": "安全限制：AI 模型配置与目录管理仅限在宿主机桌面端窗口操作",
        })),
    )
        .into_response()
}

async fn api_ai_config_get() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_config_post() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_guides_get() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_guides_open() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_mcp_locked() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_models() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_test() -> Response {
    desktop_only_forbidden()
}

async fn api_ai_status(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, Some(&q.token)) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    Json(json!({ "ok": true, "task": state.ai.get_status() })).into_response()
}

async fn api_ai_history(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, Some(&q.token)) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    Json(json!({ "ok": true, "runs": state.ai.get_history(20) })).into_response()
}

async fn api_ai_capabilities(State(state): State<Arc<AppState>>) -> Response {
    Json(json!({ "ok": true, "capabilities": state.ai.get_capabilities() })).into_response()
}

async fn api_ai_frame(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath((task_id, step, kind, revision)): AxumPath<(String, usize, String, usize)>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, Some(&q.token)) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let Some(jpeg) = state.ai.get_frame(&task_id, step, &kind, revision) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "本步截图已失效" }))).into_response();
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, no-store")
        .body(Body::from(jpeg))
        .unwrap()
}

async fn api_ai_start(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    if !state.db.get_settings().remote_control_enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "宿主机已在设置中关闭远程控制" })),
        )
            .into_response();
    }
    let instruction = data.get("instruction").and_then(|v| v.as_str()).unwrap_or("");
    let monitor = data.get("monitor").and_then(|v| v.as_i64()).unwrap_or(0);
    let guide_id = data.get("guide_id").and_then(|v| v.as_str());
    match state.ai.start_task_with_guide(instruction, monitor, guide_id) {
        Ok(snap) => Json(json!({ "ok": true, "task": snap })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_stop(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let reason = body
        .as_ref()
        .and_then(|j| j.0.get("reason").and_then(|v| v.as_str()))
        .unwrap_or("已手动停止并接管控制权");
    let snap = state.ai.stop_task(reason);
    Json(json!({ "ok": true, "task": snap })).into_response()
}

async fn api_ai_control(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let action = data.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let snap = match action {
        "pause" => state.ai.set_paused(true),
        "resume" => state.ai.set_paused(false),
        "stop" => state.ai.stop_task("已手动停止"),
        "steer" => {
            let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
            state.ai.steer_task(text)
        }
        _ => state.ai.get_status(),
    };
    Json(json!({ "ok": true, "task": snap })).into_response()
}

async fn api_ai_permission(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let allow = data.get("allow_all").and_then(|v| v.as_bool()).unwrap_or(false);
    state.ai.set_permission(allow);
    Json(json!({ "ok": true, "task": state.ai.get_status() })).into_response()
}

async fn api_ai_confirm(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let approved = data.get("approved").and_then(|v| v.as_bool()).unwrap_or(false);
    let snap = state.ai.confirm_task(approved);
    Json(json!({ "ok": true, "task": snap })).into_response()
}

async fn api_ai_transcribe(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    req: Request<Body>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let Ok(mut mp) = Multipart::from_request(req, &state).await else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "未收到音频文件" }))).into_response();
    };
    let mut audio = Vec::new();
    let mut fname = "voice.wav".to_string();
    let mut mime = "audio/wav".to_string();
    let mut auto_exec = true;
    let mut monitor = 0i64;
    while let Ok(Some(field)) = mp.next_field().await {
        match field.name().unwrap_or("") {
            "file" => {
                if let Some(f) = field.file_name() {
                    fname = f.to_string();
                }
                if let Some(m) = field.content_type() {
                    mime = m.to_string();
                }
                if let Ok(b) = field.bytes().await {
                    audio = b.to_vec();
                }
            }
            "auto_execute" => {
                if let Ok(t) = field.text().await {
                    auto_exec = matches!(t.trim(), "1" | "true" | "yes");
                }
            }
            "monitor" => {
                if let Ok(t) = field.text().await {
                    monitor = t.trim().parse().unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    if audio.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "未收到音频文件" }))).into_response();
    }
    match state.ai.transcribe_audio(audio, &fname, &mime).await {
        Ok(text) => {
            if text.is_empty() {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "未识别出清晰语音" }))).into_response();
            }
            let task = if auto_exec {
                match state.ai.start_task(&text, monitor) {
                    Ok(snap) => Some(snap),
                    Err(e) => {
                        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e, "text": text }))).into_response();
                    }
                }
            } else {
                None
            };
            Json(json!({ "ok": true, "text": text, "task": task })).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_schedules_list(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, Some(&q.token)) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    Json(json!({ "ok": true, "schedules": state.scheduler.list_tasks_json() })).into_response()
}

async fn api_ai_schedules_create_nl(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let prompt = data.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
    let monitor_id = data.get("monitor_id").and_then(|v| v.as_i64()).unwrap_or(0);
    match state.scheduler.create_from_nl(prompt, monitor_id).await {
        Ok(item) => (StatusCode::CREATED, Json(json!({ "ok": true, "schedule": item }))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_schedules_modify_nl(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let inst = data.get("instruction").and_then(|v| v.as_str()).unwrap_or("");
    match state.scheduler.modify_from_nl(&id, inst).await {
        Ok((item, summary)) => Json(json!({ "ok": true, "schedule": item, "change_summary": summary })).into_response(),
        Err(e) if e == "NOT_FOUND" => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "定时任务不存在" }))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_schedules_toggle(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let Some(enabled) = data.get("enabled").and_then(|v| v.as_bool()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺少 enabled 布尔参数" }))).into_response();
    };
    match state.scheduler.set_enabled(&id, enabled) {
        Ok(item) => Json(json!({ "ok": true, "schedule": item })).into_response(),
        Err(e) if e == "NOT_FOUND" => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "定时任务不存在" }))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_schedules_run_now(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    match state.scheduler.run_now(&id) {
        Ok(item) => Json(json!({ "ok": true, "schedule": state.scheduler.enrich_task(&item) })).into_response(),
        Err(e) => (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_schedules_update_manual(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(data): Json<Value>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    let title = data.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let inst = data.get("instruction").and_then(|v| v.as_str()).unwrap_or("");
    let cron = data.get("cron_expr").and_then(|v| v.as_str()).unwrap_or("");
    match state.scheduler.update_manual(&id, title, inst, cron) {
        Ok(item) => Json(json!({ "ok": true, "schedule": item })).into_response(),
        Err(e) if e == "NOT_FOUND" => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "定时任务不存在" }))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_schedules_delete(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    if !state.scheduler.delete_task(&id) {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "定时任务不存在" }))).into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

async fn api_ai_schedule_runs(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(schedule_id): AxumPath<String>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, Some(&q.token)) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    Json(json!({ "ok": true, "runs": state.scheduler.get_runs(&schedule_id, 10) })).into_response()
}
