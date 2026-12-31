//! On-demand screen capture.
//!
//! SkyShot's own window is painted out of the *model's copy* only. It is never hidden
//! from the real screen, so it still shows up in the user's screenshots and recordings.

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};

use crate::sys::capture::blit;
use crate::win::{own_rects, pointer, Rect};

pub struct Shot {
    pub jpeg_b64: String,
    pub w: u32,
    pub h: u32,
}

fn mask(px: &mut [u8], w: i32, h: i32, area: Rect, bpp: usize) {
    for r in own_rects().iter().filter_map(|r| r.intersect(&area)) {
        let x0 = (r.x - area.x) * w / area.w;
        let x1 = ((r.x + r.w - area.x) * w / area.w).min(w - 1);
        let y0 = (r.y - area.y) * h / area.h;
        let y1 = ((r.y + r.h - area.y) * h / area.h).min(h - 1);
        for y in y0..=y1 {
            let a = (y * w + x0) as usize * bpp;
            let b = (y * w + x1 + 1) as usize * bpp;
            px[a..b].fill(128);
        }
    }
}

pub fn shot_jpeg_bytes(area: Rect, max_w: i32, quality: u8) -> Result<(Vec<u8>, u32, u32)> {
    let w = area.w.min(max_w).max(1);
    let h = (area.h * w / area.w.max(1)).max(1);
    if let Some(p) = pointer() {
        p.unseen(true);
    }
    let px = blit(area, w, h, true);
    if let Some(p) = pointer() {
        p.unseen(false);
    }
    let mut px = px?;
    mask(&mut px, w, h, area, 4);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in px.chunks_exact(4) {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    let mut jpeg = Vec::with_capacity(200_000);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality.clamp(30, 95)).encode(
        &rgb,
        w as u32,
        h as u32,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok((jpeg, w as u32, h as u32))
}

pub fn shot(area: Rect, max_w: i32) -> Result<Shot> {
    let (jpeg, w, h) = shot_jpeg_bytes(area, max_w, 72)?;
    Ok(Shot { jpeg_b64: STANDARD.encode(jpeg), w, h })
}

pub fn pixel_hex(x: i32, y: i32) -> Result<String> {
    let px = blit(Rect { x, y, w: 1, h: 1 }, 1, 1, false)?;
    if px.len() < 4 {
        anyhow::bail!("pixel capture returned empty data");
    }
    Ok(format!("#{:02x}{:02x}{:02x}", px[2], px[1], px[0]))
}

/// A tiny fingerprint of the screen, for noticing when it changes and when it settles.
/// What SkyShot's own windows and cursor cover isn't known, and so never counts as a difference.
/// Neither does what comes to light when the bar gets smaller.
#[derive(Clone)]
pub struct Thumb(Vec<i16>);

const HIDDEN: i16 = -1;

pub fn thumb(area: Rect) -> Option<Thumb> {
    // They can be moving, so what they cover is asked before and after.
    let covers = || own_rects().into_iter().chain(pointer().map(|p| p.covers()).unwrap_or_default());
    let mut under: Vec<Rect> = covers().collect();
    let px = blit(area, TW, TH, false).ok()?;
    under.extend(covers());
    let mut t = Thumb(px.chunks_exact(4).map(|p| (p[0] as i16 + p[1] as i16 * 2 + p[2] as i16) / 4).collect());
    under.iter().for_each(|r| t.hide(*r, area));
    Some(t)
}

fn differ(a: i16, b: i16) -> bool {
    a != HIDDEN && b != HIDDEN && a.abs_diff(b) > 10
}

impl PartialEq for Thumb {
    fn eq(&self, o: &Thumb) -> bool {
        self.0.iter().zip(&o.0).all(|(a, b)| a == b || *a == HIDDEN || *b == HIDDEN)
    }
}

const TW: i32 = 160;
const TH: i32 = 100;

impl Thumb {
    fn hide(&mut self, r: Rect, area: Rect) {
        let Some(r) = r.intersect(&area) else { return };
        let cells = |from: i32, len: i32, n: i32, of: i32| from * n / of..((from + len) * n + of - 1) / of;
        for y in cells(r.y - area.y, r.h, TH, area.h) {
            for x in cells(r.x - area.x, r.w, TW, area.w) {
                self.0[(y * TW + x) as usize] = HIDDEN;
            }
        }
    }

    /// Whether something happened since `before`. Any change inside `focus`, the window being
    /// worked on, counts. Elsewhere it has to be the size of a menu or a window: a clock
    /// ticking or a spinner in the background is not a result.
    pub fn moved_on(&self, before: &Thumb, area: Rect, focus: Option<Rect>) -> bool {
        let (mut inside, mut outside) = (0, 0);
        for (i, (a, b)) in self.0.iter().zip(&before.0).enumerate() {
            if differ(*a, *b) {
                let (x, y) = Self::at(i, area);
                if focus.is_none_or(|f| f.contains(x, y)) { inside += 1 } else { outside += 1 }
            }
        }
        inside > 0 || outside > 32
    }

    /// Whether something in `window` differs that isn't in `field`.
    pub fn moved_beyond(&self, before: &Thumb, area: Rect, window: Option<Rect>, field: Rect) -> bool {
        self.0.iter().zip(&before.0).enumerate().any(|(i, (a, b))| {
            let (x, y) = Self::at(i, area);
            differ(*a, *b) && !field.contains(x, y) && window.is_none_or(|w| w.contains(x, y))
        })
    }

    /// Whether what's around a place on screen is mostly something else by now.
    pub fn changed_at(&self, before: &Thumb, area: Rect, x: i32, y: i32) -> bool {
        let (cx, cy) = ((x - area.x) * TW / area.w.max(1), (y - area.y) * TH / area.h.max(1));
        let (mut n, mut other) = (0, 0);
        for (px, py) in (cy - 1..=cy + 1).flat_map(|py| (cx - 2..=cx + 2).map(move |px| (px, py))) {
            if (0..TW).contains(&px) && (0..TH).contains(&py) {
                let i = (py * TW + px) as usize;
                n += (self.0[i] != HIDDEN && before.0[i] != HIDDEN) as i32;
                other += differ(self.0[i], before.0[i]) as i32;
            }
        }
        other * 2 > n
    }

    /// Where a cell is on screen.
    fn at(i: usize, area: Rect) -> (i32, i32) {
        let (cx, cy) = (i as i32 % TW, i as i32 / TW);
        (area.x + (cx * 2 + 1) * area.w / (TW * 2), area.y + (cy * 2 + 1) * area.h / (TH * 2))
    }

    /// Which cells differ, for finding out why something counted as a change.
    pub fn cells(&self, o: &Thumb) -> Vec<(i32, i32, i16, i16)> {
        let cells = self.0.iter().zip(&o.0).enumerate().filter(|(_, (a, b))| differ(**a, **b));
        cells.map(|(i, (a, b))| (i as i32 % TW, i as i32 / TW, *b, *a)).take(40).collect()
    }

    /// Whether the only difference is as small and thin as a text cursor.
    pub fn just_a_caret(&self, before: &Thumb, area: Rect, focus: Option<Rect>) -> bool {
        let cells = self.0.iter().zip(&before.0).enumerate().filter(|(_, (a, b))| differ(**a, **b)).map(|(i, _)| i);
        let (mut n, mut left, mut right, mut top, mut bottom) = (0, TW, 0, TH, 0);
        for i in cells {
            let (at, x, y) = (Self::at(i, area), i as i32 % TW, i as i32 / TW);
            if focus.is_none_or(|f| f.contains(at.0, at.1)) {
                (n, left, right, top, bottom) = (n + 1, left.min(x), right.max(x), top.min(y), bottom.max(y));
            }
        }
        n > 0 && right - left <= 1 && bottom - top <= 5
    }

    /// Share of cells that differ, 0.0 to 1.0.
    pub fn diff(&self, o: &Thumb) -> f32 {
        let n = self.0.iter().zip(&o.0).filter(|(a, b)| differ(**a, **b)).count();
        n as f32 / self.0.len().max(1) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_when_a_place_has_changed() {
        let area = Rect { x: 0, y: 0, w: 1600, h: 1000 };
        let blank = Thumb(vec![0; (TW * TH) as usize]);
        let mut popup = blank.clone();
        (40..60).for_each(|y| (50..90).for_each(|x| popup.0[(y * TW + x) as usize] = 200));
        assert!(popup.changed_at(&blank, area, 700, 500));
        assert!(!popup.changed_at(&blank, area, 100, 100));
        assert!(!popup.changed_at(&blank, area, 1599, 999));
        // A caret or a pointer there is nothing.
        let mut dot = blank.clone();
        dot.0[(50 * TW + 70) as usize] = 200;
        assert!(!dot.changed_at(&blank, area, 705, 505));
    }

    #[test]
    fn its_own_cursor_is_never_a_change() {
        let area = Rect { x: 0, y: 0, w: 1600, h: 1000 };
        let blank = Thumb(vec![0; (TW * TH) as usize]);
        let mut with = blank.clone();
        (50..53).for_each(|y| (70..73).for_each(|x| with.0[(y * TW + x) as usize] = 200));
        assert!(with != blank && with.moved_on(&blank, area, None));
        with.hide(Rect { x: 700, y: 500, w: 30, h: 30 }, area);
        assert!(with == blank && !with.moved_on(&blank, area, None) && !with.changed_at(&blank, area, 700, 500));
        // What happens around it still counts, and it may hang over the edge.
        with.0[(49 * TW + 70) as usize] = 200;
        assert!(with.moved_on(&blank, area, None));
        with.hide(Rect { x: 1590, y: 990, w: 40, h: 40 }, area);
        with.hide(Rect { x: -20, y: -20, w: 30, h: 30 }, area);
        with.hide(Rect { x: 1700, y: 0, w: 9, h: 9 }, area);
        assert_eq!(with.0.iter().filter(|c| **c == HIDDEN).count(), 11);
        // Up to the last row, also where there are more cells than pixels.
        let mut close = blank.clone();
        close.hide(Rect { x: 0, y: 44, w: 140, h: 44 }, Rect { x: 0, y: 0, w: 140, h: 85 });
        assert!(close.0[((TH - 1) * TW) as usize..].iter().all(|c| *c == HIDDEN));
    }

    #[test]
    fn background_flicker_is_not_a_result() {
        let area = Rect { x: 0, y: 0, w: 1600, h: 1000 };
        let window = Some(Rect { x: 400, y: 300, w: 600, h: 400 });
        let blank = Thumb(vec![0; (TW * TH) as usize]);
        let with = |cells: &[(i32, i32)]| {
            let mut t = blank.clone();
            cells.iter().for_each(|(x, y)| t.0[(y * TW + x) as usize] = 200);
            t
        };
        assert!(!blank.moved_on(&blank, area, window));
        assert!(!with(&[(2, 2), (3, 2), (150, 98)]).moved_on(&blank, area, window));
        assert!(with(&[(60, 45)]).moved_on(&blank, area, window));
        assert!(with(&[(2, 2)]).moved_on(&blank, area, None));
        let caret = with(&[(60, 45), (60, 46), (60, 47), (2, 2)]);
        assert!(caret.just_a_caret(&blank, area, window));
        assert!(!with(&[(60, 45), (64, 45)]).just_a_caret(&blank, area, window));
        let menu: Vec<_> = (0..50).map(|i| (i % 10, i / 10)).collect();
        assert!(with(&menu).moved_on(&blank, area, window));
    }
}
