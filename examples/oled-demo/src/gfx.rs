//! Grayscale canvas, ordered dithering to 1 bit, and small math helpers.
//!
//! Scenes draw 8-bit gray into a 128x64 canvas. An 8x8 Bayer matrix turns it
//! into on/off pixels; the matrix shifts every other frame, so at 100+ fps the
//! eye averages two dither patterns and sees finer gray steps.

use core::convert::Infallible;

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use micromath::F32Ext;

use crate::frame::{BYTES, H, Page, W};

pub type Gray = [u8; W * H];

const BAYER8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// Thresholds 0..=255 for the two alternating matrices.
const fn thresholds(shift: usize) -> [[u8; 8]; 8] {
    let mut out = [[0u8; 8]; 8];
    let mut y = 0;
    while y < 8 {
        let mut x = 0;
        while x < 8 {
            let v = BAYER8[(y + shift) % 8][(x + shift) % 8] as u32;
            // +2 keeps 0 fully off and 255 fully on.
            out[y][x] = (v * 4 + 2) as u8;
            x += 1;
        }
        y += 1;
    }
    out
}
const THRESH: [[[u8; 8]; 8]; 2] = [thresholds(0), thresholds(4)];

/// Dithers `gray` into SSD1306 page order.
pub fn dither(gray: &Gray, out: &mut Page, frame: u32, temporal: bool) {
    let matrix = &THRESH[if temporal { (frame & 1) as usize } else { 0 }];
    for page in 0..H / 8 {
        for x in 0..W {
            let mut byte = 0u8;
            for bit in 0..8 {
                let y = page * 8 + bit;
                if gray[y * W + x] > matrix[y & 7][x & 7] {
                    byte |= 1 << bit;
                }
            }
            out[page * W + x] = byte;
        }
    }
}

/// 1-bit draw target over a page buffer, for text drawn after dithering.
pub struct PageTarget<'a>(pub &'a mut Page);

impl PageTarget<'_> {
    pub fn set(&mut self, x: i32, y: i32, on: bool) {
        if x < 0 || y < 0 || x >= W as i32 || y >= H as i32 {
            return;
        }
        let index = (y as usize / 8) * W + x as usize;
        let bit = 1u8 << (y & 7);
        if on {
            self.0[index] |= bit;
        } else {
            self.0[index] &= !bit;
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, on: bool) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.set(xx, yy, on);
            }
        }
    }
}

impl OriginDimensions for PageTarget<'_> {
    fn size(&self) -> Size {
        Size::new(W as u32, H as u32)
    }
}

impl DrawTarget for PageTarget<'_> {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, c) in pixels {
            self.set(p.x, p.y, c.is_on());
        }
        Ok(())
    }
}

/// Gray draw target: `On` pixels get `level`, `Off` pixels are left alone.
pub struct GrayTarget<'a> {
    pub gray: &'a mut Gray,
    pub level: u8,
}

impl OriginDimensions for GrayTarget<'_> {
    fn size(&self) -> Size {
        Size::new(W as u32, H as u32)
    }
}

impl DrawTarget for GrayTarget<'_> {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, c) in pixels {
            if c.is_on() && p.x >= 0 && p.y >= 0 && (p.x as usize) < W && (p.y as usize) < H {
                self.gray[p.y as usize * W + p.x as usize] = self.level;
            }
        }
        Ok(())
    }
}

/// Adds `level` to one pixel, saturating.
#[inline]
pub fn add(gray: &mut Gray, x: i32, y: i32, level: u8) {
    if x >= 0 && y >= 0 && (x as usize) < W && (y as usize) < H {
        let p = &mut gray[y as usize * W + x as usize];
        *p = p.saturating_add(level);
    }
}

/// Additive line, brightness fading from `a` to `b`.
pub fn line(gray: &mut Gray, x0: i32, y0: i32, x1: i32, y1: i32, a: u8, b: u8) {
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let steps = dx.max(-dy).max(1);
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let (mut x, mut y, mut err) = (x0, y0, dx + dy);
    let mut n = 0;
    loop {
        let level = a as i32 + (b as i32 - a as i32) * n / steps;
        add(gray, x, y, level as u8);
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
        n += 1;
    }
}

// micromath approximations, called through the trait so core's unstable
// inherent float methods never shadow them.
#[inline]
pub fn sin(x: f32) -> f32 {
    F32Ext::sin(x)
}
#[inline]
pub fn cos(x: f32) -> f32 {
    F32Ext::cos(x)
}
#[inline]
pub fn sqrt(x: f32) -> f32 {
    F32Ext::sqrt(x)
}
#[inline]
pub fn atan2(y: f32, x: f32) -> f32 {
    F32Ext::atan2(y, x)
}

/// xorshift32.
pub struct Rng(pub u32);

impl Rng {
    pub fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    /// 0.0..1.0
    pub fn unit(&mut self) -> f32 {
        (self.next() >> 8) as f32 / (1u32 << 24) as f32
    }
}

const _: () = assert!(BYTES == 1024);
