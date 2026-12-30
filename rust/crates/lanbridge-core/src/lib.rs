pub mod ai_agent;
pub mod ai_guides;
pub mod ai_scheduler;
pub mod clipboard;
pub mod codex_auth;
pub mod config;
pub mod cron_util;
pub mod db;
pub mod events;
pub mod http;
pub mod native_cu;
pub mod net;
pub mod remote;
pub mod tls;
pub mod uploads;

use std::net::SocketAddr;
use std::path::PathBuf;

use ai_agent::AiAgentService;
use ai_scheduler::AiSchedulerService;
use clipboard::ClipboardService;
use db::Database;
use events::EventBus;
use http::{build_router, AppState};
use remote::RemoteDesktopService;
use uploads::ResumableUploadManager;

pub struct ServerHandle {
    pub port: u16,
    pub https_port: Option<u16>,
    pub clipboard_backend: &'static str,
    pub state: AppState,
}

impl ServerHandle {
    pub fn stop(&self) {
        self.state.scheduler.stop();
        self.state.clipboard.stop();
    }
}

pub fn create_state(
    data_dir: PathBuf,
    port: u16,
    start_watcher: bool,
    web_dir_override: Option<PathBuf>,
) -> rusqlite::Result<AppState> {
    create_state_full(data_dir, port, start_watcher, false, false, web_dir_override)
}

pub fn create_state_full(
    data_dir: PathBuf,
    port: u16,
    start_watcher: bool,
    start_rtc: bool,
    start_scheduler: bool,
    web_dir_override: Option<PathBuf>,
) -> rusqlite::Result<AppState> {
    let db = Database::open(data_dir)?;
    let bus = EventBus::new(256);
    let uploader = ResumableUploadManager::new(db.clone());
    let clipboard = ClipboardService::new(start_watcher, db.clone(), bus.clone());
    let remote = RemoteDesktopService::new(db.clone(), clipboard.clone(), start_rtc);
    let ai = AiAgentService::new(db.clone(), remote.clone(), bus.clone());
    let scheduler = AiSchedulerService::new(db.clone(), ai.clone(), bus.clone(), start_scheduler);
    Ok(AppState {
        db,
        bus,
        uploader,
        clipboard,
        remote,
        ai,
        scheduler,
        port,
        https_port: None,
        ca_cert_path: None,
        web_dir_override,
    })
}

pub fn find_available_port(preferred: u16) -> u16 {
    find_available_port_excluding(preferred, &[])
}

pub fn find_available_port_excluding(preferred: u16, exclude: &[u16]) -> u16 {
    for p in preferred..preferred.saturating_add(30) {
        if p == 18788 || p == 18789 || exclude.contains(&p) {
            continue;
        }
        if std::net::TcpListener::bind(("0.0.0.0", p)).is_ok() {
            return p;
        }
    }
    preferred
}

pub async fn start_background_server(
    data_dir: PathBuf,
    preferred_port: u16,
    start_watcher: bool,
    start_rtc: bool,
    start_scheduler: bool,
    web_dir_override: Option<PathBuf>,
) -> Result<ServerHandle, Box<dyn std::error::Error + Send + Sync>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let port = find_available_port(preferred_port);
    let mut state = create_state_full(
        data_dir.clone(),
        port,
        start_watcher,
        start_rtc,
        start_scheduler,
        web_dir_override,
    )?;

    // Attempt to generate/load Local Root CA + SAN leaf cert and start companion HTTPS server.
    let addrs = net::get_lan_addresses();
    let mut extra_ips: Vec<String> = addrs.iter().map(|a| a.ip.clone()).collect();
    let mut extra_dns: Vec<String> = Vec::new();
    let ts_info = net::get_tailscale_info(port, false);
    if !ts_info.ip.is_empty() {
        extra_ips.push(ts_info.ip);
    }
    if !ts_info.dns_name.is_empty() {
        extra_dns.push(ts_info.dns_name);
    }

    let mut tls_cfg_opt = None;
    let mut https_port_opt = None;
    if let Ok(bundle) = tls::ensure_tls_certificates(&data_dir, &extra_ips, &extra_dns) {
        if let Ok(rustls_cfg) =
            axum_server::tls_rustls::RustlsConfig::from_pem_file(&bundle.cert_path, &bundle.key_path)
                .await
        {
            let hp = find_available_port_excluding(port.saturating_add(1), &[port]);
            state.https_port = Some(hp);
            state.ca_cert_path = Some(bundle.ca_cert_path);
            https_port_opt = Some(hp);
            tls_cfg_opt = Some((hp, rustls_cfg));
        }
    }

    let router = build_router(state.clone());
    let http_addr = SocketAddr::from(([0, 0, 0, 0], port));
    let http_router = router.clone();
    tokio::spawn(async move {
        if let Ok(listener) = tokio::net::TcpListener::bind(http_addr).await {
            let _ = axum::serve(
                listener,
                http_router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        }
    });

    if let Some((hp, rustls_cfg)) = tls_cfg_opt {
        let https_addr = SocketAddr::from(([0, 0, 0, 0], hp));
        tokio::spawn(async move {
            let _ = axum_server::bind_rustls(https_addr, rustls_cfg)
                .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                .await;
        });
    }

    Ok(ServerHandle {
        port,
        https_port: https_port_opt,
        clipboard_backend: state.clipboard.backend_name(),
        state,
    })
}

pub async fn run_server(
    data_dir: PathBuf,
    preferred_port: u16,
    start_watcher: bool,
    web_dir_override: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let handle = start_background_server(
        data_dir,
        preferred_port,
        start_watcher,
        true,
        true,
        web_dir_override,
    )
    .await?;

    let addrs = net::get_lan_addresses();
    println!("\n{}", "=".repeat(64));
    println!("  LanBridge Rust v2 服务已启动 (Core + WebRTC + HTTPS + AI)");
    println!("{}", "=".repeat(64));
    println!("  本机 HTTP 地址 : http://127.0.0.1:{}", handle.port);
    if let Some(hp) = handle.https_port {
        println!("  本机 HTTPS 地址: https://127.0.0.1:{hp}");
    }
    for a in addrs.iter().take(4) {
        println!("  局域网访问     : http://{}:{}   ({})", a.ip, handle.port, a.adapter);
    }
    println!("{}", "-".repeat(64));
    println!("  剪贴板监听     : {}", handle.clipboard_backend);
    println!("  按 Ctrl+C 停止服务");
    println!("{}\n", "=".repeat(64));

    let _ = tokio::signal::ctrl_c().await;
    handle.stop();
    Ok(())
}
