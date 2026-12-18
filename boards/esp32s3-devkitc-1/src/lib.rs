#![no_std]
//! Board support for a generic ESP32-S3-DevKitC-1 clone. The unit on hand
//! (checked with `espflash board-info`, 2026-11-29) is chip revision v0.2
//! with 8 MB flash, eFuse features "WiFi, BLE, Embedded Flash", and no PSRAM
//! reported. Other clones ship N16R8 modules (16 MB flash, 8 MB octal PSRAM);
//! the pin advice below stays conservative so it holds for both.
//!
//! Sources: Espressif ESP32-S3-DevKitC-1 user guide (v1.1 and v1.0 pages,
//! docs.espressif.com/projects/esp-dev-kits/en/latest/esp32s3/esp32-s3-devkitc-1/)
//! and the ESP32-S3 datasheet v2.2, section 2.3 (pin restrictions) and
//! section 3 (strapping pins).
//!
//! | GPIO | Use here |
//! |---|---|
//! | 0 | BOOT button, low while pressed; strapping pin (user guide, datasheet 3.1) |
//! | 8 (SDA), 9 (SCL) | default I2C0 bus, 400 kHz; no free-standing pull-ups on the board |
//! | 48 ([`RGB_LED_GPIO`]) | addressable RGB LED (WS2812-type), initial board version; v1.1 uses 38 |
//! | 10 (CS), 11 (MOSI), 12 (SCK), 13 (MISO) | default SPI2 bus, the chip's FSPI IO MUX pins (datasheet 2.3) |
//! | 19, 20 | native USB (USB-Serial-JTAG D-, D+) |
//! | 43, 44 | console UART0 TX, RX, wired to the USB-to-UART bridge port |
//!
//! Pins to avoid in defaults (datasheet 2.3 and user guide note):
//!
//! - GPIO35, 36, 37: used by the octal PSRAM of R8 modules; the user guide
//!   says they are not available for external use. GPIO33 and 34 belong to the
//!   same 8-line SPI interface (datasheet 3.1, priority 3 pins), so do not use
//!   them either on an R8 module.
//! - GPIO26-32: SPI0/1 flash and PSRAM; datasheet priority 4, not recommended.
//! - GPIO0, 3, 45, 46: strapping pins. They have latches sampled at reset;
//!   the board only reads GPIO0 after boot.
//! - GPIO19, 20: native USB; GPIO39-42: JTAG; GPIO43, 44: console UART0.
//!
//! Heart rate 4 click (MAX30101 at I2C 0x57) wiring used in this repo's
//! `max30101-raw` example: SDA to GPIO8, SCL to GPIO9, INT to GPIO4 (the
//! example owns GPIO4), 3V3 and 5V (green LED supply). The sensor INT is not a
//! board feature, so [`take_board!`] leaves GPIO4 in `peripherals`.
//!
//! Console: `esp-println` is built with its `auto` mode: it prints to the
//! native USB port once a USB host is seen there, and to UART0 (the bridge
//! port) otherwise.
//!
//! PSRAM is not set up here (needs esp-hal's `psram` feature and an
//! allocator region; not needed yet).
//!
//! Checked on hardware: the I2C bus on GPIO8/9, the console on the bridge
//! port, Wi-Fi station and fleet check-ins, signed OTA updates with bootloader
//! rollback (`examples/s3-fleet-node`, details in
//! `examples/ota-layout/README.md`). Not checked: the RGB LED GPIO of this
//! clone, setup mode and the BOOT-button setup watch on this board.

mod button;
mod error;
mod i2c;
pub mod pins;
mod setup;
mod spi;
mod wifi;

use esp_hal::peripherals as p;
use ull_esp_platform::flash::Flash;
use ull_esp_platform::watchdog::Watchdog;

pub use button::BootButton;
pub use error::BoardError;
pub use i2c::I2c0;
pub use pins::RGB_LED_GPIO;
pub use spi::{Spi2, Spi2Cs};
pub use ull_esp_platform::wifi::{ApState, WifiLink, WifiMode};
pub use wifi::{DEFAULT_WIFI_SOCKETS, Wifi, WifiStation};

/// The peripherals the DevKitC-1 mapping uses. Build it with [`take_board!`],
/// which moves only these fields out of `esp_hal::peripherals::Peripherals`.
pub struct BoardParts {
    pub timg1: p::TIMG1<'static>,
    pub lpwr: p::LPWR<'static>,
    pub flash: p::FLASH<'static>,
    pub wifi: p::WIFI<'static>,
    pub i2c0: p::I2C0<'static>,
    pub spi2: p::SPI2<'static>,
    pub gpio0: pins::BootButtonPin,
    pub gpio8: pins::I2c0SdaPin,
    pub gpio9: pins::I2c0SclPin,
    pub gpio10: pins::Spi2CsPin,
    pub gpio11: pins::Spi2MosiPin,
    pub gpio12: pins::Spi2SckPin,
    pub gpio13: pins::Spi2MisoPin,
    pub rgb_led: pins::RgbLedPin,
}

/// Moves the board's peripherals out of a `Peripherals` value and builds a
/// [`Board`]. Every other field stays usable afterwards. The async runtime
/// is not part of the board: start it yourself.
///
/// ```ignore
/// let peripherals = esp_hal::init(Board::default_config());
/// ull_esp_platform::runtime::init_default_heap();
/// ull_esp_platform::runtime::start(peripherals.TIMG0);
/// let board = ull_esp_board_s3_devkitc::take_board!(peripherals);
/// let int_pin = peripherals.GPIO4; // not mapped by the board, still yours
/// ```
#[macro_export]
macro_rules! take_board {
    ($peripherals:ident) => {
        $crate::Board::from_parts($crate::BoardParts {
            timg1: $peripherals.TIMG1,
            lpwr: $peripherals.LPWR,
            flash: $peripherals.FLASH,
            wifi: $peripherals.WIFI,
            i2c0: $peripherals.I2C0,
            spi2: $peripherals.SPI2,
            gpio0: $peripherals.GPIO0,
            gpio8: $peripherals.GPIO8,
            gpio9: $peripherals.GPIO9,
            gpio10: $peripherals.GPIO10,
            gpio11: $peripherals.GPIO11,
            gpio12: $peripherals.GPIO12,
            gpio13: $peripherals.GPIO13,
            rgb_led: $crate::__rgb_led_pin!($peripherals),
        })
    };
}

/// The board's resources. Each field is moved out at most once, so using a
/// resource twice is a compile error:
///
/// ```ignore
/// let board = Board::init();
/// let i2c = board.i2c0.into_async()?;
/// let button = board.boot_button;
/// ```
pub struct Board {
    /// TIMG1, for the task and hardware watchdog.
    pub watchdog: Watchdog,
    pub flash: Flash,
    pub wifi: Wifi,
    /// I2C0 on GPIO8 (SDA) and GPIO9 (SCL).
    pub i2c0: I2c0,
    /// SPI2 on GPIO12 (SCK), GPIO11 (MOSI) and GPIO13 (MISO).
    pub spi2: Spi2,
    /// The SPI2 chip select on GPIO10.
    pub spi2_cs: Spi2Cs,
    /// The BOOT button on GPIO0, set up as an input.
    pub boot_button: BootButton,
    /// The addressable RGB LED data pin, [`RGB_LED_GPIO`]. Drive it with the
    /// RMT peripheral; it is a WS2812-type data line, not a plain LED.
    pub rgb_led: pins::RgbLedPin,
}

impl Board {
    /// Initializes esp-hal at max clock, sets up a 64 KiB heap and starts
    /// the async runtime. Keeps only the board's peripherals; use
    /// [`take_board!`] when the app needs others.
    pub fn init() -> Self {
        let peripherals = esp_hal::init(Self::default_config());
        ull_esp_platform::runtime::init_default_heap();
        ull_esp_platform::runtime::start(peripherals.TIMG0);
        take_board!(peripherals)
    }

    pub fn default_config() -> esp_hal::Config {
        ull_esp_platform::runtime::max_clock_config()
    }

    pub fn from_parts(parts: BoardParts) -> Self {
        Self {
            watchdog: Watchdog::new(parts.timg1, parts.lpwr),
            flash: Flash::new(parts.flash),
            wifi: Wifi {
                peripheral: parts.wifi,
            },
            i2c0: I2c0::new(parts.i2c0, parts.gpio9, parts.gpio8),
            spi2: Spi2::new(parts.spi2, parts.gpio12, parts.gpio13, parts.gpio11),
            spi2_cs: Spi2Cs::new(parts.gpio10),
            boot_button: BootButton::new(parts.gpio0),
            rgb_led: parts.rgb_led,
        }
    }
}
