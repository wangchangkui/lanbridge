use std::sync::OnceLock;

use crate::capture::MonitorDescriptor;

pub type MacH264StartFn =
    unsafe extern "C" fn(cg_display_id: u32, width: i32, height: i32, fps: i32, bitrate: i32) -> i32;
pub type MacH264PopFn =
    unsafe extern "C" fn(dst_buf: *mut u8, dst_cap: i32, timeout_ms: i32) -> i32;
pub type MacH264RequestIdrFn = unsafe extern "C" fn();
pub type MacH264StopFn = unsafe extern "C" fn();
pub type MacEnumMonitorsJsonFn = unsafe extern "C" fn(dst_buf: *mut u8, dst_cap: i32) -> i32;
pub type MacInputJsonFn =
    unsafe extern "C" fn(monitor_id: i32, json_ptr: *const u8, json_len: i32);

#[derive(Clone, Copy)]
pub struct MacBridgeCallbacks {
    pub h264_start: MacH264StartFn,
    pub h264_pop: MacH264PopFn,
    pub h264_req_idr: MacH264RequestIdrFn,
    pub h264_stop: MacH264StopFn,
    pub enum_mons: MacEnumMonitorsJsonFn,
    pub input_fn: MacInputJsonFn,
}

static MAC_CALLBACKS: OnceLock<MacBridgeCallbacks> = OnceLock::new();

pub fn set_callbacks(cb: MacBridgeCallbacks) -> bool {
    MAC_CALLBACKS.set(cb).is_ok()
}

pub fn get_callbacks() -> Option<&'static MacBridgeCallbacks> {
    MAC_CALLBACKS.get()
}

pub fn enumerate_monitors_via_host() -> Vec<MonitorDescriptor> {
    let Some(cb) = get_callbacks() else {
        return Vec::new();
    };
    let mut buf = vec![0u8; 16384];
    let n = unsafe { (cb.enum_mons)(buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 || (n as usize) > buf.len() {
        return Vec::new();
    }
    serde_json::from_slice::<Vec<MonitorDescriptor>>(&buf[..n as usize]).unwrap_or_default()
}

pub fn forward_input_to_host(monitor_id: i32, raw_json: &[u8]) {
    if let Some(cb) = get_callbacks() {
        unsafe {
            (cb.input_fn)(monitor_id, raw_json.as_ptr(), raw_json.len() as i32);
        }
    }
}
