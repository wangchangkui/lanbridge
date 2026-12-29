use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::clipboard::ClipboardService;
use crate::config::host_platform_id;
use crate::db::Database;

type HmacSha256 = Hmac<Sha256>;

pub const DEFAULT_RTC_CTRL_PORT: u16 = 18789;
pub const DEFAULT_RTC_UDP_PORT: u16 = 18788;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64
}

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Clone)]
pub struct RemoteDesktopService {
    db: Database,
    clipboard: ClipboardService,
    secret: Vec<u8>,
    failed_attempts: Arc<Mutex<HashMap<String, Vec<f64>>>>,
    active_sessions: Arc<AtomicUsize>,
    rtc_started: Arc<AtomicBool>,
    rtc_ctrl_port: u16,
    rtc_udp_port: u16,
    http: reqwest::Client,
}

impl RemoteDesktopService {
    pub fn new(db: Database, clipboard: ClipboardService, start_rtc: bool) -> Self {
        let secret = db.get_or_create_remote_secret();
        let svc = Self {
            db,
            clipboard,
            secret,
            failed_attempts: Arc::new(Mutex::new(HashMap::new())),
            active_sessions: Arc::new(AtomicUsize::new(0)),
            rtc_started: Arc::new(AtomicBool::new(false)),
            rtc_ctrl_port: std::env::var("LANBRIDGE_RTC_CTRL_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_RTC_CTRL_PORT),
            rtc_udp_port: std::env::var("LANBRIDGE_RTC_UDP_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_RTC_UDP_PORT),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .no_proxy()
                .build()
                .unwrap_or_default(),
        };
        if start_rtc {
            svc.ensure_rtc_started();
        }
        svc
    }

    pub fn ensure_rtc_started(&self) {
        if self.rtc_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let ctrl_port = self.rtc_ctrl_port;
        let udp_port = self.rtc_udp_port;
        // Propagate capture backend preference from SQLite into rust-rtc.
        let backend = self.db.get_settings().capture_backend;
        if backend == "wgc" || backend == "dxgi" {
            std::env::set_var("LANBRIDGE_CAPTURE_BACKEND", backend);
        }
        let _ = std::thread::Builder::new()
            .name("lanbridge-rtc-inproc".to_string())
            .spawn(move || {
                if let Err(err) = lanbridge_rtc::run_webrtc_server_blocking(ctrl_port, udp_port) {
                    eprintln!("lanbridge-rtc stopped: {err}");
                }
            });
    }

    pub fn rtc_ctrl_url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.rtc_ctrl_port, path)
    }

    pub async fn rtc_health(&self) -> Option<Value> {
        let resp = self
            .http
            .get(self.rtc_ctrl_url("/health"))
            .timeout(Duration::from_millis(800))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Value>().await.ok()
    }

    pub async fn negotiate_offer(&self, payload: Value) -> Result<Value, String> {
        self.ensure_rtc_started();
        let resp = self
            .http
            .post(self.rtc_ctrl_url("/offer"))
            .json(&payload)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| format!("无法连接内置 WebRTC 引擎: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("WebRTC 协商失败 ({status}): {txt}"));
        }
        resp.json::<Value>()
            .await
            .map_err(|e| format!("解析 WebRTC Answer 失败: {e}"))
    }

    pub fn list_monitors(&self) -> Vec<Value> {
        let raw = lanbridge_rtc::query_host_monitors_json();
        serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default()
    }

    pub async fn get_public_status(&self, token: &str) -> Value {
        let settings = self.db.get_settings();
        let pin = self.db.get_remote_pin();
        let health = self.rtc_health().await;
        let rtc_ok = health.is_some();
        let engine = if rtc_ok {
            if cfg!(target_os = "macos") {
                "mac-webrtc-videotoolbox-h264"
            } else {
                "rust-webrtc-h264"
            }
        } else {
            "initializing"
        };
        let monitors = self.list_monitors();
        let cap_backend = health
            .as_ref()
            .and_then(|h| h.get("capture_backend").and_then(|v| v.as_str()))
            .unwrap_or(&settings.capture_backend)
            .to_string();

        json!({
            "enabled": settings.remote_control_enabled,
            "pin_required": !pin.is_empty(),
            "authorized": self.verify_token(token),
            "platform": host_platform_id(),
            "webrtc_available": rtc_ok,
            "engine": engine,
            "capture_backend": cap_backend,
            "screen_permission": true,
            "input_permission": true,
            "monitors": monitors,
            "active_sessions": self.active_sessions.load(Ordering::Relaxed),
        })
    }

    fn derive_key(&self, pin: &str) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(&self.secret);
        h.update(b":");
        h.update(pin.as_bytes());
        let out = h.finalize();
        let mut key = [0u8; 32];
        key.copy_from_slice(&out);
        key
    }

    pub fn issue_token(&self, pin: &str) -> String {
        let exp = (now_unix() + 30 * 86400).to_string();
        let key = self.derive_key(pin);
        let mut mac = HmacSha256::new_from_slice(&key).expect("hmac key size");
        mac.update(exp.as_bytes());
        let sig = hex::encode(mac.finalize().into_bytes());
        format!("{exp}.{sig}")
    }

    pub fn verify_token(&self, token: &str) -> bool {
        let settings = self.db.get_settings();
        if !settings.remote_control_enabled {
            return false;
        }
        let pin = self.db.get_remote_pin();
        if pin.is_empty() {
            return true;
        }
        let Some((exp_str, sig)) = token.split_once('.') else {
            return false;
        };
        let Ok(exp) = exp_str.parse::<i64>() else {
            return false;
        };
        if exp < now_unix() {
            return false;
        }
        let key = self.derive_key(&pin);
        let Ok(mut mac) = HmacSha256::new_from_slice(&key) else {
            return false;
        };
        mac.update(exp_str.as_bytes());
        let expected = hex::encode(mac.finalize().into_bytes());
        constant_time_eq(sig.as_bytes(), expected.as_bytes())
    }

    pub fn authenticate_pin(&self, client_ip: &str, candidate: &str) -> Result<String, (u16, String)> {
        if !self.db.get_settings().remote_control_enabled {
            return Err((403, "宿主机已在桌面设置中关闭网页远程控制".to_string()));
        }
        let now = now_f64();
        let mut guard = self.failed_attempts.lock().unwrap();
        let hist = guard.entry(client_ip.to_string()).or_default();
        hist.retain(|t| now - *t < 30.0);
        if hist.len() >= 5 {
            return Err((401, "PIN 尝试过于频繁，请等待 30 秒后再试".to_string()));
        }

        let real_pin = self.db.get_remote_pin();
        if real_pin.is_empty() {
            return Ok(self.issue_token(""));
        }
        let cand = candidate.trim();
        if constant_time_eq(cand.as_bytes(), real_pin.as_bytes()) {
            hist.clear();
            Ok(self.issue_token(&real_pin))
        } else {
            hist.push(now);
            let left = 5usize.saturating_sub(hist.len());
            Err((401, format!("远控 PIN 错误（剩余 {left} 次尝试机会）")))
        }
    }

    pub fn enter_session(&self) {
        self.active_sessions.fetch_add(1, Ordering::Relaxed);
    }

    pub fn leave_session(&self) {
        let _ = self
            .active_sessions
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
    }

    pub fn paste_text(&self, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let ok = self.clipboard.write_text(text);
        if ok {
            std::thread::sleep(Duration::from_millis(40));
            self.inject_hotkey("ctrl_v");
        }
        ok
    }

    pub fn inject_hotkey(&self, hotkey_id: &str) -> bool {
        inject_platform_hotkey(hotkey_id)
    }

    pub fn inject_click(&self, nx: f64, ny: f64, button: &str, clicks: u8) -> bool {
        inject_platform_click(nx, ny, button, clicks)
    }

    pub fn inject_move(&self, nx: f64, ny: f64) -> bool {
        inject_platform_move(nx, ny)
    }

    pub fn inject_scroll(&self, dy: i32) -> bool {
        inject_platform_scroll(dy)
    }
}

#[cfg(windows)]
mod win_os_input {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
        MOUSEEVENTF_WHEEL, MOUSEINPUT, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RETURN,
        VK_SHIFT, VK_TAB, VK_F4,
    };
    use windows_sys::Win32::System::Shutdown::LockWorkStation;

    fn send_keys(seq: &[(u16, bool)]) -> bool {
        let mut inputs = Vec::with_capacity(seq.len());
        for &(vk, up) in seq {
            let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
            if vk == VK_LWIN {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let scan = unsafe { (MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) & 0xFF) as u16 };
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        sent as usize == inputs.len()
    }

    pub fn hotkey(id: &str) -> bool {
        let k = id.trim().to_ascii_lowercase();
        match k.as_str() {
            "ctrl_c" => send_keys(&[(VK_CONTROL, false), (b'C' as u16, false), (b'C' as u16, true), (VK_CONTROL, true)]),
            "ctrl_v" => send_keys(&[(VK_CONTROL, false), (b'V' as u16, false), (b'V' as u16, true), (VK_CONTROL, true)]),
            "ctrl_x" => send_keys(&[(VK_CONTROL, false), (b'X' as u16, false), (b'X' as u16, true), (VK_CONTROL, true)]),
            "ctrl_z" => send_keys(&[(VK_CONTROL, false), (b'Z' as u16, false), (b'Z' as u16, true), (VK_CONTROL, true)]),
            "ctrl_a" => send_keys(&[(VK_CONTROL, false), (b'A' as u16, false), (b'A' as u16, true), (VK_CONTROL, true)]),
            "alt_tab" => send_keys(&[(VK_MENU, false), (VK_TAB, false), (VK_TAB, true), (VK_MENU, true)]),
            "win" => send_keys(&[(VK_LWIN, false), (VK_LWIN, true)]),
            "win_d" => send_keys(&[(VK_LWIN, false), (b'D' as u16, false), (b'D' as u16, true), (VK_LWIN, true)]),
            "alt_f4" => send_keys(&[(VK_MENU, false), (VK_F4, false), (VK_F4, true), (VK_MENU, true)]),
            "task_mgr" => send_keys(&[(VK_CONTROL, false), (VK_SHIFT, false), (VK_ESCAPE, false), (VK_ESCAPE, true), (VK_SHIFT, true), (VK_CONTROL, true)]),
            "esc" | "escape" => send_keys(&[(VK_ESCAPE, false), (VK_ESCAPE, true)]),
            "enter" | "return" => send_keys(&[(VK_RETURN, false), (VK_RETURN, true)]),
            "lock" => unsafe { LockWorkStation() != 0 },
            _ => false,
        }
    }

    fn abs_mouse(nx: f64, ny: f64, flags: u32, mouse_data: i32) -> INPUT {
        let ax = (nx.clamp(0.0, 1.0) * 65535.0).round() as i32;
        let ay = (ny.clamp(0.0, 1.0) * 65535.0).round() as i32;
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: ax,
                    dy: ay,
                    mouseData: mouse_data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub fn move_to(nx: f64, ny: f64) -> bool {
        let inp = [abs_mouse(nx, ny, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0)];
        unsafe { SendInput(1, inp.as_ptr(), std::mem::size_of::<INPUT>() as i32) == 1 }
    }

    pub fn click(nx: f64, ny: f64, button: &str, clicks: u8) -> bool {
        let (down, up) = match button {
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        };
        let mut inputs = vec![abs_mouse(nx, ny, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0)];
        for _ in 0..clicks.clamp(1, 3) {
            inputs.push(abs_mouse(nx, ny, down, 0));
            inputs.push(abs_mouse(nx, ny, up, 0));
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        sent as usize == inputs.len()
    }

    pub fn scroll(dy: i32) -> bool {
        let inp = [INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: (dy * 120) as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }];
        unsafe { SendInput(1, inp.as_ptr(), std::mem::size_of::<INPUT>() as i32) == 1 }
    }
}

fn inject_platform_hotkey(hotkey_id: &str) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::hotkey(hotkey_id);
    }
    #[cfg(not(windows))]
    {
        let _ = hotkey_id;
        false
    }
}

fn inject_platform_click(nx: f64, ny: f64, button: &str, clicks: u8) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::click(nx, ny, button, clicks);
    }
    #[cfg(not(windows))]
    {
        let _ = (nx, ny, button, clicks);
        false
    }
}

fn inject_platform_move(nx: f64, ny: f64) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::move_to(nx, ny);
    }
    #[cfg(not(windows))]
    {
        let _ = (nx, ny);
        false
    }
}

fn inject_platform_scroll(dy: i32) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::scroll(dy);
    }
    #[cfg(not(windows))]
    {
        let _ = dy;
        false
    }
}
