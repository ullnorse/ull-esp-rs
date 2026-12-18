#![no_std]
//! Board support for the ESP32 DevKit V1 (ESP32-WROOM-32, chip v1.0 on the
//! unit on hand).
//!
//! | GPIO | Use here |
//! |---|---|
//! | 0 | BOOT button, low while pressed; strapping pin |
//! | 2 | blue status LED, high = on |
//! | 21 (SDA), 22 (SCL) | default I2C0 bus, 400 kHz; no pull-ups on the board |
//! | 18 (SCK), 19 (MISO), 23 (MOSI), 5 (CS) | default SPI2 bus |
//! | 17 (TX), 16 (RX) | default UART2 |

mod button;
mod error;
mod i2c;
mod led;
pub mod pins;
mod setup;
mod spi;
mod uart;
mod wifi;

use esp_hal::peripherals as p;
use ull_esp_platform::flash::Flash;
use ull_esp_platform::watchdog::Watchdog;

pub use button::BootButton;
pub use error::BoardError;
pub use i2c::I2c0;
pub use led::StatusLed;
pub use spi::{Spi2, Spi2Cs};
pub use uart::Uart2;
pub use ull_esp_platform::wifi::{ApState, WifiLink, WifiMode};
pub use wifi::{DEFAULT_WIFI_SOCKETS, Wifi, WifiStation};

/// The peripherals the DevKit V1 mapping uses. Build it with [`take_board!`],
/// which moves only these fields out of `esp_hal::peripherals::Peripherals`.
pub struct BoardParts {
    pub timg1: p::TIMG1<'static>,
    pub lpwr: p::LPWR<'static>,
    pub flash: p::FLASH<'static>,
    pub wifi: p::WIFI<'static>,
    pub i2c0: p::I2C0<'static>,
    pub spi2: p::SPI2<'static>,
    pub uart2: p::UART2<'static>,
    pub gpio0: pins::BootButtonPin,
    pub gpio2: pins::StatusLedPin,
    pub gpio5: pins::Spi2CsPin,
    pub gpio16: pins::Uart2RxPin,
    pub gpio17: pins::Uart2TxPin,
    pub gpio18: pins::Spi2SckPin,
    pub gpio19: pins::Spi2MisoPin,
    pub gpio21: pins::I2c0SdaPin,
    pub gpio22: pins::I2c0SclPin,
    pub gpio23: pins::Spi2MosiPin,
}

/// Moves the board's peripherals out of a `Peripherals` value and builds a
/// [`Board`]. Every other field stays usable afterwards. The async runtime
/// is not part of the board: start it yourself.
///
/// ```ignore
/// let peripherals = esp_hal::init(Board::default_config());
/// ull_esp_platform::runtime::init_default_heap();
/// ull_esp_platform::runtime::start(peripherals.TIMG0);
/// let board = ull_esp_board_devkit_v1::take_board!(peripherals);
/// let adc = peripherals.ADC1; // not mapped by the board, still yours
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
            uart2: $peripherals.UART2,
            gpio0: $peripherals.GPIO0,
            gpio2: $peripherals.GPIO2,
            gpio5: $peripherals.GPIO5,
            gpio16: $peripherals.GPIO16,
            gpio17: $peripherals.GPIO17,
            gpio18: $peripherals.GPIO18,
            gpio19: $peripherals.GPIO19,
            gpio21: $peripherals.GPIO21,
            gpio22: $peripherals.GPIO22,
            gpio23: $peripherals.GPIO23,
        })
    };
}

/// The board's resources. Each field is moved out at most once, so using a
/// resource twice is a compile error:
///
/// ```ignore
/// let board = Board::init();
/// let mut storage = board.flash.into_storage()?;
/// let wifi = board.wifi.into_station(spawner, &config)?;
/// ```
pub struct Board {
    /// TIMG1, for the task and hardware watchdog.
    pub watchdog: Watchdog,
    pub flash: Flash,
    pub wifi: Wifi,
    /// I2C0 on GPIO21 (SDA) and GPIO22 (SCL).
    pub i2c0: I2c0,
    /// SPI2 on GPIO18 (SCK), GPIO19 (MISO), GPIO23 (MOSI).
    pub spi2: Spi2,
    /// SPI2 chip select, GPIO5.
    pub spi2_cs: Spi2Cs,
    /// UART2 on GPIO17 (TX) and GPIO16 (RX).
    pub uart2: Uart2,
    /// The BOOT button on GPIO0, set up as an input.
    pub boot_button: BootButton,
    /// The status LED on GPIO2, off.
    pub status_led: StatusLed,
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
            i2c0: I2c0::new(parts.i2c0, parts.gpio22, parts.gpio21),
            spi2: Spi2::new(parts.spi2, parts.gpio18, parts.gpio19, parts.gpio23),
            spi2_cs: Spi2Cs::new(parts.gpio5),
            uart2: Uart2::new(parts.uart2, parts.gpio17, parts.gpio16),
            boot_button: BootButton::new(parts.gpio0),
            status_led: StatusLed::new(parts.gpio2),
        }
    }
}
