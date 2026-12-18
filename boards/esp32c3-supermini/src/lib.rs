#![no_std]
//! Board support for the ESP32-C3 SuperMini (ESP32-C3FH4, 4 MB embedded flash).
//!
//! Header pinout (USB-C pointing left, component side up — matches
//! `jumperwire`'s `c3-supermini` layout):
//!
//! - Top header (columns 1..=8): `5V`, `GND`, `3V3`, `GPIO4`, `GPIO3`, `GPIO2`, `GPIO1`, `GPIO0`
//! - Bottom header (columns 1..=8): `GPIO5`, `GPIO6`, `GPIO7`, `GPIO8`, `GPIO9`, `GPIO10`, `GPIO20`, `GPIO21`
//!
//! | GPIO | Use here |
//! |---|---|
//! | 0, 1, 3 | free header pins (`ADC1_CH0`, `ADC1_CH1`, `ADC1_CH3`), left in `peripherals` by [`take_board!`] |
//! | 2 (MISO), 6 (SCK), 7 (MOSI), 10 (CS) | default SPI2 bus, the chip's FSPI IO MUX pins (`GPIO2` is also a strapping pin) |
//! | 4 (SDA), 5 (SCL) | default I2C0 bus, 400 kHz; no pull-ups on the board |
//! | 8 | onboard blue status LED, active-low (low = on); strapping pin |
//! | 9 | BOOT button, low while pressed; strapping pin with internal weak pull-up |
//! | 18, 19 | native USB-Serial-JTAG (`D-`, `D+`), wired to the USB-C connector |
//! | 20 (RX), 21 (TX) | UART0 console pins on the bottom header, left in `peripherals` by [`take_board!`] |

mod button;
mod error;
mod i2c;
mod led;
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
pub use led::StatusLed;
pub use spi::{Spi2, Spi2Cs};
pub use ull_esp_platform::wifi::{ApState, WifiLink, WifiMode};
pub use wifi::{DEFAULT_WIFI_SOCKETS, Wifi, WifiStation};

/// The peripherals the ESP32-C3 SuperMini mapping uses. Build it with
/// [`take_board!`], which moves only these fields out of
/// `esp_hal::peripherals::Peripherals` and leaves `GPIO0`, `GPIO1`, `GPIO3`,
/// `GPIO20` and `GPIO21` available to the app.
pub struct BoardParts {
    pub timg1: p::TIMG1<'static>,
    pub lpwr: p::LPWR<'static>,
    pub flash: p::FLASH<'static>,
    pub wifi: p::WIFI<'static>,
    pub i2c0: p::I2C0<'static>,
    pub spi2: p::SPI2<'static>,
    pub gpio2: pins::Spi2MisoPin,
    pub gpio4: pins::I2c0SdaPin,
    pub gpio5: pins::I2c0SclPin,
    pub gpio6: pins::Spi2SckPin,
    pub gpio7: pins::Spi2MosiPin,
    pub gpio8: pins::StatusLedPin,
    pub gpio9: pins::BootButtonPin,
    pub gpio10: pins::Spi2CsPin,
}

/// Moves the board's peripherals out of a `Peripherals` value and builds a
/// [`Board`]. Every other field (such as `GPIO0`, `GPIO1`, `GPIO3`, `GPIO20`,
/// `GPIO21` and `ADC1`) stays usable afterwards. The async runtime is not part
/// of the board: start it yourself.
///
/// ```ignore
/// let peripherals = esp_hal::init(Board::default_config());
/// ull_esp_platform::runtime::init_default_heap();
/// ull_esp_platform::runtime::start(peripherals.TIMG0);
/// let board = ull_esp_board_c3_supermini::take_board!(peripherals);
/// let ext_led = peripherals.GPIO0; // free header pin, still yours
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
            gpio2: $peripherals.GPIO2,
            gpio4: $peripherals.GPIO4,
            gpio5: $peripherals.GPIO5,
            gpio6: $peripherals.GPIO6,
            gpio7: $peripherals.GPIO7,
            gpio8: $peripherals.GPIO8,
            gpio9: $peripherals.GPIO9,
            gpio10: $peripherals.GPIO10,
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
    /// I2C0 on GPIO4 (SDA) and GPIO5 (SCL).
    pub i2c0: I2c0,
    /// SPI2 on GPIO6 (SCK), GPIO2 (MISO), GPIO7 (MOSI).
    pub spi2: Spi2,
    /// SPI2 chip select, GPIO10.
    pub spi2_cs: Spi2Cs,
    /// The BOOT button on GPIO9, set up as a pulled-up input.
    pub boot_button: BootButton,
    /// The onboard blue status LED on GPIO8 (active-low), initialized off.
    pub status_led: StatusLed,
}

impl Board {
    /// Initializes esp-hal at max clock, sets up a 64 KiB heap and starts
    /// the async runtime. Keeps only the board's peripherals; use
    /// [`take_board!`] when the app needs unmapped header pins (`GPIO0`,
    /// `GPIO1`, `GPIO3`, `GPIO20`, `GPIO21`) or other peripherals.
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
            i2c0: I2c0::new(parts.i2c0, parts.gpio5, parts.gpio4),
            spi2: Spi2::new(parts.spi2, parts.gpio6, parts.gpio2, parts.gpio7),
            spi2_cs: Spi2Cs::new(parts.gpio10),
            boot_button: BootButton::new(parts.gpio9),
            status_led: StatusLed::new(parts.gpio8),
        }
    }
}
