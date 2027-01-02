//! Pure-Rust software shader & Win32 layered-window presenter for LanBridge's AI cursor aura:
//! - Multi-stop rotating cyber-aurora halo (Neon Magenta `#FF388E` -> Electric Violet `#9333EA` -> Cyber Cyan `#22D3EE`)
//! - Smooth cubic-Bézier glowing comet ribbon trail (`220 ms` decay)
//! - Dual-wave colored click shockwave ripples (left: Magenta + Cyan, right: Electric Blue + Violet, double: cascading pulse)
//! - Glowing neon pointer rim accent that leaves the exact click pixel unobstructed
//! - Zero external `.exe`, multi-monitor virtual-desktop positioning, `0%` CPU idle sleep, and
//!   flicker-free `WDA_EXCLUDEFROMCAPTURE` invisibility during the AI's own perception screenshots.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const SPRITE_SIZE: usize = 320;
pub const SPRITE_HALF: i32 = (SPRITE_SIZE / 2) as i32;

const TRAIL_TTL_SECS: f32 = 0.22;
const MAX_TRAIL_POINTS: usize = 32;
const IDLE_HOLD_SECS: f32 = 2.6;
const FADE_IN_SECS: f32 = 0.12;
const FADE_OUT_SECS: f32 = 0.42;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RippleTone {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug)]
struct TrailPoint {
    x: f32,
    y: f32,
    at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct Shockwave {
    x: f32,
    y: f32,
    start: Instant,
    delay: f32,
    duration: f32,
    r_from: f32,
    r_to: f32,
    stroke: f32,
    color: (u8, u8, u8),
}

#[derive(Clone, Copy, Debug)]
struct DirtyBox {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl DirtyBox {
    fn empty() -> Self {
        Self {
            x0: SPRITE_SIZE,
            y0: SPRITE_SIZE,
            x1: 0,
            y1: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    fn include_bounds(&mut self, min_x: i32, min_y: i32, max_x: i32, max_y: i32) {
        let x0 = min_x.clamp(0, SPRITE_SIZE as i32) as usize;
        let y0 = min_y.clamp(0, SPRITE_SIZE as i32) as usize;
        let x1 = max_x.clamp(0, SPRITE_SIZE as i32) as usize;
        let y1 = max_y.clamp(0, SPRITE_SIZE as i32) as usize;
        if x0 < x1 && y0 < y1 {
            self.x0 = self.x0.min(x0);
            self.y0 = self.y0.min(y0);
            self.x1 = self.x1.max(x1);
            self.y1 = self.y1.max(y1);
        }
    }
}

pub struct AuroraScene {
    epoch: Instant,
    pub cx: i32,
    pub cy: i32,
    has_pos: bool,
    alpha: f32,
    target_alpha: f32,
    last_anim_step: Instant,
    idle_deadline: Option<Instant>,
    press_pulse_until: Option<Instant>,
    trail: VecDeque<TrailPoint>,
    waves: Vec<Shockwave>,
    prev_dirty: DirtyBox,
}

impl AuroraScene {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            epoch: now,
            cx: 0,
            cy: 0,
            has_pos: false,
            alpha: 0.0,
            target_alpha: 0.0,
            last_anim_step: now,
            idle_deadline: None,
            press_pulse_until: None,
            trail: VecDeque::with_capacity(MAX_TRAIL_POINTS),
            waves: Vec::with_capacity(12),
            prev_dirty: DirtyBox::empty(),
        }
    }

    pub fn move_to(&mut self, x: i32, y: i32, now: Instant) {
        self.cx = x;
        self.cy = y;
        if !self.has_pos {
            self.has_pos = true;
            self.trail.clear();
        }
        let push = match self.trail.back() {
            Some(last) => {
                let dx = x as f32 - last.x;
                let dy = y as f32 - last.y;
                (dx * dx + dy * dy) >= 6.0
            }
            None => true,
        };
        if push {
            if self.trail.len() >= MAX_TRAIL_POINTS {
                self.trail.pop_front();
            }
            self.trail.push_back(TrailPoint {
                x: x as f32,
                y: y as f32,
                at: now,
            });
        }
        self.target_alpha = 1.0;
        self.idle_deadline = Some(now + Duration::from_secs_f32(IDLE_HOLD_SECS));
    }

    pub fn trigger_click(&mut self, x: i32, y: i32, button: &str, now: Instant) {
        self.move_to(x, y, now);
        self.press_pulse_until = Some(now + Duration::from_millis(190));

        let (tone, bursts) = match button {
            "right" => (RippleTone::Right, 1),
            "middle" => (RippleTone::Middle, 1),
            "double" => (RippleTone::Left, 2),
            _ => (RippleTone::Left, 1),
        };

        let (primary, secondary) = match tone {
            // Classic Neon Magenta-Rose + Cyber Cyan harmonic wave
            RippleTone::Left => ((255, 56, 142), (34, 211, 238)),
            // Electric Cobalt-Blue + Luminous Violet
            RippleTone::Right => ((14, 165, 233), (168, 85, 247)),
            // Emerald + Cyan
            RippleTone::Middle => ((48, 209, 88), (34, 211, 238)),
        };

        for b in 0..bursts {
            let base_delay = b as f32 * 0.125;
            self.waves.push(Shockwave {
                x: x as f32,
                y: y as f32,
                start: now,
                delay: base_delay,
                duration: 0.54,
                r_from: 9.0,
                r_to: 72.0,
                stroke: 3.1,
                color: primary,
            });
            self.waves.push(Shockwave {
                x: x as f32,
                y: y as f32,
                start: now,
                delay: base_delay + 0.065,
                duration: 0.46,
                r_from: 5.0,
                r_to: 48.0,
                stroke: 2.1,
                color: secondary,
            });
        }
    }

    pub fn begin_fade_out(&mut self, now: Instant) {
        self.target_alpha = 0.0;
        self.idle_deadline = None;
        let _ = now;
    }

    pub fn is_visible(&self) -> bool {
        self.has_pos && (self.alpha > 0.008 || self.target_alpha > 0.0 || !self.waves.is_empty())
    }

    /// Renders one 32-bit premultiplied BGRA (`0xAARRGGBB` little-endian) frame into `buf`
    /// (`SPRITE_SIZE * SPRITE_SIZE`). Returns `true` if animation should continue on next tick.
    pub fn render_frame(&mut self, buf: &mut [u32], now: Instant) -> bool {
        debug_assert_eq!(buf.len(), SPRITE_SIZE * SPRITE_SIZE);

        // Clear only the rectangle dirtied by the previous frame.
        if !self.prev_dirty.is_empty() {
            for y in self.prev_dirty.y0..self.prev_dirty.y1 {
                let row = y * SPRITE_SIZE;
                buf[row + self.prev_dirty.x0..row + self.prev_dirty.x1].fill(0);
            }
        }
        let mut dirty = DirtyBox::empty();

        let dt = now
            .saturating_duration_since(self.last_anim_step)
            .as_secs_f32()
            .clamp(0.001, 0.08);
        self.last_anim_step = now;

        if let Some(deadline) = self.idle_deadline {
            if now >= deadline {
                self.target_alpha = 0.0;
                self.idle_deadline = None;
            }
        }

        if self.alpha < self.target_alpha {
            self.alpha = (self.alpha + dt / FADE_IN_SECS).min(self.target_alpha);
        } else if self.alpha > self.target_alpha {
            self.alpha = (self.alpha - dt / FADE_OUT_SECS).max(self.target_alpha);
        }

        while let Some(front) = self.trail.front() {
            if now.saturating_duration_since(front.at).as_secs_f32() > TRAIL_TTL_SECS {
                self.trail.pop_front();
            } else {
                break;
            }
        }

        self.waves.retain(|w| {
            now.saturating_duration_since(w.start).as_secs_f32() < w.delay + w.duration
        });

        if !self.has_pos || (self.alpha <= 0.005 && self.waves.is_empty()) {
            self.prev_dirty = DirtyBox::empty();
            return false;
        }

        let origin_x = (self.cx - SPRITE_HALF) as f32;
        let origin_y = (self.cy - SPRITE_HALF) as f32;
        let phase = now.saturating_duration_since(self.epoch).as_secs_f32() * 3.1;

        // 1. Silky cubic-Bézier comet ribbon trail
        if self.trail.len() >= 2 && self.alpha > 0.01 {
            for i in 0..(self.trail.len() - 1) {
                let p0 = self.trail[i];
                let p1 = self.trail[i + 1];
                let age1 = now.saturating_duration_since(p1.at).as_secs_f32();
                let life = (1.0 - age1 / TRAIL_TTL_SECS).clamp(0.0, 1.0);
                if life <= 0.02 {
                    continue;
                }
                let ax = p0.x - origin_x;
                let ay = p0.y - origin_y;
                let bx = p1.x - origin_x;
                let by = p1.y - origin_y;

                let core_r = 1.2 + 3.4 * life;
                let glow_r = 4.0 + 10.5 * life;
                let min_x = (ax.min(bx) - glow_r - 2.0).floor() as i32;
                let max_x = (ax.max(bx) + glow_r + 2.0).ceil() as i32;
                let min_y = (ay.min(by) - glow_r - 2.0).floor() as i32;
                let max_y = (ay.max(by) + glow_r + 2.0).ceil() as i32;
                dirty.include_bounds(min_x, min_y, max_x, max_y);

                let x0 = min_x.clamp(0, SPRITE_SIZE as i32);
                let x1 = max_x.clamp(0, SPRITE_SIZE as i32);
                let y0 = min_y.clamp(0, SPRITE_SIZE as i32);
                let y1 = max_y.clamp(0, SPRITE_SIZE as i32);

                // Shift color from Cyber-Cyan -> Electric Violet -> Neon Magenta toward head
                let col = aurora_palette(phase + (1.0 - life) * 2.4);
                let seg_dx = bx - ax;
                let seg_dy = by - ay;
                let seg_len_sq = (seg_dx * seg_dx + seg_dy * seg_dy).max(0.001);

                for py in y0..y1 {
                    let fy = py as f32 + 0.5;
                    let row = py as usize * SPRITE_SIZE;
                    for px in x0..x1 {
                        let fx = px as f32 + 0.5;
                        // Keep 3.2px pinhole around exact cursor tip clear
                        if (fx - SPRITE_HALF as f32).powi(2) + (fy - SPRITE_HALF as f32).powi(2)
                            < 10.24
                        {
                            continue;
                        }
                        let edge = sprite_edge_feather(fx, fy);
                        if edge <= 0.001 {
                            continue;
                        }
                        let t = (((fx - ax) * seg_dx + (fy - ay) * seg_dy) / seg_len_sq)
                            .clamp(0.0, 1.0);
                        let qx = ax + seg_dx * t;
                        let qy = ay + seg_dy * t;
                        let d = ((fx - qx).powi(2) + (fy - qy).powi(2)).sqrt();
                        if d >= glow_r {
                            continue;
                        }
                        let bloom = (1.0 - d / glow_r).powi(2) * 0.24 * life;
                        let core = if d < core_r {
                            (1.0 - d / core_r).powf(1.3) * 0.55 * life
                        } else {
                            0.0
                        };
                        let a = ((bloom + core) * self.alpha * edge).clamp(0.0, 0.82);
                        if a > 0.004 {
                            // Brighten core slightly toward white
                            let boost = (core * 0.7).clamp(0.0, 0.45);
                            let r = lerp_u8(col.0, 255, boost);
                            let g = lerp_u8(col.1, 245, boost);
                            let b = lerp_u8(col.2, 255, boost);
                            blend_over(&mut buf[row + px as usize], r, g, b, a);
                        }
                    }
                }
            }
        }

        // 2. Multi-wave colored click shockwave ripples (anchored in global screen space)
        for w in &self.waves {
            let elapsed = now.saturating_duration_since(w.start).as_secs_f32() - w.delay;
            if elapsed < 0.0 {
                continue;
            }
            let p = (elapsed / w.duration).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - p).powi(3);
            let radius = w.r_from + (w.r_to - w.r_from) * ease;
            let fade = (1.0 - p).powf(1.35);
            let lx = w.x - origin_x;
            let ly = w.y - origin_y;
            let outer_pad = w.stroke + 7.5;

            let min_x = (lx - radius - outer_pad).floor() as i32;
            let max_x = (lx + radius + outer_pad).ceil() as i32;
            let min_y = (ly - radius - outer_pad).floor() as i32;
            let max_y = (ly + radius + outer_pad).ceil() as i32;
            dirty.include_bounds(min_x, min_y, max_x, max_y);

            let x0 = min_x.clamp(0, SPRITE_SIZE as i32);
            let x1 = max_x.clamp(0, SPRITE_SIZE as i32);
            let y0 = min_y.clamp(0, SPRITE_SIZE as i32);
            let y1 = max_y.clamp(0, SPRITE_SIZE as i32);

            for py in y0..y1 {
                let fy = py as f32 + 0.5;
                let row = py as usize * SPRITE_SIZE;
                for px in x0..x1 {
                    let fx = px as f32 + 0.5;
                    if (fx - SPRITE_HALF as f32).powi(2) + (fy - SPRITE_HALF as f32).powi(2) < 10.24
                    {
                        continue;
                    }
                    let edge = sprite_edge_feather(fx, fy);
                    if edge <= 0.001 {
                        continue;
                    }
                    let d = ((fx - lx).powi(2) + (fy - ly).powi(2)).sqrt();
                    let ring_dist = (d - radius).abs();
                    if ring_dist > outer_pad {
                        continue;
                    }
                    let ring = (1.0 - (ring_dist / w.stroke).min(1.0)).powf(1.4) * 0.88;
                    let halo = (1.0 - (ring_dist / outer_pad).min(1.0)).powi(2) * 0.28;
                    let a = ((ring + halo) * fade * edge).clamp(0.0, 0.95);
                    if a > 0.004 {
                        let hot = (ring * 0.42).clamp(0.0, 0.42);
                        let r = lerp_u8(w.color.0, 255, hot);
                        let g = lerp_u8(w.color.1, 255, hot);
                        let b = lerp_u8(w.color.2, 255, hot);
                        blend_over(&mut buf[row + px as usize], r, g, b, a);
                    }
                }
            }
        }

        // 3. Rotating Prismatic Cyber-Aurora Cursor Halo & Orbit Ring around (SPRITE_HALF, SPRITE_HALF)
        if self.alpha > 0.01 {
            let center = SPRITE_HALF as f32;
            let press_squeeze = self
                .press_pulse_until
                .and_then(|until| {
                    (until > now).then(|| {
                        let rem = until.saturating_duration_since(now).as_secs_f32() / 0.19;
                        (rem * std::f32::consts::PI).sin()
                    })
                })
                .unwrap_or(0.0);

            let breathe = 1.0 + 0.05 * (phase * 0.8).sin();
            let ring_r = (19.0 * breathe) - 4.8 * press_squeeze;
            let outer_r = 46.0;

            let min_c = (center - outer_r - 2.0).floor() as i32;
            let max_c = (center + outer_r + 2.0).ceil() as i32;
            dirty.include_bounds(min_c, min_c, max_c, max_c);

            let c0 = min_c.clamp(0, SPRITE_SIZE as i32);
            let c1 = max_c.clamp(0, SPRITE_SIZE as i32);

            for py in c0..c1 {
                let fy = py as f32 + 0.5 - center;
                let row = py as usize * SPRITE_SIZE;
                for px in c0..c1 {
                    let fx = px as f32 + 0.5 - center;
                    let r = (fx * fx + fy * fy).sqrt();
                    if r > outer_r || r < 3.2 {
                        continue;
                    }
                    let angle = fy.atan2(fx);
                    let col = aurora_palette(angle - phase);

                    // Soft neon aura bloom around cursor
                    let aura = if r > 5.0 {
                        let norm = ((r - 5.0) / (outer_r - 5.0)).clamp(0.0, 1.0);
                        (1.0 - norm).powf(2.15) * 0.34
                    } else {
                        0.0
                    };

                    // Crisp rotating prismatic orbit ring with twin bright energy crests
                    let ring_d = (r - ring_r).abs();
                    let crest = 0.72 + 0.28 * (2.0 * (angle + phase * 0.85)).cos();
                    let ring = if ring_d < 2.6 {
                        (1.0 - ring_d / 2.6).powf(1.35) * 0.84 * crest
                    } else {
                        0.0
                    };
                    let ring_glow = if ring_d < 7.5 {
                        (1.0 - ring_d / 7.5).powi(2) * 0.22
                    } else {
                        0.0
                    };

                    let a = ((aura + ring + ring_glow) * self.alpha).clamp(0.0, 0.94);
                    if a > 0.004 {
                        let hot = (ring * 0.45).clamp(0.0, 0.45);
                        let rr = lerp_u8(col.0, 255, hot);
                        let gg = lerp_u8(col.1, 250, hot);
                        let bb = lerp_u8(col.2, 255, hot);
                        blend_over(&mut buf[row + px as usize], rr, gg, bb, a);
                    }
                }
            }

            // 4. Classic Neon Magenta-Pink Pointer Arrow Glow Accent (tip at (center, center))
            render_neon_arrow_accent(buf, &mut dirty, center, center, self.alpha);
        }

        self.prev_dirty = dirty;
        self.alpha > 0.005 || self.target_alpha > 0.0 || !self.waves.is_empty()
    }
}

/// Smooth 3-stop cyclic neon palette:
/// Neon Magenta-Rose (`#FF388E`) -> Electric Violet (`#9333EA`) -> Cyber Cyan (`#22D3EE`) -> Magenta.
#[inline]
pub fn aurora_palette(angle: f32) -> (u8, u8, u8) {
    let tau = std::f32::consts::TAU;
    let u = angle.rem_euclid(tau) / tau; // 0.0 .. 1.0
    let stops: [(f32, f32, f32); 3] = [
        (255.0, 56.0, 142.0), // Neon Magenta-Rose
        (147.0, 51.0, 234.0), // Electric Violet
        (34.0, 211.0, 238.0), // Cyber Cyan
    ];
    let scaled = u * 3.0;
    let idx = (scaled.floor() as usize) % 3;
    let frac = scaled - scaled.floor();
    // Smoothstep interpolation for rich vibrant mid-tones
    let s = frac * frac * (3.0 - 2.0 * frac);
    let a = stops[idx];
    let b = stops[(idx + 1) % 3];
    (
        (a.0 + (b.0 - a.0) * s).round() as u8,
        (a.1 + (b.1 - a.1) * s).round() as u8,
        (a.2 + (b.2 - a.2) * s).round() as u8,
    )
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

/// Smoothly feathers alpha to 0 near the outer border of the `320x320` sprite window so long
/// trails or distant ripples never show a hard rectangular clip edge.
#[inline]
fn sprite_edge_feather(fx: f32, fy: f32) -> f32 {
    let margin = 22.0;
    let max_coord = SPRITE_SIZE as f32;
    let dx = fx.min(max_coord - fx);
    let dy = fy.min(max_coord - fy);
    let d = dx.min(dy);
    if d <= 0.0 {
        0.0
    } else if d >= margin {
        1.0
    } else {
        let t = d / margin;
        t * t * (3.0 - 2.0 * t)
    }
}

/// Renders a crisp anti-aliased neon magenta pointer silhouette (`#FF388E` + white rim) with tip
/// offset by `(1.5, 1.5)` so the exact target pixel at `(cx, cy)` stays clean.
fn render_neon_arrow_accent(
    buf: &mut [u32],
    dirty: &mut DirtyBox,
    cx: f32,
    cy: f32,
    alpha: f32,
) {
    let verts: [(f32, f32); 7] = [
        (cx + 1.0, cy + 1.0),
        (cx + 1.0, cy + 23.0),
        (cx + 7.0, cy + 18.0),
        (cx + 11.5, cy + 27.5),
        (cx + 15.5, cy + 25.8),
        (cx + 11.2, cy + 16.5),
        (cx + 19.5, cy + 16.5),
    ];

    let min_x = (cx - 8.0).floor() as i32;
    let max_x = (cx + 28.0).ceil() as i32;
    let min_y = (cy - 8.0).floor() as i32;
    let max_y = (cy + 36.0).ceil() as i32;
    dirty.include_bounds(min_x, min_y, max_x, max_y);

    let x0 = min_x.clamp(0, SPRITE_SIZE as i32);
    let x1 = max_x.clamp(0, SPRITE_SIZE as i32);
    let y0 = min_y.clamp(0, SPRITE_SIZE as i32);
    let y1 = max_y.clamp(0, SPRITE_SIZE as i32);

    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let row = py as usize * SPRITE_SIZE;
        for px in x0..x1 {
            let fx = px as f32 + 0.5;
            // Keep 3px around exact click tip clear
            if (fx - cx).powi(2) + (fy - cy).powi(2) < 9.0 {
                continue;
            }
            let (inside, edge_d) = polygon_sdf(&verts, fx, fy);
            if !inside && edge_d > 7.0 {
                continue;
            }
            if inside {
                // Crisp white rim near border, vibrant neon magenta fill inside
                let rim = (1.0 - (edge_d / 1.7).min(1.0)).clamp(0.0, 1.0);
                let r = 255;
                let g = lerp_u8(56, 255, rim);
                let b = lerp_u8(142, 255, rim);
                blend_over(&mut buf[row + px as usize], r, g, b, (0.92 * alpha).min(1.0));
            } else {
                // Soft neon magenta outer glow around the arrow
                let glow = (1.0 - edge_d / 7.0).powi(2) * 0.45 * alpha;
                if glow > 0.005 {
                    blend_over(&mut buf[row + px as usize], 255, 56, 142, glow);
                }
            }
        }
    }
}

fn polygon_sdf(verts: &[(f32, f32)], px: f32, py: f32) -> (bool, f32) {
    let mut inside = false;
    let mut min_d_sq = f32::MAX;
    let n = verts.len();
    for i in 0..n {
        let (ax, ay) = verts[i];
        let (bx, by) = verts[(i + 1) % n];
        if ((ay > py) != (by > py)) && (px < (bx - ax) * (py - ay) / (by - ay + 1e-6) + ax) {
            inside = !inside;
        }
        let dx = bx - ax;
        let dy = by - ay;
        let len_sq = (dx * dx + dy * dy).max(1e-5);
        let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
        let qx = ax + dx * t;
        let qy = ay + dy * t;
        let d_sq = (px - qx).powi(2) + (py - qy).powi(2);
        if d_sq < min_d_sq {
            min_d_sq = d_sq;
        }
    }
    (inside, min_d_sq.sqrt())
}

/// Porter-Duff `src OVER dst` into a premultiplied `0xAARRGGBB` little-endian `u32` pixel.
#[inline]
pub fn blend_over(dst_px: &mut u32, r: u8, g: u8, b: u8, alpha: f32) {
    let sa = (alpha * 255.0).round().clamp(0.0, 255.0) as u32;
    if sa == 0 {
        return;
    }
    let sr = (r as u32 * sa + 127) / 255;
    let sg = (g as u32 * sa + 127) / 255;
    let sb = (b as u32 * sa + 127) / 255;
    if sa >= 255 {
        *dst_px = (255 << 24) | (sr << 16) | (sg << 8) | sb;
        return;
    }
    let d = *dst_px;
    let da = (d >> 24) & 0xFF;
    let dr = (d >> 16) & 0xFF;
    let dg = (d >> 8) & 0xFF;
    let db = d & 0xFF;
    let inv = 255 - sa;
    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    *dst_px = (oa << 24) | (or << 16) | (og << 8) | ob;
}

// ==================== Win32 Layered Window Presenter ====================

#[cfg(windows)]
pub mod win32_overlay {
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::Instant;

    use parking_lot::Mutex;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        DIB_RGB_COLORS, HDC,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    use super::{AuroraScene, SPRITE_HALF, SPRITE_SIZE};
    use crate::win::{Pointer, Rect, POINTER_TITLE};

    const WM_APP_WAKE: u32 = WM_APP + 10;
    const WM_APP_UNSEEN: u32 = WM_APP + 11;
    const TIMER_ID_FRAME: usize = 1;
    const FRAME_INTERVAL_MS: u32 = 14; // ~71 FPS

    enum Cmd {
        Move(i32, i32),
        Click(i32, i32, String),
        FadeOut,
    }

    pub struct Win32AuroraPointer {
        hwnd: isize,
        owner_tid: AtomicU32,
        queue: Arc<Mutex<Vec<Cmd>>>,
        visible: Arc<AtomicBool>,
        last_x: Arc<AtomicI32>,
        last_y: Arc<AtomicI32>,
    }

    impl Win32AuroraPointer {
        pub fn spawn() -> Option<Self> {
            let queue = Arc::new(Mutex::new(Vec::<Cmd>::with_capacity(32)));
            let visible = Arc::new(AtomicBool::new(false));
            let last_x = Arc::new(AtomicI32::new(0));
            let last_y = Arc::new(AtomicI32::new(0));

            let q_clone = queue.clone();
            let vis_clone = visible.clone();
            let lx_clone = last_x.clone();
            let ly_clone = last_y.clone();

            let (tx, rx) = mpsc::sync_channel::<Option<(isize, u32)>>(1);
            std::thread::Builder::new()
                .name("lanbridge-aurora-pointer".to_string())
                .spawn(move || {
                    overlay_thread_main(q_clone, vis_clone, lx_clone, ly_clone, tx);
                })
                .ok()?;

            let (hwnd, tid) = rx.recv().ok().flatten()?;
            Some(Self {
                hwnd,
                owner_tid: AtomicU32::new(tid),
                queue,
                visible,
                last_x,
                last_y,
            })
        }

        fn push_cmd(&self, cmd: Cmd) {
            {
                let mut q = self.queue.lock();
                // Coalesce consecutive Move commands so fast bursts never build a backlog
                if let Cmd::Move(x, y) = cmd {
                    if let Some(Cmd::Move(px, py)) = q.last_mut() {
                        *px = x;
                        *py = y;
                    } else {
                        q.push(Cmd::Move(x, y));
                    }
                } else {
                    q.push(cmd);
                }
            }
            unsafe {
                let _ = PostMessageW(
                     Some(HWND(self.hwnd as *mut _)),
                    WM_APP_WAKE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    impl Pointer for Win32AuroraPointer {
        fn fly(&self, x: i32, y: i32, _go: &dyn Fn() -> bool) {
            let (sx, sy) = crate::sys::input::cursor_pos().unwrap_or((x, y));
            self.last_x.store(sx, Ordering::Relaxed);
            self.last_y.store(sy, Ordering::Relaxed);
            self.push_cmd(Cmd::Move(sx, sy));
        }

        fn lead(&self, x: i32, y: i32) {
            self.last_x.store(x, Ordering::Relaxed);
            self.last_y.store(y, Ordering::Relaxed);
            self.push_cmd(Cmd::Move(x, y));
        }

        fn tap(&self) {
            let x = self.last_x.load(Ordering::Relaxed);
            let y = self.last_y.load(Ordering::Relaxed);
            self.push_cmd(Cmd::Click(x, y, "left".to_string()));
        }

        fn tap_kind(&self, button: &str) {
            let (x, y) = crate::sys::input::cursor_pos().unwrap_or_else(|| {
                (
                    self.last_x.load(Ordering::Relaxed),
                    self.last_y.load(Ordering::Relaxed),
                )
            });
            self.last_x.store(x, Ordering::Relaxed);
            self.last_y.store(y, Ordering::Relaxed);
            self.push_cmd(Cmd::Click(x, y, button.to_string()));
        }

        fn fade_out(&self) {
            self.push_cmd(Cmd::FadeOut);
        }

        fn covers(&self) -> Vec<Rect> {
            if !self.visible.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let cx = self.last_x.load(Ordering::Relaxed);
            let cy = self.last_y.load(Ordering::Relaxed);
            vec![Rect {
                x: cx - 76,
                y: cy - 76,
                w: 152,
                h: 152,
            }]
        }

        fn unseen(&self, on: bool) {
            if !self.visible.load(Ordering::Relaxed) && on {
                return;
            }
            unsafe {
                let w = HWND(self.hwnd as *mut _);
                let tid = GetCurrentThreadId();
                if tid == self.owner_tid.load(Ordering::Relaxed) {
                    let _ = SetWindowDisplayAffinity(
                        w,
                        if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE },
                    );
                } else {
                    let _ = SendMessageW(
                        w,
                        WM_APP_UNSEEN,
                        Some(WPARAM(usize::from(on))),
                        Some(LPARAM(0)),
                    );
                }
                if on {
                    let _ = DwmFlush();
                }
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_APP_UNSEEN => {
                let on = wparam.0 != 0;
                let _ = SetWindowDisplayAffinity(
                    hwnd,
                    if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE },
                );
                LRESULT(0)
            }
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_ERASEBKGND => LRESULT(1),
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn overlay_thread_main(
        queue: Arc<Mutex<Vec<Cmd>>>,
        visible: Arc<AtomicBool>,
        last_x: Arc<AtomicI32>,
        last_y: Arc<AtomicI32>,
        ready_tx: mpsc::SyncSender<Option<(isize, u32)>>,
    ) {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let tid = GetCurrentThreadId();

            let cls_name = wide_nul("LanBridgeAuroraPointerClass");
            let title = wide_nul(POINTER_TITLE);

            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                lpszClassName: PCWSTR(cls_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;
            let Ok(hwnd) = CreateWindowExW(
                ex_style,
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                SPRITE_SIZE as i32,
                SPRITE_SIZE as i32,
                None,
                None,
                None,
                None,
            ) else {
                let _ = ready_tx.send(None);
                return;
            };

            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SPRITE_SIZE as i32,
                biHeight: -(SPRITE_SIZE as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(Some(screen_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                let _ = DestroyWindow(hwnd);
                let _ = ready_tx.send(None);
                return;
            };
            let old_obj = SelectObject(mem_dc, dib.into());
            ReleaseDC(None, screen_dc);

            if bits.is_null() {
                SelectObject(mem_dc, old_obj);
                let _ = DeleteObject(dib.into());
                let _ = DeleteDC(mem_dc);
                let _ = DestroyWindow(hwnd);
                let _ = ready_tx.send(None);
                return;
            }

            let pixel_slice =
                std::slice::from_raw_parts_mut(bits as *mut u32, SPRITE_SIZE * SPRITE_SIZE);
            pixel_slice.fill(0);

            let _ = ready_tx.send(Some((hwnd.0 as isize, tid)));

            let mut scene = AuroraScene::new();
            let mut timer_running = false;
            let mut window_shown = false;
            let mut batch = Vec::<Cmd>::with_capacity(32);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message != WM_APP_WAKE && msg.message != WM_TIMER {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                // Drain any pending wake/timer messages already queued so we render once per burst
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        SelectObject(mem_dc, old_obj);
                        let _ = DeleteObject(dib.into());
                        let _ = DeleteDC(mem_dc);
                        return;
                    }
                    if msg.message != WM_APP_WAKE && msg.message != WM_TIMER {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                let now = Instant::now();
                {
                    let mut q = queue.lock();
                    std::mem::swap(&mut batch, &mut *q);
                }
                for cmd in batch.drain(..) {
                    match cmd {
                        Cmd::Move(x, y) => {
                            last_x.store(x, Ordering::Relaxed);
                            last_y.store(y, Ordering::Relaxed);
                            scene.move_to(x, y, now);
                        }
                        Cmd::Click(x, y, btn) => {
                            last_x.store(x, Ordering::Relaxed);
                            last_y.store(y, Ordering::Relaxed);
                            scene.trigger_click(x, y, &btn, now);
                        }
                        Cmd::FadeOut => {
                            scene.begin_fade_out(now);
                        }
                    }
                }

                let keep_going = scene.render_frame(pixel_slice, now);
                if scene.is_visible() {
                    present_layered(hwnd, mem_dc, scene.cx - SPRITE_HALF, scene.cy - SPRITE_HALF);
                    if !window_shown {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        window_shown = true;
                        visible.store(true, Ordering::Relaxed);
                    }
                }

                if keep_going {
                    if !timer_running {
                        let _ = SetTimer(Some(hwnd), TIMER_ID_FRAME, FRAME_INTERVAL_MS, None);
                        timer_running = true;
                    }
                } else {
                    if timer_running {
                        let _ = KillTimer(Some(hwnd), TIMER_ID_FRAME);
                        timer_running = false;
                    }
                    if window_shown {
                        // Present one clean empty frame and hide so zero ghost pixels ever remain
                        present_layered(
                            hwnd,
                            mem_dc,
                            scene.cx - SPRITE_HALF,
                            scene.cy - SPRITE_HALF,
                        );
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        window_shown = false;
                        visible.store(false, Ordering::Relaxed);
                    }
                }
            }

            SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem_dc);
        }
    }

    unsafe fn present_layered(hwnd: HWND, mem_dc: HDC, dst_x: i32, dst_y: i32) {
        let pt_dst = POINT { x: dst_x, y: dst_y };
        let size = SIZE {
            cx: SPRITE_SIZE as i32,
            cy: SPRITE_SIZE as i32,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&size),
            Some(mem_dc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aurora_scene_renders_glow_trail_ripples_and_clears_cleanly_on_fade() {
        let mut buf = vec![0u32; SPRITE_SIZE * SPRITE_SIZE];
        let mut scene = AuroraScene::new();
        let t0 = Instant::now();

        scene.move_to(500, 400, t0);
        scene.move_to(540, 425, t0 + Duration::from_millis(16));
        scene.trigger_click(575, 445, "left", t0 + Duration::from_millis(32));

        let active = scene.render_frame(&mut buf, t0 + Duration::from_millis(48));
        assert!(active, "scene should stay active while cursor and ripples animate");

        let non_zero = buf.iter().filter(|&&px| px != 0).count();
        assert!(
            non_zero > 800,
            "expected rich aurora halo + comet trail + shockwave pixels, got {non_zero}"
        );

        // Exact click tip center (SPRITE_HALF, SPRITE_HALF) must remain unobstructed!
        let center_px = buf[SPRITE_HALF as usize * SPRITE_SIZE + SPRITE_HALF as usize];
        assert_eq!(center_px, 0, "exact click target pixel must remain clear");

        // Verify premultiplied alpha invariant: R, G, B <= A for every rendered pixel
        for &px in &buf {
            let a = (px >> 24) & 0xFF;
            let r = (px >> 16) & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = px & 0xFF;
            assert!(
                r <= a && g <= a && b <= a,
                "premultiplied invariant violated: a={a} r={r} g={g} b={b}"
            );
        }

        // Advance across realistic 16ms frame ticks past fade + ripple lifetime and confirm canvas clears back to 100% zeros
        let fade_t = t0 + Duration::from_secs(1);
        scene.begin_fade_out(fade_t);
        let mut still_active = true;
        for frame in 1..=45 {
            still_active = scene.render_frame(&mut buf, fade_t + Duration::from_millis(frame * 16));
        }
        assert!(!still_active, "scene must stop animating once fade completes");
        assert!(
            buf.iter().all(|&px| px == 0),
            "dirty-box clear must leave zero residual pixels after fade-out"
        );
    }

    #[cfg(windows)]
    #[test]
    fn win32_layered_pointer_spawns_glides_toggles_unseen_and_fades() {
        use crate::win::Pointer;
        let ptr = win32_overlay::Win32AuroraPointer::spawn()
            .expect("Win32AuroraPointer layered window should spawn");
        ptr.fly(320, 320, &|| true);
        ptr.lead(360, 350);
        ptr.tap_kind("left");
        std::thread::sleep(Duration::from_millis(45));
        assert!(!ptr.covers().is_empty(), "active overlay should report covered rect");
        // Verify synchronous WDA_EXCLUDEFROMCAPTURE toggle on owning thread does not deadlock
        ptr.unseen(true);
        ptr.unseen(false);
        ptr.fade_out();
        std::thread::sleep(Duration::from_millis(650));
        assert!(ptr.covers().is_empty(), "overlay window should hide once fade-out finishes");
    }
}
