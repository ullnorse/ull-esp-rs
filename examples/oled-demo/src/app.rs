//! Core 0: finds the fastest I2C clock the panel takes, then streams frames
//! from the renderer on core 1 as fast as the bus allows.

use core::sync::atomic::Ordering;

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::Async;
use esp_hal::i2c::master::{Config, I2c};
use esp_hal::system::Stack;
use esp_hal::time::Rate;
use static_cell::ConstStaticCell;
use ull_esp_board_devkit_v1::{Board, BoardError, BootButton, I2c0, take_board};
use ull_ssd1306::{DisplaySize128x64, Rotation, Ssd1306};

use crate::frame;
use crate::render;

/// Panel mounting. The `sht3x-ssd1306` example uses the same.
const ROTATION: Rotation = Rotation::Rotate180;

/// I2C clocks to try, fastest first. The SSD1306 datasheet allows 400 kHz;
/// most modules run well past it. The first clock that sends every probe
/// frame without a bus error wins. If the picture is garbled at the chosen
/// clock, drop the top entries.
const PROBE_KHZ: [u32; 7] = [2000, 1700, 1400, 1200, 1000, 800, 400];
const PROBE_FRAMES: u32 = 40;

static CORE1_STACK: ConstStaticCell<Stack<16384>> = ConstStaticCell::new(Stack::new());

pub async fn run(spawner: Spawner) -> Result<(), BoardError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0, peripherals.FROM_CPU_INTR0);
    let cpu_ctrl = peripherals.CPU_CTRL;
    let int1 = peripherals.FROM_CPU_INTR1;
    let board = take_board!(peripherals);

    esp_rtos::start_second_core(cpu_ctrl, int1, CORE1_STACK.take(), render::run);
    spawner.spawn(button_task(board.boot_button)?);

    let mut i2c = board.i2c0.into_async_with_config(I2c0::default_config())?;
    let khz = probe_fastest_clock(&mut i2c).await;
    frame::I2C_KHZ.store(khz, Ordering::Relaxed);
    log::info!("streaming at {khz} kHz");

    start_display(&mut i2c).await;
    let mut display =
        Ssd1306::new(&mut i2c, DisplaySize128x64, ROTATION).into_buffered_graphics_mode();
    frame::STREAMING.store(true, Ordering::Release);

    let mut frames = 0u32;
    let mut window = Instant::now();
    loop {
        if frame::take(display.buffer_mut()) {
            if let Err(err) = display.flush().await {
                log::warn!("flush failed: {err}; reinitializing");
                Timer::after(Duration::from_millis(50)).await;
                let i2c = display.release();
                start_display(i2c).await;
                display =
                    Ssd1306::new(i2c, DisplaySize128x64, ROTATION).into_buffered_graphics_mode();
                continue;
            }
            frames += 1;
        } else {
            embassy_futures::yield_now().await;
        }

        let elapsed = window.elapsed().as_micros();
        if elapsed >= 500_000 {
            let fps_x10 = (u64::from(frames) * 10_000_000 / elapsed) as u32;
            frame::DISPLAY_FPS_X10.store(fps_x10, Ordering::Relaxed);
            frames = 0;
            window = Instant::now();
        }
    }
}

/// Panel address; the driver's default.
const ADDRESS: u8 = 0x3C;

/// Initializes the panel, then runs its oscillator at the top setting.
async fn start_display(i2c: &mut I2c<'static, Async>) {
    loop {
        let mut display = Ssd1306::new(&mut *i2c, DisplaySize128x64, ROTATION);
        match display.init().await {
            Ok(()) => break,
            Err(err) => {
                log::warn!("display init failed: {err}");
                Timer::after(Duration::from_millis(500)).await;
            }
        }
    }
    // Control byte 0x00 (command stream), then 0xD5: display clock. Upper
    // nibble = oscillator frequency (0xF = fastest), lower nibble = divide
    // ratio - 1. A faster panel scan means less tearing at 100+ frames per
    // second. `init` sets 0x80, so this goes after it.
    if let Err(err) = i2c.write_async(ADDRESS, &[0x00, 0xD5, 0xF0]).await {
        log::warn!("clock setting failed: {err:?}");
    }
}

/// Tries each clock in [`PROBE_KHZ`] and returns the first one that pushes
/// [`PROBE_FRAMES`] full frames without a bus error.
async fn probe_fastest_clock(i2c: &mut I2c<'static, Async>) -> u32 {
    for khz in PROBE_KHZ {
        let config = Config::default().with_frequency(Rate::from_khz(khz));
        if let Err(err) = i2c.apply_config(&config) {
            log::warn!("{khz} kHz: config rejected: {err:?}");
            continue;
        }
        let mut display =
            Ssd1306::new(&mut *i2c, DisplaySize128x64, ROTATION).into_buffered_graphics_mode();
        if display.init().await.is_err() {
            log::info!("{khz} kHz: init failed");
            Timer::after(Duration::from_millis(20)).await;
            continue;
        }
        let start = Instant::now();
        let mut ok = true;
        for n in 0..PROBE_FRAMES {
            // A sweeping bar, so the probe is visible on the panel.
            let buffer = display.buffer_mut();
            buffer.fill(0);
            let column = (n as usize * 128 / PROBE_FRAMES as usize).min(127);
            for page in 0..8 {
                buffer[page * 128 + column] = 0xFF;
            }
            if display.flush().await.is_err() {
                ok = false;
                break;
            }
        }
        if ok {
            let us = start.elapsed().as_micros().max(1);
            log::info!(
                "{khz} kHz: {PROBE_FRAMES} frames in {us} us = {} fps",
                u64::from(PROBE_FRAMES) * 1_000_000 / us
            );
            return khz;
        }
        log::info!("{khz} kHz: bus error");
        Timer::after(Duration::from_millis(20)).await;
    }
    let fallback = 400;
    let config = Config::default().with_frequency(Rate::from_khz(fallback));
    let _ = i2c.apply_config(&config);
    fallback
}

/// BOOT skips to the next scene.
#[embassy_executor::task]
async fn button_task(mut button: BootButton) {
    loop {
        button.wait_for_press().await;
        frame::SKIP.store(true, Ordering::Relaxed);
        Timer::after(Duration::from_millis(50)).await;
        while button.is_pressed() {
            Timer::after(Duration::from_millis(10)).await;
        }
        Timer::after(Duration::from_millis(50)).await;
    }
}
