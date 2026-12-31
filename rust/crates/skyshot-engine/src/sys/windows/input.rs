//! SendInput.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

use crate::win::{keyboard_layout, virtual_screen, Rect};

pub type Key = VIRTUAL_KEY;
pub const SHIFT: Key = VK_SHIFT;
pub const PLUS: Key = VK_OEM_PLUS;

fn send(inputs: &[INPUT]) -> Result<(), String> {
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n as usize == inputs.len() {
        Ok(())
    } else {
        Err("Windows blocked the input (secure or elevated window)".into())
    }
}

/// Windows maps 0-65536 back to a pixel by rounding down, so aim for the pixel's centre.
/// Aiming for its edge lands one pixel short on wide desktops.
fn normalized(x: i32, y: i32, v: Rect) -> (i32, i32) {
    let n = |p: i32, len: i32| (((p as i64 * 2 + 1) * 65536) / (len.max(1) as i64 * 2)) as i32;
    (n(x - v.x, v.w), n(y - v.y, v.h))
}

fn mouse(x: i32, y: i32, flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    let (nx, ny) = normalized(x, y, virtual_screen());
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: data as u32,
                dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut f = KEYBD_EVENT_FLAGS(0);
    if up {
        f |= KEYEVENTF_KEYUP;
    }
    if matches!(
        vk,
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_DELETE | VK_INSERT | VK_LWIN | VK_APPS
    ) {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    // Browsers and games read the scan code; without one, the key arrives nameless.
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: f, time: 0, dwExtraInfo: 0 } },
    }
}

/// How one character gets typed.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stroke {
    /// A key that exists on the user's keyboard, with or without Shift.
    Key(VIRTUAL_KEY, bool),
    /// Anything else, sent as a character. Apps look these up late, so a burst of them
    /// can turn into copies of the last one. They have to be sent slowly, one at a time.
    Char(char),
}

fn stroke(c: char, layout: HKL, plain: bool) -> Stroke {
    match c {
        '\n' => return Stroke::Key(VK_RETURN, false),
        '\t' => return Stroke::Key(VK_TAB, false),
        _ if !plain || !(' '..='~').contains(&c) => return Stroke::Char(c),
        _ => {}
    }
    let r = unsafe { VkKeyScanExW(c as u16, layout) };
    let (vk, shift) = ((r & 0xff) as u16, (r >> 8) & 0xff);
    // Needs AltGr, isn't on this keyboard, or is an accent key that waits for the next letter.
    if r == -1 || shift > 1 || unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_CHAR, Some(layout)) } & 0x8000_0000 != 0 {
        return Stroke::Char(c);
    }
    Stroke::Key(VIRTUAL_KEY(vk), shift == 1)
}

/// Chinese, Japanese and Korean input methods would swallow plain letters.
fn composes(layout: HKL) -> bool {
    matches!(layout.0 as usize & 0x3ff, 0x04 | 0x11 | 0x12)
}

/// Pause after each `Stroke::Char`. 6 ms is known to lose text in Windows 11 Notepad.
const CHAR_PAUSE_MS: u64 = 12;

fn unicode(unit: u16, up: bool) -> INPUT {
    let f = if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: f, time: 0, dwExtraInfo: 0 } },
    }
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).ok()? };
    Some((pt.x, pt.y))
}

pub fn move_to(x: i32, y: i32, _dragging: bool) -> Result<(), String> {
    send(&[mouse(x, y, MOUSEEVENTF_MOVE, 0)])
}

pub fn button(x: i32, y: i32, right: bool, down: bool, _count: u8) -> Result<(), String> {
    // Ensure cursor is at (x, y) first, then emit a pure hardware-style button event
    // WITHOUT MOUSEEVENTF_ABSOLUTE (dx=0, dy=0). DirectX / Unreal Engine games (e.g. Delta Force)
    // often ignore button packets that carry synthetic ABSOLUTE coordinates.
    let _ = (x, y);
    let flag = match (right, down) {
        (false, true) => MOUSEEVENTF_LEFTDOWN,
        (false, false) => MOUSEEVENTF_LEFTUP,
        (true, true) => MOUSEEVENTF_RIGHTDOWN,
        (true, false) => MOUSEEVENTF_RIGHTUP,
    };
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flag,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send(&[inp])
}

/// One notch: positive is down or right.
pub fn wheel(way: i32, horizontal: bool) -> Result<(), String> {
    let (step, flag) = if horizontal { (120 * way, MOUSEEVENTF_HWHEEL) } else { (-120 * way, MOUSEEVENTF_WHEEL) };
    let mut i = mouse(0, 0, flag, step);
    i.Anonymous.mi.dwFlags = flag;
    send(&[i])
}

pub fn chord(keys: &[Key], down: bool) -> Result<(), String> {
    send(&keys.iter().map(|k| key(*k, !down)).collect::<Vec<_>>())
}

/// Text on its way into one window.
pub struct Typist(Vec<Stroke>);

impl Typist {
    pub fn new(text: &str, into: isize) -> Self {
        let layout = keyboard_layout(into);
        let plain = !composes(layout) && unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 == 0;
        Self(text.chars().map(|c| stroke(c, layout, plain)).collect())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Sends the next few characters from `i`. Returns how many went, and the pause they need.
    pub fn send(&mut self, i: usize) -> Result<(usize, u64), String> {
        let mut batch = Vec::with_capacity(32);
        if let Stroke::Char(c) = self.0[i] {
            let mut b = [0u16; 2];
            for u in c.encode_utf16(&mut b) {
                batch.extend([unicode(*u, false), unicode(*u, true)]);
            }
            send(&batch)?;
            return Ok((1, CHAR_PAUSE_MS));
        }
        let mut n = 0;
        for s in self.0[i..].iter().take(8) {
            let Stroke::Key(vk, shift) = *s else { break };
            if shift {
                batch.push(key(VK_SHIFT, false));
            }
            batch.extend([key(vk, false), key(vk, true)]);
            if shift {
                batch.push(key(VK_SHIFT, true));
            }
            n += 1;
            // Enter can move the focus, so stop and let the caller look again.
            if vk == VK_RETURN {
                break;
            }
        }
        send(&batch)?;
        Ok((n, 6))
    }
}

/// The key, and whether it needs Shift, as "?" does.
pub fn parse_key(k: &str) -> Result<(Key, bool), String> {
    let mut ch = k.chars();
    let shift = match (ch.next(), ch.next()) {
        (Some(c), None) if !c.is_alphanumeric() => {
            let r = unsafe { VkKeyScanW(c as u16) };
            r != -1 && r >> 8 == 1
        }
        _ => false,
    };
    Ok((named(k)?, shift))
}

fn named(k: &str) -> Result<Key, String> {
    Ok(match k {
        "ctrl" | "control" => VK_CONTROL,
        "alt" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" | "windows" | "super" | "meta" | "cmd" => VK_LWIN,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" => VK_PRIOR,
        "pagedown" | "pgdn" => VK_NEXT,
        "menu" | "apps" => VK_APPS,
        "volumeup" => VK_VOLUME_UP,
        "volumedown" => VK_VOLUME_DOWN,
        "mute" => VK_VOLUME_MUTE,
        "playpause" => VK_MEDIA_PLAY_PAUSE,
        "nexttrack" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" => VK_MEDIA_PREV_TRACK,
        "printscreen" => VK_SNAPSHOT,
        _ => {
            if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=24).contains(n)) {
                return Ok(VIRTUAL_KEY(VK_F1.0 + n - 1));
            }
            let mut ch = k.chars();
            match (ch.next(), ch.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => VIRTUAL_KEY(c.to_ascii_uppercase() as u16),
                (Some(c), None) => {
                    let vk = unsafe { VkKeyScanW(c as u16) };
                    if vk == -1 {
                        return Err(format!("unknown key \"{k}\""));
                    }
                    VIRTUAL_KEY((vk & 0xff) as u16)
                }
                _ => return Err(format!("unknown key \"{k}\"")),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_land_on_the_exact_pixel() {
        for v in [Rect { x: 0, y: 0, w: 1920, h: 1080 }, Rect { x: -2560, y: -300, w: 6400, h: 2160 }, Rect { x: 0, y: 0, w: 1366, h: 768 }] {
            for (x, y) in (0..v.w).map(|i| (v.x + i, v.y + i % v.h)) {
                let (nx, ny) = normalized(x, y, v);
                let back = (v.x + ((nx as i64 * v.w as i64) >> 16) as i32, v.y + ((ny as i64 * v.h as i64) >> 16) as i32);
                assert_eq!(back, (x, y));
            }
        }
    }

    #[test]
    fn odd_characters_are_never_sent_as_keys() {
        let layout = unsafe { GetKeyboardLayout(0) };
        for c in ['é', '“', 'न', '你', '😀'] {
            assert_eq!(stroke(c, layout, true), Stroke::Char(c));
        }
        assert_eq!(stroke('a', layout, false), Stroke::Char('a'));
        assert_eq!(stroke('\n', layout, false), Stroke::Key(VK_RETURN, false));
    }
}
