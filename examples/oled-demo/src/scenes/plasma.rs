//! Four-wave plasma plus a zone-plate term from a moving centre. The sum is
//! run through the sine table again, which folds it into contour bands.

use crate::frame::{H, W};
use crate::gfx::{Gray, sqrt};

pub fn enter(scratch: &mut [u8]) {
    let rad = &mut scratch[..W * H];
    for y in 0..H {
        for x in 0..W {
            let dx = x as f32 - 64.0;
            let dy = y as f32 - 32.0;
            rad[y * W + x] = ((sqrt(dx * dx + dy * dy) * 5.0) as u32 & 255) as u8;
        }
    }
}

pub fn draw(scratch: &[u8], sin: &[u8; 256], gray: &mut Gray, t: f32) {
    let rad = &scratch[..W * H];
    let a = (t * 70.0) as i32;
    let b = (t * -53.0) as i32;
    let c = (t * 37.0) as i32;
    let d = (t * -110.0) as i32;
    let cx = 64 + (crate::gfx::sin(t * 0.7) * 50.0) as i32;
    let cy = 32 + (crate::gfx::cos(t * 0.53) * 26.0) as i32;
    let palette = (t * 40.0) as i32;

    for y in 0..H as i32 {
        let wy = sin[((y * 6 + b) & 255) as usize] as i32;
        let dy2 = (y - cy) * (y - cy);
        for x in 0..W as i32 {
            let i = (y * W as i32 + x) as usize;
            let dx = x - cx;
            let v = sin[((x * 4 + a) & 255) as usize] as i32
                + wy
                + sin[(((x + y) * 3 + c) & 255) as usize] as i32
                + sin[((rad[i] as i32 + d) & 255) as usize] as i32
                + sin[(((dx * dx + dy2) >> 3) & 255) as usize] as i32;
            gray[i] = sin[((v / 5 * 2 + palette) & 255) as usize];
        }
    }
}
