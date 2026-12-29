use std::path::PathBuf;

use lanbridge_core::config::{resolve_data_dir, DEFAULT_SERVER_PORT};
use lanbridge_core::run_server;

#[tokio::main]
async fn main() {
    let mut port: u16 = std::env::var("LANBRIDGE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_SERVER_PORT);
    let mut start_watcher = true;
    let mut data_dir = resolve_data_dir();
    let mut web_dir: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                if let Some(v) = args.next() {
                    if let Ok(p) = v.parse::<u16>() {
                        port = p;
                    }
                }
            }
            "--data-dir" => {
                if let Some(v) = args.next() {
                    data_dir = PathBuf::from(v);
                }
            }
            "--web-dir" => {
                if let Some(v) = args.next() {
                    web_dir = Some(PathBuf::from(v));
                }
            }
            "--no-watcher" => start_watcher = false,
            "--help" | "-h" => {
                println!(
                    "LanBridge Rust v2 Server (Phase 1)\n\
                     Options:\n\
                       --port <PORT>       Listen port (default: 8787)\n\
                       --data-dir <PATH>   SQLite & files data dir\n\
                       --web-dir <PATH>    Optional override directory for web/ assets\n\
                       --no-watcher        Disable desktop clipboard watcher"
                );
                return;
            }
            _ => {}
        }
    }

    if let Err(err) = run_server(data_dir, port, start_watcher, web_dir).await {
        eprintln!("LanBridge server error: {err}");
        std::process::exit(1);
    }
}
