//! Pure drawing logic for the edgeGlow / pill overlay (no Wayland needed).
//!
//! Everything here is plain math over an ARGB8888 pixel buffer (a `u32` per
//! pixel, `0xAARRGGBB` in native byte order when written to the shm canvas),
//! so it is fully unit-testable off-screen.

/// Width of the flat bright band hugging the window border, in px.
pub const BAND_PX: f32 = 3.0;
/// Distance at which the band has fully faded to transparent, in px.
pub const FALLOFF_PX: f32 = 9.0;
/// Period of the highlight sweeping around the perimeter, in seconds.
pub const SWEEP_PERIOD_S: f32 = 2.5;
/// Period of the base-hue cycle, in seconds.
pub const HUE_PERIOD_S: f32 = 18.0;
/// Width of the sweeping arc as a fraction of the perimeter.
pub const SWEEP_ARC: f32 = 0.18;
/// Fade-out duration when returning to idle, in seconds.
pub const FADE_S: f32 = 0.15;
/// Pulse period during the transcribing phase, in seconds.
pub const PULSE_PERIOD_S: f32 = 1.5;

/// Brightness profile of the glow band as a function of the (unsigned)
/// distance to the window border, in px.
///
/// Flat-ish bright band up to [`BAND_PX`] (1.0 → 0.75), then a quadratic
/// falloff reaching 0.0 at [`FALLOFF_PX`].
pub fn band_profile(dist: f32) -> f32 {
    if dist <= 0.0 {
        return 1.0;
    }
    if dist <= BAND_PX {
        1.0 - 0.25 * (dist / BAND_PX)
    } else if dist < FALLOFF_PX {
        let t = (dist - BAND_PX) / (FALLOFF_PX - BAND_PX);
        let k = 1.0 - t;
        0.75 * k * k
    } else {
        0.0
    }
}

/// Which side of the window rectangle a point projects onto (clockwise
/// ordering starting at the top side).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// A rectangle in surface-local float coordinates (edges, not size).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl RectF {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        let w = w.max(1) as f32;
        let h = h.max(1) as f32;
        RectF {
            l: x as f32,
            t: y as f32,
            r: x as f32 + w,
            b: y as f32 + h,
        }
    }

    pub fn perim(&self) -> f32 {
        2.0 * ((self.r - self.l) + (self.b - self.t))
    }
}

/// Signed distance from `(px, py)` to the rectangle border (negative inside),
/// plus the nearest side.
pub fn signed_dist(px: f32, py: f32, r: &RectF) -> (f32, Side) {
    let ox = if px < r.l {
        r.l - px
    } else if px > r.r {
        px - r.r
    } else {
        0.0
    };
    let oy = if py < r.t {
        r.t - py
    } else if py > r.b {
        py - r.b
    } else {
        0.0
    };
    if ox > 0.0 || oy > 0.0 {
        // Outside: Euclidean distance; the corner goes to whichever axis dominates.
        let side = if ox >= oy {
            if px <= (r.l + r.r) * 0.5 {
                Side::Left
            } else {
                Side::Right
            }
        } else if py <= (r.t + r.b) * 0.5 {
            Side::Top
        } else {
            Side::Bottom
        };
        (ox.hypot(oy), side)
    } else {
        let dl = px - r.l;
        let dr = r.r - px;
        let dt = py - r.t;
        let db = r.b - py;
        let m = dl.min(dr).min(dt).min(db);
        let side = if m == dl {
            Side::Left
        } else if m == dr {
            Side::Right
        } else if m == dt {
            Side::Top
        } else {
            Side::Bottom
        };
        (-m, side)
    }
}

/// Arc-length position along the rectangle perimeter (clockwise from the
/// top-left corner), given the nearest side.
pub fn perim_pos(px: f32, py: f32, side: Side, r: &RectF) -> f32 {
    let w = r.r - r.l;
    let h = r.b - r.t;
    let p = match side {
        Side::Top => px - r.l,
        Side::Right => w + (py - r.t),
        Side::Bottom => w + h + (r.r - px),
        Side::Left => 2.0 * w + h + (r.b - py),
    };
    p.rem_euclid(w + h + w + h)
}

/// Position of the sweep head along the perimeter at time `t` (monotonically
/// increasing, wraps with period [`SWEEP_PERIOD_S`]).
pub fn sweep_pos(t: f32, perim: f32) -> f32 {
    (t / SWEEP_PERIOD_S).rem_euclid(1.0) * perim
}

/// Shortest circular gap between `a` and `b` on a loop of length `span`.
pub fn circ_gap(a: f32, b: f32, span: f32) -> f32 {
    let d = (a - b).abs().rem_euclid(span);
    d.min(span - d)
}

/// Cosine-window boost (0..1) at perimeter position `pos` for a sweep head
/// at `s` with arc width `SWEEP_ARC * perim`.
pub fn sweep_gain(pos: f32, perim: f32, s: f32) -> f32 {
    let arc = (SWEEP_ARC * perim).max(1.0);
    let d = circ_gap(pos, s, perim);
    if d >= arc {
        0.0
    } else {
        0.5 * (1.0 + (std::f32::consts::PI * d / arc).cos())
    }
}

/// Slowly cycling base hue (degrees) driven by the animation clock.
pub fn hue_at(t: f32) -> f32 {
    (t / HUE_PERIOD_S).rem_euclid(1.0) * 360.0
}

/// Gentle brightness pulse used during "transcribing" (0.6 ..= 1.0), driven
/// by the wall clock (the sweep itself is frozen then).
pub fn pulse_at(t: f32) -> f32 {
    0.8 + 0.2 * (t * std::f32::consts::TAU / PULSE_PERIOD_S).cos()
}

/// Fade-out gain: 1.0 at the start of the fade, 0.0 after [`FADE_S`].
pub fn fade_gain(elapsed_s: f32) -> f32 {
    (1.0 - elapsed_s / FADE_S).clamp(0.0, 1.0)
}

/// HSV → RGB, `h` in degrees, `s`/`v` in 0..=1.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let i = h.floor().max(0.0) as u32 % 6;
    let f = h - h.floor();
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let tt = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i {
        0 => (v, tt, p),
        1 => (q, v, p),
        2 => (p, v, tt),
        3 => (p, q, v),
        4 => (tt, p, v),
        _ => (v, p, q),
    };
    let c = |x: f32| (x * 255.0).round().clamp(0.0, 255.0) as u8;
    (c(r), c(g), c(b))
}

/// Everything a single glow frame needs.
#[derive(Clone, Copy, Debug)]
pub struct GlowFrame {
    /// Window rectangle in surface-local coordinates.
    pub rect: RectF,
    /// Animation clock (frozen during transcribing/fade-out).
    pub anim_t: f32,
    /// Wall clock (drives the transcribing pulse only).
    pub wall_t: f32,
    /// Voice level, 0..=1.
    pub rms: f32,
    /// True while speech recognition is running.
    pub transcribing: bool,
    /// Global fade gain 0..=1 (1 while active, ramps down on fade-out).
    pub gain: f32,
}

/// The ARGB8888 pixel (0xAARRGGBB) for canvas position `(x, y)`, or 0 when
/// outside the band.
pub fn glow_pixel(x: u32, y: u32, g: &GlowFrame) -> u32 {
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let (d, side) = signed_dist(px, py, &g.rect);
    let ad = d.abs();
    if ad >= FALLOFF_PX {
        return 0;
    }
    let base = band_profile(ad);
    let (intensity, hue, saturation) = if g.transcribing {
        // A stationary amber outline makes recognition visible without a mic level.
        (pulse_at(g.wall_t), 39.0, 0.9)
    } else {
        let per = g.rect.perim();
        let sweep = sweep_gain(perim_pos(px, py, side, &g.rect), per, sweep_pos(g.anim_t, per));
        let rms = g.rms.clamp(0.0, 1.0);
        ((1.0 + 1.6 * sweep) * (0.35 + 0.65 * rms), hue_at(g.anim_t), 0.85 - 0.35 * rms)
    };
    let alpha = (base * intensity * g.gain.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u32;
    if alpha == 0 {
        return 0;
    }
    let (r, green, b) = hsv_to_rgb(hue, saturation, 0.95);
    let premultiply = |channel: u8| (u32::from(channel) * alpha + 127) / 255;
    (alpha << 24) | (premultiply(r) << 16) | (premultiply(green) << 8) | premultiply(b)
}

#[inline]
fn put(canvas: &mut [u8], width: usize, x: usize, y: usize, argb: u32) {
    let i = (y * width + x) * 4;
    canvas[i..i + 4].copy_from_slice(&argb.to_ne_bytes());
}

/// Paint the glow into a cleared-then-drawn `w*h` ARGB canvas (4 bytes/px,
/// native-endian u32 — ARGB8888 on little-endian machines).
///
/// Only the four border strips around the rectangle are visited.
pub fn paint_glow(canvas: &mut [u8], w: u32, h: u32, g: &GlowFrame) {
    debug_assert_eq!(canvas.len(), (w as usize) * (h as usize) * 4);
    canvas.fill(0);
    let pad = FALLOFF_PX.ceil() as i64;
    let rl = g.rect.l.floor() as i64;
    let rt = g.rect.t.floor() as i64;
    let rr = g.rect.r.ceil() as i64;
    let rb = g.rect.b.ceil() as i64;
    let (wi, hi) = (w as i64, h as i64);

    let mut strip = |x0: i64, x1: i64, y0: i64, y1: i64| {
        let (x0, x1) = (x0.max(0).min(wi), x1.max(0).min(wi));
        let (y0, y1) = (y0.max(0).min(hi), y1.max(0).min(hi));
        for y in y0..y1 {
            for x in x0..x1 {
                let c = glow_pixel(x as u32, y as u32, g);
                if c != 0 {
                    put(canvas, w as usize, x as usize, y as usize, c);
                }
            }
        }
    };
    // Top and bottom strips span the corners; left/right strips skip them.
    strip(rl - pad, rr + pad, rt - pad, rt + pad);
    strip(rl - pad, rr + pad, rb - pad, rb + pad);
    strip(rl - pad, rl + pad, rt + pad, rb - pad);
    strip(rr - pad, rr + pad, rt + pad, rb - pad);
}

// ---------------------------------------------------------------------------
// pill indicator
// ---------------------------------------------------------------------------

pub const PILL_W: u32 = 180;
pub const PILL_H: u32 = 28;
pub const PILL_TOP: u32 = 24;

/// Pill placement: centered horizontally, [`PILL_TOP`] px below the top edge.
pub fn pill_box(surf_w: u32) -> (i32, i32, u32, u32) {
    (
        (surf_w.saturating_sub(PILL_W) / 2) as i32,
        PILL_TOP as i32,
        PILL_W,
        PILL_H,
    )
}

/// Text shown inside the pill (uppercase; the embedded font is 5x7 caps).
pub fn pill_text(seconds: f64, transcribing: bool) -> String {
    if transcribing {
        "TRANSCRIBING...".to_string()
    } else {
        format!("RECORDING {}S", seconds.floor().max(0.0) as u64)
    }
}

/// Capsule containment test for the pill rectangle `(bx, by, bw, bh)`.
pub fn in_capsule(x: i64, y: i64, bx: i64, by: i64, bw: i64, bh: i64) -> bool {
    let r = bh / 2;
    let cy = by + r;
    let lo = bx + r;
    let hi = bx + bw - r;
    let dx = if x < lo {
        lo - x
    } else if x > hi {
        x - hi
    } else {
        0
    };
    let dy = (y - cy).abs();
    (dx * dx + dy * dy) <= r * r
}

/// A 5x7 uppercase glyph: 7 rows, bit 4 = leftmost pixel.
pub fn glyph(ch: char) -> Option<[u8; 7]> {
    let g: [u8; 7] = match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => return None,
    };
    Some(g)
}

/// Paint the pill capsule (red dot + text) onto a canvas.
pub fn paint_pill(canvas: &mut [u8], w: u32, h: u32, seconds: f64, transcribing: bool, gain: f32) {
    debug_assert_eq!(canvas.len(), (w as usize) * (h as usize) * 4);
    canvas.fill(0);
    if gain <= 0.0 {
        return;
    }
    let (bx, by, bw, bh) = pill_box(w);
    let (bx, by, bw, bh) = (bx as i64, by as i64, bw as i64, bh as i64);
    let bg = 0.8f32 * gain; // capsule background alpha (fraction)
    let (bg_r, bg_g, bg_b) = (0x18u32, 0x18u32, 0x1Au32);
    let argb = |a: f32, r: u32, gc: u32, b: u32| -> u32 {
        let a = (a * 255.0).round().clamp(0.0, 255.0) as u32;
        (a << 24) | (r << 16) | (gc << 8) | b
    };

    // capsule body
    for y in by..by + bh {
        for x in bx..bx + bw {
            if in_capsule(x, y, bx, by, bw, bh) {
                let c = argb(bg, bg_r, bg_g, bg_b);
                if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                    put(canvas, w as usize, x as usize, y as usize, c);
                }
            }
        }
    }

    // red recording dot
    let dcx = bx + 15;
    let dcy = by + bh / 2;
    for y in dcy - 6..dcy + 7 {
        for x in dcx - 6..dcx + 7 {
            let dx = x - dcx;
            let dy = y - dcy;
            if dx * dx + dy * dy <= 25 {
                let c = argb(1.0 * gain, 0xFF, 0x45, 0x3A);
                if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                    put(canvas, w as usize, x as usize, y as usize, c);
                }
            }
        }
    }

    // text
    let text = pill_text(seconds, transcribing);
    let tx0 = bx + 28;
    let ty0 = by + (bh - 7) / 2;
    for (i, ch) in text.chars().enumerate() {
        let gx = tx0 + (i as i64) * 6;
        if gx + 5 > bx + bw - 4 {
            break; // out of capsule; drop the rest
        }
        let rows = match glyph(ch) {
            Some(g) => g,
            None => continue,
        };
        for (r, row) in rows.iter().enumerate() {
            for c in 0..5u32 {
                if row & (1 << (4 - c)) != 0 {
                    let (x, y) = (gx + c as i64, ty0 + r as i64);
                    if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                        let col = argb(1.0 * gain, 0xE8, 0xEA, 0xED);
                        put(canvas, w as usize, x as usize, y as usize, col);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// geometry mapping
// ---------------------------------------------------------------------------

/// Convert a global (compositor-space) rectangle to surface-local
/// coordinates for a monitor whose top-left corner is at `mon_pos`.
pub fn local_rect(x: i32, y: i32, w: u32, h: u32, mon_pos: (i32, i32)) -> (i32, i32, u32, u32) {
    (x - mon_pos.0, y - mon_pos.1, w, h)
}

/// True when the center of rectangle `(x, y, w, h)` lies inside the monitor
/// occupying `[pos.0, pos.0 + size.0) x [pos.1, pos.1 + size.1)` (global coords).
pub fn rect_center_in_monitor(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    mon_pos: (i32, i32),
    mon_size: (u32, u32),
) -> bool {
    let cx = x as i64 + w as i64 / 2;
    let cy = y as i64 + h as i64 / 2;
    cx >= mon_pos.0 as i64
        && cx < mon_pos.0 as i64 + mon_size.0 as i64
        && cy >= mon_pos.1 as i64
        && cy < mon_pos.1 as i64 + mon_size.1 as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame() -> GlowFrame {
        GlowFrame {
            rect: RectF::new(100, 80, 640, 400),
            anim_t: 0.0,
            wall_t: 0.0,
            rms: 0.5,
            transcribing: false,
            gain: 1.0,
        }
    }

    #[test]
    fn band_profile_at_0_3_9() {
        assert!((band_profile(0.0) - 1.0).abs() < 1e-6);
        assert!((band_profile(3.0) - 0.75).abs() < 1e-6);
        assert!((band_profile(9.0) - 0.0).abs() < 1e-6);
        assert_eq!(band_profile(9.5), 0.0);
    }

    #[test]
    fn band_profile_monotonic_decreasing() {
        let mut prev = f32::INFINITY;
        for i in 0..=90 {
            let v = band_profile(i as f32 / 10.0);
            assert!(v <= prev + 1e-6, "band profile not monotonic at {i}");
            prev = v;
        }
    }

    #[test]
    fn glow_alpha_follows_band_profile() {
        let g = sample_frame();
        // On the top border, far from the sweep head and hue effects:
        // compare alpha of border pixels at increasing distance. The sweep is
        // at perimeter 0 (top-left corner) at anim_t=0, so sample mid-edge.
        let rect = g.rect;
        let a0 = glow_pixel(((rect.l + rect.r) / 2.0) as u32, rect.t as u32, &g) >> 24;
        let mut prev = a0;
        for d in 1..=9u32 {
            // walk *inward* from the top edge; pick anim_t where the sweep is
            // away from this pixel to keep it comparable: use same x, so gain
            // constant across d for fixed x (perimeter position depends only
            // on x for the top side).
            let a = glow_pixel(((rect.l + rect.r) / 2.0) as u32, (rect.t + d as f32) as u32, &g) >> 24;
            assert!(a <= prev, "alpha not decreasing at inward distance {d}: {a} > {prev}");
            prev = a;
        }
        assert_eq!(prev, 0, "no full falloff by 9px");
        assert!(a0 > 0);
    }

    #[test]
    fn glow_zero_far_from_rect() {
        let g = sample_frame();
        assert_eq!(glow_pixel(400, 280, &g), 0); // deep inside the window
        assert_eq!(glow_pixel(20, 20, &g), 0); // far outside
    }

    #[test]
    fn sweep_position_monotonic_and_wraps() {
        let per = 1000.0;
        let steps = 100;
        let mut prev = sweep_pos(0.0, per);
        for i in 1..=steps {
            let t = i as f32 * (3.0 * SWEEP_PERIOD_S) / steps as f32; // 3 periods
            let s = sweep_pos(t, per);
            // monotonic modulo wrap: either it advanced, or wrapped near 0.
            let advanced = s >= prev || (s < per * 0.5 && prev > per * 0.5);
            assert!(advanced, "sweep went backwards at t={t}: {prev} -> {s}");
            assert!((0.0..per).contains(&s));
            prev = s;
        }
        // wraps exactly:
        let s0 = sweep_pos(0.0, per);
        let s1 = sweep_pos(SWEEP_PERIOD_S, per);
        assert!((s0 - s1).abs() < 1e-3);
    }

    #[test]
    fn sweep_gain_peak_at_head_and_wraps_around_seam() {
        let per = 1000.0;
        let s = 500.0;
        assert!((sweep_gain(500.0, per, s) - 1.0).abs() < 1e-6);
        assert!(sweep_gain(500.0 + 0.1 * per, per, s) < sweep_gain(500.0 + 0.05 * per, per, s));
        assert_eq!(sweep_gain(500.0 + 0.5 * per, per, s), 0.0);
        // continuity across the 0/perimeter seam:
        let hi = sweep_gain(999.0, per, 1.0);
        let lo = sweep_gain(1.0, per, 999.0);
        assert!(hi > 0.9 && lo > 0.9, "seam discontinuity: {hi} {lo}");
    }

    #[test]
    fn rms_scales_brightness() {
        let mut g = sample_frame();
        // park the sweep exactly on the sampled pixel so only rms varies
        let per = g.rect.perim();
        let px = (g.rect.l + 40.0) as u32;
        let py = g.rect.t as u32;
        g.anim_t = (40.0 / per) * SWEEP_PERIOD_S;
        g.rms = 0.0;
        let a0 = glow_pixel(px, py, &g) >> 24;
        g.rms = 1.0;
        let a1 = glow_pixel(px, py, &g) >> 24;
        assert!(a1 > a0, "rms must raise brightness: {a0} vs {a1}");
    }

    #[test]
    fn transcribing_uses_amber_pulse_independent_of_recording_level() {
        let mut g = sample_frame();
        g.transcribing = true;
        let x = (g.rect.l + 10.0) as u32;
        let y = g.rect.t as u32;
        g.wall_t = 0.0;
        let bright = glow_pixel(x, y, &g);
        g.rms = 1.0;
        g.anim_t += 1.0;
        assert_eq!(glow_pixel(x, y, &g), bright);
        g.wall_t = PULSE_PERIOD_S / 2.0;
        let dim = glow_pixel(x, y, &g);
        assert!(bright >> 24 > dim >> 24);
        let red = (bright >> 16) & 255;
        let green = (bright >> 8) & 255;
        let blue = bright & 255;
        assert!(red > green && green > blue);
    }

    #[test]
    fn fade_gain_ramps_to_zero_in_150ms() {
        assert!((fade_gain(0.0) - 1.0).abs() < 1e-6);
        assert!((fade_gain(0.075) - 0.5).abs() < 1e-6);
        assert_eq!(fade_gain(0.15), 0.0);
        assert_eq!(fade_gain(1.0), 0.0);
    }

    #[test]
    fn hsv_primaries() {
        assert_eq!(hsv_to_rgb(0.0, 1.0, 1.0), (255, 0, 0));
        assert_eq!(hsv_to_rgb(120.0, 1.0, 1.0), (0, 255, 0));
        assert_eq!(hsv_to_rgb(240.0, 1.0, 1.0), (0, 0, 255));
        assert_eq!(hsv_to_rgb(0.0, 0.0, 1.0), (255, 255, 255));
        assert_eq!(hsv_to_rgb(60.0, 1.0, 1.0), (255, 255, 0));
    }

    #[test]
    fn hue_cycles_slowly_and_wraps() {
        let h0 = hue_at(0.0);
        let h1 = hue_at(HUE_PERIOD_S / 2.0);
        assert!((h1 - (h0 + 180.0)).abs() < 1e-3);
        assert!((hue_at(HUE_PERIOD_S) - h0).abs() < 1e-3);
        assert!(hue_at(HUE_PERIOD_S / 4.0) > h0);
    }

    #[test]
    fn signed_dist_inside_and_outside() {
        let r = RectF::new(0, 0, 100, 50);
        let (d, s) = signed_dist(50.0, 10.0, &r);
        assert_eq!((d, s), (-10.0, Side::Top));
        let (d, s) = signed_dist(98.0, 10.0, &r);
        assert_eq!((d, s), (-2.0, Side::Right));
        let (d, _) = signed_dist(-3.0, 25.0, &r);
        assert!((d - 3.0).abs() < 1e-6);
        // corner outside: Euclidean
        let (d, _) = signed_dist(-1.0, -1.0, &r);
        assert!((d - 2.0f32.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn perim_position_is_continuous_along_sides() {
        let r = RectF::new(10, 10, 100, 50);
        assert!((perim_pos(60.0, 10.0, Side::Top, &r) - 50.0).abs() < 1e-6);
        assert!((perim_pos(110.0, 30.0, Side::Right, &r) - (100.0 + 20.0)).abs() < 1e-6);
        assert!((perim_pos(50.0, 60.0, Side::Bottom, &r) - (100.0 + 50.0 + 60.0)).abs() < 1e-6);
        assert!((perim_pos(10.0, 30.0, Side::Left, &r) - (2.0 * 150.0 - 20.0)).abs() < 1e-6);
    }

    #[test]
    fn local_vs_global_rect_math() {
        // window at global (1920+100, 50) on the second monitor at (1920, 0)
        let (x, y, w, h) = local_rect(2020, 50, 800, 600, (1920, 0));
        assert_eq!((x, y, w, h), (100, 50, 800, 600));
        // negative local coords (window sticking out over the left edge) are preserved
        let (x, _, _, _) = local_rect(-40, 0, 400, 300, (0, 0));
        assert_eq!(x, -40);
        assert!(rect_center_in_monitor(-40, 0, 400, 300, (0, 0), (1920, 1080)));
        assert!(!rect_center_in_monitor(2500, 0, 400, 300, (0, 0), (1920, 1080)));
        assert!(rect_center_in_monitor(2500, 0, 400, 300, (1920, 0), (1920, 1080)));
    }

    #[test]
    fn paint_glow_only_touches_band_and_leaves_transparency() {
        let (w, h) = (200u32, 150u32);
        let mut canvas = vec![0xFFu8; (w as usize) * (h as usize) * 4];
        let g = GlowFrame {
            rect: RectF::new(50, 50, 100, 60),
            anim_t: 0.1,
            wall_t: 0.0,
            rms: 1.0,
            transcribing: false,
            gain: 1.0,
        };
        paint_glow(&mut canvas, w, h, &g);
        // center of the window untouched (alpha 0)
        let center = ((75 * w as u32 + 100) * 4) as usize;
        assert_eq!(canvas[center + 3], 0);
        // far outside untouched
        let out = ((5 * w as u32 + 5) * 4) as usize;
        assert_eq!(canvas[out + 3], 0);
        // on the border: nonzero alpha present
        let any = canvas
            .chunks_exact(4)
            .map(|c| c[3])
            .filter(|a| *a != 0)
            .count();
        assert!(any > 0 && any < (w * h) as usize, "band pixels: {any}");
    }

    #[test]
    fn pill_layout_and_text() {
        assert_eq!(pill_box(2560), ((2560 - 180) / 2, 24, 180, 28));
        assert_eq!(pill_box(120), (0, 24, 180, 28)); // smaller than pill → flush left
        assert_eq!(pill_text(3.9, false), "RECORDING 3S");
        assert_eq!(pill_text(0.0, true), "TRANSCRIBING...");
        assert!(in_capsule(90 + 90, 24 + 14, 90, 24, 180, 28)); // center of the box
    }

    #[test]
    fn pill_capsule_geometry() {
        let (bx, by, bw, bh) = (100i64, 24i64, 180i64, 28i64);
        assert!(in_capsule(100 + 14, 24 + 14, bx, by, bw, bh)); // mid-left cap
        assert!(in_capsule(100 + 90, 24 + 1, bx, by, bw, bh)); // top middle strip
        assert!(!in_capsule(100, 24, bx, by, bw, bh)); // top-left square corner
        assert!(!in_capsule(100 + 90, 24 + 14 + 15, bx, by, bw, bh)); // below capsule
    }

    #[test]
    fn font_covers_pill_text_alphabet() {
        for ch in pill_text(12.5, false).chars().chain(pill_text(0.0, true).chars()) {
            assert!(glyph(ch).is_some(), "missing glyph for {ch:?}");
        }
        assert!(glyph('ü').is_none());
    }

    #[test]
    fn paint_pill_draws_capsule_dot_and_text() {
        let (w, h) = (800u32, 600u32);
        let mut canvas = vec![0u8; (w as usize) * (h as usize) * 4];
        paint_pill(&mut canvas, w, h, 7.0, false, 1.0);
        let px = |x: u32, y: u32| -> (u8, u8, u8, u8) {
            let i = ((y * w + x) * 4) as usize;
            let v = u32::from_ne_bytes(canvas[i..i + 4].try_into().unwrap());
            ((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)
        };
        // capsule background under the text area
        let (a, _, _, _) = px(400 + 90 - 20, 24 + 14);
        assert!(a > 0, "capsule background missing");
        // red dot
        let (a, r, g, b) = px((w - PILL_W) / 2 + 15, 24 + 14);
        assert!(a > 200 && r > 200 && g < 120 && b < 120, "dot: {a},{r},{g},{b}");
        // some white text pixels exist in the text band
        let mut white = 0;
        for y in (24 + 10)..(24 + 18) {
            for x in (w - PILL_W) / 2 + 28..(w - PILL_W) / 2 + 130 {
                let (a, r, gc, b) = px(x, y);
                if a > 200 && r > 200 && gc > 200 && b > 200 {
                    white += 1;
                }
            }
        }
        assert!(white > 40, "text pixels: {white}");
    }
}
