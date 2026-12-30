#[cfg(windows)]
pub mod ocr_win;
#[cfg(windows)]
pub mod overlay_win;

use std::io::Cursor;
use std::time::{SystemTime, UNIX_EPOCH};

use image::{ImageEncoder, RgbaImage};
use lanbridge_core::config::host_source_label;
use lanbridge_core::db::{ClipboardItem, Database};
use lanbridge_core::events::EventBus;
use lanbridge_core::clipboard::ClipboardService;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapWindow {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualBounds {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

pub fn get_virtual_bounds() -> VirtualBounds {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32;
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32;
            return VirtualBounds { x, y, w, h };
        }
    }
    #[cfg(target_os = "macos")]
    {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct CGPoint { x: f64, y: f64 }
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct CGSize { width: f64, height: f64 }
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct CGRect { origin: CGPoint, size: CGSize }
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGMainDisplayID() -> u32;
            fn CGDisplayBounds(display: u32) -> CGRect;
        }
        let b = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        return VirtualBounds {
            x: b.origin.x.round() as i32,
            y: b.origin.y.round() as i32,
            w: b.size.width.round().max(1.0) as u32,
            h: b.size.height.round().max(1.0) as u32,
        };
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        VirtualBounds {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        }
    }
}

/// Enumerate visible desktop windows in front-to-back Z-order excluding drop-shadow borders.
pub fn enumerate_snappable_windows() -> Vec<SnapWindow> {
    #[cfg(windows)]
    {
        return win_shot::enumerate_windows();
    }
    #[cfg(not(windows))]
    {
        let vb = get_virtual_bounds();
        vec![SnapWindow {
            x: vb.x,
            y: vb.y,
            w: vb.w,
            h: vb.h,
            title: "全屏".to_string(),
        }]
    }
}

/// Capture an arbitrary virtual-screen rectangle as RGBA pixels (full native resolution).
pub fn capture_region_rgba(x: i32, y: i32, w: u32, h: u32) -> Result<RgbaImage, String> {
    #[cfg(windows)]
    {
        return win_shot::capture_rect(x, y, w, h);
    }
    #[cfg(target_os = "macos")]
    {
        let tmp = std::env::temp_dir().join(format!("lb_cap_{}.png", Uuid::new_v4().simple()));
        let rect = format!("{x},{y},{w},{h}");
        let status = std::process::Command::new("/usr/sbin/screencapture")
            .args(["-x", "-t", "png", "-R", &rect])
            .arg(&tmp)
            .status()
            .map_err(|e| format!("调用 screencapture 失败: {e}"))?;
        if !status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err("screencapture 截图失败，请检查「屏幕录制」权限".to_string());
        }
        let bytes = std::fs::read(&tmp).map_err(|e| format!("读取截图失败: {e}"))?;
        let _ = std::fs::remove_file(&tmp);
        let img = image::load_from_memory(&bytes).map_err(|e| format!("解码截图失败: {e}"))?;
        return Ok(img.to_rgba8());
    }
    #[cfg(target_os = "linux")]
    {
        let tmp = std::env::temp_dir().join(format!("lb_cap_{}.png", Uuid::new_v4().simple()));
        let crop = format!("{w}x{h}+{x}+{y}");
        let geom = format!("{x},{y} {w}x{h}");
        let ok = std::process::Command::new("import")
            .args(["-window", "root", "-crop", &crop])
            .arg(&tmp)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            || std::process::Command::new("grim")
                .args(["-g", &geom])
                .arg(&tmp)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        if !ok {
            let _ = std::fs::remove_file(&tmp);
            return Err("未找到可用的 Linux 截图命令（import/grim）".to_string());
        }
        let bytes = std::fs::read(&tmp).map_err(|e| format!("读取截图失败: {e}"))?;
        let _ = std::fs::remove_file(&tmp);
        let img = image::load_from_memory(&bytes).map_err(|e| format!("解码截图失败: {e}"))?;
        return Ok(img.to_rgba8());
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (x, y, w, h);
        Err("当前平台暂不支持截图".to_string())
    }
}

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(Cursor::new(&mut out));
    enc.write_image(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| format!("编码 PNG 失败: {e}"))?;
    Ok(out)
}

/// Save an RGBA screenshot losslessly, copy to clipboard, persist in SQLite, and emit SSE event.
pub fn save_rgba_and_sync(
    db: &Database,
    bus: &EventBus,
    clipboard: &ClipboardService,
    rgba: &RgbaImage,
) -> Result<ClipboardItem, String> {
    let png = encode_png(rgba)?;
    let hash = Database::hash_bytes(&png);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let fname = format!("clip_{ts}_{}.png", &Uuid::new_v4().simple().to_string()[..8]);
    let full = db.clip_img_dir.join(&fname);
    std::fs::write(&full, &png).map_err(|e| format!("保存截图失败: {e}"))?;

    let caption = format!("标注截图 {}×{}", rgba.width(), rgba.height());
    let src_label = format!("{} 截图", host_source_label());
    let item = db
        .add_clipboard_item(
            "image",
            &caption,
            &hash,
            "windows",
            &src_label,
            Some(&fname),
            rgba.width() as i64,
            rgba.height() as i64,
        )
        .map_err(|e| format!("写入剪贴板历史失败: {e}"))?;

    let _ = clipboard.write_image_file(&full);
    bus.publish("clipboard_added", &item);
    Ok(item)
}

#[derive(Debug, Clone, Serialize)]
pub enum ShotDoneEvent {
    Cancelled,
    Copied { message: String },
    Saved { message: String },
    OcrReady { text: String },
    Failed { message: String },
}

/// Launch the interactive native screenshot overlay on a dedicated OS thread.
/// Supports Copy, Save-as-PNG, and native Windows WinRT OCR preview (returns text without
/// silently overwriting the clipboard so the user can review/edit it first).
pub fn launch_interactive_capture(
    db: Database,
    bus: EventBus,
    clipboard: ClipboardService,
    on_done: Option<Box<dyn FnOnce(ShotDoneEvent) + Send>>,
) {
    let _ = std::thread::Builder::new()
        .name("lanbridge-shot-overlay".to_string())
        .spawn(move || {
            #[cfg(windows)]
            let evt = match overlay_win::run_interactive_capture() {
                Ok(overlay_win::OverlayOutcome::CopyImage(rgba)) => {
                    match save_rgba_and_sync(&db, &bus, &clipboard, &rgba) {
                        Ok(_) => ShotDoneEvent::Copied {
                            message: "截图已复制并同步".to_string(),
                        },
                        Err(e) => ShotDoneEvent::Failed { message: e },
                    }
                }
                Ok(overlay_win::OverlayOutcome::SavedFile(path)) => ShotDoneEvent::Saved {
                    message: format!("已保存：{path}"),
                },
                Ok(overlay_win::OverlayOutcome::OcrImage(rgba)) => {
                    match ocr_win::recognize_rgba(&rgba) {
                        Ok(text) => ShotDoneEvent::OcrReady { text },
                        Err(e) => ShotDoneEvent::Failed { message: e },
                    }
                }
                Ok(overlay_win::OverlayOutcome::Cancelled) => ShotDoneEvent::Cancelled,
                Err(e) => ShotDoneEvent::Failed { message: e },
            };
            #[cfg(target_os = "macos")]
            let evt = {
                let tmp = std::env::temp_dir().join(format!("lb_shot_{}.png", Uuid::new_v4().simple()));
                match std::process::Command::new("/usr/sbin/screencapture")
                    .args(["-i", "-x", "-t", "png"])
                    .arg(&tmp)
                    .status()
                {
                    Ok(st) if st.success() && tmp.is_file() => {
                        let res = std::fs::read(&tmp)
                            .map_err(|e| format!("读取截图失败: {e}"))
                            .and_then(|b| {
                                if b.is_empty() {
                                    Err("empty".to_string())
                                } else {
                                    image::load_from_memory(&b)
                                        .map(|img| img.to_rgba8())
                                        .map_err(|e| format!("解码截图失败: {e}"))
                                }
                            });
                        let _ = std::fs::remove_file(&tmp);
                        match res {
                            Ok(rgba) => match save_rgba_and_sync(&db, &bus, &clipboard, &rgba) {
                                Ok(_) => ShotDoneEvent::Copied {
                                    message: "截图已复制并同步".to_string(),
                                },
                                Err(e) => ShotDoneEvent::Failed { message: e },
                            },
                            Err(e) if e == "empty" => ShotDoneEvent::Cancelled,
                            Err(e) => ShotDoneEvent::Failed { message: e },
                        }
                    }
                    Ok(_) => {
                        let _ = std::fs::remove_file(&tmp);
                        ShotDoneEvent::Cancelled
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        ShotDoneEvent::Failed {
                            message: format!("启动系统截图失败: {e}"),
                        }
                    }
                }
            };
            #[cfg(target_os = "linux")]
            let evt = {
                let tmp = std::env::temp_dir().join(format!("lb_shot_{}.png", Uuid::new_v4().simple()));
                let tmp_s = tmp.to_string_lossy().to_string();
                let launched = std::process::Command::new("gnome-screenshot")
                    .args(["-a", "-f", &tmp_s])
                    .status()
                    .or_else(|_| std::process::Command::new("scrot").args(["-s", &tmp_s]).status())
                    .or_else(|_| {
                        std::process::Command::new("xfce4-screenshooter")
                            .args(["-r", "-s", &tmp_s])
                            .status()
                    })
                    .or_else(|_| {
                        std::process::Command::new("sh")
                            .args(["-c", "grim -g \"$(slurp)\" \"$1\"", "_", &tmp_s])
                            .status()
                    });
                match launched {
                    Ok(st) if st.success() && tmp.is_file() => {
                        let res = std::fs::read(&tmp)
                            .map_err(|e| format!("读取截图失败: {e}"))
                            .and_then(|b| {
                                image::load_from_memory(&b)
                                    .map(|img| img.to_rgba8())
                                    .map_err(|e| format!("解码截图失败: {e}"))
                            });
                        let _ = std::fs::remove_file(&tmp);
                        match res {
                            Ok(rgba) => match save_rgba_and_sync(&db, &bus, &clipboard, &rgba) {
                                Ok(_) => ShotDoneEvent::Copied {
                                    message: "截图已复制并同步".to_string(),
                                },
                                Err(e) => ShotDoneEvent::Failed { message: e },
                            },
                            Err(e) => ShotDoneEvent::Failed { message: e },
                        }
                    }
                    Ok(_) => {
                        let _ = std::fs::remove_file(&tmp);
                        ShotDoneEvent::Cancelled
                    }
                    Err(_) => {
                        let _ = std::fs::remove_file(&tmp);
                        ShotDoneEvent::Failed {
                            message: "未找到交互截图工具，请安装 gnome-screenshot、scrot 或 grim+slurp".to_string(),
                        }
                    }
                }
            };
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            let evt = {
                let _ = (db, bus, clipboard);
                ShotDoneEvent::Failed {
                    message: "当前平台交互式原生截图覆盖层尚未实现".to_string(),
                }
            };
            if let Some(cb) = on_done {
                cb(evt);
            }
        });
}

/// Capture a screen region (or full virtual screen if `region` is None), save lossless PNG,
/// copy to the OS clipboard, persist in SQLite, and broadcast `clipboard_added`.
pub fn capture_and_sync(
    db: &Database,
    bus: &EventBus,
    clipboard: &ClipboardService,
    region: Option<(i32, i32, u32, u32)>,
) -> Result<ClipboardItem, String> {
    let (x, y, w, h) = region.unwrap_or_else(|| {
        let vb = get_virtual_bounds();
        (vb.x, vb.y, vb.w, vb.h)
    });
    let rgba = capture_region_rgba(x, y, w, h)?;
    save_rgba_and_sync(db, bus, clipboard, &rgba)
}

#[cfg(windows)]
mod win_shot {
    use super::SnapWindow;
    use image::RgbaImage;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowTextW, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, WS_EX_TRANSPARENT,
    };

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam as *mut Vec<SnapWindow>);
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TRANSPARENT) != 0 {
            return 1;
        }
        let mut cloaked: i32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<i32>() as u32,
        );
        if cloaked != 0 {
            return 1;
        }

        let mut cls_buf = [0u16; 128];
        let cls_len = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        let cls_name = String::from_utf16_lossy(&cls_buf[..cls_len.max(0) as usize]);
        if matches!(
            cls_name.as_str(),
            "Progman" | "WorkerW" | "Windows.UI.Core.CoreWindow"
        ) {
            return 1;
        }

        let mut rc: RECT = std::mem::zeroed();
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut rc as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        );
        if hr != 0 {
            GetWindowRect(hwnd, &mut rc);
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w < 28 || h < 28 {
            return 1;
        }

        let mut title_buf = [0u16; 256];
        let title_len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = String::from_utf16_lossy(&title_buf[..title_len.max(0) as usize])
            .trim()
            .to_string();

        out.push(SnapWindow {
            x: rc.left,
            y: rc.top,
            w: w as u32,
            h: h as u32,
            title: if title.is_empty() { cls_name } else { title },
        });
        1
    }

    pub fn enumerate_windows() -> Vec<SnapWindow> {
        let mut list = Vec::<SnapWindow>::new();
        unsafe {
            EnumWindows(Some(enum_cb), &mut list as *mut _ as LPARAM);
        }
        let vb = super::get_virtual_bounds();
        list.push(SnapWindow {
            x: vb.x,
            y: vb.y,
            w: vb.w,
            h: vb.h,
            title: "全屏".to_string(),
        });
        list
    }

    pub fn capture_rect(x: i32, y: i32, w: u32, h: u32) -> Result<RgbaImage, String> {
        if w == 0 || h == 0 {
            return Err("截图尺寸无效".to_string());
        }
        unsafe {
            let hdc_scr = GetDC(std::ptr::null_mut());
            if hdc_scr.is_null() {
                return Err("无法获取屏幕 DC".to_string());
            }
            let hdc_mem = CreateCompatibleDC(hdc_scr);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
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
                return Err("无法创建屏幕位图".to_string());
            }
            let old = SelectObject(hdc_mem, hbm);
            let ok = BitBlt(hdc_mem, 0, 0, w as i32, h as i32, hdc_scr, x, y, SRCCOPY);
            let total = (w as usize) * (h as usize) * 4;
            let mut rgba = vec![0u8; total];
            if ok != 0 {
                let src = std::slice::from_raw_parts(bits as *const u8, total);
                for (dst_px, src_px) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
            }
            SelectObject(hdc_mem, old);
            DeleteObject(hbm);
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_scr);
            if ok == 0 {
                return Err("BitBlt 屏幕采集失败".to_string());
            }
            RgbaImage::from_raw(w, h, rgba).ok_or_else(|| "构造 RGBA 图像失败".to_string())
        }
    }
}
