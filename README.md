# ull-esp-rs

Personal ESP32 support workspace for `esp-hal` + `esp-rtos` + `embassy` projects.

For the current design direction, see [`ARCHITECTURE.md`](./ARCHITECTURE.md).

This repository sits between app code and device drivers:

- `ull-drivers-rs` owns reusable chip and module drivers
- `ull-esp-rs` owns ESP32 runtime, Wi-Fi, board, flash, and OTA setup
- app repositories own task topology and product logic

## Goals

- make new ESP32 projects faster to start
- keep an Arduino-like happy path without hiding raw control
- standardize the repetitive runtime and Wi-Fi setup
- keep board-specific code separate from generic ESP32 support
- avoid framework-style abstractions that fight the hardware model

## Workspace Layout

```text
ull-esp-rs/
├── crates/
│   ├── ull-esp-core/
│   └── ull-esp-platform/
├── boards/
│   ├── esp32-devkit-v1/
│   ├── esp32c3-supermini/
│   ├── esp32s3-devkitc-1/
│   └── ull-pocket/
└── examples/
    ├── blinky/
    ├── c3-blinky/
    ├── http-ota/
    ├── max30101-raw/
    ├── oled-demo/
    ├── ota-layout/
    ├── pocket-hello/
    ├── round-clock/
    ├── s3-fleet-node/
    ├── sht3x-ssd1306/
    └── ull-pocket/
```

`boards/esp32-devkit-v1` contains the Cargo package `ull-esp-board-devkit-v1`;
`boards/esp32c3-supermini` contains `ull-esp-board-c3-supermini`;
`boards/esp32s3-devkitc-1` contains `ull-esp-board-s3-devkitc`;
`boards/ull-pocket` contains `ull-esp-board-pocket`.

## Workspace Packages

- `ull-esp-core`: hardware-free logic (otadata rules, image header and app descriptor checks, OTA signature verification, HTTP response parsing, the fleet check-in protocol, restart notes). Builds and tests on the host.
- `ull-esp-platform`: reusable runtime, Wi-Fi, flash, OTA, fleet agent, restart reasons, watchdog, and peripheral helpers for ESP32 / C3 / C6 / S3 projects using Embassy.
- `ull-esp-board-devkit-v1`: ESP32 DevKit V1 board mapping and convenience helpers built on `ull-esp-platform`.
- `ull-esp-board-c3-supermini`: ESP32-C3 SuperMini board mapping (`GPIO0..=10`, `GPIO20`, `GPIO21`, BOOT button on `GPIO9`, active-low status LED on `GPIO8`, default I2C0 and FSPI SPI2) matching `jumperwire`'s `c3-supermini` layout.
- `ull-esp-board-s3-devkitc`: ESP32-S3-DevKitC-1 clone pin map, BOOT button, RGB LED pin, default I2C bus on GPIO8/9, default SPI2 bus on GPIO10-13, and the pins to avoid. Also has Wi-Fi, setup mode and the BOOT-button setup watch like the DevKit V1 board. Runs the `max30101-raw`, `round-clock`, and `s3-fleet-node` examples.
- `ull-esp-board-pocket`: ull-pocket (ESP32-C6) pin map, buttons, user LED, charger control, e-paper bus and the board's firmware rules. Not run on hardware yet.

## Chips & Simulator

`ull-esp-platform` builds for the ESP32 (`esp32` feature), ESP32-C3 (`esp32c3`),
ESP32-C6 (`esp32c6`) and ESP32-S3 (`esp32s3`); each board crate turns on its
chip. Build one board's crates at a time. ESP32 crates use the default target;
ESP32-C3, ESP32-C6 and ESP32-S3 crates go through the aliases in
`.cargo/config.toml`:

```bash
cargo build --release -p sht3x-ssd1306      # ESP32
cargo c3-build --release -p c3-blinky       # ESP32-C3
cargo c6-build --release -p ull-pocket      # ESP32-C6
cargo s3-build --release -p round-clock     # ESP32-S3
```

For interactive simulation in [`jumperwire`](https://jumperwire.dev), use the
`c3-sim`, `c6-sim`, and `s3-sim` aliases (`runner = "jumperwire run --open"`),
or run the headless circuit + firmware test suites with `jumperwire test`:

```bash
jumperwire test examples/c3-blinky/jumperwire-test.toml
jumperwire test examples/pocket-hello/jumperwire-test.toml
jumperwire test examples/ull-pocket/jumperwire-test.toml
jumperwire test examples/round-clock/jumperwire-test.toml
```

The OTA bootloaders in `examples/ota-layout` are built for ESP32 and ESP32-S3.

## API Direction

The intended shape is explicit parts over framework-style wrappers:

- `ull-esp-platform` owns generic ESP bring-up under module-qualified APIs like `runtime`, `wifi`, `flash`, `ota`, `i2c`, `spi`, `uart`, `config`, and `error`.
- Each board crate owns its pin map and board-specific convenience composition on top of `ull-esp-platform`.

All board crates have the same shape:

- `Board` has one public field per board resource (`watchdog`, `flash`,
  `wifi`, `i2c0`, `boot_button`, LEDs, ...). Using a field moves it, so taking
  a resource twice is a compile error, not a runtime check.
- Buses are held unconfigured and turned into HAL drivers by the app:
  `into_async()`, `into_async_with_config(config)`, `into_shared()`.
- Board-owned devices (LEDs, buttons, charger) are set up when the board is
  built, so they are in a known state from boot.
- `pins.rs` names every mapped pin as a type alias.
- The async runtime belongs to the platform, not the board.

`Board::init()` keeps only the peripherals the board maps and starts the
runtime; use `take_board!` when the app needs others:

```rust
let peripherals = esp_hal::init(Board::default_config());
ull_esp_platform::runtime::init_default_heap();
ull_esp_platform::runtime::start(peripherals.TIMG0);
let board = ull_esp_board_devkit_v1::take_board!(peripherals); // `Board::init()` does all of this
let adc = peripherals.ADC1; // not mapped by the board, still usable

let i2c_bus = board.i2c0.into_shared()?;
let spi = board.spi2.into_async()?;
let spi_cs = board.spi2_cs.into_output();
let uart = board.uart2.into_async()?;

let wifi_config = ull_esp_platform::config::WifiConfig::new("ssid", "password");
let wifi = board.wifi.into_station(spawner, &wifi_config)?;
```

Board defaults: I2C0 runs at 400 kHz (`into_async_with_config` for 100 kHz
parts; ull-pocket always runs 100 kHz), and `into_station` reserves 3 sockets
(`into_station_with` takes your own `WifiStackResources<N>`).

Crash recovery: linking `ull-esp-platform` installs a panic handler that logs,
keeps the panic message in RTC memory and resets the device.
`board.watchdog.start(spawner, &PULSES)` reboots when a watched task stops
reporting progress, and the hardware watchdog resets the chip when no task runs.
`ull_esp_platform::restart::last()` tells the next boot why it happened; the
fleet agent reports it.

Settings: `ull_esp_platform::settings::load` reads the Wi-Fi name, password and
fleet server URL saved in the `nvs` partition, falling back to the ones built
into the firmware. With none, or after the BOOT button is held for 3 seconds
(`board.boot_button.watch_for_setup`), or after 5 minutes without Wi-Fi
(`wifi.watch_for_setup`), the board restarts into setup mode
(`board.wifi.run_setup`): it opens the open network `ull-setup-xxxx` (the last four
hex digits of its MAC), and a phone that joins it is shown a page to enter the
settings. Saving restarts the board with them; setup mode also restarts after
10 minutes without a request.

Lower-level platform helpers remain available under module-qualified paths such as `ull_esp_platform::i2c::init_i2c`, `ull_esp_platform::spi::init_spi`, and `ull_esp_platform::uart::init_uart`.

## Examples

- `examples/blinky`: smallest ESP32 DevKit V1 smoke test for runtime startup and the status LED.
- `examples/c3-blinky`: ESP32-C3 SuperMini blinky smoke test (`GPIO0` breadboard LED + `GPIO8` onboard status LED), with `board.json` and `jumperwire-test.toml`.
- `examples/pocket-hello`: first power-up test for ull-pocket (ESP32-C6): buttons, user LED, USB power and wake lines, with `board.json` and `jumperwire-test.toml`.
- `examples/ull-pocket`: unified ull-pocket (ESP32-C6) firmware on `ull-esp-board-pocket` + `pocket-logic` + `pocket-ui`: reads SHT40, BMP580, MAX17048 and LIS2DW12 on I2C0, renders screens onto the SSD1681 1.54" e-paper (`ull-ssd1681`), handles UP/OK/DN buttons and deep sleep, with `board.json` and `jumperwire-test.toml`.
- `examples/oled-demo`: dual-core SSD1306 I2C scene reel on the ESP32 DevKit V1 (`ull-ssd1306`).
- `examples/max30101-raw`: raw red/IR samples of a MAX30101 (Heart rate 4 click) as CSV over the console, on the ESP32-S3-DevKitC-1 (`ull-max30101`).
- `examples/s3-fleet-node`: ESP32-S3 fleet node: Wi-Fi check-ins reporting uptime, signed OTA updates with bootloader rollback, BOOT-held setup mode. No sensor.
- `examples/sht3x-ssd1306`: fleet node: SHT3x readings on an SSD1306 and reported to the ull-fleet server, with signed OTA updates.
- `examples/http-ota`: the fleet agent alone (heartbeats and OTA), no sensors.
- `examples/round-clock`: analog clock on a 1.28" round GC9A01 TFT over SPI (`ull-gc9a01`), on the ESP32-S3-DevKitC-1, with `board.json` and `jumperwire-test.toml`.
- `examples/ota-layout`: bootloaders and partition table for the OTA examples, first-flash and update-image commands, install checks.

## Fleet agent

`ull_esp_platform::fleet::Agent` talks to
[ull-fleet-rs](https://github.com/ullnorse/ull-fleet-rs): it checks in every
30 s with firmware identity, Wi-Fi signal and the latest metrics, installs an
update when the server offers one, and confirms or rolls back the new image.

```rust
ull_esp_platform::firmware_app_desc!(); // version and secure_version per build

static METRICS: FleetMetrics = FleetMetrics::new();

fleet::start(
    spawner,
    stack,
    flash,
    settings.server_url.as_str(),
    ull_esp_platform::built_in_update_key!(),
    &ESP_APP_DESC,
    &METRICS,
)?;
METRICS.set("temperature_c", 21.5);
```

`built_in_update_key!()` reads `OTA_PUBLIC_KEY` exported by the app's
`build.rs` (see Shared configuration below). For another key or your own task,
build a `fleet::Agent` and call `run` on it.

`firmware_app_desc!` needs `export_firmware_identity()` from
`examples/build_support.rs` in the crate's `build.rs`.

## Shared configuration

The Wi-Fi network, fleet server and update key live in one file for every
project: `~/.config/ull-esp/device.env` (template: `device.env.example`; another
path with `ULL_ESP_CONFIG`). Apps that use them call `export_device_env()` from
`examples/build_support.rs` in their own `build.rs` (`ull-esp-platform` itself
has no host config dependency); a variable set in the environment wins for one
build. `ull_esp_platform::built_in_settings!()` and
`ull_esp_platform::built_in_update_key!()` read the values at the app site, and
settings saved on a board win over them.

## A new app

`main.rs` is the same in every app; the app's own code goes in `app::run`:

```rust
#![no_std]
#![no_main]

use embassy_executor::Spawner;

mod app;

ull_esp_platform::firmware_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    ull_esp_platform::runtime::run_app(spawner, app::run).await
}
```

`run_app` starts logging and, when `app::run` returns an error, logs it and
resets the device. See `examples/sht3x-ssd1306/src/app.rs` for an app with
settings, setup mode, Wi-Fi, updates and sensors.

Published drivers (`ull-gc9a01`, `ull-ssd1306`, `ull-max30101`, `ull-sht3x`) are pulled from
crates.io (`"0.1"`).

## Prerequisites

- the checked-in Rust toolchain channel is `esp` (`rust-version = "1.100"`; source `~/export-esp.sh` for Xtensa `esp32` / `esp32s3` builds)
- the checked-in Cargo config builds for `xtensa-esp32-none-elf` by default and enables `build-std = ["alloc", "core"]`
- `examples/http-ota`, `examples/s3-fleet-node`, and `examples/sht3x-ssd1306` read `~/.config/ull-esp/device.env` when present (see Shared configuration)

## Commands

```bash
# host unit tests for hardware-free logic (otadata, signatures, settings, HTTP, setup)
cargo +stable test -p ull-esp-core --target x86_64-unknown-linux-gnu

# build all four chip targets (source ~/export-esp.sh for Xtensa)
cargo build --release -p blinky -p http-ota -p oled-demo -p sht3x-ssd1306
cargo c3-build --release -p c3-blinky
cargo c6-build --release -p pocket-hello -p ull-pocket
cargo s3-build --release -p round-clock -p s3-fleet-node -p max30101-raw
```

The Xtensa-only rustflags live under `[target.xtensa-esp32-none-elf]` in
`.cargo/config.toml`, and stable Cargo ignores the `[unstable]` build-std
table, so host builds of `ull-esp-core` work from the workspace root.
