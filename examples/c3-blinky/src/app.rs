//! Blinks both the breadboard LED on GPIO0 (`board.json`) and the ESP32-C3
//! SuperMini's onboard status LED on GPIO8 every 500 ms.

use embassy_executor::Spawner;
use embassy_time::Timer;
use esp_hal::gpio::{Level, Output, OutputConfig};
use ull_esp_board_c3_supermini::{Board, BoardError, take_board};

pub async fn run(_spawner: Spawner) -> Result<(), BoardError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0);
    let mut board = take_board!(peripherals);
    let mut ext_led = Output::new(peripherals.GPIO0, Level::Low, OutputConfig::default());

    let mut tick: u32 = 0;
    loop {
        ext_led.toggle();
        board.status_led.toggle();
        tick = tick.wrapping_add(1);
        log::info!("led toggled ({tick})");
        Timer::after_millis(500).await;
    }
}
