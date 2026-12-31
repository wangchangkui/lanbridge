//! The GPU-composited desktop is scaled and copied in one blit, so nothing runs between
//! captures.

use anyhow::{bail, Result};
use windows::Win32::Graphics::Gdi::*;

use crate::win::Rect;

/// Screen area scaled to `w`×`h` as BGRX.
pub fn blit(area: Rect, w: i32, h: i32, smooth: bool) -> Result<Vec<u8>> {
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0);
        let result = match dib {
            Ok(bmp) => {
                let old = SelectObject(mem, bmp.into());
                SetStretchBltMode(mem, if smooth { HALFTONE } else { COLORONCOLOR });
                let _ = SetBrushOrgEx(mem, 0, 0, None);
                let ok = StretchBlt(mem, 0, 0, w, h, Some(screen), area.x, area.y, area.w, area.h, SRCCOPY).as_bool();
                let _ = GdiFlush();
                let data = ok.then(|| std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec());
                SelectObject(mem, old);
                let _ = DeleteObject(bmp.into());
                data
            }
            Err(_) => None,
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        match result {
            Some(d) => Ok(d),
            None => bail!("the screen can't be captured right now (is it locked?)"),
        }
    }
}
