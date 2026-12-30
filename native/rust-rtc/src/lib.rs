mod capture;
#[cfg(windows)]
mod wgc_capture;
mod encoder;
mod input;
#[cfg(not(windows))]
mod mac_bridge;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use capture::MonitorDescriptor;
#[cfg(windows)]
use capture::{enumerate_monitors, DxgiNv12Capturer};
#[cfg(windows)]
use wgc_capture::WgcNv12Capturer;

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureMode {
    Auto,
    Wgc,
    Dxgi,
}

#[cfg(windows)]
impl CaptureMode {
    fn from_env() -> Self {
        match std::env::var("LANBRIDGE_CAPTURE_BACKEND")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "dxgi" => Self::Dxgi,
            "wgc" | "dwm" => Self::Wgc,
            _ => Self::Auto,
        }
    }
}

#[cfg(windows)]
enum ScreenCapturer {
    Wgc(WgcNv12Capturer),
    Dxgi(DxgiNv12Capturer),
}

#[cfg(windows)]
impl ScreenCapturer {
    fn new(mode: CaptureMode, mon: MonitorDescriptor, out_w: u32, out_h: u32, force_dxgi: bool) -> Result<Self, String> {
        let try_wgc = !force_dxgi && matches!(mode, CaptureMode::Auto | CaptureMode::Wgc);
        if try_wgc {
            match WgcNv12Capturer::new(mon.clone(), out_w, out_h) {
                Ok(cap) => {
                    eprintln!(
                        "[lanbridge-rtc] capture backend active: wgc ({}x{} -> {}x{} @ {}Hz)",
                        mon.w, mon.h, out_w, out_h, mon.hz
                    );
                    return Ok(Self::Wgc(cap));
                }
                Err(e) => {
                    eprintln!("[lanbridge-rtc] WGC init failed: {e}");
                    if mode == CaptureMode::Wgc {
                        return Err(e);
                    }
                    eprintln!("[lanbridge-rtc] falling back to DXGI Desktop Duplication");
                }
            }
        }
        let cap = DxgiNv12Capturer::new(mon.clone(), out_w, out_h)?;
        eprintln!(
            "[lanbridge-rtc] capture backend active: dxgi ({}x{} -> {}x{} @ {}Hz)",
            mon.w, mon.h, out_w, out_h, mon.hz
        );
        Ok(Self::Dxgi(cap))
    }

    fn backend_name(&self) -> &'static str {
        match self {
            Self::Wgc(_) => "wgc",
            Self::Dxgi(_) => "dxgi",
        }
    }

    fn mon(&self) -> &MonitorDescriptor {
        match self {
            Self::Wgc(c) => &c.mon,
            Self::Dxgi(c) => &c.mon,
        }
    }

    fn out_w(&self) -> u32 {
        match self {
            Self::Wgc(c) => c.out_w,
            Self::Dxgi(c) => c.out_w,
        }
    }

    fn out_h(&self) -> u32 {
        match self {
            Self::Wgc(c) => c.out_h,
            Self::Dxgi(c) => c.out_h,
        }
    }

    fn resize_output(&mut self, out_w: u32, out_h: u32) -> Result<(), String> {
        match self {
            Self::Wgc(c) => c.resize_output(out_w, out_h),
            Self::Dxgi(c) => c.resize_output(out_w, out_h),
        }
    }

    fn capture_nv12(&mut self, timeout_ms: u32, out_buf: &mut Vec<u8>) -> Result<bool, String> {
        match self {
            Self::Wgc(c) => c.capture_nv12(timeout_ms, out_buf),
            Self::Dxgi(c) => c.capture_nv12(timeout_ms, out_buf),
        }
    }
}
#[cfg(windows)]
use encoder::MfH264Encoder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice::mdns::MulticastDnsMode;
use webrtc::ice::network_type::NetworkType;
use webrtc::ice::udp_network::{EphemeralUDP, UDPNetwork};
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType};
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QualityTier {
    Smooth,
    Hd,
    Original,
}

impl QualityTier {
    fn from_name(s: &str) -> Self {
        match s {
            "smooth" => Self::Smooth,
            "original" => Self::Original,
            _ => Self::Hd,
        }
    }

    fn as_name(&self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::Hd => "hd",
            Self::Original => "original",
        }
    }

    fn target_params(&self, src_w: u32, src_h: u32, monitor_hz: u32, client_max_fps: u32) -> (u32, u32, u32, u32) {
        let (max_w, base_bitrate) = match self {
            Self::Smooth => (1280u32, 2_800_000u32),
            Self::Hd => (1920u32, 6_000_000u32),
            Self::Original => (2560u32, 12_000_000u32),
        };
        let (ow, oh) = if src_w > max_w {
            let scale = (max_w as f64) / (src_w as f64);
            let w = (((src_w as f64) * scale).round() as u32 & !1).max(64);
            let h = (((src_h as f64) * scale).round() as u32 & !1).max(64);
            (w, h)
        } else {
            ((src_w & !1).max(64), (src_h & !1).max(64))
        };

        // Match physical display refresh rate up to client display ceiling and H.264 Level 5.2 macroblock ceiling
        let host_hz = monitor_hz.clamp(30, 240);
        let client_cap = client_max_fps.clamp(30, 240);
        let mb_per_frame = ((ow + 15) / 16) * ((oh + 15) / 16);
        let level52_max_fps = (2_073_600u32 / mb_per_frame.max(1)).clamp(30, 240);
        let fps = host_hz.min(client_cap).min(level52_max_fps);

        let bitrate = if fps > 60 {
            let scaled = (base_bitrate as f64) * ((fps as f64) / 60.0).powf(0.65);
            (scaled.round() as u32).min(32_000_000)
        } else {
            base_bitrate
        };
        (ow, oh, bitrate, fps)
    }
}

struct PeerEntry {
    pc: Arc<webrtc::peer_connection::RTCPeerConnection>,
    counted: Arc<AtomicBool>,
    last_seen: Arc<Mutex<Instant>>,
}

struct EngineContext {
    video_track: Arc<TrackLocalStaticSample>,
    webrtc_api: webrtc::api::API,
    peers: Mutex<HashMap<u64, PeerEntry>>,
    next_peer_id: AtomicU64,
    active_peers: AtomicU32,
    monitor_id: AtomicI32,
    quality_code: AtomicU32, // 0 = smooth, 1 = hd, 2 = original
    client_max_fps: AtomicU32,
    force_idr: AtomicBool,
    reconfig_needed: AtomicBool,
    monitors: RwLock<Vec<MonitorDescriptor>>,
    capture_backend: RwLock<String>,
}

impl EngineContext {
    fn current_quality(&self) -> QualityTier {
        match self.quality_code.load(Ordering::Relaxed) {
            0 => QualityTier::Smooth,
            2 => QualityTier::Original,
            _ => QualityTier::Hd,
        }
    }

    fn set_quality(&self, tier: QualityTier) {
        let code = match tier {
            QualityTier::Smooth => 0,
            QualityTier::Hd => 1,
            QualityTier::Original => 2,
        };
        if self.quality_code.swap(code, Ordering::Relaxed) != code {
            self.reconfig_needed.store(true, Ordering::Release);
            self.force_idr.store(true, Ordering::Release);
        }
    }

    fn release_peer(&self, peer_id: u64, counted: &AtomicBool) -> Option<Arc<webrtc::peer_connection::RTCPeerConnection>> {
        if counted.swap(false, Ordering::AcqRel) {
            self.active_peers.fetch_sub(1, Ordering::AcqRel);
        }
        self.peers.lock().unwrap().remove(&peer_id).map(|e| e.pc)
    }

    fn active_monitor(&self) -> MonitorDescriptor {
        let mid = self.monitor_id.load(Ordering::Relaxed);
        let guard = self.monitors.read().unwrap();
        guard
            .iter()
            .find(|m| m.id == mid)
            .cloned()
            .or_else(|| guard.first().cloned())
            .unwrap_or(MonitorDescriptor {
                id: 0,
                cg_display_id: 0,
                name: "主屏".into(),
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                hz: 60,
                primary: true,
                adapter_idx: 0,
                output_idx: 0,
            })
    }
}

fn query_host_monitors() -> Vec<MonitorDescriptor> {
    #[cfg(windows)]
    {
        enumerate_monitors()
    }
    #[cfg(not(windows))]
    {
        mac_bridge::enumerate_monitors_via_host()
    }
}

#[derive(Deserialize)]
struct OfferPayload {
    sdp: String,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    monitor: Option<i32>,
    #[serde(default)]
    max_fps: Option<u32>,
}

#[derive(Serialize)]
struct AnswerPayload {
    ok: bool,
    sdp: String,
    monitors: Vec<MonitorDescriptor>,
    active_monitor: i32,
    screen_w: u32,
    screen_h: u32,
    target_fps: u32,
    quality: String,
}

#[cfg(windows)]
fn spawn_media_worker(ctx: Arc<EngineContext>, rt_handle: tokio::runtime::Handle) {
    // Keep network backpressure away from the DXGI capture and MFT thread. A
    // small bounded queue intentionally drops the newest frame when the sender
    // is congested instead of allowing latency to accumulate.
    let (sample_tx, mut sample_rx) = tokio::sync::mpsc::channel::<Sample>(4);
    let track_writer = Arc::clone(&ctx.video_track);
    rt_handle.spawn(async move {
        while let Some(sample) = sample_rx.recv().await {
            let _ = track_writer.write_sample(&sample).await;
        }
    });

    std::thread::Builder::new()
        .name("lanbridge-dxgi-h264".into())
        .spawn(move || {
            #[cfg(windows)]
            unsafe {
                let _ = windows::Win32::Media::timeBeginPeriod(1);
            }

            let capture_mode = CaptureMode::from_env();
            let mut capturer: Option<ScreenCapturer> = None;
            let mut encoder: Option<MfH264Encoder> = None;
            let mut last_req_fps = 60u32;
            let mut nv12_buf = Vec::new();
            let mut last_mon_scan = Instant::now();
            let mut next_deadline = Instant::now();
            let mut wgc_fallback_until: Option<Instant> = None;
            let mut wgc_err_streak = 0u32;

            loop {
                if ctx.active_peers.load(Ordering::Acquire) == 0 {
                    // Zero idle overhead when nobody is watching
                    capturer = None;
                    encoder = None;
                    wgc_fallback_until = None;
                    wgc_err_streak = 0;
                    std::thread::sleep(Duration::from_millis(60));
                    next_deadline = Instant::now();
                    continue;
                }

                if last_mon_scan.elapsed() > Duration::from_secs(5) {
                    let fresh = enumerate_monitors();
                    if !fresh.is_empty() {
                        *ctx.monitors.write().unwrap() = fresh;
                    }
                    last_mon_scan = Instant::now();
                }

                let mon = ctx.active_monitor();
                let tier = ctx.current_quality();
                let client_cap = ctx.client_max_fps.load(Ordering::Relaxed);
                let (out_w, out_h, bitrate, req_fps) =
                    tier.target_params(mon.w, mon.h, mon.hz, client_cap);

                let reconfig = ctx.reconfig_needed.swap(false, Ordering::AcqRel);
                let mon_changed = capturer.as_ref().map_or(true, |c| {
                    let cm = c.mon();
                    cm.id != mon.id || cm.w != mon.w || cm.h != mon.h || cm.hz != mon.hz
                });
                let size_changed = capturer
                    .as_ref()
                    .map_or(true, |c| c.out_w() != out_w || c.out_h() != out_h);
                let fps_changed = last_req_fps != req_fps;

                if mon_changed {
                    capturer = None;
                    encoder = None;
                    let force_dxgi = wgc_fallback_until
                        .map_or(false, |until| Instant::now() < until);
                    if !force_dxgi {
                        wgc_fallback_until = None;
                    }
                    match (
                        ScreenCapturer::new(capture_mode, mon.clone(), out_w, out_h, force_dxgi),
                        MfH264Encoder::new(out_w, out_h, req_fps, bitrate),
                    ) {
                        (Ok(cap), Ok(enc)) => {
                            last_req_fps = req_fps;
                            *ctx.capture_backend.write().unwrap() = cap.backend_name().to_string();
                            capturer = Some(cap);
                            encoder = Some(enc);
                            ctx.force_idr.store(true, Ordering::Release);
                            let now_init = Instant::now();
                            next_deadline = now_init;
                        }
                        (cap_res, enc_res) => {
                            if let Err(e) = cap_res {
                                eprintln!("[lanbridge-rtc] ScreenCapturer::new error: {e}");
                            }
                            if let Err(e) = enc_res {
                                eprintln!("[lanbridge-rtc] MfH264Encoder::new error: {e}");
                            }
                            std::thread::sleep(Duration::from_millis(200));
                            next_deadline = Instant::now();
                            continue;
                        }
                    }
                } else if reconfig || size_changed || fps_changed || encoder.is_none() {
                    if let Some(cap) = capturer.as_mut() {
                        if let Err(e) = cap.resize_output(out_w, out_h) {
                            eprintln!("[lanbridge-rtc] resize_output error: {e}");
                            capturer = None;
                            encoder = None;
                            continue;
                        }
                    }
                    match MfH264Encoder::new(out_w, out_h, req_fps, bitrate) {
                        Ok(enc) => {
                            last_req_fps = req_fps;
                            encoder = Some(enc);
                            ctx.force_idr.store(true, Ordering::Release);
                            let now_init = Instant::now();
                            next_deadline = now_init;
                        }
                        Err(e) => {
                            eprintln!("[lanbridge-rtc] MfH264Encoder::new resize error: {e}");
                            encoder = None;
                            std::thread::sleep(Duration::from_millis(150));
                            continue;
                        }
                    }
                }

                let eff_fps = encoder.as_ref().map(|e| e.actual_fps).unwrap_or(req_fps).max(15);
                let frame_budget = Duration::from_nanos(1_000_000_000 / (eff_fps as u64));

                let cap = capturer.as_mut().unwrap();
                let enc = encoder.as_mut().unwrap();

                match cap.capture_nv12(16, &mut nv12_buf) {
                    Ok(true) => {
                        wgc_err_streak = 0;
                        let force_key = ctx.force_idr.swap(false, Ordering::AcqRel);
                        if let Ok(nal_packets) = enc.encode_nv12(&nv12_buf, force_key) {
                            for packet in nal_packets {
                                if sample_tx
                                    .try_send(Sample {
                                        data: packet,
                                        duration: frame_budget,
                                        ..Default::default()
                                    })
                                    .is_err()
                                {
                                    // A full queue means the network is behind.
                                    // Drop this frame and keep the newest capture
                                    // moving so input latency stays bounded.
                                    break;
                                }
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let was_wgc = cap.backend_name() == "wgc";
                        let is_res_change = e.contains("content size changed");
                        eprintln!("[lanbridge-rtc] capture error ({}), rebuilding pipeline: {e}", cap.backend_name());
                        if was_wgc && !is_res_change && capture_mode == CaptureMode::Auto {
                            wgc_err_streak += 1;
                            if wgc_err_streak >= 3 {
                                eprintln!("[lanbridge-rtc] persistent WGC error, falling back to DXGI for 30s");
                                wgc_fallback_until = Some(Instant::now() + Duration::from_secs(30));
                                wgc_err_streak = 0;
                            }
                        }
                        let fresh = enumerate_monitors();
                        if !fresh.is_empty() {
                            *ctx.monitors.write().unwrap() = fresh;
                        }
                        last_mon_scan = Instant::now();
                        capturer = None;
                        encoder = None;
                        std::thread::sleep(Duration::from_millis(60));
                        next_deadline = Instant::now();
                        continue;
                    }
                }

                // Drift-free 60.0 Hz deadline pacing with 1ms Windows scheduler quantum
                next_deadline += frame_budget;
                let now = Instant::now();
                if next_deadline > now {
                    let rem = next_deadline - now;
                    if rem > Duration::from_micros(1500) {
                        std::thread::sleep(rem - Duration::from_micros(1000));
                    }
                    while Instant::now() < next_deadline {
                        std::hint::spin_loop();
                    }
                } else if now >= next_deadline {
                    // Do not run a burst of catch-up captures after a slow frame.
                    // Resetting the deadline keeps cadence and latency stable.
                    next_deadline = now;
                }
            }
        })
        .expect("Failed to spawn DXGI H.264 media worker");
}

#[cfg(not(windows))]
fn spawn_media_worker(ctx: Arc<EngineContext>, rt_handle: tokio::runtime::Handle) {
    // Keep VideoToolbox capture/encoding independent from network backpressure
    // just like the Windows DXGI path.
    let (sample_tx, mut sample_rx) = tokio::sync::mpsc::channel::<Sample>(4);
    let track_writer = Arc::clone(&ctx.video_track);
    rt_handle.spawn(async move {
        while let Some(sample) = sample_rx.recv().await {
            let _ = track_writer.write_sample(&sample).await;
        }
    });

    std::thread::Builder::new()
        .name("lanbridge-mac-vt-h264".into())
        .spawn(move || {
            let mut pkt_buf = vec![0u8; 2 * 1024 * 1024];
            let mut stream_running = false;
            let mut last_mon_scan = Instant::now();

            loop {
                let Some(cb) = mac_bridge::get_callbacks() else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };

                if ctx.active_peers.load(Ordering::Acquire) == 0 {
                    if stream_running {
                        unsafe { (cb.h264_stop)() };
                        stream_running = false;
                    }
                    std::thread::sleep(Duration::from_millis(60));
                    continue;
                }

                if last_mon_scan.elapsed() > Duration::from_secs(5) {
                    let fresh = query_host_monitors();
                    if !fresh.is_empty() {
                        *ctx.monitors.write().unwrap() = fresh;
                    }
                    last_mon_scan = Instant::now();
                }

                let mon = ctx.active_monitor();
                let tier = ctx.current_quality();
                let client_cap = ctx.client_max_fps.load(Ordering::Relaxed);
                let (out_w, out_h, bitrate, fps) =
                    tier.target_params(mon.w, mon.h, mon.hz, client_cap);
                let frame_budget = Duration::from_nanos(1_000_000_000 / (fps as u64));

                let _ = ctx.reconfig_needed.swap(false, Ordering::AcqRel);
                let started = unsafe {
                    (cb.h264_start)(
                        mon.cg_display_id,
                        out_w as i32,
                        out_h as i32,
                        fps as i32,
                        bitrate as i32,
                    )
                };
                if started != 1 {
                    stream_running = false;
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                stream_running = true;

                if ctx.force_idr.swap(false, Ordering::AcqRel) {
                    unsafe { (cb.h264_req_idr)() };
                }

                let n = unsafe { (cb.h264_pop)(pkt_buf.as_mut_ptr(), pkt_buf.len() as i32, 35) };
                if n > 0 && (n as usize) <= pkt_buf.len() {
                    let sample_bytes = bytes::Bytes::copy_from_slice(&pkt_buf[..n as usize]);
                    let _ = sample_tx.try_send(Sample {
                        data: sample_bytes,
                        duration: frame_budget,
                        ..Default::default()
                    });
                } else if n < 0 {
                    stream_running = false;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .expect("Failed to spawn macOS VideoToolbox H.264 media worker");
}

fn wire_data_channel(ctx: Arc<EngineContext>, dc: Arc<RTCDataChannel>, last_seen: Arc<Mutex<Instant>>) {
    let dc_reply = dc.clone();
    dc.on_message(Box::new(move |msg: DataChannelMessage| {
        *last_seen.lock().unwrap() = Instant::now();
        let ctx_inner = ctx.clone();
        let dc_out = dc_reply.clone();
        Box::pin(async move {
            let Ok(text) = std::str::from_utf8(&msg.data) else {
                return;
            };
            let Ok(val) = serde_json::from_str::<Value>(text) else {
                return;
            };
            let Some(mtype) = val.get("t").and_then(|v| v.as_str()) else {
                return;
            };

            match mtype {
                "mouse" | "key" | "text" | "hotkey" => {
                    #[cfg(windows)]
                    {
                        match mtype {
                            "mouse" => {
                                let mon = ctx_inner.active_monitor();
                                input::inject_mouse(&mon, &val);
                            }
                            "key" => input::inject_key(&val),
                            "text" => {
                                if let Some(s) = val.get("v").and_then(|v| v.as_str()) {
                                    input::inject_text(s);
                                }
                            }
                            "hotkey" => {
                                if let Some(hid) = val.get("id").and_then(|v| v.as_str()) {
                                    input::inject_hotkey(hid);
                                }
                            }
                            _ => {}
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        let mid = ctx_inner.monitor_id.load(Ordering::Relaxed);
                        mac_bridge::forward_input_to_host(mid, &msg.data);
                    }
                }
                "ping" => {
                    let pong = json!({
                        "type": "pong",
                        "ts": val.get("ts").cloned().unwrap_or(Value::Null)
                    });
                    let _ = dc_out.send_text(pong.to_string()).await;
                }
                "keyframe" => {
                    ctx_inner.force_idr.store(true, Ordering::Release);
                }
                "cfg" => {
                    if let Some(mid) = val.get("monitor").and_then(|v| v.as_i64()) {
                        let prev = ctx_inner.monitor_id.swap(mid as i32, Ordering::Relaxed);
                        if prev != mid as i32 {
                            ctx_inner.reconfig_needed.store(true, Ordering::Release);
                        }
                    }
                    if let Some(q_str) = val.get("quality").and_then(|v| v.as_str()) {
                        ctx_inner.set_quality(QualityTier::from_name(q_str));
                    }
                    if let Some(mfps) = val.get("max_fps").and_then(|v| v.as_u64()) {
                        let clamped = (mfps as u32).clamp(30, 240);
                        let prev_f = ctx_inner.client_max_fps.swap(clamped, Ordering::Relaxed);
                        if prev_f != clamped {
                            ctx_inner.reconfig_needed.store(true, Ordering::Release);
                            ctx_inner.force_idr.store(true, Ordering::Release);
                        }
                    }
                    let mons = query_host_monitors();
                    if !mons.is_empty() {
                        *ctx_inner.monitors.write().unwrap() = mons.clone();
                    }
                    let active = ctx_inner.active_monitor();
                    let tier = ctx_inner.current_quality();
                    let (_, _, _, target_fps) = tier.target_params(
                        active.w,
                        active.h,
                        active.hz,
                        ctx_inner.client_max_fps.load(Ordering::Relaxed),
                    );
                    let hello = json!({
                        "type": "hello",
                        "monitors": *ctx_inner.monitors.read().unwrap(),
                        "active_monitor": active.id,
                        "screen_w": active.w,
                        "screen_h": active.h,
                        "target_fps": target_fps,
                        "quality": tier.as_name(),
                    });
                    let _ = dc_out.send_text(hello.to_string()).await;
                }
                _ => {}
            }
        })
    }));
}

async fn health_handler(State(ctx): State<Arc<EngineContext>>) -> Json<Value> {
    let mons = ctx.monitors.read().unwrap().clone();
    let backend = ctx.capture_backend.read().unwrap().clone();
    Json(json!({
        "ok": true,
        "engine": "rust-dxgi-h264-webrtc",
        "capture_backend": backend,
        "active_peers": ctx.active_peers.load(Ordering::Relaxed),
        "monitors": mons,
    }))
}

async fn offer_handler(
    State(ctx): State<Arc<EngineContext>>,
    Json(req): Json<OfferPayload>,
) -> Result<Json<AnswerPayload>, (axum::http::StatusCode, String)> {
    if let Some(ref q) = req.quality {
        ctx.set_quality(QualityTier::from_name(q));
    }
    if let Some(mfps) = req.max_fps {
        let clamped = mfps.clamp(30, 240);
        let prev_f = ctx.client_max_fps.swap(clamped, Ordering::Relaxed);
        if prev_f != clamped {
            ctx.reconfig_needed.store(true, Ordering::Release);
            ctx.force_idr.store(true, Ordering::Release);
        }
    }
    if let Some(mid) = req.monitor {
        let prev = ctx.monitor_id.swap(mid, Ordering::Relaxed);
        if prev != mid {
            ctx.reconfig_needed.store(true, Ordering::Release);
        }
    }

    let fresh_mons = query_host_monitors();
    if !fresh_mons.is_empty() {
        *ctx.monitors.write().unwrap() = fresh_mons;
    }

    let pc = Arc::new(
        ctx.webrtc_api
            .new_peer_connection(RTCConfiguration::default())
            .await
            .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    );

    let rtp_sender = pc
        .add_track(Arc::clone(&ctx.video_track) as Arc<dyn TrackLocal + Send + Sync>)
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Drain incoming RTCP packets; whenever client sends PLI/FIR after wireless packet loss, emit instant IDR!
    let ctx_rtcp = ctx.clone();
    tokio::spawn(async move {
        let mut rtcp_buf = vec![0u8; 1500];
        while let Ok((packets, _)) = rtp_sender.read(&mut rtcp_buf).await {
            for pkt in packets {
                let dbg_name = format!("{:?}", pkt);
                if dbg_name.contains("PictureLossIndication") || dbg_name.contains("FullIntraRequest") {
                    ctx_rtcp.force_idr.store(true, Ordering::Release);
                }
            }
        }
    });

    let peer_id = ctx.next_peer_id.fetch_add(1, Ordering::Relaxed);
    let counted = Arc::new(AtomicBool::new(true));
    let last_seen = Arc::new(Mutex::new(Instant::now()));
    ctx.peers.lock().unwrap().insert(
        peer_id,
        PeerEntry {
            pc: Arc::clone(&pc),
            counted: Arc::clone(&counted),
            last_seen: Arc::clone(&last_seen),
        },
    );
    ctx.active_peers.fetch_add(1, Ordering::AcqRel);
    ctx.force_idr.store(true, Ordering::Release);

    let ctx_dc = ctx.clone();
    let counted_dc = counted.clone();
    let seen_dc = last_seen.clone();
    pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
        *seen_dc.lock().unwrap() = Instant::now();
        if dc.label() == "reliable" {
            let ctx_close = ctx_dc.clone();
            let counted_close = counted_dc.clone();
            dc.on_close(Box::new(move || {
                let ctx_c = ctx_close.clone();
                let counted_c = counted_close.clone();
                Box::pin(async move {
                    if let Some(old_pc) = ctx_c.release_peer(peer_id, &counted_c) {
                        let _ = old_pc.close().await;
                    }
                })
            }));
        }
        wire_data_channel(ctx_dc.clone(), dc, seen_dc.clone());
        Box::pin(async {})
    }));

    let ctx_state = ctx.clone();
    pc.on_peer_connection_state_change(Box::new(move |s: RTCPeerConnectionState| {
        let ctx_s = ctx_state.clone();
        let counted_s = counted.clone();
        Box::pin(async move {
            match s {
                RTCPeerConnectionState::Connected => {
                    ctx_s.force_idr.store(true, Ordering::Release);
                }
                RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                    if let Some(old_pc) = ctx_s.release_peer(peer_id, &counted_s) {
                        let _ = old_pc.close().await;
                    }
                }
                RTCPeerConnectionState::Disconnected => {
                    // Grace period of 4s for transient Wi-Fi / 5G Tailscale roam before closing
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let should_close = {
                        let guard = ctx_s.peers.lock().unwrap();
                        guard
                            .get(&peer_id)
                            .map(|e| e.pc.connection_state() == RTCPeerConnectionState::Disconnected)
                            .unwrap_or(false)
                    };
                    if should_close {
                        if let Some(old_pc) = ctx_s.release_peer(peer_id, &counted_s) {
                            let _ = old_pc.close().await;
                        }
                    }
                }
                _ => {}
            }
        })
    }));

    let offer = RTCSessionDescription::offer(req.sdp)
        .map_err(|e| (axum::http::StatusCode::BAD_REQUEST, format!("Invalid offer SDP: {e}")))?;
    pc.set_remote_description(offer)
        .await
        .map_err(|e| (axum::http::StatusCode::BAD_REQUEST, format!("set_remote_description: {e}")))?;

    let answer = pc
        .create_answer(None)
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut gather_done = pc.gathering_complete_promise().await;
    pc.set_local_description(answer)
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let _ = tokio::time::timeout(Duration::from_millis(800), gather_done.recv()).await;

    let local_desc = pc
        .local_description()
        .await
        .ok_or((axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Missing local SDP".into()))?;

    let active_mon = ctx.active_monitor();
    let tier = ctx.current_quality();
    let (_, _, _, target_fps) = tier.target_params(
        active_mon.w,
        active_mon.h,
        active_mon.hz,
        ctx.client_max_fps.load(Ordering::Relaxed),
    );
    let mons = ctx.monitors.read().unwrap().clone();
    Ok(Json(AnswerPayload {
        ok: true,
        sdp: local_desc.sdp,
        monitors: mons,
        active_monitor: active_mon.id,
        screen_w: active_mon.w,
        screen_h: active_mon.h,
        target_fps,
        quality: tier.as_name().to_string(),
    }))
}

pub fn query_host_monitors_json() -> String {
    serde_json::to_string(&query_host_monitors()).unwrap_or_else(|_| "[]".to_string())
}

pub fn run_webrtc_server_blocking(ctrl_port: u16, udp_port: u16) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(run_webrtc_server(ctrl_port, udp_port))
        .map_err(|e| e.to_string())
}

pub fn run_standalone_cli() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
    }

    #[cfg(windows)]
    if std::env::args().any(|a| a == "--bench") {
        let mons = query_host_monitors();
        println!("Monitors: {:?}", mons);
        let mon = mons.first().expect("No monitor found").clone();
        let (ow, oh, br, fps) = QualityTier::Hd.target_params(mon.w, mon.h, mon.hz, 240);
        let mode = CaptureMode::from_env();
        let mut cap = ScreenCapturer::new(mode, mon, ow, oh, false).expect("Capture init failed");
        println!("Active capture backend: {} (mode={:?})", cap.backend_name(), mode);
        let mut enc = MfH264Encoder::new(ow, oh, fps, br).expect("MF H264 init failed");
        println!(
            "Negotiated encoder: {ow}x{oh} @ {} FPS pacing (MFT VUI {} FPS, requested {fps} FPS, bitrate {br})",
            enc.actual_fps, enc.mft_fps
        );
        let mut buf = Vec::new();
        for _ in 0..15 {
            if matches!(cap.capture_nv12(50, &mut buf), Ok(true)) {
                break;
            }
        }
        let t_start = Instant::now();
        let mut encoded_frames = 0usize;
        let mut total_bytes = 0usize;
        for i in 0..600 {
            if cap.capture_nv12(20, &mut buf).unwrap_or(false) {
                let pkts = enc.encode_nv12(&buf, i == 0).expect("H264 encode failed");
                for p in &pkts {
                    total_bytes += p.len();
                    encoded_frames += 1;
                }
            }
        }
        let dt = t_start.elapsed();
        println!(
            "BENCH 600 loops ({ow}x{oh}): encoded_nals={encoded_frames}, total_bytes={total_bytes}, total_ms={:.1}, avg_ms_per_frame={:.2} (max theoretical FPS={:.1})",
            dt.as_secs_f64() * 1000.0,
            dt.as_secs_f64() * 1000.0 / 600.0,
            600.0 / dt.as_secs_f64()
        );
        return Ok(());
    }

    let ctrl_port: u16 = std::env::var("LANBRIDGE_RTC_CTRL_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18789);
    let udp_port: u16 = std::env::var("LANBRIDGE_RTC_UDP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18788);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_webrtc_server(ctrl_port, udp_port))
}

async fn run_webrtc_server(ctrl_port: u16, udp_port: u16) -> Result<(), Box<dyn std::error::Error>> {

    // Register H.264 Constrained Baseline (42e01f) & Baseline (42001f) for universal iPad/iPhone Safari + Desktop Chrome hardware decode
    let video_rtcp_fb = vec![
        RTCPFeedback { typ: "goog-remb".to_owned(), parameter: "".to_owned() },
        RTCPFeedback { typ: "ccm".to_owned(), parameter: "fir".to_owned() },
        RTCPFeedback { typ: "nack".to_owned(), parameter: "".to_owned() },
        RTCPFeedback { typ: "nack".to_owned(), parameter: "pli".to_owned() },
        RTCPFeedback { typ: "transport-cc".to_owned(), parameter: "".to_owned() },
    ];
    let mut m = MediaEngine::default();
    for (pt, fmtp) in [
        (102u8, "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e034"),
        (103u8, "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"),
        (104u8, "level-asymmetry-allowed=1;packetization-mode=0;profile-level-id=42e01f"),
        (106u8, "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f"),
        (108u8, "level-asymmetry-allowed=1;packetization-mode=0;profile-level-id=42001f"),
    ] {
        m.register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90000,
                    channels: 0,
                    sdp_fmtp_line: fmtp.to_owned(),
                    rtcp_feedback: video_rtcp_fb.clone(),
                },
                payload_type: pt,
                ..Default::default()
            },
            RTPCodecType::Video,
        )?;
    }

    let mut registry = Registry::new();
    registry = register_default_interceptors(registry, &mut m)?;

    // Per-interface IPv4 UDP binding across physical LAN/Wi-Fi (192.168.x.x / 10.x.x.x) and Tailscale (100.x.x.x).
    // Binding each candidate socket directly to its own interface IP (instead of a single 0.0.0.0 wildcard socket)
    // pins outgoing source IPs and prevents proxy TUN drivers (sing-box / Clash / Mihomo) or multi-NIC routing
    // from misrouting STUN/RTP packets. Also enables QueryOnly mDNS so browser .local candidates resolve on LAN/localhost.
    let mut se = SettingEngine::default();
    se.set_network_types(vec![NetworkType::Udp4]);
    se.set_ice_multicast_dns_mode(MulticastDnsMode::QueryOnly);
    se.set_interface_filter(Box::new(|iface_name: &str| {
        let lower = iface_name.to_ascii_lowercase();
        let blocked = [
            "singbox",
            "wintun",
            "clash",
            "mihomo",
            "vethernet",
            "wsl",
            "hyper-v",
            "docker",
            "vmware",
            "vbox",
            "virtualbox",
            "npcap",
        ];
        !blocked.iter().any(|kw| lower.contains(kw))
    }));
    se.set_ip_filter(Box::new(|ip: IpAddr| match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            // Exclude 198.18.0.0/15 (sing-box / Clash TUN fake-ip subnet), APIPA 169.254.x.x, 0.0.0.0, multicast
            let is_tun_fakeip = oct[0] == 198 && (oct[1] == 18 || oct[1] == 19);
            !v4.is_link_local() && !v4.is_unspecified() && !v4.is_multicast() && !is_tun_fakeip
        }
        IpAddr::V6(_) => false,
    }));
    if let Ok(eph) = EphemeralUDP::new(udp_port, udp_port.saturating_add(63)) {
        se.set_udp_network(UDPNetwork::Ephemeral(eph));
    }

    let webrtc_api = APIBuilder::new()
        .with_media_engine(m)
        .with_interceptor_registry(registry)
        .with_setting_engine(se)
        .build();

    let video_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            channels: 0,
            sdp_fmtp_line:
                // Level 5.2 matches the high-resolution/high-refresh targets
                // negotiated by QualityTier::target_params.
                "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e034".to_owned(),
            rtcp_feedback: vec![],
        },
        "video".to_owned(),
        "lanbridge-desktop".to_owned(),
    ));

    let initial_mons = query_host_monitors();
    let default_mon_id = initial_mons.first().map(|m| m.id).unwrap_or(0);

    let ctx = Arc::new(EngineContext {
        video_track,
        webrtc_api,
        peers: Mutex::new(HashMap::new()),
        next_peer_id: AtomicU64::new(1),
        active_peers: AtomicU32::new(0),
        monitor_id: AtomicI32::new(default_mon_id),
        quality_code: AtomicU32::new(1),
        client_max_fps: AtomicU32::new(240),
        force_idr: AtomicBool::new(true),
        reconfig_needed: AtomicBool::new(true),
        monitors: RwLock::new(initial_mons),
        capture_backend: RwLock::new(if cfg!(windows) {
            "auto(wgc->dxgi)".to_string()
        } else {
            "sck".to_string()
        }),
    });

    spawn_media_worker(ctx.clone(), tokio::runtime::Handle::current());

    // Zombie peer heartbeat reaper: if an iPad/iPhone locks screen or drops silently without
    // sending any DataChannel ping/input for 20s, release the peer so GPU/CPU drops back to 0%.
    let ctx_reaper = ctx.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            let stale_ids: Vec<(u64, Arc<AtomicBool>)> = {
                let guard = ctx_reaper.peers.lock().unwrap();
                guard
                    .iter()
                    .filter_map(|(&pid, entry)| {
                        if entry.last_seen.lock().unwrap().elapsed() > Duration::from_secs(20) {
                            Some((pid, Arc::clone(&entry.counted)))
                        } else {
                            None
                        }
                    })
                    .collect()
            };
            for (pid, counted_flag) in stale_ids {
                if let Some(old_pc) = ctx_reaper.release_peer(pid, &counted_flag) {
                    let _ = old_pc.close().await;
                }
            }
        }
    });

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/offer", post(offer_handler))
        .with_state(ctx);

    let bind_addr = SocketAddr::from(([127, 0, 0, 1], ctrl_port));
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    println!("lanbridge-rtc listening on http://{bind_addr} (UDP mux :{udp_port})");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(not(windows))]
#[no_mangle]
pub unsafe extern "C" fn lb_rtc_start_macos_inproc(
    ctrl_port: u16,
    udp_port: u16,
    h264_start: mac_bridge::MacH264StartFn,
    h264_pop: mac_bridge::MacH264PopFn,
    h264_req_idr: mac_bridge::MacH264RequestIdrFn,
    h264_stop: mac_bridge::MacH264StopFn,
    enum_mons: mac_bridge::MacEnumMonitorsJsonFn,
    input_fn: mac_bridge::MacInputJsonFn,
) -> i32 {
    let inserted = mac_bridge::set_callbacks(mac_bridge::MacBridgeCallbacks {
        h264_start,
        h264_pop,
        h264_req_idr,
        h264_stop,
        enum_mons,
        input_fn,
    });
    if !inserted {
        // Already started in this process
        return 1;
    }

    let res = std::thread::Builder::new()
        .name("lanbridge-rtc-inproc".into())
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                let _ = rt.block_on(run_webrtc_server(ctrl_port, udp_port));
            }
        });
    if res.is_ok() { 1 } else { 0 }
}
