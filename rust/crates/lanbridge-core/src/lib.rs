pub mod ai_agent;
pub mod ai_guides;
pub mod ai_mcp;
pub mod ai_memory;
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
pub mod web_auth;

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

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
        self.state.ai.shutdown_background();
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
    let web_auth = web_auth::WebAuthService::new(&db);
    let proxy_peers = Arc::new(Mutex::new(HashMap::new()));
    Ok(AppState {
        db,
        bus,
        uploader,
        clipboard,
        remote,
        ai,
        scheduler,
        web_auth,
        proxy_peers,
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
    let acceptor = LoopbackProxyV1Acceptor {
        peers: state.proxy_peers.clone(),
    };
    tokio::spawn(async move {
        let _ = axum_server::bind(http_addr)
            .acceptor(acceptor)
            .serve(http_router.into_make_service_with_connect_info::<SocketAddr>())
            .await;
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

/// Parses an HAProxy PROXY Protocol v1 header line (without trailing `\r\n`), e.g.:
/// `PROXY TCP4 203.0.113.10 198.51.100.1 54321 8787`
pub fn parse_proxy_v1_line(line: &str) -> Option<SocketAddr> {
    let mut parts = line.split(' ');
    if parts.next()? != "PROXY" {
        return None;
    }
    let proto = parts.next()?;
    if proto == "UNKNOWN" {
        return None;
    }
    if proto != "TCP4" && proto != "TCP6" {
        return None;
    }
    let src_ip: IpAddr = parts.next()?.parse().ok()?;
    let _dst_ip: IpAddr = parts.next()?.parse().ok()?;
    let src_port: u16 = parts.next()?.parse().ok()?;
    let _dst_port: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SocketAddr::new(src_ip, src_port))
}

/// Inspects an accepted TCP stream: ONLY when the immediate TCP peer is loopback (`127.0.0.1` / `::1`,
/// such as a local `frpc` tunnel with `transport.proxyProtocolVersion = "v1"`), peeks for an optional
/// `PROXY ... \r\n` header, consumes it if present, and returns the real remote `SocketAddr`.
/// Direct HTTP connections (which start with `GET `, `POST `, etc.) and non-loopback LAN peers
/// pass through untouched without consuming any bytes.
pub async fn accept_with_loopback_proxy_v1(
    mut stream: tokio::net::TcpStream,
    peer_addr: SocketAddr,
) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
    if !peer_addr.ip().is_loopback() {
        return Ok((stream, peer_addr));
    }

    let mut buf = [0u8; 108];
    let first_n = match tokio::time::timeout(Duration::from_secs(2), stream.peek(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return Ok((stream, peer_addr)),
    };

    if first_n < 6 || &buf[..6] != b"PROXY " {
        return Ok((stream, peer_addr));
    }

    let deadline = Instant::now() + Duration::from_millis(300);
    let mut n = first_n;
    let line_end = loop {
        if let Some(pos) = buf[..n].windows(2).position(|w| w == b"\r\n") {
            break pos;
        }
        if n >= buf.len() || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Malformed PROXY protocol v1 header",
            ));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        n = stream.peek(&mut buf).await?;
    };

    let line = std::str::from_utf8(&buf[..line_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Non-ASCII PROXY v1 header"))?;
    let real_addr = parse_proxy_v1_line(line).unwrap_or(peer_addr);

    let mut discard = [0u8; 108];
    stream.read_exact(&mut discard[..line_end + 2]).await?;
    Ok((stream, real_addr))
}

pub struct ProxyTrackedStream {
    inner: tokio::net::TcpStream,
    peer_key: Option<SocketAddr>,
    peers: Arc<Mutex<HashMap<SocketAddr, SocketAddr>>>,
}

impl Drop for ProxyTrackedStream {
    fn drop(&mut self) {
        if let Some(ref k) = self.peer_key {
            if let Ok(mut guard) = self.peers.lock() {
                guard.remove(k);
            }
        }
    }
}

impl AsyncRead for ProxyTrackedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for ProxyTrackedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[derive(Clone)]
struct LoopbackProxyV1Acceptor {
    peers: Arc<Mutex<HashMap<SocketAddr, SocketAddr>>>,
}

impl<S> axum_server::accept::Accept<tokio::net::TcpStream, S> for LoopbackProxyV1Acceptor
where
    S: Send + 'static,
{
    type Stream = ProxyTrackedStream;
    type Service = S;
    type Future = Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: tokio::net::TcpStream, service: S) -> Self::Future {
        let peers = self.peers.clone();
        Box::pin(async move {
            let _ = stream.set_nodelay(true);
            let raw_peer = stream.peer_addr()?;
            let (clean_stream, real_addr) =
                accept_with_loopback_proxy_v1(stream, raw_peer).await?;
            let peer_key = if real_addr != raw_peer {
                if let Ok(mut guard) = peers.lock() {
                    guard.insert(raw_peer, real_addr);
                }
                Some(raw_peer)
            } else {
                None
            };
            Ok((
                ProxyTrackedStream {
                    inner: clean_stream,
                    peer_key,
                    peers,
                },
                service,
            ))
        })
    }
}
