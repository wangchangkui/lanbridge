//! One shared switchboard for everything that can interrupt the agent.
//!
//! * **stop**: the run is over.
//! * **redirect**: the user said something new, so the current batch is out of date.
//! * **hold**: freeze between keystrokes (the user is talking, or pressed pause).
//! * **yield**: the user touched the real mouse or keyboard, so hands off until they finish.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long the user's hands must be still before the agent takes over again.
pub const YIELD_MS: u64 = 1200;

pub fn now_ms() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    Stopped,
    Redirected,
    UserTookOver,
}

#[derive(Default)]
pub struct Gate {
    armed: AtomicBool,
    stop: AtomicBool,
    paused: AtomicBool,
    speaking: AtomicBool,
    epoch: AtomicU64,
    last_user: AtomicU64,
}

impl Gate {
    pub fn arm(&self) {
        self.stop.store(false, SeqCst);
        self.paused.store(false, SeqCst);
        self.last_user.store(0, SeqCst);
        self.armed.store(true, SeqCst);
    }
    pub fn disarm(&self) {
        self.armed.store(false, SeqCst);
        self.paused.store(false, SeqCst);
    }
    pub fn armed(&self) -> bool {
        self.armed.load(SeqCst)
    }
    pub fn stop(&self) {
        self.stop.store(true, SeqCst);
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(SeqCst)
    }
    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, SeqCst);
        if !on {
            self.last_user.store(0, SeqCst);
        }
    }
    pub fn paused(&self) -> bool {
        self.paused.load(SeqCst)
    }
    pub fn set_speaking(&self, on: bool) {
        self.speaking.store(on, SeqCst);
    }
    pub fn speaking(&self) -> bool {
        self.speaking.load(SeqCst)
    }
    pub fn redirect(&self) {
        self.epoch.fetch_add(1, SeqCst);
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(SeqCst)
    }
    pub fn user_input(&self) {
        self.last_user.store(now_ms(), SeqCst);
    }
    pub fn yielding(&self) -> bool {
        let t = self.last_user.load(SeqCst);
        t != 0 && now_ms().saturating_sub(t) < YIELD_MS
    }
    pub fn held(&self) -> bool {
        self.paused() || self.speaking.load(SeqCst)
    }

    /// Called between every keystroke chunk and mouse step. Blocks while held.
    pub fn check(&self, epoch: u64) -> Result<(), Halt> {
        self.clear(epoch, true)
    }

    /// For steps that don't touch the mouse or keyboard, so the user is free to use them.
    pub fn check_hands_free(&self, epoch: u64) -> Result<(), Halt> {
        self.clear(epoch, false)
    }

    fn clear(&self, epoch: u64, hands: bool) -> Result<(), Halt> {
        loop {
            if self.stopped() {
                return Err(Halt::Stopped);
            }
            if self.epoch() != epoch {
                return Err(Halt::Redirected);
            }
            if hands && self.yielding() {
                return Err(Halt::UserTookOver);
            }
            if !self.held() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    pub fn sleep(&self, ms: u64, epoch: u64) -> Result<(), Halt> {
        self.rest(ms, epoch, true)
    }

    pub fn sleep_hands_free(&self, ms: u64, epoch: u64) -> Result<(), Halt> {
        self.rest(ms, epoch, false)
    }

    fn rest(&self, ms: u64, epoch: u64, hands: bool) -> Result<(), Halt> {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            self.clear(epoch, hands)?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(10)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn stop_beats_a_hold() {
        let g = Arc::new(Gate::default());
        g.arm();
        g.set_speaking(true);
        let g2 = g.clone();
        let t = std::thread::spawn(move || g2.check(0));
        std::thread::sleep(Duration::from_millis(30));
        assert!(!t.is_finished(), "speech must freeze the hands");
        g.stop();
        assert_eq!(t.join().unwrap(), Err(Halt::Stopped));
    }

    #[test]
    fn new_instruction_cancels_the_current_action() {
        let g = Gate::default();
        g.arm();
        let e = g.epoch();
        assert_eq!(g.check(e), Ok(()));
        g.redirect();
        assert_eq!(g.check(e), Err(Halt::Redirected));
    }

    #[test]
    fn touching_the_mouse_yields_control() {
        let g = Gate::default();
        g.arm();
        g.user_input();
        assert_eq!(g.check(g.epoch()), Err(Halt::UserTookOver));
        assert_eq!(g.sleep_hands_free(5, g.epoch()), Ok(()), "waiting for a window doesn't need the mouse");
        g.set_paused(false);
        assert_eq!(g.check(g.epoch()), Ok(()));
    }
}
