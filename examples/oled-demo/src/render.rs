//! Core 1: plays the reel, dithers, draws the overlay and hands
//! finished frames to core 0. The reel loops after a short black gap; BOOT
//! restarts it from the top (handy for filming).

use core::sync::atomic::Ordering;

use esp_hal::time::Instant;
use static_cell::ConstStaticCell;

use crate::frame::{self, BYTES, H, Page, W};
use crate::gfx::{self, Gray};
use crate::reel::{GAP, REEL, overlay, post};
use crate::scenes::Scenes;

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

                r.scenes
                    .draw(shot.scene, &mut r.gray, t + shot.offset, frame_no);
                post(&mut r.gray, shot, index == REEL.len() - 1, t);
                gfx::dither(&r.gray, &mut r.page, frame_no, false);
                let took = (now_us() - start) as u32;
                render_us = (render_us * 7 + took) / 8;

                overlay(
                    &mut r.page,
                    shot.scene,
                    index == REEL.len() - 1,
                    t,
                    shot.seconds,
                );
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
