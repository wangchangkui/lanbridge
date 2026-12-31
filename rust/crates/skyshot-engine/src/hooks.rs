//! Notices the user's *physical* mouse and keyboard while the agent is working.

use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;

use crate::gate::{now_ms, Gate};
use crate::{sys, win};

/// Pixels of real mouse travel within the window below that count as "I've got it".
const TRAVEL: i32 = 60;
const TRAVEL_WINDOW_MS: u64 = 300;

struct State {
    gate: Arc<Gate>,
    on_stop: Box<dyn Fn() + Send + Sync>,
}

static STATE: OnceLock<State> = OnceLock::new();

#[derive(Default)]
struct Track {
    last: Option<(i32, i32)>,
    travel: i32,
    since: u64,
    esc: u64,
    /// Keys that are down right now, one bit each.
    held: [u128; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Esc,
    Modifier,
    /// Says nothing about who has the computer: volume, locks, input-method switches.
    Bystander,
    Normal,
}

impl Track {
    /// True only for a new press, not for the repeats of a key that was already down,
    /// such as the Enter that just sent the command.
    fn press(&mut self, vk: u32) -> bool {
        let (i, bit) = ((vk as usize >> 7) & 1, 1u128 << (vk & 127));
        let new = self.held[i] & bit == 0;
        self.held[i] |= bit;
        new
    }
    fn release(&mut self, vk: u32) {
        self.held[(vk as usize >> 7) & 1] &= !(1u128 << (vk & 127));
    }
    /// Distance since the last event, wherever the pointer was left by then.
    fn step(&mut self, p: (i32, i32)) -> i32 {
        let d = self.last.map_or(0, |l| (p.0 - l.0).abs() + (p.1 - l.1).abs());
        self.last = Some(p);
        d
    }
}

static TRACK: Mutex<Track> = Mutex::new(Track { last: None, travel: 0, since: 0, esc: 0, held: [0; 2] });

/// `on_stop` fires on a physical double-tap of Esc.
pub fn install(gate: Arc<Gate>, on_stop: impl Fn() + Send + Sync + 'static) {
    if STATE.set(State { gate, on_stop: Box::new(on_stop) }).is_err() {
        return;
    }
    std::thread::Builder::new().name("skyshot-hooks".into()).spawn(sys::hooks::listen).expect("spawn hook thread");
}

/// A mouse event from the system. `ours` is true for input a program made up, including us.
pub(crate) fn mouse(at: (i32, i32), moved: bool, ours: bool) {
    let mut t = TRACK.lock();
    // Followed even between tasks. A position left over from the last task would make
    // the first tiny movement of the next one look like a grab for the mouse.
    let step = t.step(at);
    let Some(s) = STATE.get().filter(|s| s.gate.armed() && !ours) else { return };
    if moved {
        let now = now_ms();
        if now - t.since > TRAVEL_WINDOW_MS {
            t.since = now;
            t.travel = 0;
        }
        t.travel += step;
        if t.travel <= TRAVEL {
            return;
        }
    }
    drop(t);
    if !win::is_own_at(at.0, at.1) {
        s.gate.user_input();
    }
}

/// A physical key event. `hotkey` tells whether SkyShot's own shortcut may be under way.
pub(crate) fn key(code: u32, down: bool, kind: Kind, hotkey: impl FnOnce() -> bool) {
    let mut t = TRACK.lock();
    if !down {
        return t.release(code);
    }
    let fresh = t.press(code);
    let Some(s) = STATE.get().filter(|s| fresh && s.gate.armed()) else { return };
    match kind {
        Kind::Esc => {
            let now = now_ms();
            let double = t.esc != 0 && now - t.esc < 600;
            t.esc = if double { 0 } else { now };
            drop(t);
            if double {
                (s.on_stop)();
            }
        }
        Kind::Normal => {
            drop(t);
            if !hotkey() && !win::is_own(win::foreground_hwnd()) {
                s.gate.user_input();
            }
        }
        Kind::Modifier | Kind::Bystander => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_held_from_before_is_not_a_takeover() {
        let mut t = Track::default();
        assert!(t.press(0x0D));
        assert!(!t.press(0x0D));
        assert!(t.press(0xDE));
        t.release(0x0D);
        assert!(t.press(0x0D));
    }

    #[test]
    fn distance_is_from_the_latest_position() {
        let mut t = Track::default();
        t.step((10, 10));
        t.step((900, 500));
        assert_eq!(t.step((901, 500)), 1);
    }
}
