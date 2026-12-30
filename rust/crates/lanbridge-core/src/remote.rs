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
        if start_rtc && !cfg!(target_os = "linux") {
            svc.ensure_rtc_started();
        }
        svc
    }

    pub fn ensure_rtc_started(&self) {
        #[cfg(target_os = "linux")]
        {
            return;
        }
        #[cfg(not(target_os = "linux"))]
        {
            if self.rtc_started.swap(true, Ordering::SeqCst) {
                return;
            }
            let ctrl_port = self.rtc_ctrl_port;
            let udp_port = self.rtc_udp_port;
            #[cfg(windows)]
            {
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
            #[cfg(target_os = "macos")]
            {
                if !macos_remote::try_start_rtc_inproc(ctrl_port, udp_port) {
                    // Leave rtc_started false if dylib isn't bundled so WS JPEG fallback works cleanly.
                    self.rtc_started.store(false, Ordering::SeqCst);
                }
            }
        }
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
        #[cfg(windows)]
        {
            let raw = lanbridge_rtc::query_host_monitors_json();
            return serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default();
        }
        #[cfg(target_os = "macos")]
        {
            return macos_remote::enumerate_monitors();
        }
        #[cfg(target_os = "linux")]
        {
            return linux_remote::enumerate_monitors();
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            Vec::new()
        }
    }

    pub async fn get_public_status(&self, token: &str) -> Value {
        let settings = self.db.get_settings();
        let pin = self.db.get_remote_pin();
        let mut health = if cfg!(target_os = "linux") {
            None
        } else {
            self.rtc_health().await
        };
        if health.is_none() && !cfg!(target_os = "linux") && self.rtc_started.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(250)).await;
            health = self.rtc_health().await;
        }
        let rtc_ok = health.is_some();
        let engine = if rtc_ok {
            if cfg!(target_os = "macos") {
                "mac-webrtc-videotoolbox-h264"
            } else {
                "rust-webrtc-h264"
            }
        } else if cfg!(target_os = "macos") {
            "mac-ws-jpeg"
        } else if cfg!(target_os = "linux") {
            "linux-ws-jpeg"
        } else {
            "initializing"
        };
        let monitors = self.list_monitors();
        let cap_backend = health
            .as_ref()
            .and_then(|h| h.get("capture_backend").and_then(|v| v.as_str()))
            .unwrap_or(&settings.capture_backend)
            .to_string();

        #[cfg(target_os = "macos")]
        let (screen_perm, input_perm) = (
            macos_remote::has_screen_permission(),
            macos_remote::has_input_permission(),
        );
        #[cfg(not(target_os = "macos"))]
        let (screen_perm, input_perm) = (true, true);

        json!({
            "enabled": settings.remote_control_enabled,
            "pin_required": !pin.is_empty(),
            "authorized": self.verify_token(token),
            "platform": host_platform_id(),
            "webrtc_available": rtc_ok,
            "engine": engine,
            "capture_backend": cap_backend,
            "screen_permission": screen_perm,
            "input_permission": input_perm,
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

    pub fn inject_mouse_event(&self, mon: &Value, msg: &Value) -> bool {
        inject_platform_mouse_event(mon, msg)
    }

    pub fn inject_key_event(&self, msg: &Value) -> bool {
        inject_platform_key_event(msg)
    }

    pub fn inject_text_event(&self, text: &str, via_paste: bool) -> bool {
        if text.is_empty() {
            return true;
        }
        if via_paste {
            return self.paste_text(text);
        }
        inject_platform_unicode_text(text)
    }

    /// Capture a monitor region and optionally encode as JPEG (returns `(stream_w, stream_h, sig, Option<jpeg>)`).
    /// When `prev_sig == Some(sig)` and `!force_encode`, returns `None` for the JPEG bytes to save CPU/bandwidth.
    pub fn capture_monitor_jpeg(
        &self,
        mon_x: i32,
        mon_y: i32,
        mon_w: u32,
        mon_h: u32,
        max_width: u32,
        jpeg_quality: u8,
        prev_sig: Option<u64>,
        force_encode: bool,
    ) -> Option<(u32, u32, u64, Option<Vec<u8>>)> {
        capture_platform_monitor_jpeg(mon_x, mon_y, mon_w, mon_h, max_width, jpeg_quality, prev_sig, force_encode)
    }
}

#[cfg(windows)]
mod win_os_input {
    use std::io::Cursor;
    use image::{ExtendedColorType, ImageEncoder};
    use serde_json::Value;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        COLORONCOLOR, DIB_RGB_COLORS, SRCCOPY,
    };
    use windows_sys::Win32::System::Shutdown::LockWorkStation;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VK_BACK,
        VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11,
        VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT,
        VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5,
        VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE,
        VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    fn is_extended_vk(vk: u16) -> bool {
        matches!(
            vk,
            VK_PRIOR
                | VK_NEXT
                | VK_END
                | VK_HOME
                | VK_LEFT
                | VK_UP
                | VK_RIGHT
                | VK_DOWN
                | VK_INSERT
                | VK_DELETE
                | VK_LWIN
                | VK_RWIN
        )
    }

    fn map_key_to_vk(raw: &str) -> Option<u16> {
        let k = raw.to_ascii_lowercase();
        let vk = match k.as_str() {
            "backspace" => VK_BACK,
            "tab" => VK_TAB,
            "enter" | "return" => VK_RETURN,
            "shift" => VK_SHIFT,
            "control" | "ctrl" => VK_CONTROL,
            "alt" => VK_MENU,
            "pause" => VK_PAUSE,
            "capslock" => VK_CAPITAL,
            "escape" | "esc" => VK_ESCAPE,
            " " | "space" => VK_SPACE,
            "pageup" => VK_PRIOR,
            "pagedown" => VK_NEXT,
            "end" => VK_END,
            "home" => VK_HOME,
            "arrowleft" | "left" => VK_LEFT,
            "arrowup" | "up" => VK_UP,
            "arrowright" | "right" => VK_RIGHT,
            "arrowdown" | "down" => VK_DOWN,
            "insert" => VK_INSERT,
            "delete" | "del" => VK_DELETE,
            "meta" | "win" | "os" => VK_LWIN,
            "f1" => VK_F1,
            "f2" => VK_F2,
            "f3" => VK_F3,
            "f4" => VK_F4,
            "f5" => VK_F5,
            "f6" => VK_F6,
            "f7" => VK_F7,
            "f8" => VK_F8,
            "f9" => VK_F9,
            "f10" => VK_F10,
            "f11" => VK_F11,
            "f12" => VK_F12,
            ";" => VK_OEM_1,
            "=" => VK_OEM_PLUS,
            "," => VK_OEM_COMMA,
            "-" => VK_OEM_MINUS,
            "." => VK_OEM_PERIOD,
            "/" => VK_OEM_2,
            "`" => VK_OEM_3,
            "[" => VK_OEM_4,
            "\\" => VK_OEM_5,
            "]" => VK_OEM_6,
            "'" => VK_OEM_7,
            _ => {
                if k.len() == 1 {
                    let b = k.as_bytes()[0];
                    if b.is_ascii_digit() {
                        b as u16
                    } else if b.is_ascii_lowercase() {
                        (b - b'a' + b'A') as u16
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
        };
        Some(vk)
    }

    fn send_keys(seq: &[(u16, bool)]) -> bool {
        if seq.is_empty() {
            return true;
        }
        let mut inputs = Vec::with_capacity(seq.len());
        for &(vk, up) in seq {
            let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
            if is_extended_vk(vk) {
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

    pub fn unicode_text(text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let mut inputs = Vec::with_capacity(text.len() * 2);
        for unit in text.encode_utf16() {
            if unit == 0x000D {
                continue;
            }
            if unit == 0x000A {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: VK_RETURN, wScan: 0, dwFlags: 0, time: 0, dwExtraInfo: 0 },
                    },
                });
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: VK_RETURN, wScan: 0, dwFlags: KEYEVENTF_KEYUP, time: 0, dwExtraInfo: 0 },
                    },
                });
            } else {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: KEYEVENTF_UNICODE, time: 0, dwExtraInfo: 0 },
                    },
                });
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, time: 0, dwExtraInfo: 0 },
                    },
                });
            }
        }
        if inputs.is_empty() {
            return true;
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        sent as usize == inputs.len()
    }

    pub fn key_event(msg: &Value) -> bool {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("tap");
        let key_raw = msg.get("k").and_then(|v| v.as_str()).unwrap_or("");
        let mods: Vec<String> = msg
            .get("mods")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();

        if mods.is_empty() && key_raw.chars().count() == 1 && (action == "tap" || action == "down") {
            let ch = key_raw.chars().next().unwrap();
            if !ch.is_control() && ch != ' ' {
                return unicode_text(key_raw);
            }
        }

        let Some(vk) = map_key_to_vk(key_raw) else {
            return false;
        };

        let mut mod_vks = Vec::new();
        for m in &mods {
            if let Some(mvk) = map_key_to_vk(m) {
                if mvk != vk && !mod_vks.contains(&mvk) {
                    mod_vks.push(mvk);
                }
            }
        }

        let mut seq = Vec::new();
        match action {
            "down" => seq.push((vk, false)),
            "up" => seq.push((vk, true)),
            _ => {
                for &mvk in &mod_vks {
                    seq.push((mvk, false));
                }
                seq.push((vk, false));
                seq.push((vk, true));
                for &mvk in mod_vks.iter().rev() {
                    seq.push((mvk, true));
                }
            }
        }
        send_keys(&seq)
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

    fn abs_mouse_raw(ax: i32, ay: i32, flags: u32, mouse_data: i32) -> INPUT {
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

    fn abs_mouse(nx: f64, ny: f64, flags: u32, mouse_data: i32) -> INPUT {
        let ax = (nx.clamp(0.0, 1.0) * 65535.0).round() as i32;
        let ay = (ny.clamp(0.0, 1.0) * 65535.0).round() as i32;
        abs_mouse_raw(ax, ay, flags, mouse_data)
    }

    pub fn mouse_event(mon: &Value, msg: &Value) -> bool {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("");
        let nx = msg.get("x").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
        let ny = msg.get("y").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
        let btn = msg.get("b").and_then(|v| v.as_str()).unwrap_or("left");

        let mon_x = mon.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let mon_y = mon.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let mon_w = mon.get("w").and_then(|v| v.as_u64()).unwrap_or(1920).max(2) as i32;
        let mon_h = mon.get("h").and_then(|v| v.as_u64()).unwrap_or(1080).max(2) as i32;

        let sx = mon_x + (nx * ((mon_w - 1) as f64)).round() as i32;
        let sy = mon_y + (ny * ((mon_h - 1) as f64)).round() as i32;

        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let ax = (((sx - vx) as f64) * 65535.0 / ((vw - 1) as f64)).round() as i32;
        let ay = (((sy - vy) as f64) * 65535.0 / ((vh - 1) as f64)).round() as i32;
        let base_move = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

        let (down_flag, up_flag) = match btn {
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        };

        let mut inputs = Vec::with_capacity(4);
        match action {
            "move" => inputs.push(abs_mouse_raw(ax, ay, base_move, 0)),
            "down" => inputs.push(abs_mouse_raw(ax, ay, base_move | down_flag, 0)),
            "up" => inputs.push(abs_mouse_raw(ax, ay, base_move | up_flag, 0)),
            "click" => {
                inputs.push(abs_mouse_raw(ax, ay, base_move | down_flag, 0));
                inputs.push(abs_mouse_raw(ax, ay, base_move | up_flag, 0));
            }
            "dblclick" => {
                inputs.push(abs_mouse_raw(ax, ay, base_move | down_flag, 0));
                inputs.push(abs_mouse_raw(ax, ay, base_move | up_flag, 0));
                inputs.push(abs_mouse_raw(ax, ay, base_move | down_flag, 0));
                inputs.push(abs_mouse_raw(ax, ay, base_move | up_flag, 0));
            }
            "wheel" => {
                let dy = msg.get("dy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let dx = msg.get("dx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                inputs.push(abs_mouse_raw(ax, ay, base_move, 0));
                if dy != 0 {
                    inputs.push(abs_mouse_raw(0, 0, MOUSEEVENTF_WHEEL, dy));
                }
                if dx != 0 {
                    inputs.push(abs_mouse_raw(0, 0, MOUSEEVENTF_HWHEEL, dx));
                }
            }
            _ => return false,
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        sent as usize == inputs.len()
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

    pub fn capture_monitor_jpeg(
        mon_x: i32,
        mon_y: i32,
        mon_w: u32,
        mon_h: u32,
        max_width: u32,
        jpeg_quality: u8,
        prev_sig: Option<u64>,
        force_encode: bool,
    ) -> Option<(u32, u32, u64, Option<Vec<u8>>)> {
        let sw = mon_w.max(2) as i32;
        let sh = mon_h.max(2) as i32;
        let (tw, th) = if mon_w > max_width {
            let scale = (max_width as f64) / (mon_w as f64);
            (
                (((mon_w as f64) * scale).round() as u32 & !1).max(64),
                (((mon_h as f64) * scale).round() as u32 & !1).max(64),
            )
        } else {
            ((mon_w & !1).max(64), (mon_h & !1).max(64))
        };
        let dw = tw as i32;
        let dh = th as i32;
        unsafe {
            let hdc_scr = GetDC(std::ptr::null_mut());
            if hdc_scr.is_null() {
                return None;
            }
            let hdc_mem = CreateCompatibleDC(hdc_scr);
            if hdc_mem.is_null() {
                ReleaseDC(std::ptr::null_mut(), hdc_scr);
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: dw,
                    biHeight: -dh, // top-down DIB at target stream resolution
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let hbm = CreateDIBSection(hdc_scr, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if hbm.is_null() || bits.is_null() {
                DeleteDC(hdc_mem);
                ReleaseDC(std::ptr::null_mut(), hdc_scr);
                return None;
            }
            let old = SelectObject(hdc_mem, hbm);
            let ok = if dw == sw && dh == sh {
                BitBlt(hdc_mem, 0, 0, dw, dh, hdc_scr, mon_x, mon_y, SRCCOPY)
            } else {
                SetStretchBltMode(hdc_mem, COLORONCOLOR as i32);
                StretchBlt(hdc_mem, 0, 0, dw, dh, hdc_scr, mon_x, mon_y, sw, sh, SRCCOPY)
            };
            let total = (dw as usize) * (dh as usize) * 4;
            let mut sig = 0xcbf29ce484222325u64;
            let mut rgb = Vec::new();
            if ok != 0 {
                let src = std::slice::from_raw_parts(bits as *const u8, total);
                // Sample every ~2KB with FNV-1a for fast duplicate-frame skipping
                let stride = 2048usize;
                let mut i = 0usize;
                while i + 3 < total {
                    sig ^= src[i] as u64;
                    sig = sig.wrapping_mul(0x100000001b3);
                    sig ^= src[i + 1] as u64;
                    sig = sig.wrapping_mul(0x100000001b3);
                    sig ^= src[i + 2] as u64;
                    sig = sig.wrapping_mul(0x100000001b3);
                    i += stride;
                }
                if force_encode || prev_sig != Some(sig) {
                    let px_count = (dw as usize) * (dh as usize);
                    rgb.reserve_exact(px_count * 3);
                    for src_px in src.chunks_exact(4) {
                        rgb.push(src_px[2]);
                        rgb.push(src_px[1]);
                        rgb.push(src_px[0]);
                    }
                }
            }
            SelectObject(hdc_mem, old);
            DeleteObject(hbm);
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_scr);

            if ok == 0 {
                return None;
            }
            if rgb.is_empty() {
                return Some((tw, th, sig, None));
            }
            let mut out = Vec::with_capacity(96 * 1024);
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
                Cursor::new(&mut out),
                jpeg_quality.clamp(35, 95),
            );
            enc.write_image(&rgb, tw, th, ExtendedColorType::Rgb8).ok()?;
            Some((tw, th, sig, Some(out)))
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_remote {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::io::Cursor;
    use std::process::Command;

    use image::{ExtendedColorType, ImageEncoder};
    use serde_json::{json, Value};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
    const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
    const K_CG_EVENT_FLAG_SHIFT: u64 = 0x00020000;
    const K_CG_EVENT_FLAG_CONTROL: u64 = 0x00040000;
    const K_CG_EVENT_FLAG_ALTERNATE: u64 = 0x00080000;
    const K_CG_EVENT_FLAG_COMMAND: u64 = 0x00100000;
    const RTLD_LAZY: c_int = 0x1;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetActiveDisplayList(max_displays: u32, active: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayModeGetRefreshRate(mode: *mut c_void) -> f64;
        fn CGDisplayModeRelease(mode: *mut c_void);
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGEventCreateMouseEvent(
            source: *mut c_void,
            mouse_type: u32,
            pos: CGPoint,
            button: u32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(
            source: *mut c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventKeyboardSetUnicodeString(
            event: *mut c_void,
            string_length: usize,
            unicode_string: *const u16,
        );
        fn CGEventCreateScrollWheelEvent(
            source: *mut c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
        ) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
        fn CGEventPost(tap: u32, event: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *mut c_void);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    pub fn has_screen_permission() -> bool {
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    pub fn has_input_permission() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    pub fn enumerate_monitors() -> Vec<Value> {
        let mut ids = [0u32; 16];
        let mut count: u32 = 0;
        let rc = unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) };
        if rc != 0 || count == 0 {
            return vec![json!({
                "id": 0, "cg_display_id": 0, "name": "主屏 (1440×900 · 60Hz)",
                "x": 0, "y": 0, "w": 1440, "h": 900, "hz": 60, "primary": true
            })];
        }
        let main_id = unsafe { CGMainDisplayID() };
        let mut out = Vec::new();
        for idx in 0..(count as usize) {
            let did = ids[idx];
            let bounds = unsafe { CGDisplayBounds(did) };
            let w = bounds.size.width.round().max(1.0) as u32;
            let h = bounds.size.height.round().max(1.0) as u32;
            let _ = unsafe { (CGDisplayPixelsWide(did), CGDisplayPixelsHigh(did)) };
            let mut hz = 60u32;
            let mode = unsafe { CGDisplayCopyDisplayMode(did) };
            if !mode.is_null() {
                let r = unsafe { CGDisplayModeGetRefreshRate(mode) };
                unsafe { CGDisplayModeRelease(mode) };
                if r.is_finite() && r >= 24.0 {
                    hz = r.round() as u32;
                }
            }
            let primary = did == main_id;
            let label = if primary {
                format!("主屏 ({w}×{h} · {hz}Hz)")
            } else {
                format!("副屏 {} ({w}×{h} · {hz}Hz)", idx + 1)
            };
            out.push(json!({
                "id": idx as i32,
                "cg_display_id": did,
                "name": label,
                "x": bounds.origin.x.round() as i32,
                "y": bounds.origin.y.round() as i32,
                "w": w,
                "h": h,
                "hz": hz,
                "primary": primary,
            }));
        }
        out.sort_by_key(|m| if m["primary"].as_bool() == Some(true) { 0 } else { 1 });
        for (i, m) in out.iter_mut().enumerate() {
            if let Some(o) = m.as_object_mut() {
                o.insert("id".to_string(), json!(i as i32));
            }
        }
        out
    }

    fn post_mouse(mouse_type: u32, x: f64, y: f64, button: u32, click_state: i64) -> bool {
        unsafe {
            let ev = CGEventCreateMouseEvent(std::ptr::null_mut(), mouse_type, CGPoint { x, y }, button);
            if ev.is_null() {
                return false;
            }
            if click_state > 0 {
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, click_state);
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
            true
        }
    }

    fn post_key(vk: u16, down: bool, flags: u64) -> bool {
        unsafe {
            let ev = CGEventCreateKeyboardEvent(std::ptr::null_mut(), vk, down);
            if ev.is_null() {
                return false;
            }
            if flags != 0 {
                CGEventSetFlags(ev, flags);
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
            true
        }
    }

    fn mac_vk(raw: &str) -> Option<u16> {
        let k = raw.trim().to_ascii_lowercase();
        let vk = match k.as_str() {
            "a" => 0x00, "s" => 0x01, "d" => 0x02, "f" => 0x03, "h" => 0x04, "g" => 0x05, "z" => 0x06, "x" => 0x07,
            "c" => 0x08, "v" => 0x09, "b" => 0x0B, "q" => 0x0C, "w" => 0x0D, "e" => 0x0E, "r" => 0x0F, "y" => 0x10,
            "t" => 0x11, "1" => 0x12, "2" => 0x13, "3" => 0x14, "4" => 0x15, "6" => 0x16, "5" => 0x17, "=" => 0x18,
            "9" => 0x19, "7" => 0x1A, "-" => 0x1B, "8" => 0x1C, "0" => 0x1D, "]" => 0x1E, "o" => 0x1F, "u" => 0x20,
            "[" => 0x21, "i" => 0x22, "p" => 0x23, "enter" | "return" => 0x24, "l" => 0x25, "j" => 0x26,
            "'" => 0x27, "k" => 0x28, ";" => 0x29, "\\" => 0x2A, "," => 0x2B, "/" => 0x2C, "n" => 0x2D, "m" => 0x2E,
            "." => 0x2F, "tab" => 0x30, " " | "space" => 0x31, "`" => 0x32, "backspace" => 0x33,
            "escape" | "esc" => 0x35, "meta" | "win" | "os" | "command" => 0x37,
            "shift" => 0x38, "capslock" => 0x39, "alt" | "option" => 0x3A, "control" | "ctrl" => 0x3B,
            "f5" => 0x60, "f6" => 0x61, "f7" => 0x62, "f3" => 0x63, "f8" => 0x64, "f9" => 0x65, "f11" => 0x67,
            "f10" => 0x6D, "f12" => 0x6F, "home" => 0x73, "pageup" => 0x74, "delete" | "del" => 0x75,
            "f4" => 0x76, "end" => 0x77, "f2" => 0x78, "pagedown" => 0x79, "f1" => 0x7A,
            "arrowleft" | "left" => 0x7B, "arrowright" | "right" => 0x7C,
            "arrowdown" | "down" => 0x7D, "arrowup" | "up" => 0x7E,
            _ => return None,
        };
        Some(vk)
    }

    pub fn hotkey(id: &str) -> bool {
        match id.trim().to_ascii_lowercase().as_str() {
            "ctrl_c" => post_key(0x08, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x08, false, K_CG_EVENT_FLAG_COMMAND),
            "ctrl_v" => post_key(0x09, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x09, false, K_CG_EVENT_FLAG_COMMAND),
            "ctrl_x" => post_key(0x07, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x07, false, K_CG_EVENT_FLAG_COMMAND),
            "ctrl_z" => post_key(0x06, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x06, false, K_CG_EVENT_FLAG_COMMAND),
            "ctrl_a" => post_key(0x00, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x00, false, K_CG_EVENT_FLAG_COMMAND),
            "alt_tab" => post_key(0x30, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x30, false, K_CG_EVENT_FLAG_COMMAND),
            "win" => post_key(0x31, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x31, false, K_CG_EVENT_FLAG_COMMAND),
            "alt_f4" => post_key(0x0C, true, K_CG_EVENT_FLAG_COMMAND) && post_key(0x0C, false, K_CG_EVENT_FLAG_COMMAND),
            "esc" | "escape" => post_key(0x35, true, 0) && post_key(0x35, false, 0),
            "enter" | "return" => post_key(0x24, true, 0) && post_key(0x24, false, 0),
            "lock" => post_key(0x0C, true, K_CG_EVENT_FLAG_CONTROL | K_CG_EVENT_FLAG_COMMAND)
                && post_key(0x0C, false, K_CG_EVENT_FLAG_CONTROL | K_CG_EVENT_FLAG_COMMAND),
            _ => false,
        }
    }

    pub fn move_to(nx: f64, ny: f64) -> bool {
        let b = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        let x = b.origin.x + nx.clamp(0.0, 1.0) * b.size.width;
        let y = b.origin.y + ny.clamp(0.0, 1.0) * b.size.height;
        post_mouse(K_CG_EVENT_MOUSE_MOVED, x, y, 0, 0)
    }

    pub fn click(nx: f64, ny: f64, btn: &str, clicks: u8) -> bool {
        let b = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        let x = b.origin.x + nx.clamp(0.0, 1.0) * b.size.width;
        let y = b.origin.y + ny.clamp(0.0, 1.0) * b.size.height;
        let (down_t, up_t, mb) = match btn {
            "right" => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP, 1),
            "middle" => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_EVENT_OTHER_MOUSE_UP, 2),
            _ => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP, 0),
        };
        let mut ok = true;
        for i in 1..=clicks.clamp(1, 3) {
            ok &= post_mouse(down_t, x, y, mb, i as i64);
            ok &= post_mouse(up_t, x, y, mb, i as i64);
        }
        ok
    }

    pub fn scroll(dy: i32) -> bool {
        unsafe {
            let ev = CGEventCreateScrollWheelEvent(std::ptr::null_mut(), 0, 1, dy.saturating_mul(10));
            if ev.is_null() {
                return false;
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
            true
        }
    }

    pub fn mouse_event(mon: &Value, msg: &Value) -> bool {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("");
        let nx = msg.get("x").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
        let ny = msg.get("y").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
        let btn = msg.get("b").and_then(|v| v.as_str()).unwrap_or("left");
        let mx = mon.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let my = mon.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let mw = mon.get("w").and_then(|v| v.as_f64()).unwrap_or(1440.0).max(1.0);
        let mh = mon.get("h").and_then(|v| v.as_f64()).unwrap_or(900.0).max(1.0);
        let x = mx + nx * mw;
        let y = my + ny * mh;
        let (down_t, up_t, mb) = match btn {
            "right" => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP, 1),
            "middle" => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_EVENT_OTHER_MOUSE_UP, 2),
            _ => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP, 0),
        };
        match action {
            "move" => post_mouse(K_CG_EVENT_MOUSE_MOVED, x, y, 0, 0),
            "down" => post_mouse(down_t, x, y, mb, 1),
            "up" => post_mouse(up_t, x, y, mb, 1),
            "click" => post_mouse(down_t, x, y, mb, 1) && post_mouse(up_t, x, y, mb, 1),
            "dblclick" => {
                post_mouse(down_t, x, y, mb, 1)
                    && post_mouse(up_t, x, y, mb, 1)
                    && post_mouse(down_t, x, y, mb, 2)
                    && post_mouse(up_t, x, y, mb, 2)
            }
            "wheel" => {
                let dy = msg.get("dy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                unsafe {
                    let ev = CGEventCreateScrollWheelEvent(std::ptr::null_mut(), 0, 1, dy / 12);
                    if ev.is_null() {
                        return false;
                    }
                    CGEventPost(K_CG_HID_EVENT_TAP, ev);
                    CFRelease(ev);
                    true
                }
            }
            _ => false,
        }
    }

    pub fn unicode_text(text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let down = CGEventCreateKeyboardEvent(std::ptr::null_mut(), 0, true);
            if down.is_null() {
                return false;
            }
            CGEventKeyboardSetUnicodeString(down, utf16.len(), utf16.as_ptr());
            CGEventPost(K_CG_HID_EVENT_TAP, down);
            CFRelease(down);
            let up = CGEventCreateKeyboardEvent(std::ptr::null_mut(), 0, false);
            if !up.is_null() {
                CGEventKeyboardSetUnicodeString(up, utf16.len(), utf16.as_ptr());
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(up);
            }
        }
        true
    }

    pub fn key_event(msg: &Value) -> bool {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("tap");
        let key_raw = msg.get("k").and_then(|v| v.as_str()).unwrap_or("");
        let mut flags = 0u64;
        if let Some(mods) = msg.get("mods").and_then(|v| v.as_array()) {
            for m in mods.iter().filter_map(|x| x.as_str()) {
                match m.to_ascii_lowercase().as_str() {
                    "shift" => flags |= K_CG_EVENT_FLAG_SHIFT,
                    "ctrl" | "control" => flags |= K_CG_EVENT_FLAG_COMMAND,
                    "alt" | "option" => flags |= K_CG_EVENT_FLAG_ALTERNATE,
                    "meta" | "win" | "os" | "command" => flags |= K_CG_EVENT_FLAG_COMMAND,
                    _ => {}
                }
            }
        }
        if flags == 0 && key_raw.chars().count() == 1 && (action == "tap" || action == "down") {
            let ch = key_raw.chars().next().unwrap();
            if !ch.is_control() && ch != ' ' {
                return unicode_text(key_raw);
            }
        }
        let Some(vk) = mac_vk(key_raw) else {
            return false;
        };
        match action {
            "down" => post_key(vk, true, flags),
            "up" => post_key(vk, false, flags),
            _ => post_key(vk, true, flags) && post_key(vk, false, flags),
        }
    }

    pub fn capture_monitor_jpeg(
        mon_x: i32,
        mon_y: i32,
        mon_w: u32,
        mon_h: u32,
        max_width: u32,
        jpeg_quality: u8,
        prev_sig: Option<u64>,
        force_encode: bool,
    ) -> Option<(u32, u32, u64, Option<Vec<u8>>)> {
        let tmp = std::env::temp_dir().join(format!("lb_ws_{}.jpg", std::process::id()));
        let rect = format!("{mon_x},{mon_y},{mon_w},{mon_h}");
        let status = Command::new("/usr/sbin/screencapture")
            .args(["-x", "-t", "jpg", "-R", &rect, tmp.to_str()?])
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        let raw = std::fs::read(&tmp).ok()?;
        let _ = std::fs::remove_file(&tmp);
        let mut sig = 0xcbf29ce484222325u64;
        for b in raw.iter().step_by(512) {
            sig ^= *b as u64;
            sig = sig.wrapping_mul(0x100000001b3);
        }
        let (tw, th) = if mon_w > max_width {
            let s = (max_width as f64) / (mon_w as f64);
            (
                (((mon_w as f64) * s).round() as u32 & !1).max(64),
                (((mon_h as f64) * s).round() as u32 & !1).max(64),
            )
        } else {
            ((mon_w & !1).max(64), (mon_h & !1).max(64))
        };
        if !force_encode && prev_sig == Some(sig) {
            return Some((tw, th, sig, None));
        }
        let img = image::load_from_memory(&raw).ok()?;
        let resized = if img.width() != tw || img.height() != th {
            img.resize_exact(tw, th, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let rgb = resized.to_rgb8();
        let mut out = Vec::with_capacity(96 * 1024);
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
            Cursor::new(&mut out),
            jpeg_quality.clamp(35, 95),
        );
        enc.write_image(rgb.as_raw(), tw, th, ExtendedColorType::Rgb8).ok()?;
        Some((tw, th, sig, Some(out)))
    }

    unsafe extern "C" fn mac_enum_monitors_cb(dst_buf: *mut u8, dst_cap: i32) -> i32 {
        if dst_buf.is_null() || dst_cap <= 0 {
            return 0;
        }
        let mons = enumerate_monitors();
        let Ok(bytes) = serde_json::to_vec(&mons) else {
            return 0;
        };
        if bytes.len() > dst_cap as usize {
            return 0;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_buf, bytes.len());
        bytes.len() as i32
    }

    unsafe extern "C" fn mac_input_cb(monitor_id: i32, json_ptr: *const u8, json_len: i32) {
        if json_ptr.is_null() || json_len <= 0 {
            return;
        }
        let slice = std::slice::from_raw_parts(json_ptr, json_len as usize);
        let Ok(val) = serde_json::from_slice::<Value>(slice) else {
            return;
        };
        let mons = enumerate_monitors();
        let mon = mons
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_i64()) == Some(monitor_id as i64))
            .or_else(|| mons.first());
        match val.get("t").and_then(|v| v.as_str()).unwrap_or("") {
            "mouse" => {
                if let Some(m) = mon {
                    mouse_event(m, &val);
                }
            }
            "key" => {
                key_event(&val);
            }
            "text" => {
                if let Some(s) = val.get("v").and_then(|v| v.as_str()) {
                    unicode_text(s);
                }
            }
            "hotkey" => {
                if let Some(hid) = val.get("id").and_then(|v| v.as_str()) {
                    hotkey(hid);
                }
            }
            _ => {}
        }
    }

    pub fn try_start_rtc_inproc(ctrl_port: u16, udp_port: u16) -> bool {
        let mut cands = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                cands.push(dir.join("../Frameworks/liblanbridge_sck.dylib"));
                cands.push(dir.join("liblanbridge_sck.dylib"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            cands.push(cwd.join("bin/liblanbridge_sck.dylib"));
        }
        let Some(dylib_path) = cands.into_iter().find(|p| p.is_file()) else {
            return false;
        };
        let Ok(c_path) = CString::new(dylib_path.to_string_lossy().as_bytes()) else {
            return false;
        };
        unsafe {
            let handle = dlopen(c_path.as_ptr(), RTLD_LAZY);
            if handle.is_null() {
                return false;
            }
            macro_rules! sym {
                ($name:expr, $ty:ty) => {{
                    let n = CString::new($name).unwrap();
                    let p = dlsym(handle, n.as_ptr());
                    if p.is_null() {
                        return false;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            let h264_start = sym!(
                "lb_h264_start",
                unsafe extern "C" fn(u32, i32, i32, i32, i32) -> i32
            );
            let h264_pop = sym!(
                "lb_h264_pop_packet",
                unsafe extern "C" fn(*mut u8, i32, i32) -> i32
            );
            let h264_req_idr = sym!("lb_h264_request_idr", unsafe extern "C" fn());
            let h264_stop = sym!("lb_h264_stop", unsafe extern "C" fn());
            let rc = lanbridge_rtc::lb_rtc_start_macos_inproc(
                ctrl_port,
                udp_port,
                h264_start,
                h264_pop,
                h264_req_idr,
                h264_stop,
                mac_enum_monitors_cb,
                mac_input_cb,
            );
            rc == 1
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_remote {
    use std::io::Cursor;
    use std::process::Command;

    use image::{ExtendedColorType, ImageEncoder};
    use serde_json::{json, Value};

    pub fn enumerate_monitors() -> Vec<Value> {
        if let Ok(out) = Command::new("xrandr").arg("--query").output() {
            if out.status.success() {
                let txt = String::from_utf8_lossy(&out.stdout);
                let mut mons = Vec::new();
                for line in txt.lines() {
                    if !line.contains(" connected ") {
                        continue;
                    }
                    let primary = line.contains(" primary ");
                    let name_prefix = line.split_whitespace().next().unwrap_or("Display");
                    for tok in line.split_whitespace() {
                        // Match geometry like 1920x1080+0+0
                        if let Some((wh, rest)) = tok.split_once('+') {
                            if let Some((ws, hs)) = wh.split_once('x') {
                                if let (Ok(w), Ok(h)) = (ws.parse::<u32>(), hs.parse::<u32>()) {
                                    let mut xy = rest.split('+');
                                    let x = xy.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                                    let y = xy.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                                    let idx = mons.len() as i32;
                                    mons.push(json!({
                                        "id": idx,
                                        "cg_display_id": 0,
                                        "name": format!("{name_prefix} ({w}×{h})"),
                                        "x": x,
                                        "y": y,
                                        "w": w,
                                        "h": h,
                                        "hz": 60,
                                        "primary": primary || idx == 0,
                                    }));
                                    break;
                                }
                            }
                        }
                    }
                }
                if !mons.is_empty() {
                    return mons;
                }
            }
        }
        vec![json!({
            "id": 0, "cg_display_id": 0, "name": "主屏 (1920×1080 · 60Hz)",
            "x": 0, "y": 0, "w": 1920, "h": 1080, "hz": 60, "primary": true
        })]
    }

    fn xdotool(args: &[&str]) -> bool {
        Command::new("xdotool")
            .args(args)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn x11_key(raw: &str) -> String {
        match raw.trim().to_ascii_lowercase().as_str() {
            "enter" | "return" => "Return".to_string(),
            "esc" | "escape" => "Escape".to_string(),
            "backspace" => "BackSpace".to_string(),
            "delete" | "del" => "Delete".to_string(),
            "tab" => "Tab".to_string(),
            " " | "space" => "space".to_string(),
            "arrowleft" | "left" => "Left".to_string(),
            "arrowright" | "right" => "Right".to_string(),
            "arrowup" | "up" => "Up".to_string(),
            "arrowdown" | "down" => "Down".to_string(),
            "home" => "Home".to_string(),
            "end" => "End".to_string(),
            "pageup" => "Prior".to_string(),
            "pagedown" => "Next".to_string(),
            "shift" => "Shift_L".to_string(),
            "ctrl" | "control" => "Control_L".to_string(),
            "alt" => "Alt_L".to_string(),
            "meta" | "win" | "os" => "Super_L".to_string(),
            other => other.to_string(),
        }
    }

    pub fn hotkey(id: &str) -> bool {
        let combo = match id.trim().to_ascii_lowercase().as_str() {
            "ctrl_c" => "ctrl+c",
            "ctrl_v" => "ctrl+v",
            "ctrl_x" => "ctrl+x",
            "ctrl_z" => "ctrl+z",
            "ctrl_a" => "ctrl+a",
            "alt_tab" => "alt+Tab",
            "win" => "Super_L",
            "alt_f4" => "alt+F4",
            "esc" | "escape" => "Escape",
            "enter" | "return" => "Return",
            _ => return false,
        };
        xdotool(&["key", combo])
    }

    pub fn move_to(nx: f64, ny: f64) -> bool {
        let mons = enumerate_monitors();
        let m = &mons[0];
        let x = m["x"].as_f64().unwrap_or(0.0) + nx.clamp(0.0, 1.0) * m["w"].as_f64().unwrap_or(1920.0);
        let y = m["y"].as_f64().unwrap_or(0.0) + ny.clamp(0.0, 1.0) * m["h"].as_f64().unwrap_or(1080.0);
        xdotool(&["mousemove", &format!("{}", x.round() as i32), &format!("{}", y.round() as i32)])
    }

    pub fn click(nx: f64, ny: f64, btn: &str, clicks: u8) -> bool {
        let b = match btn { "right" => "3", "middle" => "2", _ => "1" };
        move_to(nx, ny) && xdotool(&["click", "--repeat", &format!("{}", clicks.clamp(1, 3)), b])
    }

    pub fn scroll(dy: i32) -> bool {
        let btn = if dy >= 0 { "4" } else { "5" };
        xdotool(&["click", "--repeat", &format!("{}", dy.unsigned_abs().max(1)), btn])
    }

    pub fn mouse_event(mon: &Value, msg: &Value) -> bool {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("");
        let nx = msg.get("x").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
        let ny = msg.get("y").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0.0, 1.0);
        let btn = match msg.get("b").and_then(|v| v.as_str()).unwrap_or("left") {
            "right" => "3",
            "middle" => "2",
            _ => "1",
        };
        let x = (mon.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) + nx * mon.get("w").and_then(|v| v.as_f64()).unwrap_or(1920.0)).round() as i32;
        let y = (mon.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) + ny * mon.get("h").and_then(|v| v.as_f64()).unwrap_or(1080.0)).round() as i32;
        let xs = x.to_string();
        let ys = y.to_string();
        match action {
            "move" => xdotool(&["mousemove", &xs, &ys]),
            "down" => xdotool(&["mousemove", &xs, &ys, "mousedown", btn]),
            "up" => xdotool(&["mousemove", &xs, &ys, "mouseup", btn]),
            "click" => xdotool(&["mousemove", &xs, &ys, "click", btn]),
            "dblclick" => xdotool(&["mousemove", &xs, &ys, "click", "--repeat", "2", btn]),
            "wheel" => {
                let dy = msg.get("dy").and_then(|v| v.as_i64()).unwrap_or(0);
                let b = if dy >= 0 { "4" } else { "5" };
                xdotool(&["mousemove", &xs, &ys, "click", b])
            }
            _ => false,
        }
    }

    pub fn unicode_text(text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        xdotool(&["type", "--clearmodifiers", "--delay", "0", text])
    }

    pub fn key_event(msg: &Value) -> bool {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("tap");
        let raw_k = msg.get("k").and_then(|v| v.as_str()).unwrap_or("");
        let mut parts = Vec::new();
        if let Some(mods) = msg.get("mods").and_then(|v| v.as_array()) {
            for m in mods.iter().filter_map(|x| x.as_str()) {
                parts.push(match m.to_ascii_lowercase().as_str() {
                    "shift" => "shift",
                    "ctrl" | "control" => "ctrl",
                    "alt" => "alt",
                    "meta" | "win" | "os" => "super",
                    _ => continue,
                });
            }
        }
        let key_name = x11_key(raw_k);
        let combo = if parts.is_empty() {
            key_name
        } else {
            format!("{}+{}", parts.join("+"), key_name)
        };
        match action {
            "down" => xdotool(&["keydown", &combo]),
            "up" => xdotool(&["keyup", &combo]),
            _ => xdotool(&["key", &combo]),
        }
    }

    pub fn capture_monitor_jpeg(
        mon_x: i32,
        mon_y: i32,
        mon_w: u32,
        mon_h: u32,
        max_width: u32,
        jpeg_quality: u8,
        prev_sig: Option<u64>,
        force_encode: bool,
    ) -> Option<(u32, u32, u64, Option<Vec<u8>>)> {
        let tmp = std::env::temp_dir().join(format!("lb_ws_{}.png", std::process::id()));
        let tmp_str = tmp.to_str()?;
        let crop = format!("{mon_w}x{mon_h}+{mon_x}+{mon_y}");
        let geom = format!("{mon_x},{mon_y} {mon_w}x{mon_h}");
        let ok = Command::new("import")
            .args(["-window", "root", "-crop", &crop, tmp_str])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            || Command::new("scrot")
                .args(["-o", "-z", tmp_str])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            || Command::new("grim")
                .args(["-g", &geom, tmp_str])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        if !ok {
            return None;
        }
        let raw = std::fs::read(&tmp).ok()?;
        let _ = std::fs::remove_file(&tmp);
        let mut sig = 0xcbf29ce484222325u64;
        for b in raw.iter().step_by(512) {
            sig ^= *b as u64;
            sig = sig.wrapping_mul(0x100000001b3);
        }
        let (tw, th) = if mon_w > max_width {
            let s = (max_width as f64) / (mon_w as f64);
            (
                (((mon_w as f64) * s).round() as u32 & !1).max(64),
                (((mon_h as f64) * s).round() as u32 & !1).max(64),
            )
        } else {
            ((mon_w & !1).max(64), (mon_h & !1).max(64))
        };
        if !force_encode && prev_sig == Some(sig) {
            return Some((tw, th, sig, None));
        }
        let img = image::load_from_memory(&raw).ok()?;
        let resized = if img.width() != tw || img.height() != th {
            img.resize_exact(tw, th, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let rgb = resized.to_rgb8();
        let mut out = Vec::with_capacity(96 * 1024);
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
            Cursor::new(&mut out),
            jpeg_quality.clamp(35, 95),
        );
        enc.write_image(rgb.as_raw(), tw, th, ExtendedColorType::Rgb8).ok()?;
        Some((tw, th, sig, Some(out)))
    }
}

fn inject_platform_hotkey(hotkey_id: &str) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::hotkey(hotkey_id);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_remote::hotkey(hotkey_id);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::hotkey(hotkey_id);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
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
    #[cfg(target_os = "macos")]
    {
        return macos_remote::click(nx, ny, button, clicks);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::click(nx, ny, button, clicks);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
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
    #[cfg(target_os = "macos")]
    {
        return macos_remote::move_to(nx, ny);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::move_to(nx, ny);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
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
    #[cfg(target_os = "macos")]
    {
        return macos_remote::scroll(dy);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::scroll(dy);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = dy;
        false
    }
}

fn inject_platform_mouse_event(mon: &Value, msg: &Value) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::mouse_event(mon, msg);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_remote::mouse_event(mon, msg);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::mouse_event(mon, msg);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (mon, msg);
        false
    }
}

fn inject_platform_key_event(msg: &Value) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::key_event(msg);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_remote::key_event(msg);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::key_event(msg);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = msg;
        false
    }
}

fn inject_platform_unicode_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::unicode_text(text);
    }
    #[cfg(target_os = "macos")]
    {
        return macos_remote::unicode_text(text);
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::unicode_text(text);
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = text;
        false
    }
}

fn capture_platform_monitor_jpeg(
    mon_x: i32,
    mon_y: i32,
    mon_w: u32,
    mon_h: u32,
    max_width: u32,
    jpeg_quality: u8,
    prev_sig: Option<u64>,
    force_encode: bool,
) -> Option<(u32, u32, u64, Option<Vec<u8>>)> {
    #[cfg(windows)]
    {
        return win_os_input::capture_monitor_jpeg(
            mon_x,
            mon_y,
            mon_w,
            mon_h,
            max_width,
            jpeg_quality,
            prev_sig,
            force_encode,
        );
    }
    #[cfg(target_os = "macos")]
    {
        return macos_remote::capture_monitor_jpeg(
            mon_x,
            mon_y,
            mon_w,
            mon_h,
            max_width,
            jpeg_quality,
            prev_sig,
            force_encode,
        );
    }
    #[cfg(target_os = "linux")]
    {
        return linux_remote::capture_monitor_jpeg(
            mon_x,
            mon_y,
            mon_w,
            mon_h,
            max_width,
            jpeg_quality,
            prev_sig,
            force_encode,
        );
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (mon_x, mon_y, mon_w, mon_h, max_width, jpeg_quality, prev_sig, force_encode);
        None
    }
}
