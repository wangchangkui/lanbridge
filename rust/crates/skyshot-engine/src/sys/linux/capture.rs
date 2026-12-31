//! Screen capture from the X server's root window.

use anyhow::{bail, Context, Result};
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

use super::x::x;
use crate::win::Rect;

/// Screen area scaled to `w`×`h` as BGRX.
pub fn blit(area: Rect, w: i32, h: i32, smooth: bool) -> Result<Vec<u8>> {
    let x = x().context("the screen can't be captured without an X server")?;
    let Some(a) = area.intersect(&super::win::desktop()) else { bail!("that display is gone") };
    let image = x.c.get_image(ImageFormat::Z_PIXMAP, x.root, a.x as i16, a.y as i16, a.w as u16, a.h as u16, !0)?.reply()?;
    if image.data.len() < (a.w * a.h * 4) as usize {
        bail!("this display's colour depth isn't supported");
    }
    Ok(scale(&image.data, a.w as usize, a.h as usize, w as usize, h as usize, smooth))
}

/// Averages the pixels behind each new one, or just picks one when `smooth` is off.
fn scale(src: &[u8], sw: usize, sh: usize, w: usize, h: usize, smooth: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 4);
    let span = |i: usize, from: usize, to: usize| {
        let a = i * from / to;
        (a, ((i + 1) * from / to).clamp(a + 1, from.max(a + 1)))
    };
    for y in 0..h {
        let (y0, y1) = span(y, sh, h);
        for x in 0..w {
            let (x0, x1) = span(x, sw, w);
            if !smooth {
                let i = ((y0 + y1) / 2).min(sh - 1) * sw + ((x0 + x1) / 2).min(sw - 1);
                out.extend_from_slice(&src[i * 4..i * 4 + 4]);
                continue;
            }
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                for p in src[(sy * sw + x0) * 4..(sy * sw + x1) * 4].chunks_exact(4) {
                    (0..3).for_each(|c| sum[c] += p[c] as u32);
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend_from_slice(&[(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_keeps_colours_and_size() {
        let src: Vec<u8> = (0..16).flat_map(|i| if i % 4 < 2 { [10, 20, 30, 0] } else { [200, 100, 50, 0] }).collect();
        for smooth in [true, false] {
            let out = scale(&src, 4, 4, 2, 2, smooth);
            assert_eq!(out.len(), 16);
            assert_eq!((&out[0..3], &out[4..7]), (&[10u8, 20, 30][..], &[200u8, 100, 50][..]));
        }
        assert_eq!(scale(&src, 4, 4, 3, 3, true).len(), 36);
        assert_eq!(scale(&src, 4, 4, 8, 8, true).len(), 256);
    }
}
