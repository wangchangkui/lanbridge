//! Mouse and keyboard events, posted where the hardware's own come in.

use super::ffi::*;

/// A virtual key code, and the modifier flag it sets if it is a modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key(u16, u64);

const SHIFT_FLAG: u64 = 0x20000;
pub const SHIFT: Key = Key(56, SHIFT_FLAG);
pub const PLUS: Key = Key(24, 0);

fn post(e: Ref) -> Result<(), String> {
    let e = Cf(e).some().ok_or("macOS refused the input")?;
    unsafe { CGEventPost(0, e.0) };
    Ok(())
}

fn mouse(kind: u32, x: i32, y: i32, right: bool, count: u8) -> Result<(), String> {
    unsafe {
        let e = CGEventCreateMouseEvent(std::ptr::null(), kind, CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 }, right as u32);
        if !e.is_null() {
            // Field 1 is the click count, which is how apps know a double-click.
            CGEventSetIntegerValueField(e, 1, count as i64);
            CGEventSetFlags(e, 0);
        }
        post(e)
    }
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let e = Cf(CGEventCreate(std::ptr::null())).some()?;
        let p = CGEventGetLocation(e.0);
        Some((p.x.round() as i32, p.y.round() as i32))
    }
}

pub fn move_to(x: i32, y: i32, dragging: bool) -> Result<(), String> {
    mouse(if dragging { 6 } else { 5 }, x, y, false, 0)
}

pub fn button(x: i32, y: i32, right: bool, down: bool, count: u8) -> Result<(), String> {
    let kind = match (right, down) {
        (false, true) => 1,
        (false, false) => 2,
        (true, true) => 3,
        (true, false) => 4,
    };
    mouse(kind, x, y, right, count)
}

/// One notch, about three lines: positive is down or right.
pub fn wheel(way: i32, horizontal: bool) -> Result<(), String> {
    let n = -3 * way;
    let (v, h) = if horizontal { (0, n) } else { (n, 0) };
    post(unsafe { CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, v, h, 0) })
}

fn stroke(code: u16, down: bool, flags: u64) -> Result<(), String> {
    unsafe {
        let e = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
        if !e.is_null() {
            CGEventSetFlags(e, flags);
        }
        post(e)
    }
}

pub fn chord(keys: &[Key], down: bool) -> Result<(), String> {
    let mut flags = if down { 0 } else { keys.iter().fold(0, |f, k| f | k.1) };
    for k in keys {
        flags = if down { flags | k.1 } else { flags & !k.1 };
        stroke(k.0, down, flags)?;
    }
    Ok(())
}

/// Text on its way into one window.
pub struct Typist(Vec<char>);

impl Typist {
    pub fn new(text: &str, _into: isize) -> Self {
        Self(text.chars().collect())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Sends the character at `i`. Returns how many went, and the pause they need.
    pub fn send(&mut self, i: usize) -> Result<(usize, u64), String> {
        let c = self.0[i];
        let code = match c {
            '\n' => 36,
            '\t' => 48,
            _ => 0,
        };
        for down in [true, false] {
            if code != 0 {
                stroke(code, down, 0)?;
                continue;
            }
            // The event carries the character itself, whatever the keyboard layout.
            unsafe {
                let e = CGEventCreateKeyboardEvent(std::ptr::null(), 0, down);
                if !e.is_null() {
                    let mut b = [0u16; 2];
                    let s = c.encode_utf16(&mut b);
                    CGEventSetFlags(e, 0);
                    CGEventKeyboardSetUnicodeString(e, s.len(), s.as_ptr());
                }
                post(e)?;
            }
        }
        Ok((1, 4))
    }
}

/// The key, and whether it needs Shift, as "?" does. Codes are for the US layout.
pub fn parse_key(k: &str) -> Result<(Key, bool), String> {
    let plain = |c: u16| Ok((Key(c, 0), false));
    match k {
        "cmd" | "command" | "win" | "windows" | "super" | "meta" => Ok((Key(55, 0x100000), false)),
        "ctrl" | "control" => Ok((Key(59, 0x40000), false)),
        "alt" | "option" | "opt" => Ok((Key(58, 0x80000), false)),
        "shift" => Ok((SHIFT, false)),
        "enter" | "return" => plain(36),
        "tab" => plain(48),
        "space" => plain(49),
        "backspace" => plain(51),
        "esc" | "escape" => plain(53),
        "delete" | "del" => plain(117),
        "insert" | "ins" => plain(114),
        "home" => plain(115),
        "end" => plain(119),
        "pageup" | "pgup" => plain(116),
        "pagedown" | "pgdn" => plain(121),
        "left" => plain(123),
        "right" => plain(124),
        "down" => plain(125),
        "up" => plain(126),
        "volumeup" => plain(72),
        "volumedown" => plain(73),
        "mute" => plain(74),
        _ => {
            const F: [u16; 20] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90];
            if let Some(c) = k.strip_prefix('f').and_then(|n| n.parse::<usize>().ok()).and_then(|n| F.get(n.wrapping_sub(1))) {
                return plain(*c);
            }
            let mut ch = k.chars();
            let (Some(c), None) = (ch.next(), ch.next()) else { return Err(format!("unknown key \"{k}\"")) };
            // Position in these rows is the key code.
            const PLAIN: &str = "asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.\0\0`";
            const SHIFTED: &str = "ASDFHGZXCV\0BQWERYT!@#$^%+(&_*)}OU{IP\0LJ\"K:|<?NM>\0\0~";
            if c != '\0' {
                if let Some(i) = PLAIN.chars().position(|p| p == c.to_ascii_lowercase()) {
                    return plain(i as u16);
                }
                if let Some(i) = SHIFTED.chars().position(|p| p == c) {
                    return Ok((Key(i as u16, 0), true));
                }
            }
            Err(format!("unknown key \"{k}\""))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_codes_match_apples_table() {
        for (k, code) in [("a", 0), ("h", 4), ("g", 5), ("s", 1), ("c", 8), ("v", 9), ("b", 11), ("t", 17), ("1", 18), ("=", 24), ("0", 29), ("p", 35), ("l", 37), ("j", 38), (",", 43), ("n", 45), ("m", 46), (".", 47), ("`", 50)] {
            assert_eq!(parse_key(k).unwrap(), (Key(code, 0), false), "{k}");
        }
        assert_eq!(parse_key("?").unwrap(), (Key(44, 0), true));
        assert_eq!(parse_key("cmd").unwrap().0 .1, 0x100000);
    }
}
