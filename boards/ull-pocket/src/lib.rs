#![no_std]
//! Board support for ull-pocket rev 0.10 (ESP32-C6-MINI-1-N4). The pin map
//! comes from the schematic netlist; the rules come from PARTS.md in the
//! ull-pocket repo.
//!
//! | GPIO | Net | Use |
//! |---|---|---|
//! | IO0 | BAT_ALRT_N | MAX17048 alert, low while set (LP, wake) |
//! | IO1 | USB_PGOOD_N | low while USB power is present (LP, wake) |
//! | IO2 | BTN_N | UP button, low when pressed (LP, wake) |
//! | IO3 | ACC_INT1 | LIS2DW12 INT1 (LP, wake; set active-low in CTRL3) |
//! | IO4 | BARO_INT | BMP580 INT, open-drain active-low, R35 pull-up (LP, wake) |
//! | IO5 | BTN2_N | OK button, low when pressed (LP, wake) |
//! | IO6, IO7 | I2C_SDA, I2C_SCL | SHT40 0x44, BMP580 0x46, LIS2DW12 0x19, MAX17048 0x36 |
//! | IO8 | LED_R | user LED red, low = on (boot strap, R16 pull-up) |
//! | IO9 | BTN3_N | DN button, low when pressed; also BOOT (not LP: poll it) |
//! | IO12, IO13 | USB D-, D+ | native USB Serial/JTAG |
//! | IO14 | LED_B | user LED blue, low = on |
//! | IO15 | CHG_DIS | high pauses charging (BQ24073 /CE); R36 pulls it low |
//! | IO18-IO23 | EPD_BUSY, EPD_RST_N, EPD_DC, EPD_CS_N, EPD_SCK, EPD_MOSI | SSD1681 e-paper |
//!
//! Rules every app must keep (PARTS.md, "Firmware rules"):
//!
//! - I2C runs at 100 kHz: the 10k pull-ups are too slow for 400 kHz. Never
//!   leave SDA or SCL driven low in sleep (330 uA per line).
//! - Before deep sleep: clear the MAX17048 alert (BAT_ALRT_N would wake the
//!   chip at once), enable the BMP580 INT before arming the wake mask, hold
//!   EPD DC/SCK/MOSI, and hold CHG_DIS low or leave it an input.
//! - Stay awake while USB_PGOOD_N is low: USB is off in deep sleep, so a
//!   sleeping board cannot be flashed.
//! - No Wi-Fi below about 3.55 V (MAX17048 reading): the LDO drops out during
//!   transmit bursts.
//!
//! Not checked on hardware yet: the board has not been built.

mod error;
mod i2c;
mod io;
pub mod pins;

use esp_hal::peripherals as p;
use ull_esp_platform::flash::Flash;
use ull_esp_platform::watchdog::Watchdog;

pub use error::BoardError;
pub use i2c::I2c0;
pub use io::{Buttons, Charger, Epd, EpdParts, UserLed, WakeInputs};

/// The peripherals the ull-pocket mapping uses. Build it with [`take_board!`],
/// which moves only these fields out of `esp_hal::peripherals::Peripherals`.
pub struct BoardParts {
    pub timg1: p::TIMG1<'static>,
    pub flash: p::FLASH<'static>,
    pub wifi: p::WIFI<'static>,
    pub i2c0: p::I2C0<'static>,
    pub spi2: p::SPI2<'static>,
    pub gpio0: pins::BatAlertPin,
    pub gpio1: pins::UsbPgoodPin,
    pub gpio2: pins::BtnUpPin,
    pub gpio3: pins::AccInt1Pin,
    pub gpio4: pins::BaroIntPin,
    pub gpio5: pins::BtnOkPin,
    pub gpio6: pins::I2c0SdaPin,
    pub gpio7: pins::I2c0SclPin,
    pub gpio8: pins::LedRedPin,
    pub gpio9: pins::BtnDnPin,
    pub gpio14: pins::LedBluePin,
    pub gpio15: pins::ChgDisPin,
    pub gpio18: pins::EpdBusyPin,
    pub gpio19: pins::EpdRstPin,
    pub gpio20: pins::EpdDcPin,
    pub gpio21: pins::EpdCsPin,
    pub gpio22: pins::EpdSckPin,
    pub gpio23: pins::EpdMosiPin,
}

/// Moves the board's peripherals out of a `Peripherals` value and builds a
/// [`Board`]. Every other field stays usable afterwards. The async runtime
/// is not part of the board: start it yourself (see [`Board::init`]).
#[macro_export]
macro_rules! take_board {
    ($peripherals:ident) => {
        $crate::Board::from_parts($crate::BoardParts {
            timg1: $peripherals.TIMG1,
            flash: $peripherals.FLASH,
            wifi: $peripherals.WIFI,
            i2c0: $peripherals.I2C0,
            spi2: $peripherals.SPI2,
            gpio0: $peripherals.GPIO0,
            gpio1: $peripherals.GPIO1,
            gpio2: $peripherals.GPIO2,
            gpio3: $peripherals.GPIO3,
            gpio4: $peripherals.GPIO4,
            gpio5: $peripherals.GPIO5,
            gpio6: $peripherals.GPIO6,
            gpio7: $peripherals.GPIO7,
            gpio8: $peripherals.GPIO8,
            gpio9: $peripherals.GPIO9,
            gpio14: $peripherals.GPIO14,
            gpio15: $peripherals.GPIO15,
            gpio18: $peripherals.GPIO18,
            gpio19: $peripherals.GPIO19,
            gpio20: $peripherals.GPIO20,
            gpio21: $peripherals.GPIO21,
            gpio22: $peripherals.GPIO22,
            gpio23: $peripherals.GPIO23,
        })
    };
}

/// The board's resources. Each field is moved out at most once, so using a
/// resource twice is a compile error. The LED, charger and input lines are
/// set up when the board is built, so they are in a known state from boot.
pub struct Board {
    /// TIMG1, for the task and hardware watchdog (`LPWR` stays free in
    /// `peripherals` for deep sleep via `esp_hal::rtc_cntl::sleep::LowPower`).
    pub watchdog: Watchdog,
    pub flash: Flash,
    /// The Wi-Fi peripheral, for `ull_esp_platform::wifi::start_station`.
    /// Check the battery first: no Wi-Fi below about 3.55 V.
    pub wifi: p::WIFI<'static>,
    /// The sensor bus on IO6 (SDA) and IO7 (SCL), 100 kHz.
    pub i2c0: I2c0,
    pub buttons: Buttons,
    /// Off.
    pub user_led: UserLed,
    /// Charging on.
    pub charger: Charger,
    pub wake_inputs: WakeInputs,
    pub epd: EpdParts,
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
            watchdog: Watchdog::from_timg1(parts.timg1),
            flash: Flash::new(parts.flash),
            wifi: parts.wifi,
            i2c0: I2c0::new(parts.i2c0, parts.gpio7, parts.gpio6),
            buttons: Buttons::new(parts.gpio2, parts.gpio5, parts.gpio9),
            user_led: UserLed::new(parts.gpio8, parts.gpio14),
            charger: Charger::new(parts.gpio15),
            wake_inputs: WakeInputs::new(parts.gpio0, parts.gpio1, parts.gpio3, parts.gpio4),
            epd: EpdParts {
                spi: parts.spi2,
                busy: parts.gpio18,
                rst: parts.gpio19,
                dc: parts.gpio20,
                cs: parts.gpio21,
                sck: parts.gpio22,
                mosi: parts.gpio23,
            },
        }
    }
}
