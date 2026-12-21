//! Pure drawing logic for the edgeGlow / pill overlay (no Wayland needed).
//!
//! Everything here is plain math over an ARGB8888 pixel buffer (a `u32` per
//! pixel, `0xAARRGGBB` in native byte order when written to the shm canvas),
//! so it is fully unit-testable off-screen.

/// Width of the flat bright band hugging the window border, in px.
pub const BAND_PX: f32 = 3.0;
/// Maximum radius of the narrow glow at the window edge.
pub const FALLOFF_PX: f32 = 15.0;
const MAX_INNER_HALO_PX: f32 = 64.0;
pub const FADE_S: f32 = 0.15;
const BREATH_PERIOD_S: f32 = 3.2;

fn voice_level(rms: f32) -> f32 {
    let db = 20.0 * rms.max(0.001).log10();
    ((db + 52.0) / 32.0).clamp(0.0, 1.0)
}

/// A fast attack and softer release keep syllables visible without flicker.
pub fn advance_recording(phase: f32, level: &mut f32, rms: f32, dt: f32) -> f32 {
    let target = voice_level(rms);
    let time_constant = if target > *level { 0.028 } else { 0.17 };
    *level += (target - *level) * (1.0 - (-dt / time_constant).exp());
    (phase + dt * (0.32 + 1.05 * *level)).rem_euclid(1.0)
}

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
    let x = (px - r.l).clamp(0.0, w);
    let y = (py - r.t).clamp(0.0, h);
    let p = match side {
        Side::Top => x,
        Side::Right => w + y,
        Side::Bottom => 2.0 * w + h - x,
        Side::Left => 2.0 * (w + h) - y,
    };
    p.rem_euclid(w + h + w + h)
}

/// The gradient wraps around all four edges with two unequal moving crests.
fn flow_at(position: f32, phase: f32) -> (f32, f32) {
    let angle = (position - phase) * std::f32::consts::TAU;
    let wave = 0.5 + 0.5 * angle.cos();
    let crest = 0.55 * wave + 0.45 * (0.5 + 0.5 * (2.0 * angle + 0.9).cos());
    (wave, crest)
}

fn breath_at(seconds: f32) -> f32 {
    0.5 + 0.5 * (seconds * std::f32::consts::TAU / BREATH_PERIOD_S).sin()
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
    /// Position of the recording gradient in turns around the window.
    pub flow_phase: f32,
    /// Time since recognition started.
    pub breath_seconds: f32,
    /// Smoothed display level, 0..=1.
    pub voice_level: f32,
    /// True while speech recognition is running.
    pub transcribing: bool,
    /// Global fade gain 0..=1 (1 while active, ramps down on fade-out).
    pub gain: f32,
}

impl GlowFrame {
    fn inner_halo_radius(&self) -> f32 {
        if self.transcribing {
            return 0.0;
        }
        // Cap the spread on small windows so a clear center remains.
        let short_side = (self.rect.r - self.rect.l).min(self.rect.b - self.rect.t);
        (MAX_INNER_HALO_PX * self.voice_level).min(0.24 * short_side)
    }
}

/// The ARGB8888 pixel (0xAARRGGBB) for canvas position `(x, y)`, or 0 when
/// outside the band.
pub fn glow_pixel(x: u32, y: u32, g: &GlowFrame) -> u32 {
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let (d, side) = signed_dist(px, py, &g.rect);
    let ad = d.abs();
    let inner_radius = if d < 0.0 { g.inner_halo_radius() } else { 0.0 };
    if ad >= FALLOFF_PX.max(inner_radius) {
        return 0;
    }
    let (intensity, spread, hue, saturation) = if g.transcribing {
        let breath = breath_at(g.breath_seconds);
        (0.38 + 0.50 * breath, 0.58 + 0.40 * breath, 35.0 + 9.0 * breath, 0.83)
    } else {
        let position = perim_pos(px, py, side, &g.rect) / g.rect.perim();
        let (wave, crest) = flow_at(position, g.flow_phase);
        let voice = g.voice_level;
        let intensity = 0.18 + 0.46 * voice + (0.16 + 0.20 * voice) * crest;
        (intensity, 0.48 + 0.40 * voice + 0.12 * crest, 174.0 + 101.0 * wave, 0.88 - 0.32 * voice * crest)
    };
    let edge = band_profile(ad / spread);
    let halo = if ad < inner_radius {
        let t = ad / inner_radius;
        let remaining = 1.0 - t;
        0.48 * g.voice_level * remaining * remaining * (1.0 + 2.0 * t)
    } else {
        0.0
    };
    let profile = edge + (1.0 - edge) * halo;
    let alpha = (profile * intensity * g.gain * 255.0).round() as u32;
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

pub fn paint_window_flash(canvas: &mut [u8], width: u32, bounds: PixelBounds, alpha: u8) {
    canvas.fill(0);
    let (xs, ys) = bounds;
    let red = u32::from(alpha);
    let pixel = ((red << 24) | (red << 16)).to_ne_bytes();
    for y in ys {
        let row_start = y * width as usize;
        let row = &mut canvas[(row_start + xs.start) * 4..(row_start + xs.end) * 4];
        for dest in row.chunks_exact_mut(4) {
            dest.copy_from_slice(&pixel);
        }
    }
}

/// Paint the glow into a cleared-then-drawn `w*h` ARGB canvas (4 bytes/px,
/// native-endian u32 — ARGB8888 on little-endian machines).
///
/// Only the four border strips around the rectangle are visited.
pub fn paint_glow(canvas: &mut [u8], w: u32, h: u32, g: &GlowFrame) {
    debug_assert_eq!(canvas.len(), (w as usize) * (h as usize) * 4);
    canvas.fill(0);
    let pad = FALLOFF_PX.ceil() as i64;
    let inner = pad.max(g.inner_halo_radius().ceil() as i64);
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
    strip(rl - pad, rr + pad, rt - pad, rt + inner);
    strip(rl - pad, rr + pad, rb - inner, rb + pad);
    strip(rl - pad, rl + inner, rt + inner, rb - inner);
    strip(rr - inner, rr + pad, rt + inner, rb - inner);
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

pub type PixelBounds = (std::ops::Range<usize>, std::ops::Range<usize>);

/// Intersect a surface-local rectangle with the surface's pixel bounds.
pub fn clip_rect((x, y, w, h): (i32, i32, u32, u32), size: (u32, u32)) -> Option<PixelBounds> {
    let left = i64::from(x).max(0);
    let top = i64::from(y).max(0);
    let right = (i64::from(x) + i64::from(w)).min(i64::from(size.0));
    let bottom = (i64::from(y) + i64::from(h)).min(i64::from(size.1));
    (left < right && top < bottom)
        .then(|| (left as usize..right as usize, top as usize..bottom as usize))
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
            flow_phase: 0.0,
            breath_seconds: 0.0,
            voice_level: 0.5,
            transcribing: false,
            gain: 1.0,
        }
    }

    #[test]
    fn band_profile_at_core_and_outer_edge() {
        assert!((band_profile(0.0) - 1.0).abs() < 1e-6);
        assert!((band_profile(3.0) - 0.75).abs() < 1e-6);
        assert!((band_profile(FALLOFF_PX) - 0.0).abs() < 1e-6);
        assert_eq!(band_profile(FALLOFF_PX + 0.5), 0.0);
    }

    #[test]
    fn band_profile_monotonic_decreasing() {
        let mut prev = f32::INFINITY;
        for i in 0..=150 {
            let v = band_profile(i as f32 / 10.0);
            assert!(v <= prev + 1e-6, "band profile not monotonic at {i}");
            prev = v;
        }
    }

    #[test]
    fn glow_alpha_follows_band_profile() {
        let g = sample_frame();
        let rect = g.rect;
        let a0 = glow_pixel(((rect.l + rect.r) / 2.0) as u32, rect.t as u32, &g) >> 24;
        let mut prev = a0;
        for d in 1..=MAX_INNER_HALO_PX as u32 {
            let a = glow_pixel(((rect.l + rect.r) / 2.0) as u32, (rect.t + d as f32) as u32, &g) >> 24;
            assert!(a <= prev, "alpha not decreasing at inward distance {d}: {a} > {prev}");
            prev = a;
        }
        assert_eq!(prev, 0, "no full falloff at the outer edge");
        assert!(a0 > 0);
    }

    #[test]
    fn glow_zero_far_from_rect() {
        let g = sample_frame();
        assert_eq!(glow_pixel(400, 280, &g), 0); // deep inside the window
        assert_eq!(glow_pixel(20, 20, &g), 0); // far outside
    }

    #[test]
    fn flow_wraps_and_covers_the_whole_border() {
        let (hue_start, crest_start) = flow_at(0.0, 0.2);
        let (hue_end, crest_end) = flow_at(1.0, 0.2);
        assert!((hue_start - hue_end).abs() < 1e-6);
        assert!((crest_start - crest_end).abs() < 1e-6);
        let mut g = sample_frame();
        g.voice_level = 0.0;
        for (x, y) in [(160, 80), (740, 120), (600, 480), (100, 400)] {
            g.flow_phase = 0.0;
            let initial = glow_pixel(x, y, &g);
            g.flow_phase = 0.33;
            assert!(initial >> 24 > 0);
            assert_ne!(initial, glow_pixel(x, y, &g));
        }
    }

    #[test]
    fn speech_brightens_widens_and_accelerates_the_glow() {
        let mut g = sample_frame();
        g.voice_level = voice_level(0.001);
        let quiet_edge = glow_pixel(400, 80, &g) >> 24;
        let quiet_halo = glow_pixel(400, 88, &g) >> 24;
        g.voice_level = voice_level(0.04);
        assert!(glow_pixel(400, 80, &g) >> 24 > quiet_edge * 2);
        assert!(glow_pixel(400, 88, &g) >> 24 > quiet_halo);
        let mut level = 0.0;
        let idle_step = advance_recording(0.0, &mut level, 0.001, 0.033);
        let speech_step = advance_recording(0.0, &mut level, 0.06, 0.033);
        let speech_level = level;
        assert!(speech_step > 2.0 * idle_step);
        assert!(speech_level > 0.5);
        advance_recording(0.0, &mut level, 0.001, 0.033);
        assert!(level < speech_level && level > 0.8 * speech_level);
    }

    #[test]
    fn loud_speech_paints_a_deeper_halo_inside_the_window() {
        let (w, h) = (850, 560);
        let mut canvas = vec![0; (w * h * 4) as usize];
        let mut g = sample_frame();
        let alpha = |canvas: &[u8], x, y| canvas[((y * w + x) * 4 + 3) as usize];

        paint_glow(&mut canvas, w, h, &g);
        let quieter = alpha(&canvas, 400, 120);
        g.voice_level = 1.0;
        paint_glow(&mut canvas, w, h, &g);
        assert!(alpha(&canvas, 400, 120) > quieter + 15);
        assert!(alpha(&canvas, 700, 250) > 15);
        assert_eq!(alpha(&canvas, 400, 40), 0);
        assert_eq!(alpha(&canvas, 400, 280), 0);

        g.transcribing = true;
        paint_glow(&mut canvas, w, h, &g);
        assert_eq!(alpha(&canvas, 400, 120), 0);
    }

    #[test]
    fn recognition_breathes_in_sync_around_the_window() {
        let mut g = sample_frame();
        g.transcribing = true;
        g.breath_seconds = BREATH_PERIOD_S / 4.0;
        let bright = glow_pixel(400, 80, &g);
        g.voice_level = 1.0;
        g.flow_phase += 0.25;
        assert_eq!(glow_pixel(400, 80, &g), bright);
        assert_eq!(glow_pixel(740, 280, &g), bright);
        g.breath_seconds = BREATH_PERIOD_S * 0.75;
        let dim = glow_pixel(400, 80, &g);
        assert_eq!(glow_pixel(740, 280, &g), dim);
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
    fn window_flash_only_colors_the_visible_window_rectangle() {
        let size = (4, 3);
        let bounds = clip_rect((-1, 1, 3, 4), size).unwrap();
        let mut canvas = vec![0xFF; 4 * 3 * 4];
        paint_window_flash(&mut canvas, size.0, bounds, 112);
        let pixels: Vec<_> = canvas.chunks_exact(4)
            .map(|pixel| u32::from_ne_bytes(pixel.try_into().unwrap()))
            .collect();
        let red = 0x7070_0000;
        assert_eq!(pixels, [0, 0, 0, 0, red, red, 0, 0, red, red, 0, 0]);
        assert!(clip_rect((4, 1, 3, 1), size).is_none());
    }

    #[test]
    fn paint_glow_only_touches_band_and_leaves_transparency() {
        let (w, h) = (200u32, 150u32);
        let mut canvas = vec![0xFFu8; (w as usize) * (h as usize) * 4];
        let g = GlowFrame {
            rect: RectF::new(50, 50, 100, 60),
            flow_phase: 0.1,
            breath_seconds: 0.0,
            voice_level: 1.0,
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
