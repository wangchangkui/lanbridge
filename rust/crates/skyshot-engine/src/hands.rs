//! Real mouse and keyboard input. Every step checks the gate, so a new instruction,
//! a stop, or the user's own hand on the mouse lands within a few milliseconds.

use std::thread::sleep;
use std::time::Duration;

use crate::gate::{Gate, Halt};
use crate::sys::input::{self, Key, Typist};
use crate::win;

pub struct Hands<'a> {
    pub gate: &'a Gate,
    pub epoch: u64,
}

#[derive(Debug)]
pub enum HandError {
    Halt(Halt),
    Bad(String),
}

impl From<Halt> for HandError {
    fn from(h: Halt) -> Self {
        HandError::Halt(h)
    }
}

impl From<String> for HandError {
    fn from(s: String) -> Self {
        HandError::Bad(s)
    }
}

type R = Result<(), HandError>;

impl Hands<'_> {
    fn nap(&self, ms: u64) -> R {
        Ok(self.gate.sleep(ms, self.epoch)?)
    }

    /// Shows the user where this is going to be, before it is.
    fn fly(&self, (x, y): (i32, i32)) -> R {
        win::ensure_default_pointer();
        if let Some(p) = win::pointer() {
            let g = self.gate;
            p.fly(x, y, &|| !(g.stopped() || g.held() || g.yielding() || g.epoch() != self.epoch));
        }
        Ok(self.gate.check(self.epoch)?)
    }

    /// Generates a human-like cubic Bézier trajectory with minimum-jerk velocity easing
    /// (`10t³ - 15t⁴ + 6t⁵`) and glides the real OS cursor along it while checking the gate.
    fn glide_to(&self, to: (i32, i32), dragging: bool) -> R {
        self.gate.check(self.epoch)?;
        self.fly(to)?;
        let Some(from) = input::cursor_pos() else {
            input::move_to(to.0, to.1, dragging)?;
            if let Some(p) = win::pointer() {
                p.lead(to.0, to.1);
            }
            return Ok(());
        };
        let dx = (to.0 - from.0) as f64;
        let dy = (to.1 - from.1) as f64;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist < 4.0 {
            input::move_to(to.0, to.1, dragging)?;
            if let Some(p) = win::pointer() {
                p.lead(to.0, to.1);
            }
            return Ok(());
        };

        const STEP_MS: u64 = 7;
        let total_ms = if dragging {
            (130.0 + 55.0 * (1.0 + dist / 18.0).ln()).clamp(140.0, 460.0)
        } else {
            (95.0 + 52.0 * (1.0 + dist / 18.0).ln()).clamp(100.0, 400.0)
        };
        let steps = ((total_ms / STEP_MS as f64).round() as usize).max(8);
        let (arc_ratio, max_arc) = if dragging { (0.04, 24.0) } else { (0.11, 85.0) };
        let path = bezier_points(from, to, steps, arc_ratio, max_arc);

        let mut last = from;
        for &(px, py) in &path {
            self.nap(STEP_MS)?;
            if (px, py) != last {
                input::move_to(px, py, dragging)?;
                if let Some(p) = win::pointer() {
                    p.lead(px, py);
                }
                last = (px, py);
            }
        }
        if last != to {
            input::move_to(to.0, to.1, dragging)?;
            if let Some(p) = win::pointer() {
                p.lead(to.0, to.1);
            }
        }
        Ok(())
    }

    pub fn click(&self, x: i32, y: i32, button: &str) -> R {
        self.gate.check(self.epoch)?;
        self.glide_to((x, y), false)?;
        // Give games / UI frameworks ~35ms (2+ frames at 60Hz) to register cursor hover before pressing.
        self.nap(35)?;
        let right = button == "right";
        if let Some(p) = win::pointer() {
            p.tap_kind(button);
        }
        for i in 1..=if button == "double" { 2 } else { 1 } {
            if i > 1 {
                sleep(Duration::from_millis(55));
            }
            input::button(x, y, right, true, i)?;
            // Hold for 55ms so 30/60 FPS DirectX/UE game loops never miss a sub-frame 12ms click.
            sleep(Duration::from_millis(55));
            input::button(x, y, right, false, i)?;
        }
        Ok(())
    }

    pub fn drag(&self, from: (i32, i32), to: (i32, i32)) -> R {
        self.gate.check(self.epoch)?;
        self.glide_to(from, false)?;
        self.nap(15)?;
        input::button(from.0, from.1, false, true, 1)?;
        let result = self.glide_to(to, true);
        let end_pos = input::cursor_pos().unwrap_or(to);
        input::button(end_pos.0, end_pos.1, false, false, 1)?;
        result
    }

    /// Positive notches scroll down or right.
    pub fn scroll(&self, at: Option<(i32, i32)>, notches: i32, horizontal: bool) -> R {
        self.gate.check(self.epoch)?;
        if let Some((x, y)) = at {
            self.glide_to((x, y), false)?;
            self.nap(8)?;
        }
        for _ in 0..notches.abs() {
            input::wheel(notches.signum(), horizontal)?;
            self.nap(6)?;
        }
        Ok(())
    }

    /// Types into whatever has the focus, and stops if another window takes it.
    pub fn type_text(&self, text: &str) -> R {
        let mut home = win::foreground_hwnd();
        let mut typist = Typist::new(&text.replace("\r\n", "\n").replace('\r', "\n"), home);
        let mut i = 0;
        while i < typist.len() {
            self.gate.check(self.epoch)?;
            self.still_in(&mut home, i)?;
            let (sent, pause) = typist.send(i)?;
            i += sent;
            self.nap(pause)?;
        }
        Ok(())
    }

    fn still_in(&self, home: &mut isize, typed: usize) -> R {
        for _ in 0..12 {
            let now = win::foreground_hwnd();
            if now == *home {
                return Ok(());
            }
            // The Start menu hands over to Search after the first letter.
            if now != 0 && win::info(now).is_some_and(|w| matches!(w.process.as_str(), "searchhost" | "searchapp" | "startmenuexperiencehost")) {
                *home = now;
                return Ok(());
            }
            // Nothing is in front for a moment while windows change places.
            self.nap(15)?;
        }
        Err(HandError::Bad(format!("Another window came to the front, so typing stopped after {typed} characters. Check what arrived.")))
    }

    pub fn press(&self, combo: &str) -> R {
        self.gate.check(self.epoch)?;
        let mut keys = parse_combo(combo)?;
        let r = input::chord(&keys, true);
        // Hold key for 50ms so 30/60 FPS games reliably poll the key-down state across frames.
        sleep(Duration::from_millis(50));
        keys.reverse();
        input::chord(&keys, false)?;
        Ok(r?)
    }
}

/// Computes `steps` interpolated points from `from` to `to` along a smooth cubic Bézier arc
/// parameterized by the human minimum-jerk velocity profile `s(t) = 10t³ - 15t⁴ + 6t⁵`.
pub fn bezier_points(
    from: (i32, i32),
    to: (i32, i32),
    steps: usize,
    arc_ratio: f64,
    max_arc: f64,
) -> Vec<(i32, i32)> {
    let steps = steps.max(1);
    let (x0, y0) = (from.0 as f64, from.1 as f64);
    let (x3, y3) = (to.0 as f64, to.1 as f64);
    let (dx, dy) = (x3 - x0, y3 - y0);
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 1.0 {
        return vec![to];
    }

    // Perpendicular unit normal (-dy/L, dx/L) with natural deterministic arc direction & slight variance.
    let (nx, ny) = (-dy / dist, dx / dist);
    let hash = (from.0.wrapping_mul(31) ^ to.0.wrapping_mul(17) ^ from.1.wrapping_mul(13) ^ to.1) as u32;
    let sign = if hash & 1 == 0 { 1.0 } else { -1.0 };
    let scale = 0.80 + ((hash >> 1) % 41) as f64 * 0.01; // 0.80 .. 1.20
    let arc = (dist * arc_ratio * scale).min(max_arc) * sign;

    // C-shaped wrist arc: P1 curves smoothly off the chord, P2 converges back toward the target.
    let (x1, y1) = (x0 + dx * 0.30 + nx * arc * 0.85, y0 + dy * 0.30 + ny * arc * 0.85);
    let (x2, y2) = (x0 + dx * 0.72 + nx * arc * 0.50, y0 + dy * 0.72 + ny * arc * 0.50);

    let mut out = Vec::with_capacity(steps);
    for i in 1..=steps {
        if i == steps {
            out.push(to);
            break;
        }
        let t = i as f64 / steps as f64;
        // Minimum-jerk trajectory: zero velocity & zero acceleration at start and end.
        let s = t * t * t * (10.0 + t * (-15.0 + 6.0 * t));
        let u = 1.0 - s;
        let b0 = u * u * u;
        let b1 = 3.0 * u * u * s;
        let b2 = 3.0 * u * s * s;
        let b3 = s * s * s;
        let px = (b0 * x0 + b1 * x1 + b2 * x2 + b3 * x3).round() as i32;
        let py = (b0 * y0 + b1 * y1 + b2 * y2 + b3 * y3).round() as i32;
        out.push((px, py));
    }
    out
}

pub fn parse_combo(combo: &str) -> Result<Vec<Key>, String> {
    let c = combo.trim().to_lowercase();
    if c.is_empty() {
        return Err("empty key".into());
    }
    // "ctrl++" means Ctrl and the plus key.
    let (body, plus) = match c.strip_suffix("++") {
        Some(b) => (b.to_string(), true),
        None if c == "+" => (String::new(), true),
        None => (c.clone(), false),
    };
    let mut keys = Vec::new();
    for part in body.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, shift) = input::parse_key(part)?;
        if shift && !keys.contains(&input::SHIFT) {
            keys.push(input::SHIFT);
        }
        keys.push(k);
    }
    if plus {
        keys.push(input::PLUS);
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        let k = |s: &str| input::parse_key(s).unwrap().0;
        assert_eq!(parse_combo("Ctrl+Shift+T").unwrap(), vec![k("ctrl"), k("shift"), k("t")]);
        assert_eq!(parse_combo("ctrl++").unwrap(), vec![k("ctrl"), input::PLUS]);
        assert_eq!(parse_combo("f5").unwrap(), vec![k("f5")]);
        assert_ne!(k("f"), k("f5"));
        assert_eq!(parse_combo("?").unwrap()[0], input::SHIFT);
        assert!(parse_combo("banana").is_err());
        assert!(parse_combo("").is_err());
    }

    #[test]
    fn bezier_curve_arcs_smoothly_and_lands_on_exact_target() {
        let pts = bezier_points((100, 200), (900, 200), 30, 0.11, 85.0);
        assert_eq!(pts.len(), 30);
        assert_eq!(*pts.last().unwrap(), (900, 200), "must end on exact target pixel");
        // Must curve off the straight y=200 line in the middle (not a rigid straight line).
        let max_dev = pts.iter().map(|(_, y)| (*y - 200).abs()).max().unwrap_or(0);
        assert!((20..=90).contains(&max_dev), "expected natural arc deviation, got {max_dev}");
        // Minimum-jerk starts slow, moves fastest in the middle, and decelerates near target.
        let first_step = ((pts[0].0 - 100).pow(2) + (pts[0].1 - 200).pow(2)) as f64;
        let mid_step = ((pts[15].0 - pts[14].0).pow(2) + (pts[15].1 - pts[14].1).pow(2)) as f64;
        let last_step = ((pts[29].0 - pts[28].0).pow(2) + (pts[29].1 - pts[28].1).pow(2)) as f64;
        assert!(mid_step > first_step * 4.0 && mid_step > last_step * 4.0);
    }
}
