//! Screen capture through the window server.

use std::ffi::c_void;

use anyhow::{bail, Result};

use super::ffi::*;
use crate::win::Rect;

type Grab = unsafe extern "C" fn(CGRect, Ref, u32) -> Ref;

/// Everything on screen but the mouse pointer and our own cursor. macOS hides the pointer when a key is pressed,
/// which would look as if the key had done something.
fn windows() -> Option<Cf> {
    let list = Cf(unsafe { CGWindowListCopyWindowInfo(1, 0) }).some()?;
    let ids: Vec<Ref> = list
        .list()
        .iter()
        .filter(|w| w.get("kCGWindowLayer").number().unwrap_or(0.0) < POINTER_LAYER)
        .filter(|w| w.get("kCGWindowName").text().as_deref() != Some(crate::win::POINTER_TITLE))
        .filter_map(|w| Some(w.get("kCGWindowNumber").number()? as usize as Ref))
        .collect();
    // The array holds bare numbers, so nothing is to be retained or released.
    Cf(unsafe { CFArrayCreate(std::ptr::null(), ids.as_ptr(), ids.len() as isize, std::ptr::null()) }).some()
}

const POINTER_LAYER: f64 = 2_147_483_630.0;

/// Apple hides this call from newer SDKs but still ships it, so it is looked up at run time.
fn grab(area: Rect) -> Option<Cf> {
    let f = unsafe { dlsym(RTLD_DEFAULT, c"CGWindowListCreateImageFromArray".as_ptr() as _) };
    if f.is_null() {
        return None;
    }
    let f: Grab = unsafe { std::mem::transmute::<*mut c_void, Grab>(f) };
    let r = CGRect { origin: CGPoint { x: area.x as f64, y: area.y as f64 }, size: CGSize { w: area.w as f64, h: area.h as f64 } };
    // One pixel per point.
    Cf(unsafe { f(r, windows()?.0, 1 << 4) }).some()
}

/// Screen area scaled to `w`×`h` as BGRX.
pub fn blit(area: Rect, w: i32, h: i32, smooth: bool) -> Result<Vec<u8>> {
    let Some(image) = grab(area) else { return tool(area, w, h) };
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let space = Cf(CGColorSpaceCreateDeviceRGB());
        // No alpha, 32-bit little endian: the bytes come out as B, G, R, X.
        let Some(ctx) = Cf(CGBitmapContextCreate(px.as_mut_ptr() as _, w as usize, h as usize, 8, w as usize * 4, space.0, 6 | 2 << 12)).some()
        else {
            bail!("the screen can't be captured right now")
        };
        CGContextSetInterpolationQuality(ctx.0, if smooth { 4 } else { 1 });
        CGContextDrawImage(ctx.0, CGRect { origin: CGPoint::default(), size: CGSize { w: w as f64, h: h as f64 } }, image.0);
    }
    Ok(px)
}

/// Apple's own screenshot tool. Slower, but there if the call above ever goes away.
fn tool(area: Rect, w: i32, h: i32) -> Result<Vec<u8>> {
    let file = std::env::temp_dir().join(format!("skyshot-{}-{:?}.jpg", std::process::id(), std::thread::current().id()));
    let ok = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-t", "jpg", "-R", &format!("{},{},{},{}", area.x, area.y, area.w, area.h)])
        .arg(&file)
        .status()
        .is_ok_and(|s| s.success());
    let data = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    if !ok {
        bail!("the screen can't be captured right now (is it locked?)");
    }
    let rgb = image::load_from_memory(&data?)?.to_rgb8();
    let small = image::imageops::resize(&rgb, w as u32, h as u32, image::imageops::FilterType::Triangle);
    Ok(small.pixels().flat_map(|p| [p[2], p[1], p[0], 255]).collect())
}
