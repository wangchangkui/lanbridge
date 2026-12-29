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

fn setup_app() -> (tempfile::TempDir, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let save = dir.path().join("downloads");
    std::fs::create_dir_all(&save).unwrap();
    let state = create_state(dir.path().to_path_buf(), 8787, false, None).unwrap();
    state.db.set_save_dir(save.to_str().unwrap()).unwrap();
    (dir, build_router(state))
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
    let app2 = build_router(state);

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

    // 3. AI config key masking & roundtrip
    let cfg_post = body_json(
        app2.clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/ai/config")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "active_profile_id": "p1",
                            "profiles": [{
                                "id": "p1",
                                "name": "Test OpenAI",
                                "protocol": "openai_chat",
                                "base_url": "http://127.0.0.1:8090/v1",
                                "model": "qwen-vl",
                                "api_key": "sk-secret12345678"
                            }]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cfg_post["ok"], true);
    assert_eq!(cfg_post["config"]["profiles"][0]["has_key"], true);
    let masked = cfg_post["config"]["profiles"][0]["api_key_masked"]
        .as_str()
        .unwrap();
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
