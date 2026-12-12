//! "ullnorse" assembles from particles flying in from off screen, gets an
//! underline and a few sparkles while it holds, then blows apart into
//! streaks.

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::text::{Alignment, Text};

use crate::frame::{H, W};
use crate::gfx::{Gray, GrayTarget, Rng, add, cos, sin, sqrt};

pub const TEXT: &str = "ullnorse";
pub const MAX: usize = 800;
/// Text baseline; glyphs reach about 15 px above it.
const BASELINE: i32 = 36;
const FLIGHT: f32 = 0.6;
/// When the logo blows apart.
pub const EXPLODE_AT: f32 = 4.0;

#[derive(Copy, Clone)]
pub struct Particle {
    sx: f32,
    sy: f32,
    tx: f32,
    ty: f32,
    delay: f32,
    speed: f32,
}

impl Particle {
    pub const ZERO: Particle = Particle {
        sx: 0.0,
        sy: 0.0,
        tx: 0.0,
        ty: 0.0,
        delay: 0.0,
        speed: 0.0,
    };
}

/// Builds one particle per lit text pixel. Returns how many.
pub fn enter(scratch: &mut [u8], parts: &mut [Particle; MAX], rng: &mut Rng) -> usize {
    let Ok(mask) = <&mut Gray>::try_from(&mut scratch[..W * H]) else {
        return 0;
    };
    mask.fill(0);
    let style = MonoTextStyle::new(&FONT_10X20, BinaryColor::On);
    let _ = Text::with_alignment(TEXT, Point::new(64, BASELINE), style, Alignment::Center).draw(
        &mut GrayTarget {
            gray: mask,
            level: 255,
        },
    );

    let mut n = 0;
    for y in 0..H {
        for x in 0..W {
            if mask[y * W + x] == 0 || n == MAX {
                continue;
            }
            let a = rng.unit() * core::f32::consts::TAU;
            let r = 80.0 + rng.unit() * 70.0;
            parts[n] = Particle {
                sx: 64.0 + cos(a) * r,
                sy: 32.0 + sin(a) * r * 0.6,
                tx: x as f32,
                ty: y as f32,
                // Sweep in from left to right.
                delay: 0.05 + x as f32 / W as f32 * 0.35 + rng.unit() * 0.1,
                speed: 25.0 + rng.unit() * 70.0,
            };
            n += 1;
        }
    }
    n
}

pub fn draw(parts: &[Particle], gray: &mut Gray, t: f32) {
    // Trails.
    for g in gray.iter_mut() {
        *g = (*g as u16 * 5 / 8) as u8;
    }

    if t < EXPLODE_AT {
        for p in parts {
            let k = ((t - p.delay) / FLIGHT).clamp(0.0, 1.0);
            if k <= 0.0 {
                continue;
            }
            let inv = 1.0 - k;
            let e = 1.0 - inv * inv * inv;
            let x = p.sx + (p.tx - p.sx) * e;
            let y = p.sy + (p.ty - p.sy) * e;
            add(gray, (x + 0.5) as i32, (y + 0.5) as i32, 255);
        }
        // Underline grows out from the centre once the letters land.
        let u = ((t - 1.0) / 0.3).clamp(0.0, 1.0);
        if u > 0.0 {
            let e = 1.0 - (1.0 - u) * (1.0 - u);
            let half = (e * 44.0) as i32;
            for x in 64 - half..64 + half {
                add(gray, x, BASELINE + 4, 255);
            }
        }
        sparkles(parts, gray, t);
    } else {
        let tau = t - EXPLODE_AT;
        for p in parts {
            let dx = p.tx - 64.0;
            let dy = p.ty - 30.0;
            let len = sqrt(dx * dx + dy * dy).max(1.0);
            let d = p.speed * tau + 180.0 * tau * tau;
            let x = p.tx + dx / len * d;
            let y = p.ty + dy / len * d * 0.8;
            add(gray, (x + 0.5) as i32, (y + 0.5) as i32, 255);
        }
        // Flash at the moment of the blast.
        if tau < 0.06 {
            let level = (255.0 * (1.0 - tau / 0.06)) as u8;
            for g in gray.iter_mut() {
                *g = (*g).max(level / 2);
            }
        }
    }
}

/// Start times of the sparkles during the hold.
const SPARKLES: [f32; 6] = [1.5, 1.9, 2.3, 2.7, 3.1, 3.5];
const SPARKLE_LIFE: f32 = 0.35;

/// Four-point stars that grow and shrink on letter pixels.
fn sparkles(parts: &[Particle], gray: &mut Gray, t: f32) {
    if parts.is_empty() {
        return;
    }
    for (n, &start) in SPARKLES.iter().enumerate() {
        let k = (t - start) / SPARKLE_LIFE;
        if !(0.0..1.0).contains(&k) {
            continue;
        }
        // Spread the picks over the word: walk the particle list by a stride.
        let p = &parts[(n * 137 + 41) % parts.len()];
        let (x, y) = (p.tx as i32, p.ty as i32);
        let size = (sin(k * core::f32::consts::PI) * 6.0) as i32;
        for d in 1..=size {
            let level = (255 - d * 255 / (size + 1)) as u8;
            add(gray, x + d, y, level);
            add(gray, x - d, y, level);
            add(gray, x, y + d, level);
            add(gray, x, y - d, level);
            if d <= size / 2 {
                add(gray, x + d, y + d, level / 2);
                add(gray, x - d, y - d, level / 2);
                add(gray, x + d, y - d, level / 2);
                add(gray, x - d, y + d, level / 2);
            }
        }
        add(gray, x, y, 255);
    }
}
