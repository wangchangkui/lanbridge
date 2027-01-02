#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex};

use lanbridge_core::config::{resolve_data_dir, APP_VERSION, DEFAULT_SERVER_PORT};
use lanbridge_core::net::{get_lan_addresses, get_tailscale_info};
use lanbridge_core::ServerHandle;
use rand::Rng;
use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

struct DesktopState {
    server: Mutex<Option<Arc<ServerHandle>>>,
    hotkey_ok: Mutex<bool>,
    hotkey_error: Mutex<String>,
}

fn get_handle(state: &State<'_, DesktopState>) -> Result<Arc<ServerHandle>, String> {
    state
        .server
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "服务尚未启动".to_string())
}

fn open_system_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

fn launch_shot_overlay(handle: &Arc<ServerHandle>, app: Option<AppHandle>) {
    // Never hide LanBridge when it's in the foreground, and never pop it up when it's in the background!
    // Exception: only show the main window when OCR finishes so the user can preview/edit recognized text.
    lanbridge_shot::launch_interactive_capture(
        handle.state.db.clone(),
        handle.state.bus.clone(),
        handle.state.clipboard.clone(),
        Some(Box::new(move |evt| {
            let Some(a) = app else { return };
            match evt {
                lanbridge_shot::ShotDoneEvent::OcrReady { text } => {
                    show_main(&a);
                    let _ = a.emit("ocr-result", json!({ "text": text }));
                }
                lanbridge_shot::ShotDoneEvent::Copied { message }
                | lanbridge_shot::ShotDoneEvent::Saved { message } => {
                    let _ = a.emit("shot-status", json!({ "ok": true, "message": message }));
                }
                lanbridge_shot::ShotDoneEvent::Failed { message } => {
                    let _ = a.emit("shot-status", json!({ "ok": false, "message": message }));
                }
                lanbridge_shot::ShotDoneEvent::Cancelled => {}
            }
        })),
    );
}

#[tauri::command]
async fn get_dashboard(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let port = handle.port;
    let addrs = get_lan_addresses();
    let primary_url = addrs
        .first()
        .map(|a| format!("http://{}:{port}", a.ip))
        .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
    let primary_https = match (handle.https_port, addrs.first()) {
        (Some(hp), Some(a)) => format!("https://{}:{hp}", a.ip),
        (Some(hp), None) => format!("https://127.0.0.1:{hp}"),
        _ => String::new(),
    };
    let ts = get_tailscale_info(port, false);
    let settings = handle.state.db.get_settings();
    let pin = handle.state.db.get_remote_pin();
    let prof = handle.state.ai.get_active_profile();
    let ai_cfg = handle.state.ai.get_public_config();
    let remote_status = handle.state.remote.get_public_status("").await;
    let hotkey_ok = *state.hotkey_ok.lock().unwrap();
    let hotkey_error = state.hotkey_error.lock().unwrap().clone();
    Ok(json!({
        "version": APP_VERSION,
        "platform": lanbridge_core::config::host_platform_id(),
        "is_elevated": lanbridge_core::config::is_process_elevated(),
        "port": port,
        "https_port": handle.https_port,
        "primary_url": primary_url,
        "primary_https_url": primary_https,
        "urls": addrs,
        "tailscale": ts,
        "clipboard_backend": handle.clipboard_backend,
        "remote_pin": pin,
        "remote": remote_status,
        "web_password_enabled": handle.state.web_auth.is_enabled(),
        "hotkey_ok": hotkey_ok,
        "hotkey_error": hotkey_error,
        "settings": settings,
        "ai_active_label": if prof.model.is_empty() { "未配置模型".to_string() } else { prof.model },
        "ai_config": ai_cfg,
    }))
}

#[tauri::command]
fn refresh_tailscale(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    serde_json::to_value(get_tailscale_info(handle.port, true)).map_err(|e| e.to_string())
}

#[tauri::command]
fn update_settings(state: State<'_, DesktopState>, payload: Value) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let db = &handle.state.db;
    for key in [
        "auto_sync_to_windows",
        "watcher_enabled",
        "screenshot_hotkey_enabled",
        "remote_control_enabled",
    ] {
        if let Some(val) = payload.get(key).and_then(|v| v.as_bool()) {
            let _ = db.set_setting_bool(key, val);
        }
    }
    if let Some(mode) = payload.get("capture_backend").and_then(|v| v.as_str()) {
        db.set_capture_backend(mode);
    }
    if let Some(dir) = payload.get("save_dir").and_then(|v| v.as_str()) {
        if !dir.trim().is_empty() {
            db.set_save_dir(dir).map_err(|e| e.to_string())?;
        }
    }
    if let Some(port) = payload.get("server_port").and_then(|v| v.as_u64()) {
        if (1024..=65535).contains(&port) {
            db.set_server_port(port as u16)?;
        }
    }
    let settings = db.get_settings();
    handle.state.bus.publish("settings_updated", &settings);
    serde_json::to_value(settings).map_err(|e| e.to_string())
}

#[tauri::command]
fn regenerate_pin(state: State<'_, DesktopState>) -> Result<String, String> {
    let handle = get_handle(&state)?;
    let new_pin = format!("{}", rand::thread_rng().gen_range(1000..10000));
    Ok(handle.state.db.set_remote_pin(&new_pin))
}

#[tauri::command]
fn set_web_password(state: State<'_, DesktopState>, password: String) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    handle.state.web_auth.set_password(&password)?;
    Ok(json!({ "ok": true, "enabled": true }))
}

#[tauri::command]
fn clear_web_password(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    handle.state.web_auth.clear_password();
    Ok(json!({ "ok": true, "enabled": false }))
}

#[tauri::command]
fn revoke_web_sessions(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    handle.state.web_auth.revoke_all_sessions();
    Ok(json!({ "ok": true }))
}

#[tauri::command]
fn save_ai_config(state: State<'_, DesktopState>, payload: Value) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    handle.state.ai.update_config(&payload)
}

#[tauri::command]
fn refresh_ai_guides(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    serde_json::to_value(handle.state.ai.guides_summary()).map_err(|e| e.to_string())
}

#[tauri::command]
fn read_ai_guide_detail(state: State<'_, DesktopState>, id: String) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let detail = handle.state.ai.read_guide_detail(&id)?;
    serde_json::to_value(detail).map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_ai_learned_guide(state: State<'_, DesktopState>, id: String) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    handle.state.ai.delete_learned_guide(&id)
}

#[tauri::command]
fn open_ai_guides_dir(state: State<'_, DesktopState>) -> Result<(), String> {
    let handle = get_handle(&state)?;
    handle.state.ai.open_guides_dir()
}

#[tauri::command]
fn open_ai_skills_dir(state: State<'_, DesktopState>) -> Result<(), String> {
    let handle = get_handle(&state)?;
    handle.state.ai.open_skills_dir()
}

#[tauri::command]
fn open_ai_mcp_dir(state: State<'_, DesktopState>) -> Result<(), String> {
    let handle = get_handle(&state)?;
    handle.state.ai.open_mcp_dir()
}

#[tauri::command]
fn get_mcp_config_raw(state: State<'_, DesktopState>) -> Result<String, String> {
    let handle = get_handle(&state)?;
    Ok(handle.state.ai.get_mcp_raw_json())
}

#[tauri::command]
async fn save_mcp_config_raw(
    state: State<'_, DesktopState>,
    raw_json: String,
) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let summary = handle.state.ai.save_mcp_raw_json(&raw_json).await?;
    serde_json::to_value(summary).map_err(|e| e.to_string())
}

#[tauri::command]
async fn reload_ai_mcp(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let summary = handle.state.ai.reload_mcp().await;
    serde_json::to_value(summary).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_ai_memory_dir(state: State<'_, DesktopState>) -> Result<(), String> {
    let handle = get_handle(&state)?;
    handle.state.ai.open_memory_dir()
}

#[tauri::command]
fn clear_ai_learned_memory(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    Ok(handle.state.ai.clear_learned_memory())
}

#[tauri::command]
fn refresh_ai_memory(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    serde_json::to_value(handle.state.ai.memory_summary()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn fetch_ai_models(state: State<'_, DesktopState>, payload: Value) -> Result<Vec<String>, String> {
    let handle = get_handle(&state)?;
    handle.state.ai.list_provider_models(&payload).await
}

#[tauri::command]
async fn test_ai_connection(state: State<'_, DesktopState>, payload: Value) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    handle.state.ai.test_profile_connection(&payload).await
}

#[tauri::command]
fn codex_auth_accounts(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    serde_json::to_value(handle.state.ai.codex_auth().list_accounts()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn codex_auth_login(state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let acct = handle.state.ai.codex_auth().login().await?;
    let all = handle.state.ai.codex_auth().list_accounts();
    Ok(json!({ "account": acct, "accounts": all }))
}

#[tauri::command]
fn codex_auth_cancel(state: State<'_, DesktopState>) -> Result<bool, String> {
    let handle = get_handle(&state)?;
    handle.state.ai.codex_auth().cancel_login();
    Ok(true)
}

#[tauri::command]
async fn codex_auth_logout(state: State<'_, DesktopState>, id: String) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    let revoked = handle.state.ai.codex_auth().logout(&id).await?;
    let all = handle.state.ai.codex_auth().list_accounts();
    Ok(json!({ "revoked": revoked, "accounts": all }))
}

#[tauri::command]
fn trigger_screenshot(app: AppHandle, state: State<'_, DesktopState>) -> Result<Value, String> {
    let handle = get_handle(&state)?;
    launch_shot_overlay(&handle, Some(app));
    Ok(json!({ "ok": true }))
}

#[tauri::command]
fn commit_ocr_text(state: State<'_, DesktopState>, text: String) -> Result<bool, String> {
    let handle = get_handle(&state)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let ok = handle.state.clipboard.write_text(trimmed);
    let h = lanbridge_core::db::Database::hash_text(trimmed);
    if let Ok(item) = handle.state.db.add_clipboard_item(
        "text",
        trimmed,
        &h,
        "windows",
        "OCR 识别",
        None,
        0,
        0,
    ) {
        handle.state.bus.publish("clipboard_added", &item);
    }
    Ok(ok)
}

#[tauri::command]
fn copy_text(state: State<'_, DesktopState>, text: String) -> Result<bool, String> {
    let handle = get_handle(&state)?;
    Ok(handle.state.clipboard.write_text(&text))
}

#[tauri::command]
fn open_browser(url: String) {
    if url.starts_with("http://") || url.starts_with("https://") {
        open_system_url(&url);
    }
}

#[tauri::command]
fn open_save_dir(state: State<'_, DesktopState>) -> Result<(), String> {
    let handle = get_handle(&state)?;
    let dir = handle.state.db.get_save_dir();
    let s = dir.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(&s).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&s).spawn();
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(&s).spawn();
    }
    Ok(())
}

fn show_main(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn notify_already_running() {
    let msg = "LanBridge 已在运行中，请先从系统托盘退出旧实例后再启动。";
    #[cfg(windows)]
    unsafe {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONINFORMATION, MB_OK,
        };
        let title: Vec<u16> = OsStr::new("LanBridge").encode_wide().chain(Some(0)).collect();
        let body: Vec<u16> = OsStr::new(msg).encode_wide().chain(Some(0)).collect();
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
    #[cfg(not(windows))]
    {
        eprintln!("{msg}");
    }
}

fn main() {
    use fs2::FileExt;
    let data_dir = resolve_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let lock_path = data_dir.join("lanbridge.lock");
    let _instance_lock = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
    {
        Ok(file) => {
            if file.try_lock_exclusive().is_err() {
                notify_already_running();
                return;
            }
            Some(file)
        }
        Err(_) => None,
    };
    let preferred_port = std::env::var("LANBRIDGE_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(DEFAULT_SERVER_PORT);

    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(4, 8))
        .unwrap_or(4);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let handle_opt = rt
        .block_on(lanbridge_core::start_background_server(
            data_dir,
            preferred_port,
            true,
            true,
            true,
            None,
        ))
        .ok()
        .map(Arc::new);

    let state = DesktopState {
        server: Mutex::new(handle_opt.clone()),
        hotkey_ok: Mutex::new(false),
        hotkey_error: Mutex::new(String::new()),
    };

    let hk_mods = if cfg!(target_os = "macos") {
        Modifiers::CONTROL
    } else {
        Modifiers::CONTROL
    };
    let hk_shortcut = Shortcut::new(Some(hk_mods), Code::Digit1);

    let handle_for_hk = handle_opt.clone();
    tauri::Builder::default()
        .manage(state)
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    if event.state() == ShortcutState::Pressed && shortcut == &hk_shortcut {
                        if let Some(ref h) = handle_for_hk {
                            if h.state.db.get_settings().screenshot_hotkey_enabled {
                                launch_shot_overlay(h, Some(app.clone()));
                            }
                        }
                    }
                })
                .build(),
        )
        .setup(move |app| {
            // Register Ctrl+1 (Windows/Linux) / Control+1 (macOS) global screenshot shortcut.
            match app.global_shortcut().register(hk_shortcut) {
                Ok(()) => {
                    *app.state::<DesktopState>().hotkey_ok.lock().unwrap() = true;
                }
                Err(err) => {
                    *app.state::<DesktopState>().hotkey_ok.lock().unwrap() = false;
                    *app.state::<DesktopState>().hotkey_error.lock().unwrap() = format!("快捷键已被占用：{err}");
                }
            }

            let open_i = MenuItem::with_id(app, "open", "打开主面板", true, None::<&str>)?;
            let web_i = MenuItem::with_id(app, "web", "在浏览器打开", true, None::<&str>)?;
            let shot_label = if cfg!(target_os = "macos") {
                "框选截图 (Control+1)"
            } else {
                "框选截图 (Ctrl+1)"
            };
            let shot_i = MenuItem::with_id(app, "shot", shot_label, true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出 LanBridge", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_i, &web_i, &shot_i, &quit_i])?;

            let handle_for_menu = handle_opt.clone();
            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("LanBridge")
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "open" => show_main(app),
                    "web" => {
                        if let Some(ref h) = handle_for_menu {
                            open_system_url(&format!("http://127.0.0.1:{}", h.port));
                        }
                    }
                    "shot" => {
                        if let Some(ref h) = handle_for_menu {
                            launch_shot_overlay(h, Some(app.clone()));
                        }
                    }
                    "quit" => {
                        if let Some(ref h) = handle_for_menu {
                            h.stop();
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _ = tray_builder.build(app)?;
            Ok(())
        })
        .on_window_event(|win, event| {
            // Closing the window keeps the tray & background LAN server running.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = win.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard,
            refresh_tailscale,
            update_settings,
            regenerate_pin,
            set_web_password,
            clear_web_password,
            revoke_web_sessions,
            save_ai_config,
            refresh_ai_guides,
            read_ai_guide_detail,
            delete_ai_learned_guide,
            open_ai_guides_dir,
            open_ai_skills_dir,
            open_ai_mcp_dir,
            get_mcp_config_raw,
            save_mcp_config_raw,
            reload_ai_mcp,
            open_ai_memory_dir,
            clear_ai_learned_memory,
            refresh_ai_memory,
            fetch_ai_models,
            test_ai_connection,
            codex_auth_accounts,
            codex_auth_login,
            codex_auth_cancel,
            codex_auth_logout,
            trigger_screenshot,
            commit_ocr_text,
            copy_text,
            open_browser,
            open_save_dir,
        ])
        .run(tauri::generate_context!())
        .expect("error running LanBridge Tauri shell");
}
