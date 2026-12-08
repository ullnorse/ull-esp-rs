//! The clock drawing, with no chip or HAL code: any `Rgb565` `DrawTarget` of 240 × 240 will do
//! (the `ull-gc9a01` framebuffer here and on an ESP32-S3 alike).
//!
//! Copied from `ull-gc9a01`'s `examples/clock_face.rs` (ull-drivers-rs b750857, MIT), which a
//! crate cannot export. Changes: a navy face instead of black, a seconds hand (bright red,
//! 3 px, so it reads on the navy).

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle};

/// Dark navy. It is cleared into the whole frame, corners too: the round glass hides those.
const FACE: Rgb565 = Rgb565::new(0, 0, 16);

/// Bright red: pure red is hard to see on the navy.
const SECOND: Rgb565 = Rgb565::new(31, 20, 10);

/// Draws the face and the three hands at `hours`:`minutes`:`seconds`.
pub fn draw_clock_face<D>(target: &mut D, hours: u8, minutes: u8, seconds: u8) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let center = Point::new(120, 120);
    target.clear(FACE)?;

    Circle::with_center(center, 236)
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::WHITE, 2))
        .draw(target)?;

    for hour in 0..12 {
        let step = hour * 5;
        Line::new(hand_point(center, step, 100), hand_point(center, step, 112))
            .into_styled(PrimitiveStyle::with_stroke(Rgb565::WHITE, 3))
            .draw(target)?;
    }

    let hour_step = u32::from(hours % 12) * 5 + u32::from(minutes) / 12;
    Line::new(center, hand_point(center, hour_step, 60))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::WHITE, 5))
        .draw(target)?;
    Line::new(center, hand_point(center, u32::from(minutes), 95))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::CSS_ORANGE, 3))
        .draw(target)?;
    Line::new(center, hand_point(center, u32::from(seconds), 90))
        .into_styled(PrimitiveStyle::with_stroke(SECOND, 3))
        .draw(target)?;
    Circle::with_center(center, 9)
        .into_styled(PrimitiveStyle::with_fill(Rgb565::CSS_ORANGE))
        .draw(target)
}

/// sin(n * 6 degrees) * 1000 for n = 0..=15, so no floating point or libm is needed.
const SIN_MILLI: [i32; 16] = [0, 105, 208, 309, 407, 500, 588, 669, 743, 809, 866, 914, 951, 978, 995, 1000];

/// sin of `step` minute marks (6 degrees each), times 1000.
fn sin_milli(step: u32) -> i32 {
    let step = (step % 60) as usize;
    match step {
        0..=15 => SIN_MILLI[step],
        16..=30 => SIN_MILLI[30 - step],
        31..=45 => -SIN_MILLI[step - 30],
        _ => -SIN_MILLI[60 - step],
    }
}

/// Point `radius` pixels from `center` at minute mark `step`, 0 at the top, clockwise.
fn hand_point(center: Point, step: u32, radius: i32) -> Point {
    let x = radius * sin_milli(step) / 1000;
    let y = radius * sin_milli(step + 15) / 1000;
    Point::new(center.x + x, center.y - y)
}
