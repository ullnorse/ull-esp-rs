//! Texture-mapped tunnel. Per-pixel distance and angle come from tables a
//! little larger than the screen, so the view can sway inside the tunnel
//! without recomputing anything.

use crate::frame::{H, W};
use crate::gfx::{Gray, atan2, cos, sin, sqrt};

const TW: usize = W + 32;
const TH: usize = H + 16;
const N: usize = TW * TH;

pub fn enter(scratch: &mut [u8]) {
    let (dist, rest) = scratch.split_at_mut(N);
    let (ang, rest) = rest.split_at_mut(N);
    let shade = &mut rest[..N];
    for y in 0..TH {
        for x in 0..TW {
            let dx = x as f32 - TW as f32 / 2.0 + 0.5;
            let dy = (y as f32 - TH as f32 / 2.0 + 0.5) * 1.15;
            let r = sqrt(dx * dx + dy * dy).max(0.5);
            let i = y * TW + x;
            dist[i] = ((1400.0 / r) as u32 & 255) as u8;
            let a = atan2(dy, dx) / core::f32::consts::TAU * 256.0;
            ang[i] = (a as i32 & 255) as u8;
            shade[i] = (r * 7.0 - 10.0).clamp(0.0, 255.0) as u8;
        }
    }
}

pub fn draw(scratch: &[u8], gray: &mut Gray, t: f32) {
    let dist = &scratch[..N];
    let ang = &scratch[N..2 * N];
    let shade = &scratch[2 * N..3 * N];
    let ox = (16.0 + sin(t * 0.9) * 15.5) as usize;
    let oy = (8.0 + cos(t * 1.3) * 7.5) as usize;
    let spin = (t * 30.0 + sin(t * 0.4) * 60.0) as i32;
    let forward = (t * 160.0) as i32;

    for y in 0..H {
        let row = (y + oy) * TW + ox;
        for x in 0..W {
            let i = row + x;
            let u = (ang[i] as i32 + spin) & 255;
            let v = (dist[i] as i32 + forward) & 255;
            // 8 sectors x 8 rings, with a thin bright seam on every ring.
            let checker = ((u >> 5) ^ (v >> 5)) & 1;
            let tex = if v & 31 < 3 {
                255
            } else if checker == 1 {
                200
            } else {
                30
            };
            gray[y * W + x] = ((tex * shade[i] as i32) >> 8) as u8;
        }
    }
}
