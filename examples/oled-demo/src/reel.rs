//! The 30-second reel: shot list, cut flashes, final fade and the text
//! overlay. No hardware here, so a host preview can play the same reel.

use core::fmt::Write;
use core::sync::atomic::Ordering;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_4X6;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::text::{Alignment, Text};
use heapless::String;

use crate::frame::{self, H, Page, W};
use crate::gfx::{Gray, PageTarget};
use crate::scenes::{Scene, logo};

pub struct Shot {
    pub scene: Scene,
    pub seconds: f32,
    /// Added to the scene's clock, to start an animation part-way in.
    pub offset: f32,
    /// White flash on the cut into this shot.
    pub flash: bool,
}

pub const REEL: [Shot; 9] = [
    // Letters land by ~1 s and hold, readable, until the blast at 4 s.
    Shot {
        scene: Scene::Logo,
        seconds: 4.6,
        offset: 0.0,
        flash: false,
    },
    // Starts near full speed, straight out of the logo's explosion.
    Shot {
        scene: Scene::Warp,
        seconds: 3.5,
        offset: 1.8,
        flash: false,
    },
    Shot {
        scene: Scene::Tunnel,
        seconds: 3.0,
        offset: 0.0,
        flash: true,
    },
    Shot {
        scene: Scene::Torus,
        seconds: 3.5,
        offset: 0.5,
        flash: true,
    },
    Shot {
        scene: Scene::Plasma,
        seconds: 2.0,
        offset: 0.0,
        flash: true,
    },
    Shot {
        scene: Scene::Metaballs,
        seconds: 3.0,
        offset: 2.0,
        flash: true,
    },
    Shot {
        scene: Scene::Life,
        seconds: 3.0,
        offset: 0.0,
        flash: true,
    },
    Shot {
        scene: Scene::Morph,
        seconds: 3.0,
        offset: 0.0,
        flash: true,
    },
    Shot {
        scene: Scene::Fire,
        seconds: 4.4,
        offset: 0.0,
        flash: true,
    },
];
/// Black between loops.
pub const GAP: f32 = 0.8;
const FLASH: f32 = 0.07;
const FADE_OUT: f32 = 0.35;

/// Cut flash and the final fade, applied to the gray canvas.
pub fn post(gray: &mut Gray, shot: &Shot, last: bool, t: f32) {
    if shot.flash && t < FLASH {
        let level = (255.0 * (1.0 - t / FLASH)) as u8;
        for g in gray.iter_mut() {
            *g = (*g).max(level);
        }
    }
    if last && t > shot.seconds - FADE_OUT {
        let k = ((shot.seconds - t) / FADE_OUT * 256.0) as u16;
        for g in gray.iter_mut() {
            *g = ((*g as u16 * k) >> 8) as u8;
        }
    }
}

pub fn overlay(page: &mut Page, scene: Scene, last: bool, t: f32, seconds: f32) {
    let fps_x10 = frame::DISPLAY_FPS_X10.load(Ordering::Relaxed);
    let khz = frame::I2C_KHZ.load(Ordering::Relaxed);
    let mut target = PageTarget(page);
    let small = MonoTextStyle::new(&FONT_4X6, BinaryColor::On);

    if scene == Scene::Logo {
        // Subtitle types out under the logo, gone when it explodes.
        if t > 1.0 && t < logo::EXPLODE_AT {
            const SUB: &str = "esp32 + ssd1306 + rust";
            let chars = (((t - 1.0) * 60.0) as usize).min(SUB.len());
            let _ =
                Text::with_alignment(&SUB[..chars], Point::new(64, 52), small, Alignment::Center)
                    .draw(&mut target);
        }
        return;
    }

    if last && t > seconds - FADE_OUT {
        return;
    }

    // FPS counter, top right, on a black plate.
    let mut text: String<16> = String::new();
    let _ = write!(text, "{}fps", fps_x10 / 10);
    let width = text.len() as i32 * 4 + 2;
    target.fill_rect(W as i32 - width, 0, width, 7, false);
    let _ = Text::new(&text, Point::new(W as i32 - width + 1, 5), small).draw(&mut target);

    if last {
        let mut stats: String<40> = String::new();
        let _ = write!(
            stats,
            "{}.{}MHz i2c  {}fps  2 cores",
            khz / 1000,
            khz % 1000 / 100,
            fps_x10 / 10
        );
        let width = stats.len() as i32 * 4 + 4;
        target.fill_rect(64 - width / 2, H as i32 - 7, width, 7, false);
        let _ = Text::with_alignment(
            &stats,
            Point::new(64, H as i32 - 2),
            small,
            Alignment::Center,
        )
        .draw(&mut target);
    }
}
