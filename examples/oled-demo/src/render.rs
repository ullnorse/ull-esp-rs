//! Core 1: plays the 10-second reel, dithers, draws the overlay and hands
//! finished frames to core 0. The reel loops after a short black gap; BOOT
//! restarts it from the top (handy for filming).

use core::fmt::Write;
use core::sync::atomic::Ordering;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_4X6;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::text::{Alignment, Text};
use esp_hal::time::Instant;
use heapless::String;
use static_cell::ConstStaticCell;

use crate::frame::{self, BYTES, H, Page, W};
use crate::gfx::{self, Gray, PageTarget};
use crate::scenes::{Scene, Scenes, logo};

struct Shot {
    scene: Scene,
    seconds: f32,
    /// Added to the scene's clock, to start an animation part-way in.
    offset: f32,
    /// White flash on the cut into this shot.
    flash: bool,
}

const REEL: [Shot; 7] = [
    Shot { scene: Scene::Logo, seconds: 2.2, offset: 0.0, flash: false },
    // Starts near full speed, straight out of the logo's explosion.
    Shot { scene: Scene::Warp, seconds: 1.4, offset: 1.8, flash: false },
    Shot { scene: Scene::Tunnel, seconds: 1.4, offset: 0.0, flash: true },
    Shot { scene: Scene::Torus, seconds: 1.6, offset: 0.5, flash: true },
    Shot { scene: Scene::Metaballs, seconds: 1.0, offset: 2.0, flash: true },
    Shot { scene: Scene::Life, seconds: 1.0, offset: 0.0, flash: true },
    Shot { scene: Scene::Fire, seconds: 1.4, offset: 0.0, flash: true },
];
/// Black between loops.
const GAP: f32 = 0.8;
const FLASH: f32 = 0.07;
const FADE_OUT: f32 = 0.35;

struct Renderer {
    gray: Gray,
    page: Page,
    scenes: Scenes,
}

static RENDERER: ConstStaticCell<Renderer> = ConstStaticCell::new(Renderer {
    gray: [0; W * H],
    page: [0; BYTES],
    scenes: Scenes::new(),
});

fn now_us() -> u64 {
    Instant::now().duration_since_epoch().as_micros()
}

/// Second core's main function. Never returns.
pub fn run() {
    let r = RENDERER.take();
    r.scenes.setup(now_us() as u32);

    while !frame::STREAMING.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }

    let mut frame_no = 0u32;
    let mut render_us = 0u32;
    loop {
        // Black gap, also the landing spot for a BOOT restart.
        let gap_end = now_us() + (GAP * 1_000_000.0) as u64;
        r.page.fill(0);
        while now_us() < gap_end {
            frame::publish(&r.page);
        }
        frame::SKIP.store(false, Ordering::Relaxed);

        'reel: for (index, shot) in REEL.iter().enumerate() {
            r.scenes.enter(shot.scene, &mut r.gray);
            let shot_start = now_us();
            let mut frames = 0u32;
            loop {
                let start = now_us();
                let t = (start - shot_start) as f32 / 1_000_000.0;
                if t >= shot.seconds {
                    break;
                }
                if frame::SKIP.swap(false, Ordering::Relaxed) {
                    break 'reel;
                }

                r.scenes.draw(shot.scene, &mut r.gray, t + shot.offset, frame_no);
                post(&mut r.gray, shot, index == REEL.len() - 1, t);
                gfx::dither(&r.gray, &mut r.page, frame_no, false);
                let took = (now_us() - start) as u32;
                render_us = (render_us * 7 + took) / 8;

                overlay(&mut r.page, shot.scene, index == REEL.len() - 1, t, shot.seconds);
                frame::publish(&r.page);
                frame_no = frame_no.wrapping_add(1);
                frames += 1;
            }
            let fps = frame::DISPLAY_FPS_X10.load(Ordering::Relaxed);
            log::info!(
                "{}: {} frames in {:.1} s, panel {}.{} fps, render {} us",
                shot.scene.name(),
                frames,
                shot.seconds,
                fps / 10,
                fps % 10,
                render_us
            );
        }
    }
}

/// Cut flash and the final fade, applied to the gray canvas.
fn post(gray: &mut Gray, shot: &Shot, last: bool, t: f32) {
    if shot.flash && t < FLASH {
        let level = (255.0 * (1.0 - t / FLASH)) as u8;
        for g in gray.iter_mut() {
            *g = (*g).max(level);
        }
    }
    if last && t > shot.seconds - FADE_OUT {
        let k = ((shot.seconds - t) / FADE_OUT * 256.0) as u16;
        for g in gray.iter_mut() {
            *g = (*g as u16 * k >> 8) as u8;
        }
    }
}

fn overlay(page: &mut Page, scene: Scene, last: bool, t: f32, seconds: f32) {
    let fps_x10 = frame::DISPLAY_FPS_X10.load(Ordering::Relaxed);
    let khz = frame::I2C_KHZ.load(Ordering::Relaxed);
    let mut target = PageTarget(page);
    let small = MonoTextStyle::new(&FONT_4X6, BinaryColor::On);

    if scene == Scene::Logo {
        // Subtitle types out under the logo, gone when it explodes.
        if t > 1.0 && t < logo::EXPLODE_AT {
            const SUB: &str = "esp32 + ssd1306 + rust";
            let chars = (((t - 1.0) * 60.0) as usize).min(SUB.len());
            let _ = Text::with_alignment(&SUB[..chars], Point::new(64, 52), small, Alignment::Center)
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
        let _ = write!(stats, "{}.{}MHz i2c  {}fps  2 cores", khz / 1000, khz % 1000 / 100, fps_x10 / 10);
        let width = stats.len() as i32 * 4 + 4;
        target.fill_rect(64 - width / 2, H as i32 - 7, width, 7, false);
        let _ = Text::with_alignment(&stats, Point::new(64, H as i32 - 2), small, Alignment::Center)
            .draw(&mut target);
    }
}
