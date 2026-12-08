#![no_std]
#![no_main]

use embassy_executor::Spawner;

mod app;
// Copied unchanged from jumperwire `firmware/esp-hal/src/clock_face.rs` (main
// 77ea150), so the simulator and the real panel draw the same pixels. Do not
// edit or reformat it here.
#[rustfmt::skip]
mod clock_face;

ull_esp_platform::firmware_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    ull_esp_platform::runtime::run_app(spawner, app::run).await
}
