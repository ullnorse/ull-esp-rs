use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use ull_esp_board_s3_devkitc::{Board, BoardError};
use ull_esp_platform::config::WifiConfig;
use ull_esp_platform::fleet::{self, FleetMetrics};
use ull_esp_platform::watchdog::Pulse;
use ull_esp_platform::{settings, setup};

use crate::ESP_APP_DESC;

/// Reading for the fleet server: `uptime_s`. (esp-hal 1.2 has no ESP32-S3
/// temperature sensor driver, so the node has no sensor reading.)
static METRICS: FleetMetrics = FleetMetrics::new();
/// Tasks the watchdog checks; it reboots the device when one stops reporting.
static WATCHED: [&Pulse; 1] = [&fleet::PULSE];

pub async fn run(spawner: Spawner) -> Result<(), BoardError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0);
    let board = ull_esp_board_s3_devkitc::take_board!(peripherals);

    log::info!("s3-fleet-node {}", ESP_APP_DESC.version());
    if cfg!(feature = "panic-at-boot") {
        panic!("panic-at-boot test image");
    }

    board.watchdog.start(spawner, &WATCHED)?;

    // Settings saved on the board, or setup mode from a phone when there are none.
    let mut flash = board.flash.into_storage()?;
    let (settings, source) = settings::load(&mut flash, ull_esp_platform::built_in_settings!());
    if let Some(reason) = setup::reason(source) {
        log::info!("setup mode: {reason}");
        match board
            .wifi
            .run_setup(spawner, flash, settings, ESP_APP_DESC.version())
            .await? {}
    }
    board.boot_button.watch_for_setup(spawner)?;

    let wifi_config = WifiConfig::new(settings.wifi_ssid.as_str(), settings.wifi_password.as_str());
    let wifi = board.wifi.into_station(spawner, &wifi_config)?;
    wifi.watch_for_setup(spawner)?;

    // Check-ins, metrics and signed updates.
    fleet::start(
        spawner,
        wifi.stack(),
        flash,
        settings.server_url.as_str(),
        ull_esp_platform::built_in_update_key!(),
        &ESP_APP_DESC,
        &METRICS,
    )?;

    spawner.spawn(uptime_task().map_err(|_| BoardError::TaskSpawn("uptime"))?);
    Ok(())
}

#[embassy_executor::task]
async fn uptime_task() {
    loop {
        METRICS.set("uptime_s", Instant::now().as_secs() as f32);
        Timer::after(Duration::from_secs(10)).await;
    }
}
