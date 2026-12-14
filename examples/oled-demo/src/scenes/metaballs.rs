//! Six metaballs. Field = sum of r^2 / d^2; drawn as a soft glow outside,
//! a hard bright rim at the iso-line and a darker core.
//!
//! The ESP32 FPU has no divide instruction, and a float field needs 49k
//! divisions per frame. Instead, 1 / (d^2 + 1) comes from a 16-bit table
//! indexed by the squared distance, and the field is summed in integers.

use crate::frame::{H, W};
use crate::gfx::{Gray, cos, sin};
use crate::scenes::SCRATCH;

const BALLS: [(f32, f32, f32, f32, f32); 6] = [
    // speed x, speed y, phase, radius, reach
    (0.71, 1.13, 0.0, 11.0, 1.0),
    (1.31, 0.67, 1.7, 9.0, 0.9),
    (0.53, 1.61, 3.1, 13.0, 0.8),
    (1.07, 0.89, 4.4, 8.0, 1.0),
    (0.37, 1.27, 5.3, 10.0, 0.95),
    (1.53, 0.41, 2.2, 7.0, 0.85),
];

/// Largest squared distance in the table; farther pixels use the last entry.
const MAX_D2: usize = SCRATCH / 2 - 1;
/// Field value 1.0.
const ONE: u32 = 1 << 16;

pub fn enter(scratch: &mut [u8]) {
    for d2 in 0..=MAX_D2 {
        let q = (65535 / (d2 as u32 + 1)) as u16;
        scratch[d2 * 2..d2 * 2 + 2].copy_from_slice(&q.to_le_bytes());
    }
}

#[inline]
fn inv(table: &[u8], d2: u32) -> u32 {
    let i = (d2 as usize).min(MAX_D2) * 2;
    u32::from(u16::from_le_bytes([table[i], table[i + 1]]))
}

pub fn draw(scratch: &[u8], gray: &mut Gray, t: f32) {
    let mut balls = [(0i32, 0i32, 0u32); 6];
    for (out, &(sx, sy, ph, r, reach)) in balls.iter_mut().zip(BALLS.iter()) {
        let x = 64.0 + sin(t * sx + ph) * 54.0 * reach;
        let y = 32.0 + cos(t * sy + ph * 1.3) * 26.0 * reach;
        let r = r * (1.0 + 0.15 * sin(t * 3.0 + ph));
        *out = (x as i32, y as i32, (r * r) as u32);
    }

    for y in 0..H as i32 {
        let mut dy2 = [0u32; 6];
        for (d, b) in dy2.iter_mut().zip(balls.iter()) {
            *d = ((y - b.1) * (y - b.1)) as u32;
        }
        for x in 0..W as i32 {
            let mut f = 0u32;
            for (b, dy2) in balls.iter().zip(dy2.iter()) {
                let dx = x - b.0;
                f += b.2 * inv(scratch, (dx * dx) as u32 + dy2);
            }
            let v = if f < ONE {
                // Glow: f^3 * 150, steep falloff toward the rim.
                let g = f >> 8;
                (((((g * g) >> 8) * g) >> 8) * 150) >> 8
            } else if f < ONE + ONE / 4 {
                255
            } else {
                // Core: dims toward the centre of each blob.
                255u32
                    .saturating_sub(((f - ONE - ONE / 4) * 160) >> 16)
                    .max(70)
            };
            gray[(y * W as i32 + x) as usize] = v as u8;
        }
    }
}
