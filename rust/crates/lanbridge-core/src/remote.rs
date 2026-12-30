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
        let mut health = self.rtc_health().await;
        if health.is_none() && self.rtc_started.load(Ordering::Relaxed) {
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

fn inject_platform_mouse_event(mon: &Value, msg: &Value) -> bool {
    #[cfg(windows)]
    {
        return win_os_input::mouse_event(mon, msg);
    }
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
    {
        let _ = (mon_x, mon_y, mon_w, mon_h, max_width, jpeg_quality, prev_sig, force_encode);
        None
    }
}
