//! Windows and displays. What each system does differently is in `sys`.

use serde::Serialize;

pub use crate::sys::win::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let w = (self.x + self.w).min(o.x + o.w) - x;
        let h = (self.y + self.h).min(o.y + o.h) - y;
        (w > 0 && h > 0).then_some(Rect { x, y, w, h })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Monitor {
    /// 1-based display index (primary display is 1, others sorted left-to-right, top-to-bottom).
    pub id: usize,
    pub primary: bool,
    pub rect: Rect,
    pub work_rect: Rect,
}

pub fn monitor_of_rect(r: Rect, mons: &[Monitor]) -> Monitor {
    if mons.is_empty() {
        return Monitor {
            id: 1,
            primary: true,
            rect: Rect { x: 0, y: 0, w: 1920, h: 1080 },
            work_rect: Rect { x: 0, y: 0, w: 1920, h: 1040 },
        };
    }
    let (cx, cy) = r.center();
    if let Some(m) = mons.iter().find(|m| m.rect.contains(cx, cy)) {
        return *m;
    }
    // Fall back to largest intersection area, else primary.
    mons.iter()
        .filter_map(|m| m.rect.intersect(&r).map(|i| (i.w as i64 * i.h as i64, *m)))
        .max_by_key(|(area, _)| *area)
        .map(|(_, m)| m)
        .unwrap_or(mons[0])
}

pub fn monitor_of_window(hwnd: isize, mons: &[Monitor]) -> Monitor {
    if hwnd != 0 {
        if let Some(w) = info(hwnd) {
            if w.rect.w > 0 && w.rect.h > 0 {
                return monitor_of_rect(w.rect, mons);
            }
        }
        let d = display_of(hwnd);
        if d.w > 0 && d.h > 0 {
            return monitor_of_rect(d, mons);
        }
    }
    mons.first().copied().unwrap_or(Monitor {
        id: 1,
        primary: true,
        rect: Rect { x: 0, y: 0, w: 1920, h: 1080 },
        work_rect: Rect { x: 0, y: 0, w: 1920, h: 1040 },
    })
}

#[derive(Debug, Clone, Default)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    /// Lower-case program name: "chrome", "google chrome", "gnome-terminal-server".
    pub process: String,
    pub path: String,
    /// Window class, which tells a console apart from a GUI run by the same program.
    pub class: String,
    pub pid: u32,
    pub rect: Rect,
    /// Runs above our privilege level, so the system drops our input.
    pub elevated: bool,
}

type Mover = Box<dyn Fn(i32) + Send + Sync>;
static MOVER: std::sync::OnceLock<Mover> = std::sync::OnceLock::new();

/// How to move SkyShot's own window to a new height, on systems where only the interface can.
pub fn set_mover(f: impl Fn(i32) + Send + Sync + 'static) {
    let _ = MOVER.set(Box::new(f));
}

/// If our own bar covers a click target, hop it to the other end of the screen.
#[allow(dead_code)] // Windows moves its window directly
pub(crate) fn hop(x: i32, y: i32) -> bool {
    let (Some(r), Some(mover)) = (own_rects().into_iter().find(|r| r.contains(x, y)), MOVER.get()) else { return false };
    let d = display_of(foreground_hwnd());
    mover(if y > d.y + d.h / 2 { d.y + 40 } else { d.y + d.h - r.h - 72 });
    // The move happens on the interface's own thread.
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        if !own_rects().iter().any(|r| r.contains(x, y)) {
            break;
        }
    }
    true
}

/// SkyShot's own cursor, which shows the user where a click is about to go. The interface draws
/// it in a small window that lets every click through.
pub trait Pointer: Send + Sync {
    /// Moves it there and comes back once it has arrived, or as soon as `go` says no.
    fn fly(&self, x: i32, y: i32, go: &dyn Fn() -> bool);
    /// Puts it there at once, to keep up with a drag.
    fn lead(&self, x: i32, y: i32);
    fn tap(&self);
    fn tap_kind(&self, button: &str) {
        let _ = button;
        self.tap();
    }
    fn fade_out(&self) {}
    /// What it covers right now.
    fn covers(&self) -> Vec<Rect>;
    /// Keeps it out of pictures of the screen while the model's is taken.
    fn unseen(&self, on: bool);
}

/// The title of the cursor's window. It isn't in anyone's way, so it isn't counted as an app window.
pub const POINTER_TITLE: &str = "SkyShot cursor";
static POINTER: std::sync::OnceLock<Box<dyn Pointer>> = std::sync::OnceLock::new();

pub fn set_pointer(p: impl Pointer + 'static) {
    let _ = POINTER.set(Box::new(p));
}

/// Lazily initializes the built-in pure-Rust native neon aurora cursor & click ripple overlay.
pub fn ensure_default_pointer() {
    #[cfg(windows)]
    {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            if POINTER.get().is_none() {
                if let Some(p) = crate::pointer_fx::win32_overlay::Win32AuroraPointer::spawn() {
                    set_pointer(p);
                }
            }
        });
    }
}

/// Smoothly fades out the AI cursor aura when a task finishes or stops.
pub fn fade_pointer() {
    if let Some(p) = pointer() {
        p.fade_out();
    }
}

pub(crate) fn pointer() -> Option<&'static dyn Pointer> {
    POINTER.get().map(|p| &**p)
}

/// The window the user was in before they came to SkyShot.
pub fn last_external() -> Option<Win> {
    list().into_iter().find(|w| !minimized(w.hwnd))
}
