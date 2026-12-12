//! Fire rising off the text: the letters are the only heat source.

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::text::{Alignment, Text};

use crate::frame::{H, W};
use crate::gfx::{Gray, GrayTarget, Rng, sin};

const ROWS: usize = H + 2;

pub fn enter(scratch: &mut [u8]) {
    scratch[..W * ROWS].fill(0);
}

pub fn draw(scratch: &mut [u8], rng: &mut Rng, gray: &mut Gray, t: f32, text: &str) {
    let (heat, rest) = scratch.split_at_mut(W * ROWS);
    let Ok(mask) = <&mut Gray>::try_from(&mut rest[..W * H]) else {
        return;
    };

    // Burning text: stamp it into the heat map every frame.
    let style = MonoTextStyle::new(&FONT_10X20, BinaryColor::On);
    let bob = (sin(t * 2.0) * 1.5) as i32;
    if let Ok(top) = <&mut Gray>::try_from(&mut heat[..W * H]) {
        let _ = Text::with_alignment(text, Point::new(64, 54 + bob), style, Alignment::Center)
            .draw(&mut GrayTarget {
                gray: top,
                level: 255,
            });
    }

    // Rise: each cell takes the average of the cells below, minus a little.
    let wind = (sin(t * 0.8) * 1.5) as i32;
    for y in 0..ROWS - 2 {
        for x in 0..W {
            let xi = x as i32;
            let below = (y + 1) * W;
            let l = heat[below + ((xi - 1 + wind).rem_euclid(W as i32)) as usize] as u32;
            let c = heat[below + ((xi + wind).rem_euclid(W as i32)) as usize] as u32;
            let r = heat[below + ((xi + 1 + wind).rem_euclid(W as i32)) as usize] as u32;
            let b = heat[(y + 2) * W + x] as u32;
            let decay = rng.next() % 14;
            heat[y * W + x] = ((l + c + r + b) / 4).saturating_sub(decay) as u8;
        }
    }

    for (g, h) in gray.iter_mut().zip(heat[..W * H].iter()) {
        let v = *h as u32;
        *g = (v * v / 255 * 3 / 4) as u8;
    }
    // Letters stay solid white, cut out from their flames by a black outline.
    mask.fill(0);
    let _ = Text::with_alignment(text, Point::new(64, 54 + bob), style, Alignment::Center).draw(
        &mut GrayTarget {
            gray: mask,
            level: 255,
        },
    );
    for y in 1..H - 1 {
        for x in 1..W - 1 {
            let i = y * W + x;
            if mask[i] != 0 {
                gray[i] = 255;
            } else if mask[i - 1] | mask[i + 1] | mask[i - W] | mask[i + W] != 0 {
                gray[i] = 0;
            }
        }
    }
}
