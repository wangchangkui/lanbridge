//! Windows and displays, from the X server and the window manager.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask,
};

use super::x::x;
use crate::win::{hop, Monitor, Rect, Win, POINTER_TITLE};

pub fn dpi_aware() {}

/// A window property as 32-bit values: atoms, window ids, numbers.
fn numbers(w: u32, prop: u32) -> Vec<u32> {
    let Some(x) = x() else { return Vec::new() };
    let r = x.c.get_property(false, w, prop, AtomEnum::ANY, 0, 4096).ok().and_then(|c| c.reply().ok());
    r.and_then(|r| r.value32().map(|v| v.collect())).unwrap_or_default()
}

fn text(w: u32, prop: u32) -> String {
    let Some(x) = x() else { return String::new() };
    let r = x.c.get_property(false, w, prop, AtomEnum::ANY, 0, 1024).ok().and_then(|c| c.reply().ok());
    r.map(|r| String::from_utf8_lossy(&r.value).to_string()).unwrap_or_default()
}

fn pid_of(w: u32) -> u32 {
    x().and_then(|x| numbers(w, x.atoms._NET_WM_PID).first().copied()).unwrap_or(0)
}

fn rect_of(w: u32) -> Option<Rect> {
    let x = x()?;
    let g = x.c.get_geometry(w).ok()?.reply().ok()?;
    let p = x.c.translate_coordinates(w, x.root, 0, 0).ok()?.reply().ok()?;
    Some(Rect { x: p.dst_x as i32, y: p.dst_y as i32, w: g.width as i32, h: g.height as i32 })
}

pub fn info(hwnd: isize) -> Option<Win> {
    let (x, w) = (x()?, u32::try_from(hwnd).ok().filter(|w| *w != 0)?);
    let rect = rect_of(w)?;
    let title = text(w, x.atoms._NET_WM_NAME);
    let title = if title.is_empty() { text(w, AtomEnum::WM_NAME.into()) } else { title };
    // Two names, each ending in a zero byte: the instance and the class.
    let class = text(w, AtomEnum::WM_CLASS.into()).trim_end_matches('\0').rsplit('\0').next().unwrap_or("").to_string();
    let pid = pid_of(w);
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).map(|p| p.to_string_lossy().trim_end_matches(" (deleted)").to_string()).unwrap_or_default();
    let process = exe.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&class).to_lowercase();
    Some(Win { hwnd, title, process, path: exe, class, pid, rect, elevated: false })
}

pub fn foreground_hwnd() -> isize {
    x().and_then(|x| numbers(x.root, x.atoms._NET_ACTIVE_WINDOW).first().copied()).unwrap_or(0) as isize
}

pub fn foreground() -> Option<Win> {
    info(foreground_hwnd())
}

/// Windows the window manager looks after, front first.
fn managed() -> Vec<u32> {
    let Some(x) = x() else { return Vec::new() };
    let mut v = numbers(x.root, x.atoms._NET_CLIENT_LIST_STACKING);
    if v.is_empty() {
        v = numbers(x.root, x.atoms._NET_CLIENT_LIST);
    }
    v.reverse();
    v
}

/// Titled app windows, front first (including LanBridge's own window).
pub fn list() -> Vec<Win> {
    let Some(x) = x() else { return Vec::new() };
    managed()
        .into_iter()
        .filter(|&w| {
            let kinds = numbers(w, x.atoms._NET_WM_WINDOW_TYPE);
            !kinds.contains(&x.atoms._NET_WM_WINDOW_TYPE_DESKTOP) && !kinds.contains(&x.atoms._NET_WM_WINDOW_TYPE_DOCK)
        })
        .filter_map(|w| info(w as isize))
        .filter(|w| !w.title.is_empty() && w.title != POINTER_TITLE)
        .collect()
}

pub fn minimized(hwnd: isize) -> bool {
    x().is_some_and(|x| numbers(hwnd as u32, x.atoms._NET_WM_STATE).contains(&x.atoms._NET_WM_STATE_HIDDEN))
}

/// Menus are found through the app's accessibility tree instead.
pub fn popups_of(_win: &Win) -> Vec<isize> {
    Vec::new()
}

pub fn own_rects() -> Vec<Rect> {
    Vec::new()
}

/// Whether windows can be see-through, which takes a compositor.
pub fn composited() -> bool {
    let owner = || {
        let x = x()?;
        let name = x.c.intern_atom(true, b"_NET_WM_CM_S0").ok()?.reply().ok()?.atom;
        Some(x.c.get_selection_owner(name).ok()?.reply().ok()?.owner)
    };
    owner().is_some_and(|w| w != 0)
}

pub fn is_own_at(_px: i32, _py: i32) -> bool {
    false
}

pub fn is_own(_hwnd: isize) -> bool {
    false
}

pub fn dodge(px: i32, py: i32) -> bool {
    hop(px, py)
}

/// The whole desktop, across displays.
pub(super) fn desktop() -> Rect {
    x().and_then(|x| rect_of(x.root)).unwrap_or(Rect { x: 0, y: 0, w: 1, h: 1 })
}

pub fn display_of(hwnd: isize) -> Rect {
    let mons = monitors();
    let of_window = u32::try_from(hwnd).ok().filter(|w| *w != 0).and_then(rect_of).and_then(|r| {
        let (cx, cy) = r.center();
        mons.iter().find(|m| m.rect.contains(cx, cy))
    });
    of_window.or_else(|| mons.iter().find(|m| m.primary)).or(mons.first()).map_or_else(desktop, |m| m.rect)
}

pub fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = x()
        .and_then(|x| x.c.randr_get_monitors(x.root, true).ok()?.reply().ok())
        .map(|r| {
            r.monitors
                .iter()
                .filter_map(|m| {
                    let rect = Rect {
                        x: m.x as i32,
                        y: m.y as i32,
                        w: m.width as i32,
                        h: m.height as i32,
                    };
                    (rect.w > 0 && rect.h > 0).then_some(Monitor {
                        id: 0,
                        primary: m.primary || (rect.x == 0 && rect.y == 0),
                        rect,
                        work_rect: rect,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() {
        let d = desktop();
        return vec![Monitor { id: 1, primary: true, rect: d, work_rect: d }];
    }
    list.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then_with(|| a.rect.x.cmp(&b.rect.x))
            .then_with(|| a.rect.y.cmp(&b.rect.y))
    });
    for (idx, m) in list.iter_mut().enumerate() {
        m.id = idx + 1;
    }
    list
}

pub fn move_window_to_monitor(hwnd: isize, dst: &Monitor) -> Result<Rect, String> {
    let (Some(x), Ok(w)) = (x(), u32::try_from(hwnd)) else {
        return Err("X11 连接不可用或窗口无效".into());
    };
    let cur = rect_of(w).unwrap_or(Rect { x: 0, y: 0, w: 800, h: 600 });
    let nw = cur.w.clamp(200, dst.rect.w.max(200));
    let nh = cur.h.clamp(150, dst.rect.h.max(150));
    let nx = dst.rect.x + ((dst.rect.w - nw) / 2).max(0);
    let ny = dst.rect.y + ((dst.rect.h - nh) / 2).max(0);
    let aux = ConfigureWindowAux::new()
        .x(nx)
        .y(ny)
        .width(nw as u32)
        .height(nh as u32);
    let _ = x.c.configure_window(w, &aux);
    let _ = x.c.flush();
    let _ = activate(hwnd);
    Ok(rect_of(w).unwrap_or(Rect { x: nx, y: ny, w: nw, h: nh }))
}

pub fn activate(hwnd: isize) -> bool {
    let Some(x) = x() else { return false };
    if foreground_hwnd() == hwnd {
        return true;
    }
    // 2 marks the request as coming from a tool acting for the user, so it isn't held back.
    let ask = ClientMessageEvent::new(32, hwnd as u32, x.atoms._NET_ACTIVE_WINDOW, [2, 0, 0, 0, 0]);
    let _ = x.c.send_event(false, x.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ask);
    let _ = x.c.flush();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(700) {
        if foreground_hwnd() == hwnd {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}
