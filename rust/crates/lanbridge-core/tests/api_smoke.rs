use std::io::Read;
use std::net::Ipv4Addr;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use lanbridge_core::create_state;
use lanbridge_core::http::build_router;
use lanbridge_core::net::is_tailscale_cgnat_ip;
use lanbridge_core::uploads::sanitize_filename;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn body_bytes(resp: axum::response::Response) -> Vec<u8> {
    resp.into_body().collect().await.unwrap().to_bytes().to_vec()
}

async fn body_json(resp: axum::response::Response) -> Value {
    let b = body_bytes(resp).await;
    serde_json::from_slice(&b).unwrap()
}

fn attach_session_cookie(router: axum::Router, token: String) -> axum::Router {
    let cookie_val =
        axum::http::HeaderValue::from_str(&format!("lanbridge_auth={token}")).unwrap();
    router.layer(axum::middleware::from_fn(
        move |mut req: Request<Body>, next: axum::middleware::Next| {
            let cookie_val = cookie_val.clone();
            async move {
                if !req.headers().contains_key(header::COOKIE) {
                    req.headers_mut().insert(header::COOKIE, cookie_val);
                }
                next.run(req).await
            }
        },
    ))
}

fn setup_app() -> (tempfile::TempDir, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let save = dir.path().join("downloads");
    std::fs::create_dir_all(&save).unwrap();
    let state = create_state(dir.path().to_path_buf(), 8787, false, None).unwrap();
    state.db.set_save_dir(save.to_str().unwrap()).unwrap();
    let (tok, _, _) = state.web_auth.issue_session_token(true);
    (dir, attach_session_cookie(build_router(state), tok))
}

#[test]
fn unit_sanitize_and_tailscale_ip() {
    assert_eq!(sanitize_filename("../../evil:name?.txt"), "evil_name_.txt");
    assert_eq!(sanitize_filename("工作文档.pdf"), "工作文档.pdf");
    assert!(is_tailscale_cgnat_ip(Ipv4Addr::new(100, 64, 0, 1)));
    assert!(is_tailscale_cgnat_ip(Ipv4Addr::new(100, 127, 255, 254)));
    assert!(!is_tailscale_cgnat_ip(Ipv4Addr::new(192, 168, 1, 10)));
    assert!(!is_tailscale_cgnat_ip(Ipv4Addr::new(100, 63, 255, 255)));
}

#[tokio::test]
async fn serves_embedded_web_and_api_info() {
    let (_dir, app) = setup_app();

    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = String::from_utf8(body_bytes(resp).await).unwrap();
    assert!(html.contains("LanBridge"));

    let js = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/static/js/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(js.status(), StatusCode::OK);

    let info_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(info_resp.status(), StatusCode::OK);
    let info = body_json(info_resp).await;
    assert_eq!(info["port"], 8787);
    assert_eq!(info["chunk_size"], 4 * 1024 * 1024);
    assert!(info["urls"].is_array());
    assert!(info["settings"]["save_dir"].is_string());
    assert!(info["tailscale"]["state"].is_string());
}

#[tokio::test]
async fn clipboard_crud_dedup_pin_and_clear() {
    let (_dir, app) = setup_app();

    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": "hello rust" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::CREATED);
    let id1 = body_json(r1).await["item"]["id"].as_i64().unwrap();

    // Duplicate content bumps timestamp instead of creating a second row
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": "hello rust" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(body_json(r2).await["item"]["id"].as_i64().unwrap(), id1);

    // Pin item 1, add item 2, clear unpinned -> item 1 remains
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/clipboard/{id1}/pin"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": "temp item" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    let clr = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard/clear")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "include_pinned": false }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(body_json(clr).await["deleted"], 1);

    let list = body_json(
        app.oneshot(
            Request::builder()
                .uri("/api/clipboard")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(list["count"], 1);
    assert_eq!(list["items"][0]["pinned"], true);
    assert_eq!(list["items"][0]["content"], "hello rust");
}

#[tokio::test]
async fn direct_resumable_upload_range_download_and_batch_zip() {
    let (_dir, app) = setup_app();
    let chunk_size = 256 * 1024usize;
    let total_size = chunk_size + 1234;
    let mut payload = vec![0x41u8; chunk_size];
    payload.extend((0..1234).map(|i| (i % 251) as u8));

    let init = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/uploads/init")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "fingerprint": "fp-test-1",
                            "filename": "测试大文件.bin",
                            "total_size": total_size,
                            "chunk_size": chunk_size,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let uid = init["upload_id"].as_str().unwrap().to_string();
    assert_eq!(init["total_chunks"], 2);

    // Upload chunk 0 raw octet-stream
    let c0 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/uploads/{uid}/chunk/0"))
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from(payload[..chunk_size].to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(c0.status(), StatusCode::OK);

    // Status reflects chunk 0 completed (resume-ready)
    let st = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/uploads/{uid}/status"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["uploaded_chunks"], json!([0]));

    // Upload chunk 1 and complete
    let c1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/uploads/{uid}/chunk/1"))
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Body::from(payload[chunk_size..].to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(c1.status(), StatusCode::OK);

    let done = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/uploads/{uid}/complete"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(done.status(), StatusCode::CREATED);
    let file_json = body_json(done).await["file"].clone();
    let fid = file_json["id"].as_str().unwrap().to_string();
    assert_eq!(file_json["size"].as_u64().unwrap(), total_size as u64);

    // Verify Range 206 partial download
    let range_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/files/{fid}/download"))
                .header(header::RANGE, format!("bytes={chunk_size}-{}", chunk_size + 9))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        body_bytes(range_resp).await,
        payload[chunk_size..chunk_size + 10].to_vec()
    );

    // Verify 416 out-of-range
    let bad_range = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/files/{fid}/download"))
                .header(header::RANGE, "bytes=99999999-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_range.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // Verify batch-zip downloads valid STORED zip with exact original content
    let zip_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/files/batch-zip")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "ids": [fid] }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(zip_resp.status(), StatusCode::OK);
    let zbytes = body_bytes(zip_resp).await;
    let mut za = zip::ZipArchive::new(std::io::Cursor::new(zbytes)).unwrap();
    assert_eq!(za.len(), 1);
    let mut entry = za.by_index(0).unwrap();
    assert_eq!(entry.name(), "测试大文件.bin");
    let mut extracted = Vec::new();
    entry.read_to_end(&mut extracted).unwrap();
    assert_eq!(extracted, payload);

    // Delete file removes record cleanly
    let del = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/files/{fid}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
}

#[tokio::test]
async fn phase2_remote_auth_tls_and_phase4_ai_cron() {
    use lanbridge_core::ai_agent::extract_json_object;
    use lanbridge_core::cron_util::{describe_cron_zh, next_run_after, validate_cron};
    use lanbridge_core::tls::ensure_tls_certificates;

    let (dir, app) = setup_app();

    // 1. TLS self-signed Local Root CA + SAN leaf cert generation
    let bundle = ensure_tls_certificates(
        dir.path(),
        &["192.168.1.50".to_string()],
        &["host.local".to_string()],
    )
    .unwrap();
    assert!(bundle.cert_path.is_file());
    assert!(bundle.key_path.is_file());
    assert!(bundle.ca_cert_path.is_file());

    // 2. Remote PIN auth + rate limit + HMAC token validation
    let state = create_state(dir.path().to_path_buf(), 8787, false, None).unwrap();
    state.db.set_remote_pin("2468");
    let ai_svc = state.ai.clone();
    let (web_tok, _, _) = state.web_auth.issue_session_token(true);
    let app2 = attach_session_cookie(build_router(state), web_tok);

    let bad = app2
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/remote/auth")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "pin": "0000" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    let ok_auth = body_json(
        app2.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/remote/auth")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "pin": "2468" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(ok_auth["ok"], true);
    let token = ok_auth["token"].as_str().unwrap();

    let st = body_json(
        app2.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/remote/status?token={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["authorized"], true);
    assert_eq!(st["pin_required"], true);
    assert!(st["monitors"].is_array());

    // 3. AI config key masking & roundtrip (desktop IPC service layer; HTTP endpoint is locked 403)
    let http_ai_cfg = app2
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ai/config")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"active_profile_id": "p1"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(http_ai_cfg.status(), StatusCode::FORBIDDEN);

    let cfg = ai_svc
        .update_config(&json!({
            "active_profile_id": "p1",
            "profiles": [{
                "id": "p1",
                "name": "Test OpenAI",
                "protocol": "openai_chat",
                "base_url": "http://127.0.0.1:8090/v1",
                "model": "qwen-vl",
                "api_key": "sk-secret12345678"
            }]
        }))
        .unwrap();
    assert_eq!(cfg["profiles"][0]["has_key"], true);
    let masked = cfg["profiles"][0]["api_key_masked"].as_str().unwrap();
    assert!(masked.contains("••••"));
    assert!(!masked.contains("secret1234"));

    // 4. Cron validation + Chinese description + next run + JSON extraction with <think>
    let c = validate_cron("*/30 * * * *").unwrap();
    assert_eq!(c, "*/30 * * * *");
    assert_eq!(describe_cron_zh("*/30 * * * *"), "每 30 分钟");
    assert_eq!(describe_cron_zh("0 9 * * 1-5"), "工作日 09:00");
    assert!(next_run_after("0 * * * *", 1_700_000_000.0).unwrap() > 1_700_000_000.0);
    let parsed = extract_json_object("<think>hmm</think>\n```json\n{\"action\":\"done\",\"done_summary\":\"ok\"}\n```").unwrap();
    assert_eq!(parsed["action"], "done");
    assert_eq!(parsed["done_summary"], "ok");

    // Suppress unused variable warning for `app`
    let _ = app;
}

#[tokio::test]
async fn web_password_gate_blocks_unauthed_and_allows_cookie_session() {
    let dir = tempfile::tempdir().unwrap();
    let state = create_state(dir.path().to_path_buf(), 8787, false, None).unwrap();
    let raw_app = build_router(state.clone());

    // 0. Fresh install has no hardcoded password (open-source safe default)
    assert!(!state.web_auth.is_enabled());
    let st_fresh = body_json(
        raw_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_fresh["enabled"], false);
    assert_eq!(st_fresh["authenticated"], true);

    // Enable password in local SQLite (simulating Desktop Settings configuration)
    state.web_auth.set_custom_password("TestGate#2026");
    assert!(state.web_auth.is_enabled());

    // Reopening state from the same SQLite data_dir preserves the randomly-salted verifier
    let reloaded = create_state(dir.path().to_path_buf(), 8787, false, None).unwrap();
    assert!(reloaded.web_auth.is_enabled());
    assert!(reloaded.web_auth.verify_password("TestGate#2026"));

    // 1. Unauthenticated GET / serves login page instead of workbench
    let root_resp = raw_app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(root_resp.status(), StatusCode::OK);
    let login_html = String::from_utf8(body_bytes(root_resp).await).unwrap();
    assert!(login_html.contains("请输入访问密码"));
    assert!(!login_html.contains("clipboardPane"));

    // 2. Favicon is public, but JS assets and all APIs are blocked with 401
    let ico_resp = raw_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/static/lanbridge.ico")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ico_resp.status(), StatusCode::OK);

    for protected_uri in [
        "/static/js/app.js",
        "/api/info",
        "/api/clipboard",
        "/api/files",
        "/api/remote/status",
        "/api/ai/config",
        "/api/events",
    ] {
        let r = raw_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(protected_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 for {protected_uri}"
        );
    }

    let st_unauthed = body_json(
        raw_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_unauthed["enabled"], true);
    assert_eq!(st_unauthed["authenticated"], false);

    // 3. Verify login flow using the configured password

    let bad_login = raw_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "password": "wrong-password" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);

    let ok_login = raw_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "password": "TestGate#2026", "remember": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_login.status(), StatusCode::OK);
    let set_cookie = ok_login
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("lanbridge_auth="));
    assert!(set_cookie.contains("HttpOnly"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    // 4. Subsequent requests with Cookie succeed
    let authed_root = raw_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed_root.status(), StatusCode::OK);
    let index_html = String::from_utf8(body_bytes(authed_root).await).unwrap();
    assert!(index_html.contains("clipboardPane"));
    assert!(index_html.contains("lockSessionBtn"));

    let authed_info = raw_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed_info.status(), StatusCode::OK);

    // 5. Logout clears session cookie AND revokes token server-side against replay
    let logout_resp = raw_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/logout")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), StatusCode::OK);
    let clear_hdr = logout_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(clear_hdr.contains("Max-Age=0"));

    // Replaying the old captured cookie after logout must return 401
    let replay_resp = raw_app
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn security_hardening_csrf_pin_lockdown_headers_and_proxy_v1() {
    use lanbridge_core::{accept_with_loopback_proxy_v1, parse_proxy_v1_line};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let state = create_state(dir.path().to_path_buf(), 8787, false, None).unwrap();
    state.db.set_remote_pin("8642");
    let pin_token = state.remote.issue_token("8642");
    let (web_tok, _, _) = state.web_auth.issue_session_token(true);
    let app = attach_session_cookie(build_router(state), web_tok);

    // 1. Security headers present on responses
    let info_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(info_resp.status(), StatusCode::OK);
    assert_eq!(
        info_resp.headers().get("x-frame-options").unwrap(),
        "DENY"
    );
    assert_eq!(
        info_resp.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    assert_eq!(
        info_resp
            .headers()
            .get("content-security-policy")
            .unwrap(),
        "frame-ancestors 'none'"
    );

    // 2. CSRF / Cross-Origin & Same-Site Cross-Port rejection
    let cross_port_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard")
                .header(header::HOST, "bridge.example.com:8787")
                .header(header::ORIGIN, "http://bridge.example.com:8781")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": "csrf" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_port_post.status(), StatusCode::FORBIDDEN);

    let sec_fetch_cross = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard")
                .header("sec-fetch-site", "same-site")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": "csrf2" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sec_fetch_cross.status(), StatusCode::FORBIDDEN);

    let ws_cross_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/remote/ws?token={pin_token}"))
                .header(header::HOST, "bridge.example.com:8787")
                .header(header::ORIGIN, "http://evil.example")
                .header(header::UPGRADE, "websocket")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ws_cross_origin.status(), StatusCode::FORBIDDEN);

    let same_origin_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/clipboard")
                .header(header::HOST, "bridge.example.com:8787")
                .header(header::ORIGIN, "http://bridge.example.com:8787")
                .header("sec-fetch-site", "same-origin")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "content": "legit" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(same_origin_post.status(), StatusCode::CREATED);

    // 3. save_dir modification and desktop-only AI config endpoints locked over HTTP
    let save_dir_attempt = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "save_dir": "C:\\temp" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(save_dir_attempt.status(), StatusCode::FORBIDDEN);

    for locked_ep in [
        (Method::GET, "/api/ai/config"),
        (Method::POST, "/api/ai/config"),
        (Method::GET, "/api/ai/guides"),
        (Method::POST, "/api/ai/guides/open"),
        (Method::GET, "/api/ai/skills"),
        (Method::POST, "/api/ai/skills/open"),
        (Method::GET, "/api/ai/mcp"),
        (Method::POST, "/api/ai/mcp"),
        (Method::POST, "/api/ai/mcp/reload"),
        (Method::POST, "/api/ai/models"),
        (Method::POST, "/api/ai/test"),
    ] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(locked_ep.0.clone())
                    .uri(locked_ep.1)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for {:?}",
            locked_ep
        );
    }

    // 4. Loopback no longer bypasses 4-digit Remote Desktop PIN for /api/ai/* execution
    let ai_no_pin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ai/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ai_no_pin.status(), StatusCode::FORBIDDEN);

    let ai_with_pin = app
        .oneshot(
            Request::builder()
                .uri("/api/ai/status")
                .header(header::AUTHORIZATION, format!("Bearer {pin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ai_with_pin.status(), StatusCode::OK);

    // 5. HAProxy PROXY Protocol v1 real IP extraction on loopback
    let parsed_addr =
        parse_proxy_v1_line("PROXY TCP4 203.0.113.88 198.51.100.1 52400 8787").unwrap();
    assert_eq!(parsed_addr.to_string(), "203.0.113.88:52400");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_addr = listener.local_addr().unwrap();

    // Case A: tunnel client sends PROXY v1 header + HTTP payload
    let client_a = tokio::spawn(async move {
        let mut c = tokio::net::TcpStream::connect(bind_addr).await.unwrap();
        c.write_all(b"PROXY TCP4 198.51.100.7 198.51.100.1 60123 8787\r\nGET / HTTP/1.1\r\n")
            .await
            .unwrap();
        c
    });
    let (srv_stream_a, raw_peer_a) = listener.accept().await.unwrap();
    let _c_hold_a = client_a.await.unwrap();
    let (mut clean_stream_a, real_peer_a) =
        accept_with_loopback_proxy_v1(srv_stream_a, raw_peer_a)
            .await
            .unwrap();
    assert_eq!(real_peer_a.to_string(), "198.51.100.7:60123");
    let mut rem_a = [0u8; 16];
    clean_stream_a.read_exact(&mut rem_a).await.unwrap();
    assert_eq!(&rem_a, b"GET / HTTP/1.1\r\n");

    // Case B: direct localhost browser sends plain HTTP without PROXY header
    let client_b = tokio::spawn(async move {
        let mut c = tokio::net::TcpStream::connect(bind_addr).await.unwrap();
        c.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        c
    });
    let (srv_stream_b, raw_peer_b) = listener.accept().await.unwrap();
    let _c_hold_b = client_b.await.unwrap();
    let (mut clean_stream_b, real_peer_b) =
        accept_with_loopback_proxy_v1(srv_stream_b, raw_peer_b)
            .await
            .unwrap();
    assert!(real_peer_b.ip().is_loopback());
    let mut rem_b = [0u8; 16];
    clean_stream_b.read_exact(&mut rem_b).await.unwrap();
    assert_eq!(&rem_b, b"GET / HTTP/1.1\r\n");
}
