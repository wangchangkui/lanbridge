pub mod clipboard;
pub mod config;
pub mod db;
pub mod events;
pub mod http;
pub mod net;
pub mod uploads;

use std::net::SocketAddr;
use std::path::PathBuf;

use clipboard::ClipboardService;
use db::Database;
use events::EventBus;
use http::{build_router, AppState};
use uploads::ResumableUploadManager;

pub struct ServerHandle {
    pub port: u16,
    pub clipboard_backend: &'static str,
    clipboard: ClipboardService,
}

impl ServerHandle {
    pub fn stop(&self) {
        self.clipboard.stop();
    }
}

pub fn create_state(
    data_dir: PathBuf,
    port: u16,
    start_watcher: bool,
    web_dir_override: Option<PathBuf>,
) -> rusqlite::Result<AppState> {
    let db = Database::open(data_dir)?;
    let bus = EventBus::new(256);
    let uploader = ResumableUploadManager::new(db.clone());
    let clipboard = ClipboardService::new(start_watcher, db.clone(), bus.clone());
    Ok(AppState {
        db,
        bus,
        uploader,
        clipboard,
        port,
        web_dir_override,
    })
}

pub fn find_available_port(preferred: u16) -> u16 {
    for p in preferred..preferred.saturating_add(30) {
        if p == 18788 || p == 18789 {
            continue;
        }
        if std::net::TcpListener::bind(("0.0.0.0", p)).is_ok() {
            return p;
        }
    }
    preferred
}

pub async fn run_server(
    data_dir: PathBuf,
    preferred_port: u16,
    start_watcher: bool,
    web_dir_override: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let port = find_available_port(preferred_port);
    let state = create_state(data_dir, port, start_watcher, web_dir_override)?;
    let handle = ServerHandle {
        port,
        clipboard_backend: state.clipboard.backend_name(),
        clipboard: state.clipboard.clone(),
    };

    let addrs = net::get_lan_addresses();
    println!("\n{}", "=".repeat(62));
    println!("  LanBridge Rust v2 (Phase 1) 核心服务已启动");
    println!("{}", "=".repeat(62));
    println!("  本机访问地址  : http://127.0.0.1:{port}");
    for a in addrs.iter().take(4) {
        println!("  局域网访问    : http://{}:{port}   ({})", a.ip, a.adapter);
    }
    println!("{}", "-".repeat(62));
    if handle.clipboard_backend != "none" {
        println!("  本机剪贴板监听: 已运行 ({})", handle.clipboard_backend);
    } else {
        println!("  本机剪贴板监听: 无可用桌面剪贴板（纯网页同步模式）");
    }
    println!("  按 Ctrl+C 停止服务");
    println!("{}\n", "=".repeat(62));

    let router = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            handle.stop();
        })
        .await?;
    Ok(())
}
