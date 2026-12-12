//! Star warp with streaks, motion blur and a slow roll. Speed surges and
//! eases off.

use crate::frame::{H, W};
use crate::gfx::{Gray, Rng, cos, line, sin};

pub const STARS: usize = 320;
const FAR: f32 = 8.0;

#[derive(Copy, Clone)]
pub struct Star {
    x: f32,
    y: f32,
    z: f32,
}

impl Star {
    pub const ZERO: Star = Star {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
}

fn spawn(rng: &mut Rng, z: f32) -> Star {
    Star {
        x: (rng.unit() - 0.5) * 6.0,
        y: (rng.unit() - 0.5) * 3.0,
        z,
    }
}

pub fn enter(stars: &mut [Star; STARS], rng: &mut Rng) {
    for s in stars.iter_mut() {
        let z = 0.3 + rng.unit() * (FAR - 0.3);
        *s = spawn(rng, z);
    }
}

pub fn draw(stars: &mut [Star; STARS], rng: &mut Rng, gray: &mut Gray, t: f32, dt: f32) {
    // Motion blur: fade the last frame instead of clearing it.
    for g in gray.iter_mut() {
        *g = (*g as u16 * 9 / 16) as u8;
    }

    let surge = 0.5 + 0.5 * sin(t * 0.6);
    let speed = 2.0 + 9.0 * surge * surge * surge;
    let roll = t * 0.35;
    let (sr, cr) = (sin(roll), cos(roll));
    let project = |x: f32, y: f32, z: f32| {
        let rx = x * cr - y * sr;
        let ry = x * sr + y * cr;
        ((64.0 + rx / z * 40.0) as i32, (32.0 + ry / z * 40.0) as i32)
    };

    for s in stars.iter_mut() {
        let prev_z = s.z;
        s.z -= speed * dt;
        if s.z < 0.2 {
            *s = spawn(rng, FAR);
            continue;
        }
        let (x0, y0) = project(s.x, s.y, prev_z);
        let (x1, y1) = project(s.x, s.y, s.z);
        if !(-8..W as i32 + 8).contains(&x1) || !(-8..H as i32 + 8).contains(&y1) {
            *s = spawn(rng, FAR);
            continue;
        }
        let near = 1.0 - s.z / FAR;
        let head = (60.0 + 195.0 * near) as u8;
        line(gray, x0, y0, x1, y1, head / 4, head);
    }
}
