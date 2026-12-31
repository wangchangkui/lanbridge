//! Mouse and keyboard events through the XTEST extension.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;

use super::x::{x, X};

/// A keysym, X's name for what a key means whatever the layout.
pub type Key = u32;
pub const SHIFT: Key = 0xffe1;
pub const PLUS: Key = 0x2b;

fn server() -> Result<&'static X, String> {
    x().ok_or_else(|| "The X server isn't reachable".to_string())
}

fn fake(kind: u8, detail: u8, at: (i32, i32)) -> Result<(), String> {
    let x = server()?;
    x.c.xtest_fake_input(kind, detail, 0, x.root, at.0 as i16, at.1 as i16, 0).map_err(|e| e.to_string())?;
    x.c.flush().map_err(|e| e.to_string())
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let x = x()?;
    let p = x.c.query_pointer(x.root).ok()?.reply().ok()?;
    Some((p.root_x as i32, p.root_y as i32))
}

pub fn move_to(x: i32, y: i32, _dragging: bool) -> Result<(), String> {
    fake(MOTION_NOTIFY_EVENT, 0, (x, y))
}

pub fn button(x: i32, y: i32, right: bool, down: bool, _count: u8) -> Result<(), String> {
    move_to(x, y, false)?;
    press(if right { 3 } else { 1 }, down)
}

fn press(button: u8, down: bool) -> Result<(), String> {
    fake(if down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT }, button, (0, 0))
}

/// One notch: positive is down or right. X has a button for each direction.
pub fn wheel(way: i32, horizontal: bool) -> Result<(), String> {
    let b = match (horizontal, way > 0) {
        (false, false) => 4,
        (false, true) => 5,
        (true, false) => 6,
        (true, true) => 7,
    };
    press(b, true)?;
    press(b, false)
}

/// Which physical key makes which symbol, in the user's current layout.
pub(super) struct Keymap {
    first: u8,
    per: usize,
    syms: Vec<Key>,
}

impl Keymap {
    pub(super) fn load() -> Result<Self, String> {
        let x = server()?;
        let s = x.c.setup();
        let n = s.max_keycode - s.min_keycode + 1;
        let r = x.c.get_keyboard_mapping(s.min_keycode, n).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        Ok(Self { first: s.min_keycode, per: r.keysyms_per_keycode as usize, syms: r.keysyms })
    }

    /// The key code, and whether Shift is needed.
    pub(super) fn find(&self, sym: Key) -> Option<(u8, bool)> {
        for shift in [false, true] {
            if let Some(i) = self.syms.chunks_exact(self.per).position(|k| k.get(shift as usize) == Some(&sym)) {
                return Some((self.first + i as u8, shift));
            }
        }
        None
    }

    pub(super) fn sym(&self, code: u8) -> Key {
        self.syms.get((code.wrapping_sub(self.first)) as usize * self.per).copied().unwrap_or(0)
    }

    /// A key with nothing on it, to lend to characters the layout doesn't have.
    fn spare(&self) -> Option<u8> {
        self.syms.chunks_exact(self.per).rposition(|k| k.iter().all(|s| *s == 0)).map(|i| self.first + i as u8)
    }
}

fn stroke(code: u8, down: bool) -> Result<(), String> {
    fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code, (0, 0))
}

fn assign(code: u8, sym: Key) -> Result<(), String> {
    let x = server()?;
    x.c.change_keyboard_mapping(1, code, 2, &[sym, sym]).map_err(|e| e.to_string())?;
    // A round trip, so the change is in place before the key is pressed.
    x.c.get_input_focus().map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn chord(keys: &[Key], down: bool) -> Result<(), String> {
    let map = Keymap::load()?;
    let codes: Option<Vec<u8>> = keys.iter().map(|k| map.find(*k).map(|(c, _)| c)).collect();
    for c in codes.ok_or("this keyboard layout doesn't have that key")? {
        stroke(c, down)?;
    }
    Ok(())
}

fn symbol(c: char) -> Key {
    match c {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        ' '..='~' | '\u{a0}'..='\u{ff}' => c as u32,
        _ => 0x0100_0000 | c as u32,
    }
}

/// Text on its way into one window.
pub struct Typist {
    text: Vec<char>,
    map: Option<Keymap>,
    shift: Option<u8>,
    caps: bool,
    /// The borrowed key, and what it types at the moment.
    lent: Option<(u8, Key)>,
}

impl Typist {
    pub fn new(text: &str, _into: isize) -> Self {
        let map = Keymap::load().ok();
        let caps = x()
            .and_then(|x| x.c.query_pointer(x.root).ok()?.reply().ok())
            .is_some_and(|p| u16::from(p.mask) & u16::from(KeyButMask::LOCK) != 0);
        Self { text: text.chars().collect(), shift: map.as_ref().and_then(|m| m.find(SHIFT)).map(|(c, _)| c), map, caps, lent: None }
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Sends the character at `i`. Returns how many went, and the pause they need.
    pub fn send(&mut self, i: usize) -> Result<(usize, u64), String> {
        let c = self.text[i];
        let sym = symbol(c);
        let map = self.map.as_ref().ok_or("The keyboard layout can't be read")?;
        if let Some((code, shift)) = map.find(sym) {
            // Caps Lock turns letters around, so Shift has to as well.
            let shift = shift != (self.caps && c.is_ascii_alphabetic());
            let with = self.shift.filter(|_| shift);
            if let Some(s) = with {
                stroke(s, true)?;
            }
            stroke(code, true)?;
            stroke(code, false)?;
            if let Some(s) = with {
                stroke(s, false)?;
            }
            return Ok((1, 3));
        }
        let code = match self.lent {
            Some((code, _)) => code,
            None => map.spare().ok_or("This keyboard has no free key to type that character with")?,
        };
        if self.lent.is_none_or(|(_, s)| s != sym) {
            // Apps look the key up when they get to it, so let them finish with the last one.
            std::thread::sleep(std::time::Duration::from_millis(20));
            self.lent = Some((code, sym));
            assign(code, sym)?;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        stroke(code, true)?;
        stroke(code, false)?;
        Ok((1, 10))
    }
}

impl Drop for Typist {
    fn drop(&mut self) {
        if let Some((code, _)) = self.lent {
            std::thread::sleep(std::time::Duration::from_millis(60));
            let _ = assign(code, 0);
        }
    }
}

/// The key, and whether it needs Shift, as "?" does.
pub fn parse_key(k: &str) -> Result<(Key, bool), String> {
    let sym = match k {
        "ctrl" | "control" => 0xffe3,
        "alt" => 0xffe9,
        "shift" => SHIFT,
        "win" | "windows" | "super" | "meta" | "cmd" => 0xffeb,
        "enter" | "return" => 0xff0d,
        "esc" | "escape" => 0xff1b,
        "tab" => 0xff09,
        "space" => 0x20,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" | "ins" => 0xff63,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" | "pgup" => 0xff55,
        "pagedown" | "pgdn" => 0xff56,
        "end" => 0xff57,
        "menu" | "apps" => 0xff67,
        "printscreen" => 0xff61,
        "volumedown" => 0x1008_ff11,
        "mute" => 0x1008_ff12,
        "volumeup" => 0x1008_ff13,
        "playpause" => 0x1008_ff14,
        "prevtrack" => 0x1008_ff16,
        "nexttrack" => 0x1008_ff17,
        _ => {
            if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)) {
                return Ok((0xffbd + n, false));
            }
            let mut ch = k.chars();
            let (Some(c), None) = (ch.next(), ch.next()) else { return Err(format!("unknown key \"{k}\"")) };
            let shift = !c.is_alphanumeric()
                && match Keymap::load() {
                    Ok(m) => m.find(symbol(c)).is_some_and(|(_, s)| s),
                    Err(_) => "~!@#$%^&*()_+{}|:\"<>?".contains(c),
                };
            return Ok((symbol(c), shift));
        }
    };
    Ok((sym, false))
}
