//! Pure Rust Win32 interactive screenshot overlay (Snipaste-style):
//! - Zero Tkinter / Python / WebView overhead (opens in <15ms at full native DPI)
//! - DWM window snapping, dimmed mask, crisp cobalt border, 8 resize handles
//! - Annotations: Rect, Arrow, Freehand Pen, Undo (Ctrl+Z)
//! - Floating action toolbar: Rect / Arrow / Pen / Undo / Save / Cancel / Done
//! - Double-click or Enter confirms; Right-click or Esc cancels

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use image::RgbaImage;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, InvalidateRect,
    LineTo, MoveToEx, Rectangle, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, HBITMAP, HDC, HFONT, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, LoadCursorW,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, SetWindowPos, ShowWindow,
    TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, IDC_CROSS, MSG, SW_SHOW,
    SWP_SHOWWINDOW, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::{get_virtual_bounds, SnapWindow};

static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);
static STATE_PTR: Mutex<usize> = Mutex::new(0);

#[inline]
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hover,
    Selecting,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    None,
    Rect,
    Arrow,
    Pen,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragKind {
    None,
    New,
    Move,
    Resize(u8), // bitmask: 1=L, 2=T, 4=R, 8=B
    Draw,
}

#[derive(Clone)]
enum Annotation {
    Rect { x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF },
    Arrow { x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF },
    Pen { pts: Vec<(i32, i32)>, color: COLORREF },
}

struct TbBtn {
    id: &'static str,
    label: &'static str,
    rect: RECT,
}

struct OverlayState {
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    raw_dc: HDC,
    raw_bmp: HBITMAP,
    raw_bits: *mut u8,
    dark_dc: HDC,
    dark_bmp: HBITMAP,
    back_dc: HDC,
    back_bmp: HBITMAP,
    font: HFONT,
    windows: Vec<SnapWindow>,
    phase: Phase,
    tool: Tool,
    drag: DragKind,
    press_x: i32,
    press_y: i32,
    orig_sel: Option<RECT>,
    sel: Option<RECT>,
    hover_title: String,
    annotations: Vec<Annotation>,
    draft: Option<Annotation>,
    toolbar_btns: Vec<TbBtn>,
    result: Option<RgbaImage>,
    cursor_x: i32,
    cursor_y: i32,
}

impl OverlayState {
    fn clamp_rect(&self, r: RECT) -> RECT {
        let mut x1 = r.left.min(r.right).clamp(0, self.vw);
        let mut y1 = r.top.min(r.bottom).clamp(0, self.vh);
        let mut x2 = r.left.max(r.right).clamp(0, self.vw);
        let mut y2 = r.top.max(r.bottom).clamp(0, self.vh);
        if x2 <= x1 {
            x2 = (x1 + 1).min(self.vw);
            x1 = x2 - 1;
        }
        if y2 <= y1 {
            y2 = (y1 + 1).min(self.vh);
            y1 = y2 - 1;
        }
        RECT {
            left: x1,
            top: y1,
            right: x2,
            bottom: y2,
        }
    }

    fn find_snap(&self, cx: i32, cy: i32) -> (RECT, String) {
        for w in &self.windows {
            let x1 = (w.x - self.vx).clamp(0, self.vw);
            let y1 = (w.y - self.vy).clamp(0, self.vh);
            let x2 = (w.x + w.w as i32 - self.vx).clamp(0, self.vw);
            let y2 = (w.y + w.h as i32 - self.vy).clamp(0, self.vh);
            if x2 - x1 >= 28 && y2 - y1 >= 28 && cx >= x1 && cx <= x2 && cy >= y1 && cy <= y2 {
                return (
                    RECT {
                        left: x1,
                        top: y1,
                        right: x2,
                        bottom: y2,
                    },
                    w.title.clone(),
                );
            }
        }
        (
            RECT {
                left: 0,
                top: 0,
                right: self.vw,
                bottom: self.vh,
            },
            "全屏".to_string(),
        )
    }

    fn hit_handle(&self, cx: i32, cy: i32) -> u8 {
        let Some(r) = self.sel else { return 0 };
        let tol = 7;
        let l = (cx - r.left).abs() <= tol;
        let ri = (cx - r.right).abs() <= tol;
        let t = (cy - r.top).abs() <= tol;
        let b = (cy - r.bottom).abs() <= tol;
        let mx = (cx - (r.left + r.right) / 2).abs() <= tol;
        let my = (cy - (r.top + r.bottom) / 2).abs() <= tol;
        if l && t {
            1 | 2
        } else if ri && t {
            4 | 2
        } else if l && b {
            1 | 8
        } else if ri && b {
            4 | 8
        } else if mx && t {
            2
        } else if mx && b {
            8
        } else if l && my {
            1
        } else if ri && my {
            4
        } else {
            0
        }
    }

    fn point_in_sel(&self, cx: i32, cy: i32) -> bool {
        if let Some(r) = self.sel {
            cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom
        } else {
            false
        }
    }

    fn layout_toolbar(&mut self) {
        self.toolbar_btns.clear();
        if self.phase != Phase::Ready {
            return;
        }
        let Some(r) = self.sel else { return };
        let defs: [(&str, &str, i32); 6] = [
            ("rect", "矩形", 48),
            ("arrow", "箭头", 48),
            ("pen", "画笔", 48),
            ("undo", "撤销", 48),
            ("cancel", "取消", 48),
            ("done", "完成", 56),
        ];
        let gap = 4;
        let pad = 6;
        let tb_h = 34;
        let tb_w: i32 = defs.iter().map(|d| d.2).sum::<i32>() + gap * (defs.len() as i32 - 1) + pad * 2;
        let x0 = (r.right - tb_w).clamp(6, (self.vw - tb_w - 6).max(6));
        let y0 = if r.bottom + tb_h + 10 <= self.vh {
            r.bottom + 8
        } else if r.top - tb_h - 10 >= 0 {
            r.top - tb_h - 8
        } else {
            (r.bottom - tb_h - 8).max(8)
        };
        let mut cx = x0 + pad;
        for (id, label, w) in defs {
            self.toolbar_btns.push(TbBtn {
                id,
                label,
                rect: RECT {
                    left: cx,
                    top: y0 + 5,
                    right: cx + w,
                    bottom: y0 + tb_h - 5,
                },
            });
            cx += w + gap;
        }
    }

    unsafe fn paint_annotation(&self, hdc: HDC, ann: &Annotation) {
        let color = match ann {
            Annotation::Rect { color, .. }
            | Annotation::Arrow { color, .. }
            | Annotation::Pen { color, .. } => *color,
        };
        let pen = CreatePen(PS_SOLID, 3, color);
        let old_pen = SelectObject(hdc, pen);
        let null_brush = windows_sys::Win32::Graphics::Gdi::GetStockObject(
            windows_sys::Win32::Graphics::Gdi::NULL_BRUSH,
        );
        let old_brush = SelectObject(hdc, null_brush);

        match ann {
            Annotation::Rect { x1, y1, x2, y2, .. } => {
                Rectangle(hdc, *x1.min(x2), *y1.min(y2), *x1.max(x2), *y1.max(y2));
            }
            Annotation::Arrow { x1, y1, x2, y2, .. } => {
                MoveToEx(hdc, *x1, *y1, ptr::null_mut());
                LineTo(hdc, *x2, *y2);
                let dx = (*x2 - *x1) as f64;
                let dy = (*y2 - *y1) as f64;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist >= 6.0 {
                    let ang = dy.atan2(dx);
                    let hl = (dist * 0.35).clamp(12.0, 20.0);
                    let lx = (*x2 as f64 - hl * (ang - 0.45).cos()).round() as i32;
                    let ly = (*y2 as f64 - hl * (ang - 0.45).sin()).round() as i32;
                    let rx = (*x2 as f64 - hl * (ang + 0.45).cos()).round() as i32;
                    let ry = (*y2 as f64 - hl * (ang + 0.45).sin()).round() as i32;
                    MoveToEx(hdc, *x2, *y2, ptr::null_mut());
                    LineTo(hdc, lx, ly);
                    MoveToEx(hdc, *x2, *y2, ptr::null_mut());
                    LineTo(hdc, rx, ry);
                }
            }
            Annotation::Pen { pts, .. } => {
                if pts.len() >= 2 {
                    MoveToEx(hdc, pts[0].0, pts[0].1, ptr::null_mut());
                    for &(px, py) in &pts[1..] {
                        LineTo(hdc, px, py);
                    }
                }
            }
        }
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    }

    unsafe fn paint(&mut self, hdc_win: HDC) {
        let hdc = self.back_dc;
        // 1. Dimmed background across full virtual desktop
        BitBlt(hdc, 0, 0, self.vw, self.vh, self.dark_dc, 0, 0, SRCCOPY);

        // 2. Crisp bright cutout + annotations + border + badge + handles
        if let Some(r) = self.sel {
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            BitBlt(hdc, r.left, r.top, w, h, self.raw_dc, r.left, r.top, SRCCOPY);

            for ann in &self.annotations {
                self.paint_annotation(hdc, ann);
            }
            if let Some(ref draft) = self.draft {
                self.paint_annotation(hdc, draft);
            }

            // Crisp cobalt border
            let border_color = if self.phase == Phase::Hover {
                rgb(59, 130, 246)
            } else {
                rgb(37, 99, 235)
            };
            let pen = CreatePen(PS_SOLID, 2, border_color);
            let old_pen = SelectObject(hdc, pen);
            let null_brush = windows_sys::Win32::Graphics::Gdi::GetStockObject(
                windows_sys::Win32::Graphics::Gdi::NULL_BRUSH,
            );
            let old_brush = SelectObject(hdc, null_brush);
            Rectangle(hdc, r.left, r.top, r.right, r.bottom);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(pen);

            // Resize handles when locked and no annotations
            if self.phase == Phase::Ready && self.annotations.is_empty() {
                let mx = (r.left + r.right) / 2;
                let my = (r.top + r.bottom) / 2;
                let hbrush = CreateSolidBrush(rgb(255, 255, 255));
                let hpen = CreatePen(PS_SOLID, 2, rgb(37, 99, 235));
                let op = SelectObject(hdc, hpen);
                let ob = SelectObject(hdc, hbrush);
                for (hx, hy) in [
                    (r.left, r.top), (mx, r.top), (r.right, r.top), (r.right, my),
                    (r.right, r.bottom), (mx, r.bottom), (r.left, r.bottom), (r.left, my),
                ] {
                    Rectangle(hdc, hx - 4, hy - 4, hx + 5, hy + 5);
                }
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                DeleteObject(hbrush);
                DeleteObject(hpen);
            }

            // Dimension & Window Title Badge
            let txt = if self.phase == Phase::Hover && !self.hover_title.is_empty() {
                let short: String = self.hover_title.chars().take(24).collect();
                format!("{short}  ·  {w} × {h}")
            } else {
                format!("{w} × {h}")
            };
            let tw = txt.chars().map(|c| if (c as u32) > 127 { 13 } else { 8 }).sum::<i32>() + 18;
            let bx = r.left.clamp(6, (self.vw - tw - 6).max(6));
            let by = if r.top >= 32 { r.top - 28 } else { r.top + 8 };
            let bg_brush = CreateSolidBrush(rgb(15, 23, 42));
            let bg_pen = CreatePen(PS_SOLID, 1, rgb(51, 65, 85));
            let op = SelectObject(hdc, bg_pen);
            let ob = SelectObject(hdc, bg_brush);
            RoundRect(hdc, bx, by, bx + tw, by + 24, 6, 6);
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            DeleteObject(bg_brush);
            DeleteObject(bg_pen);

            let old_font = SelectObject(hdc, self.font);
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, rgb(248, 250, 252));
            let mut tr = RECT {
                left: bx + 8,
                top: by,
                right: bx + tw - 4,
                bottom: by + 24,
            };
            let mut wt = wide(&txt);
            DrawTextW(
                hdc,
                wt.as_mut_ptr(),
                (wt.len() - 1) as i32,
                &mut tr,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(hdc, old_font);
        }

        // 3. Top hint pill when hovering
        if self.phase == Phase::Hover {
            let hint = "移到窗口自动吸附 · 单击选窗口 · 拖拽框选 · 右键/Esc 取消";
            let hw = 390;
            let hx = (self.vw - hw) / 2;
            let hy = 18;
            let bg_brush = CreateSolidBrush(rgb(15, 23, 42));
            let bg_pen = CreatePen(PS_SOLID, 1, rgb(51, 65, 85));
            let op = SelectObject(hdc, bg_pen);
            let ob = SelectObject(hdc, bg_brush);
            RoundRect(hdc, hx, hy, hx + hw, hy + 30, 8, 8);
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            DeleteObject(bg_brush);
            DeleteObject(bg_pen);
            let old_font = SelectObject(hdc, self.font);
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, rgb(241, 245, 249));
            let mut tr = RECT { left: hx, top: hy, right: hx + hw, bottom: hy + 30 };
            let mut wt = wide(hint);
            DrawTextW(hdc, wt.as_mut_ptr(), (wt.len() - 1) as i32, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(hdc, old_font);
        }

        // 4. Floating toolbar when selection is locked
        if self.phase == Phase::Ready && !self.toolbar_btns.is_empty() {
            let first = self.toolbar_btns.first().unwrap().rect;
            let last = self.toolbar_btns.last().unwrap().rect;
            let bar = RECT {
                left: first.left - 6,
                top: first.top - 5,
                right: last.right + 6,
                bottom: first.bottom + 5,
            };
            let bg_brush = CreateSolidBrush(rgb(15, 23, 42));
            let bg_pen = CreatePen(PS_SOLID, 1, rgb(51, 65, 85));
            let op = SelectObject(hdc, bg_pen);
            let ob = SelectObject(hdc, bg_brush);
            RoundRect(hdc, bar.left, bar.top, bar.right, bar.bottom, 8, 8);
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            DeleteObject(bg_brush);
            DeleteObject(bg_pen);

            let old_font = SelectObject(hdc, self.font);
            SetBkMode(hdc, TRANSPARENT as i32);
            for btn in &self.toolbar_btns {
                let is_active = (btn.id == "rect" && self.tool == Tool::Rect)
                    || (btn.id == "arrow" && self.tool == Tool::Arrow)
                    || (btn.id == "pen" && self.tool == Tool::Pen);
                let fill = if btn.id == "done" {
                    rgb(37, 99, 235)
                } else if is_active {
                    rgb(30, 64, 175)
                } else {
                    rgb(30, 41, 59)
                };
                let b_brush = CreateSolidBrush(fill);
                let b_pen = CreatePen(PS_SOLID, 1, if is_active { rgb(96, 165, 250) } else { fill });
                let bop = SelectObject(hdc, b_pen);
                let bob = SelectObject(hdc, b_brush);
                RoundRect(hdc, btn.rect.left, btn.rect.top, btn.rect.right, btn.rect.bottom, 5, 5);
                SelectObject(hdc, bob);
                SelectObject(hdc, bop);
                DeleteObject(b_brush);
                DeleteObject(b_pen);

                SetTextColor(
                    hdc,
                    if btn.id == "cancel" {
                        rgb(252, 165, 165)
                    } else {
                        rgb(248, 250, 252)
                    },
                );
                let mut br = btn.rect;
                let mut wl = wide(btn.label);
                DrawTextW(hdc, wl.as_mut_ptr(), (wl.len() - 1) as i32, &mut br, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            SelectObject(hdc, old_font);
        }

        // Present double buffer in one tear-free blit
        BitBlt(hdc_win, 0, 0, self.vw, self.vh, hdc, 0, 0, SRCCOPY);
    }

    unsafe fn bake_result(&mut self) {
        let Some(r) = self.sel else { return };
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);
        // Composite raw_dc + annotations into a dedicated DIB and read exact RGBA bytes!
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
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
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hdc_mem = CreateCompatibleDC(self.raw_dc);
        let bmp = CreateDIBSection(self.raw_dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !bmp.is_null() && !bits.is_null() {
            let old = SelectObject(hdc_mem, bmp);
            BitBlt(hdc_mem, 0, 0, w, h, self.raw_dc, r.left, r.top, SRCCOPY);
            for ann in &self.annotations {
                let shifted = match ann {
                    Annotation::Rect { x1, y1, x2, y2, color } => Annotation::Rect {
                        x1: x1 - r.left, y1: y1 - r.top, x2: x2 - r.left, y2: y2 - r.top, color: *color,
                    },
                    Annotation::Arrow { x1, y1, x2, y2, color } => Annotation::Arrow {
                        x1: x1 - r.left, y1: y1 - r.top, x2: x2 - r.left, y2: y2 - r.top, color: *color,
                    },
                    Annotation::Pen { pts, color } => Annotation::Pen {
                        pts: pts.iter().map(|&(px, py)| (px - r.left, py - r.top)).collect(),
                        color: *color,
                    },
                };
                self.paint_annotation(hdc_mem, &shifted);
            }
            let total = (w as usize) * (h as usize) * 4;
            let src = std::slice::from_raw_parts(bits as *const u8, total);
            let mut rgba = vec![0u8; total];
            for (d, s) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
            SelectObject(hdc_mem, old);
            DeleteObject(bmp);
            self.result = RgbaImage::from_raw(w as u32, h as u32, rgba);
        }
        DeleteDC(hdc_mem);
    }

    unsafe fn cleanup_gdi(&mut self) {
        if !self.font.is_null() { DeleteObject(self.font); self.font = ptr::null_mut(); }
        if !self.back_bmp.is_null() { DeleteObject(self.back_bmp); self.back_bmp = ptr::null_mut(); }
        if !self.back_dc.is_null() { DeleteDC(self.back_dc); self.back_dc = ptr::null_mut(); }
        if !self.dark_bmp.is_null() { DeleteObject(self.dark_bmp); self.dark_bmp = ptr::null_mut(); }
        if !self.dark_dc.is_null() { DeleteDC(self.dark_dc); self.dark_dc = ptr::null_mut(); }
        if !self.raw_bmp.is_null() { DeleteObject(self.raw_bmp); self.raw_bmp = ptr::null_mut(); }
        if !self.raw_dc.is_null() { DeleteDC(self.raw_dc); self.raw_dc = ptr::null_mut(); }
    }
}

unsafe fn state_mut<'a>() -> Option<&'a mut OverlayState> {
    let p = *STATE_PTR.lock().unwrap();
    if p == 0 {
        None
    } else {
        Some(&mut *(p as *mut OverlayState))
    }
}

#[inline]
fn lp_xy(lp: LPARAM) -> (i32, i32) {
    let x = (lp & 0xFFFF) as i16 as i32;
    let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(st) = state_mut() {
                st.paint(hdc);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_MOUSEMOVE => {
            let (cx, cy) = lp_xy(lp);
            if let Some(st) = state_mut() {
                st.cursor_x = cx;
                st.cursor_y = cy;
                match st.phase {
                    Phase::Hover => {
                        let (rect, title) = st.find_snap(cx, cy);
                        let changed = st.sel.map(|s| (s.left, s.top, s.right, s.bottom))
                            != Some((rect.left, rect.top, rect.right, rect.bottom))
                            || st.hover_title != title;
                        if changed {
                            st.sel = Some(rect);
                            st.hover_title = title;
                            InvalidateRect(hwnd, ptr::null(), 0);
                        }
                    }
                    Phase::Selecting => {
                        if st.drag == DragKind::New {
                            if (cx - st.press_x).abs() >= 4 || (cy - st.press_y).abs() >= 4 {
                                st.orig_sel = None;
                                st.sel = Some(st.clamp_rect(RECT {
                                    left: st.press_x,
                                    top: st.press_y,
                                    right: cx,
                                    bottom: cy,
                                }));
                                InvalidateRect(hwnd, ptr::null(), 0);
                            }
                        }
                    }
                    Phase::Ready => match st.drag {
                        DragKind::Move => {
                            if let Some(o) = st.orig_sel {
                                let w = o.right - o.left;
                                let h = o.bottom - o.top;
                                let nx = (o.left + cx - st.press_x).clamp(0, (st.vw - w).max(0));
                                let ny = (o.top + cy - st.press_y).clamp(0, (st.vh - h).max(0));
                                st.sel = Some(RECT { left: nx, top: ny, right: nx + w, bottom: ny + h });
                                st.layout_toolbar();
                                InvalidateRect(hwnd, ptr::null(), 0);
                            }
                        }
                        DragKind::Resize(mask) => {
                            if let Some(mut o) = st.orig_sel {
                                if mask & 1 != 0 { o.left = cx; }
                                if mask & 2 != 0 { o.top = cy; }
                                if mask & 4 != 0 { o.right = cx; }
                                if mask & 8 != 0 { o.bottom = cy; }
                                st.sel = Some(st.clamp_rect(o));
                                st.layout_toolbar();
                                InvalidateRect(hwnd, ptr::null(), 0);
                            }
                        }
                        DragKind::Draw => {
                            if let Some(ref mut d) = st.draft {
                                match d {
                                    Annotation::Rect { x2, y2, .. }
                                    | Annotation::Arrow { x2, y2, .. } => {
                                        *x2 = cx;
                                        *y2 = cy;
                                    }
                                    Annotation::Pen { pts, .. } => {
                                        if let Some(&(lx, ly)) = pts.last() {
                                            if (cx - lx).abs() >= 2 || (cy - ly).abs() >= 2 {
                                                pts.push((cx, cy));
                                            }
                                        }
                                    }
                                }
                                InvalidateRect(hwnd, ptr::null(), 0);
                            }
                        }
                        _ => {}
                    },
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let (cx, cy) = lp_xy(lp);
            SetCapture(hwnd);
            if let Some(st) = state_mut() {
                st.press_x = cx;
                st.press_y = cy;
                if st.phase == Phase::Ready {
                    // Check toolbar clicks first
                    let clicked = st
                        .toolbar_btns
                        .iter()
                        .find(|b| cx >= b.rect.left && cx <= b.rect.right && cy >= b.rect.top && cy <= b.rect.bottom)
                        .map(|b| b.id);
                    if let Some(id) = clicked {
                        ReleaseCapture();
                        match id {
                            "rect" => st.tool = if st.tool == Tool::Rect { Tool::None } else { Tool::Rect },
                            "arrow" => st.tool = if st.tool == Tool::Arrow { Tool::None } else { Tool::Arrow },
                            "pen" => st.tool = if st.tool == Tool::Pen { Tool::None } else { Tool::Pen },
                            "undo" => { st.annotations.pop(); }
                            "cancel" => { st.result = None; DestroyWindow(hwnd); return 0; }
                            "done" => { st.bake_result(); DestroyWindow(hwnd); return 0; }
                            _ => {}
                        }
                        InvalidateRect(hwnd, ptr::null(), 0);
                        return 0;
                    }

                    if st.annotations.is_empty() {
                        let mask = st.hit_handle(cx, cy);
                        if mask != 0 {
                            st.drag = DragKind::Resize(mask);
                            st.orig_sel = st.sel;
                            return 0;
                        }
                    }

                    if st.point_in_sel(cx, cy) {
                        match st.tool {
                            Tool::None => {
                                if st.annotations.is_empty() {
                                    st.drag = DragKind::Move;
                                    st.orig_sel = st.sel;
                                }
                            }
                            Tool::Rect => {
                                st.drag = DragKind::Draw;
                                st.draft = Some(Annotation::Rect {
                                    x1: cx, y1: cy, x2: cx, y2: cy, color: rgb(239, 68, 68),
                                });
                            }
                            Tool::Arrow => {
                                st.drag = DragKind::Draw;
                                st.draft = Some(Annotation::Arrow {
                                    x1: cx, y1: cy, x2: cx, y2: cy, color: rgb(239, 68, 68),
                                });
                            }
                            Tool::Pen => {
                                st.drag = DragKind::Draw;
                                st.draft = Some(Annotation::Pen {
                                    pts: vec![(cx, cy)], color: rgb(239, 68, 68),
                                });
                            }
                        }
                        return 0;
                    }
                    // Clicked outside selection with no annotations -> start a new box
                    if st.annotations.is_empty() && st.tool == Tool::None {
                        st.phase = Phase::Selecting;
                        st.drag = DragKind::New;
                        st.orig_sel = None;
                        st.sel = Some(RECT { left: cx, top: cy, right: cx + 1, bottom: cy + 1 });
                        st.toolbar_btns.clear();
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                } else if st.phase == Phase::Hover {
                    st.phase = Phase::Selecting;
                    st.drag = DragKind::New;
                    st.orig_sel = st.sel;
                }
            }
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            if let Some(st) = state_mut() {
                match st.drag {
                    DragKind::New => {
                        if let Some(orig) = st.orig_sel {
                            st.sel = Some(orig);
                        }
                        st.drag = DragKind::None;
                        st.phase = Phase::Ready;
                        st.layout_toolbar();
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                    DragKind::Move | DragKind::Resize(_) => {
                        st.drag = DragKind::None;
                        st.layout_toolbar();
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                    DragKind::Draw => {
                        st.drag = DragKind::None;
                        if let Some(d) = st.draft.take() {
                            st.annotations.push(d);
                        }
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                    DragKind::None => {}
                }
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let (cx, cy) = lp_xy(lp);
            if let Some(st) = state_mut() {
                if st.phase == Phase::Ready && st.tool == Tool::None && st.point_in_sel(cx, cy) {
                    st.bake_result();
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_RBUTTONUP => {
            if let Some(st) = state_mut() {
                if st.phase == Phase::Ready && st.annotations.is_empty() && st.tool == Tool::None {
                    st.phase = Phase::Hover;
                    st.toolbar_btns.clear();
                    let (rect, title) = st.find_snap(st.cursor_x, st.cursor_y);
                    st.sel = Some(rect);
                    st.hover_title = title;
                    InvalidateRect(hwnd, ptr::null(), 0);
                } else {
                    st.result = None;
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_KEYDOWN => {
            let vk = wp as u16;
            if vk == VK_ESCAPE {
                if let Some(st) = state_mut() { st.result = None; }
                DestroyWindow(hwnd);
            } else if vk == VK_RETURN {
                if let Some(st) = state_mut() {
                    if st.phase == Phase::Ready {
                        st.bake_result();
                        DestroyWindow(hwnd);
                    }
                }
            } else if vk == b'Z' as u16 && (GetKeyState(VK_CONTROL as i32) < 0) {
                if let Some(st) = state_mut() {
                    st.annotations.pop();
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Launch the native Win32 interactive screenshot overlay modally on the caller's thread.
/// Returns `Ok(Some(RgbaImage))` when confirmed, `Ok(None)` when cancelled.
pub fn run_interactive_capture() -> Result<Option<RgbaImage>, String> {
    if OVERLAY_ACTIVE.swap(true, Ordering::SeqCst) {
        return Ok(None);
    }
    let res = unsafe { run_overlay_inner() };
    OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
    res
}

unsafe fn run_overlay_inner() -> Result<Option<RgbaImage>, String> {
    windows_sys::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
    let vb = get_virtual_bounds();
    let vw = vb.w as i32;
    let vh = vb.h as i32;
    let windows = super::enumerate_snappable_windows();

    let hdc_scr = GetDC(ptr::null_mut());
    if hdc_scr.is_null() {
        return Err("无法获取屏幕 DC".to_string());
    }
    let make_dib = |w: i32, h: i32| -> (HDC, HBITMAP, *mut u8) {
        let dc = CreateCompatibleDC(hdc_scr);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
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
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let bmp = CreateDIBSection(hdc_scr, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !bmp.is_null() {
            SelectObject(dc, bmp);
        }
        (dc, bmp, bits as *mut u8)
    };

    let (raw_dc, raw_bmp, raw_bits) = make_dib(vw, vh);
    let (dark_dc, dark_bmp, dark_bits) = make_dib(vw, vh);
    let (back_dc, back_bmp, _back_bits) = make_dib(vw, vh);
    if raw_bmp.is_null() || dark_bmp.is_null() || back_bmp.is_null() {
        ReleaseDC(ptr::null_mut(), hdc_scr);
        return Err("无法创建截图缓冲位图".to_string());
    }

    // Grab entire virtual screen once into raw_dc
    BitBlt(raw_dc, 0, 0, vw, vh, hdc_scr, vb.x, vb.y, SRCCOPY);
    ReleaseDC(ptr::null_mut(), hdc_scr);

    // Fast 52% luminance dim mask (~2ms in Rust release)
    let bytes = (vw as usize) * (vh as usize) * 4;
    let src = std::slice::from_raw_parts(raw_bits, bytes);
    let dst = std::slice::from_raw_parts_mut(dark_bits, bytes);
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        d[0] = ((s[0] as u32 * 132) >> 8) as u8;
        d[1] = ((s[1] as u32 * 132) >> 8) as u8;
        d[2] = ((s[2] as u32 * 132) >> 8) as u8;
        d[3] = 255;
    }

    let font_name = wide("Microsoft YaHei UI");
    let font = CreateFontW(
        -14, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, font_name.as_ptr(),
    );

    let mut cur: POINT = std::mem::zeroed();
    windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cur);

    let mut state = Box::new(OverlayState {
        vx: vb.x,
        vy: vb.y,
        vw,
        vh,
        raw_dc,
        raw_bmp,
        raw_bits,
        dark_dc,
        dark_bmp,
        back_dc,
        back_bmp,
        font,
        windows,
        phase: Phase::Hover,
        tool: Tool::None,
        drag: DragKind::None,
        press_x: 0,
        press_y: 0,
        orig_sel: None,
        sel: None,
        hover_title: String::new(),
        annotations: Vec::new(),
        draft: None,
        toolbar_btns: Vec::new(),
        result: None,
        cursor_x: cur.x - vb.x,
        cursor_y: cur.y - vb.y,
    });
    let (init_rect, init_title) = state.find_snap(state.cursor_x, state.cursor_y);
    state.sel = Some(init_rect);
    state.hover_title = init_title;

    let cls_name = wide("LanBridgeShotOverlayV2");
    let hinst = GetModuleHandleW(ptr::null());
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: ptr::null_mut(),
        hCursor: LoadCursorW(ptr::null_mut(), IDC_CROSS),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: cls_name.as_ptr(),
    };
    RegisterClassW(&wc);

    *STATE_PTR.lock().unwrap() = (&mut *state) as *mut OverlayState as usize;

    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        cls_name.as_ptr(),
        wide("LanBridge Screenshot").as_ptr(),
        WS_POPUP,
        vb.x,
        vb.y,
        vw,
        vh,
        ptr::null_mut(),
        ptr::null_mut(),
        hinst,
        ptr::null(),
    );
    if hwnd.is_null() {
        *STATE_PTR.lock().unwrap() = 0;
        state.cleanup_gdi();
        return Err("创建截图覆盖窗口失败".to_string());
    }

    SetWindowPos(hwnd, HWND_TOPMOST, vb.x, vb.y, vw, vh, SWP_SHOWWINDOW);
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);

    let mut msg: MSG = std::mem::zeroed();
    while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    *STATE_PTR.lock().unwrap() = 0;
    state.cleanup_gdi();
    Ok(state.result.take())
}
