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
//! port. Not checked: the RGB LED GPIO of this clone.

mod error;
mod i2c;

use esp_hal::gpio::{AnyPin, Input, InputConfig, Pull};
use esp_hal::peripherals as p;

pub use error::BoardError;

/// GPIO of the addressable RGB LED: 48 on the initial DevKitC-1 and (by
/// default) on clones, 38 on v1.1 (user guide, "Hardware Revision Details").
/// Needs a check on the actual board. Enable the `rgb-led-gpio38` feature to
/// switch.
#[cfg(not(feature = "rgb-led-gpio38"))]
pub const RGB_LED_GPIO: u8 = 48;
#[cfg(feature = "rgb-led-gpio38")]
pub const RGB_LED_GPIO: u8 = 38;

/// Resolves to the RGB LED pin of the selected board version.
#[doc(hidden)]
#[macro_export]
#[cfg(not(feature = "rgb-led-gpio38"))]
macro_rules! __rgb_led_pin {
    ($peripherals:ident) => {
        $crate::__degrade($peripherals.GPIO48)
    };
}

#[doc(hidden)]
#[macro_export]
#[cfg(feature = "rgb-led-gpio38")]
macro_rules! __rgb_led_pin {
    ($peripherals:ident) => {
        $crate::__degrade($peripherals.GPIO38)
    };
}

#[doc(hidden)]
pub fn __degrade(pin: impl esp_hal::gpio::Pin + 'static) -> AnyPin<'static> {
    pin.degrade()
}

/// The peripherals the DevKitC-1 mapping uses. Build it with [`take_board!`],
/// which moves only these fields out of `esp_hal::peripherals::Peripherals`.
pub struct BoardParts {
    pub timg0: p::TIMG0<'static>,
    pub cpu_int0: p::FROM_CPU_INTR0<'static>,
    pub timg1: p::TIMG1<'static>,
    pub flash: p::FLASH<'static>,
    pub i2c0: p::I2C0<'static>,
    pub gpio0: p::GPIO0<'static>,
    pub gpio8: p::GPIO8<'static>,
    pub gpio9: p::GPIO9<'static>,
    /// The RGB LED pin, [`RGB_LED_GPIO`].
    pub rgb_led: AnyPin<'static>,
}

/// Moves the board's peripherals out of a `Peripherals` value and builds a
/// [`Board`]. Every other field stays usable afterwards:
///
/// ```ignore
/// let peripherals = esp_hal::init(Board::default_config());
/// let mut board = ull_esp_board_s3_devkitc::take_board!(peripherals);
/// let int_pin = peripherals.GPIO4; // not mapped by the board, still yours
/// ```
#[macro_export]
macro_rules! take_board {
    ($peripherals:ident) => {
        $crate::Board::from_parts($crate::BoardParts {
            timg0: $peripherals.TIMG0,
            cpu_int0: $peripherals.FROM_CPU_INTR0,
            timg1: $peripherals.TIMG1,
            flash: $peripherals.FLASH,
            i2c0: $peripherals.I2C0,
            gpio0: $peripherals.GPIO0,
            gpio8: $peripherals.GPIO8,
            gpio9: $peripherals.GPIO9,
            rgb_led: $crate::__rgb_led_pin!($peripherals),
        })
    };
}

pub struct Board {
    runtime: Option<(p::TIMG0<'static>, p::FROM_CPU_INTR0<'static>)>,
    timg1: Option<p::TIMG1<'static>>,
    flash: Option<p::FLASH<'static>>,
    i2c0: Option<i2c::I2c0Parts>,
    boot_button: Option<p::GPIO0<'static>>,
    rgb_led: Option<AnyPin<'static>>,
}

impl Board {
    /// Initializes esp-hal at max clock, sets up a 64 KiB heap and starts
    /// the async runtime. Keeps only the board's peripherals; use
    /// [`take_board!`] and [`Board::from_parts`] when the app needs others,
    /// then start the runtime with [`Board::start_runtime`].
    pub fn init() -> Self {
        let peripherals = esp_hal::init(Self::default_config());
        ull_esp_platform::runtime::init_default_heap();
        let mut board = take_board!(peripherals);
        let _ = board.start_runtime();
        board
    }

    pub fn default_config() -> esp_hal::Config {
        ull_esp_platform::runtime::max_clock_config()
    }

    pub fn from_parts(parts: BoardParts) -> Self {
        Self {
            runtime: Some((parts.timg0, parts.cpu_int0)),
            timg1: Some(parts.timg1),
            flash: Some(parts.flash),
            i2c0: Some(i2c::I2c0Parts {
                controller: parts.i2c0,
                scl: parts.gpio9,
                sda: parts.gpio8,
            }),
            boot_button: Some(parts.gpio0),
            rgb_led: Some(parts.rgb_led),
        }
    }

    pub fn start_runtime(&mut self) -> Result<(), BoardError> {
        let (timg0, cpu_int0) = self
            .runtime
            .take()
            .ok_or(BoardError::AlreadyTaken("runtime"))?;
        ull_esp_platform::runtime::start(timg0, cpu_int0);
        Ok(())
    }

    /// Starts the watchdog on TIMG1: reboots when one of `pulses` is late,
    /// and the hardware watchdog resets the chip when tasks stop running.
    /// See `ull_esp_platform::watchdog`.
    pub fn start_watchdog(
        &mut self,
        spawner: embassy_executor::Spawner,
        pulses: &'static [&'static ull_esp_platform::watchdog::Pulse],
    ) -> Result<(), BoardError> {
        let timg1 = self.timg1.take().ok_or(BoardError::AlreadyTaken("timg1"))?;
        ull_esp_platform::watchdog::start(spawner, timg1, pulses)?;
        Ok(())
    }

    pub fn take_flash_storage(
        &mut self,
    ) -> Result<ull_esp_platform::flash::FlashStorageDevice, BoardError> {
        let flash = self.flash.take().ok_or(BoardError::AlreadyTaken("flash"))?;
        Ok(ull_esp_platform::flash::init_flash_storage(flash))
    }

    /// The BOOT button on GPIO0: low while pressed. It has an on-board
    /// pull-up; the internal one is enabled as well. Holding it during reset
    /// enters the ROM download mode, so only read it after boot.
    pub fn take_boot_button(&mut self) -> Result<Input<'static>, BoardError> {
        let pin = self
            .boot_button
            .take()
            .ok_or(BoardError::AlreadyTaken("boot_button"))?;
        Ok(Input::new(pin, InputConfig::default().with_pull(Pull::Up)))
    }

    /// The pin of the addressable RGB LED ([`RGB_LED_GPIO`]). It is a WS2812-
    /// type data line, not a plain LED: drive it with the RMT peripheral.
    pub fn take_rgb_led_pin(&mut self) -> Result<AnyPin<'static>, BoardError> {
        self.rgb_led
            .take()
            .ok_or(BoardError::AlreadyTaken("rgb_led"))
    }
}
