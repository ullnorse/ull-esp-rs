//! A rotating cloud of 384 points that morphs sphere -> cube -> torus ->
//! sphere. Every point has the same (u, v) on all three shapes, so a morph is
//! a straight blend. Nearer points are brighter and larger.

use crate::gfx::{Gray, add, cos, sin};

const NU: usize = 24;
const NV: usize = 16;
/// Seconds per shape, including the blend into the next.
const HOLD: f32 = 1.0;
const BLEND: f32 = 0.45;

fn shape(kind: usize, u: f32, v: f32) -> (f32, f32, f32) {
    match kind % 3 {
        0 => (cos(v) * cos(u), sin(v), cos(v) * sin(u)),
        1 => {
            // The sphere point pushed out onto the cube's surface.
            let (x, y, z) = (cos(v) * cos(u), sin(v), cos(v) * sin(u));
            let m = x.abs().max(y.abs()).max(z.abs()).max(1e-3);
            let s = 0.8 / m;
            (x * s, y * s, z * s)
        }
        _ => {
            let v2 = v * 2.0;
            let ring = 0.8 + 0.35 * cos(v2);
            (ring * cos(u), 0.35 * sin(v2), ring * sin(u))
        }
    }
}

pub fn draw(gray: &mut Gray, t: f32) {
    for g in gray.iter_mut() {
        *g = (*g as u16 / 3) as u8;
    }

    let phase = t / HOLD;
    let from = phase as usize;
    let into = ((phase - from as f32) - (1.0 - BLEND / HOLD)) / (BLEND / HOLD);
    let k = into.clamp(0.0, 1.0);
    let k = k * k * (3.0 - 2.0 * k);

    let (sa, ca) = (sin(t * 1.1), cos(t * 1.1));
    let (sb, cb) = (sin(t * 0.7), cos(t * 0.7));

    for iu in 0..NU {
        let u = iu as f32 * core::f32::consts::TAU / NU as f32;
        for iv in 0..NV {
            let v = (iv as f32 + 0.5) / NV as f32 * core::f32::consts::PI
                - core::f32::consts::FRAC_PI_2;
            let (x0, y0, z0) = shape(from, u, v);
            let (x1, y1, z1) = shape(from + 1, u, v);
            let (x, y, z) = (x0 + (x1 - x0) * k, y0 + (y1 - y0) * k, z0 + (z1 - z0) * k);
            // Rotate about Y, then X.
            let (x, z) = (x * ca + z * sa, -x * sa + z * ca);
            let (y, z) = (y * cb - z * sb, y * sb + z * cb);
            let depth = z + 3.2;
            let sx = (64.0 + x * 72.0 / depth) as i32;
            let sy = (32.0 + y * 72.0 / depth) as i32;
            let near = ((4.4 - depth) / 2.4).clamp(0.0, 1.0);
            let level = (70.0 + 185.0 * near) as u8;
            add(gray, sx, sy, level);
            if near > 0.55 {
                add(gray, sx + 1, sy, level);
                add(gray, sx, sy + 1, level);
                add(gray, sx + 1, sy + 1, level);
            }
        }
    }
}
