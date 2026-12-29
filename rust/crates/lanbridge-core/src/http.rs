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
    pub port: u16,
    pub https_port: Option<u16>,
    pub ca_cert_path: Option<PathBuf>,
    pub web_dir_override: Option<PathBuf>,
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
    if path == "/"
        || path.starts_with("/static/")
        || path.starts_with("/api/ai/")
        || path.starts_with("/api/info")
    {
        let h = resp.headers_mut();
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
        );
        h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        h.insert(header::EXPIRES, HeaderValue::from_static("0"));
    }
    resp
}

pub fn build_router(state: AppState) -> Router {
    let state = Arc::new(state);
    Router::new()
        // Pages & embedded web/static assets
        .route("/", get(index_handler))
        .route("/static/*path", get(static_handler))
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
        .route("/api/ai/models", post(api_ai_models))
        .route("/api/ai/test", post(api_ai_test))
        .route("/api/ai/status", get(api_ai_status))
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
        .with_state(state)
}

// ==================== Pages & Static ====================

async fn index_handler(State(state): State<Arc<AppState>>) -> Response {
    match read_web_asset(&state, "templates/index.html") {
        Some(bytes) => ok_no_cache_html(bytes),
        None => err_json(StatusCode::NOT_FOUND, "Missing templates/index.html"),
    }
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
    for key in ["auto_sync_to_windows", "watcher_enabled"] {
        if let Some(val) = data.get(key).and_then(|v| v.as_bool()) {
            let _ = state.db.set_setting_bool(key, val);
        }
    }
    if let Some(dir) = data.get("save_dir").and_then(|v| v.as_str()) {
        if !dir.trim().is_empty() {
            if let Err(e) = state.db.set_save_dir(dir) {
                return err_json(StatusCode::BAD_REQUEST, format!("设置保存目录失败: {e}"));
            }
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
    let files = state.db.list_shared_files().unwrap_or_default();
    let pending = state.uploader.list_pending_uploads();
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
        .trim();
    let filename = data
        .get("filename")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if fp.is_empty() || filename.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "缺少文件标识或文件名");
    }
    let total_size = data.get("total_size").and_then(|v| v.as_u64()).unwrap_or(0);
    let chunk_size = data
        .get("chunk_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_CHUNK_SIZE as u64) as usize;
    let mime_type = data.get("mime_type").and_then(|v| v.as_str()).unwrap_or("");
    let source = detect_client_label(header_str(&headers, header::USER_AGENT));

    match state
        .uploader
        .init_upload(fp, filename, total_size, chunk_size, mime_type, source)
    {
        Ok(res) => Json(res).into_response(),
        Err(msg) => err_json(StatusCode::INSUFFICIENT_STORAGE, msg),
    }
}

async fn api_upload_status(
    State(state): State<Arc<AppState>>,
    AxumPath(upload_id): AxumPath<String>,
) -> Response {
    match state.uploader.get_upload_status(&upload_id) {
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
    match state.uploader.complete_upload(&upload_id) {
        Ok(file) => {
            state.bus.publish("file_added", &file);
            (StatusCode::CREATED, Json(json!({ "file": file }))).into_response()
        }
        Err(msg) => err_json(StatusCode::BAD_REQUEST, msg),
    }
}

async fn api_upload_cancel(
    State(state): State<Arc<AppState>>,
    AxumPath(upload_id): AxumPath<String>,
) -> Json<Value> {
    state.uploader.cancel_upload(&upload_id);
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

fn client_is_loopback(conn_info: Option<&ConnectInfo<SocketAddr>>) -> bool {
    match conn_info {
        Some(ConnectInfo(addr)) => addr.ip().is_loopback(),
        // In tower::ServiceExt::oneshot tests without ConnectInfo, default to loopback.
        None => true,
    }
}

fn verify_ai_access(
    state: &AppState,
    conn_info: Option<&ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    if client_is_loopback(conn_info) {
        return true;
    }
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
    let ip = req_ext
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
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

async fn handle_remote_ws_session(mut socket: WebSocket, state: Arc<AppState>) {
    state.remote.enter_session();
    let mons = state.remote.list_monitors();
    let hello = json!({
        "type": "hello",
        "monitors": mons,
        "active_monitor": 0,
        "platform": host_platform_id(),
        "screen_permission": true,
        "input_permission": true,
        "webrtc_preferred": true,
    });
    let _ = socket.send(WsMessage::Text(hello.to_string())).await;

    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            WsMessage::Text(txt) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "ping" => {
                            let _ = socket
                                .send(WsMessage::Text(json!({ "type": "pong" }).to_string()))
                                .await;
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
                        _ => {}
                    }
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    state.remote.leave_session();
}

// ==================== Phase 4: AI Agent & Cron Scheduler ====================

async fn api_ai_config_get(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
) -> Response {
    if !client_is_loopback(ext.get::<ConnectInfo<SocketAddr>>()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "AI 模型配置请在电脑端 LanBridge「设置」中管理" })),
        )
            .into_response();
    }
    Json(json!({ "ok": true, "config": state.ai.get_public_config() })).into_response()
}

async fn api_ai_config_post(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    Json(data): Json<Value>,
) -> Response {
    if !client_is_loopback(ext.get::<ConnectInfo<SocketAddr>>()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "AI 模型配置请在电脑端 LanBridge「设置」中管理" })),
        )
            .into_response();
    }
    match state.ai.update_config(&data) {
        Ok(cfg) => Json(json!({ "ok": true, "config": cfg })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_models(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    Json(data): Json<Value>,
) -> Response {
    if !client_is_loopback(ext.get::<ConnectInfo<SocketAddr>>()) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "仅本机可用" }))).into_response();
    }
    match state.ai.list_provider_models(&data).await {
        Ok(models) => Json(json!({ "ok": true, "models": models })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_ai_test(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    Json(data): Json<Value>,
) -> Response {
    if !client_is_loopback(ext.get::<ConnectInfo<SocketAddr>>()) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "仅本机可用" }))).into_response();
    }
    match state.ai.test_profile_connection(&data).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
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

async fn api_ai_capabilities(
    State(state): State<Arc<AppState>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, Some(&q.token)) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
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
    match state.ai.start_task(instruction, monitor) {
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
) -> Response {
    if !verify_ai_access(&state, ext.get::<ConnectInfo<SocketAddr>>(), &headers, None) {
        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": "未授权" }))).into_response();
    }
    Json(json!({ "ok": true, "task": state.ai.get_status() })).into_response()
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
    Json(json!({ "ok": true, "schedules": state.scheduler.list_tasks() })).into_response()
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
        Ok(item) => Json(json!({ "ok": true, "schedule": item })).into_response(),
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
