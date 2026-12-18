#![no_std]
//! Board support for the AI-Thinker ESP32-CAM: ESP32-D0WD (v3.1 on the unit
//! on hand), 4 MB flash, 4 MB PSRAM, OV2640 or OV3660 camera, white
//! flash LED, red LED, microSD slot.
//!
//! | GPIO | Use here |
//! |---|---|
//! | 0 | sensor XVCLK (LEDC, 10 MHz); strapping pin, pulled low by the IO0 jumper to flash |
//! | 32 | sensor PWDN, high = power down |
//! | 26 (SIOD), 27 (SIOC) | SCCB (I2C0, 100 kHz) |
//! | 5, 18, 19, 21, 36, 39, 34, 35 | sensor D0..D7 (Y2..Y9) |
//! | 25, 23, 22 | sensor VSYNC, HREF, PCLK |
//! | 4 | white flash LED, high = on; also SD D1 |
//! | 33 | red LED, low = on |
//! | 14, 15, 2, 12, 13 | microSD CLK, CMD, D0, D2, D3 (HS2) |
//! | 16, 17 | PSRAM CS and CLK, used by esp-hal |
//!
//! Camera capture is `ull_esp_platform::camera` (I2S0 camera mode and its
//! DMA). It lives in the platform because it is ESP32 hardware, not this
//! board's wiring: any ESP32 board with a parallel camera uses it with its
//! own pins. This crate owns the wiring, the camera clock, the PSRAM heap and
//! the sensor bring-up order.

mod camera;
pub mod controller;
mod error;
mod led;
pub mod pins;
mod setup;
mod wifi;

use esp_hal::peripherals as p;
pub use esp_hal::psram::PsramVaddrMode;
use ull_esp_platform::flash::Flash;
use ull_esp_platform::watchdog::Watchdog;

pub use camera::{
    Bus, Camera, CameraParts, Config, FrameSize, Power, SCCB, Sensor, XCLK, psram_buffer,
};
pub use controller::{
    CameraHandle, CameraSettings, CaptureLosses, FlashLed, ImageTuning, ManagedCameraConfig,
};
pub use error::BoardError;
pub use led::Led;
pub use ull_esp_platform::wifi::{ApState, WifiLink, WifiMemoryProfile, WifiMode};
pub use wifi::{DEFAULT_WIFI_SOCKETS, Wifi, WifiStation};

/// The microSD pins, unconfigured. esp-hal has no SDMMC host driver; in SPI
/// mode they are SCK (CLK), MOSI (CMD), MISO (D0) and CS (D3).
pub struct SdPins {
    pub clk: pins::SdClkPin,
    pub cmd: pins::SdCmdPin,
    pub d0: pins::SdD0Pin,
    pub d2: pins::SdD2Pin,
    pub d3: pins::SdD3Pin,
}

/// The peripherals the ESP32-CAM mapping uses. Build it with
/// [`board_parts!`] or [`take_board!`], which move only these fields out of
/// `Peripherals`.
pub struct BoardParts {
    pub timg1: p::TIMG1<'static>,
    pub lpwr: p::LPWR<'static>,
    pub flash: p::FLASH<'static>,
    pub wifi: p::WIFI<'static>,
    pub psram: p::PSRAM<'static>,
    pub camera: CameraParts,
    pub gpio4: pins::FlashLedPin,
    pub gpio33: pins::RedLedPin,
    pub sd: SdPins,
    pub bt: p::BT<'static>,
}

/// Moves the board's peripherals out of a `Peripherals` value into a
/// [`BoardParts`] without initializing PSRAM yet. Every other field (such as
/// `TIMG0`, `CPU_CTRL` and `MCPWM0`) stays usable afterwards.
#[macro_export]
macro_rules! board_parts {
    ($peripherals:ident) => {
        $crate::BoardParts {
            timg1: $peripherals.TIMG1,
            lpwr: $peripherals.LPWR,
            flash: $peripherals.FLASH,
            wifi: $peripherals.WIFI,
            psram: $peripherals.PSRAM,
            camera: $crate::CameraParts::new(
                $peripherals.I2S0,
                $peripherals.DMA_I2S0,
                $peripherals.LEDC,
                $peripherals.I2C0,
                $peripherals.GPIO0,
                $peripherals.GPIO32,
                $peripherals.GPIO26,
                $peripherals.GPIO27,
                (
                    $peripherals.GPIO5,
                    $peripherals.GPIO18,
                    $peripherals.GPIO19,
                    $peripherals.GPIO21,
                    $peripherals.GPIO36,
                    $peripherals.GPIO39,
                    $peripherals.GPIO34,
                    $peripherals.GPIO35,
                ),
                $peripherals.GPIO25,
                $peripherals.GPIO23,
                $peripherals.GPIO22,
            ),
            gpio4: $peripherals.GPIO4,
            gpio33: $peripherals.GPIO33,
            sd: $crate::SdPins {
                clk: $peripherals.GPIO14,
                cmd: $peripherals.GPIO15,
                d0: $peripherals.GPIO2,
                d2: $peripherals.GPIO12,
                d3: $peripherals.GPIO13,
            },
            bt: $peripherals.BT,
        }
    };
}

/// Moves the board's peripherals out of a `Peripherals` value and builds a
/// [`Board`]. Every other field stays usable afterwards. Adds PSRAM to the
/// heap; the async runtime is not part of the board.
///
/// Pass a [`PsramVaddrMode`] as the second argument after starting `AppCpu` to
/// map all 4 MiB of PSRAM coherently across both cores.
///
/// ```ignore
/// let peripherals = esp_hal::init(Board::default_config());
/// ull_esp_platform::runtime::init_default_heap();
/// ull_esp_platform::runtime::start(peripherals.TIMG0);
/// let board = ull_esp_board_esp32_cam::take_board!(peripherals);
/// ```
#[macro_export]
macro_rules! take_board {
    ($peripherals:ident) => {
        $crate::Board::from_parts($crate::board_parts!($peripherals))
    };
    ($peripherals:ident, $psram_vaddr_mode:expr) => {
        $crate::Board::from_parts_with_psram($crate::board_parts!($peripherals), $psram_vaddr_mode)
    };
}

/// The board's resources. Each field is moved out at most once.
pub struct Board {
    /// Task and hardware watchdog: uses `TIMG1` MWDT in single-core builds and
    /// automatically switches to `RWDT` (`LPWR`) in dual-core coherent PSRAM
    /// builds where `esp-hal` reserves `TIMG1` for the WDT-3.15 cache-livelock
    /// workaround.
    pub watchdog: Watchdog,
    pub flash: Flash,
    pub wifi: Wifi,
    /// The OV2640 and its capture path; start it with
    /// [`CameraParts::start`].
    pub camera: CameraParts,
    /// White flash LED on GPIO4, off.
    pub flash_led: Led,
    /// Red LED on GPIO33, off.
    pub red_led: Led,
    pub sd: SdPins,
    /// Bluetooth radio peripheral for opt-in `ull_esp_platform::ble::init_ble`.
    pub bt: p::BT<'static>,
}

impl Board {
    /// Initializes esp-hal at max clock, sets up the internal heap plus
    /// the PSRAM heap and starts the async runtime.
    pub fn init() -> Self {
        let peripherals = esp_hal::init(Self::default_config());
        ull_esp_platform::runtime::init_default_heap();
        ull_esp_platform::runtime::start(peripherals.TIMG0);
        take_board!(peripherals)
    }

    pub fn default_config() -> esp_hal::Config {
        ull_esp_platform::runtime::max_clock_config()
    }

    /// Single-core [`Self::from_parts_with_psram`] using
    /// [`PsramVaddrMode::Normal`], through the PRO CPU's cache only:
    /// `esp-hal`'s default `LowHigh` and `Evenodd` route half of PSRAM through
    /// the APP CPU's cache, which is off while that core is not started.
    pub fn from_parts(parts: BoardParts) -> Self {
        Self::from_parts_with_psram(parts, PsramVaddrMode::Normal)
    }

    /// Adds PSRAM to the heap (as `MemoryCapability::External`, after the
    /// internal region, so small allocations stay internal) with the requested
    /// [`PsramVaddrMode`] and maps the board's peripherals.
    ///
    /// For dual-core coherent PSRAM ([`PsramVaddrMode::Evenodd`] or
    /// [`PsramVaddrMode::LowHigh`]), start `AppCpu` first and call this while
    /// `AppCpu` waits unstalled in internal IRAM with its cache enabled (see
    /// [`ull_esp_platform::runtime::start_second_core_with_setup`]), so all
    /// 4 MiB probe cleanly and `esp-hal` arms its `TIMG1` WDT-3.15 cache
    /// livelock workaround.
    pub fn from_parts_with_psram(parts: BoardParts, psram_vaddr_mode: PsramVaddrMode) -> Self {
        if psram_vaddr_mode != PsramVaddrMode::Normal {
            let rev = esp_hal::efuse::chip_revision();
            assert!(
                rev >= esp_hal::efuse::ChipRevision::from_combined(300),
                "dual-core coherent PSRAM ({psram_vaddr_mode:?}) requires ESP32 ECO3 (rev >= 3.0) to avoid Errata 3.2/3.9; found v{}.{}",
                rev.major,
                rev.minor,
            );
        }
        esp_alloc::psram_allocator!(
            parts.psram,
            esp_hal::psram,
            esp_hal::psram::PsramConfig {
                psram_vaddr_mode,
                ..Default::default()
            }
        );
        Self {
            watchdog: Watchdog::new(parts.timg1, parts.lpwr),
            flash: Flash::new(parts.flash),
            wifi: Wifi {
                peripheral: parts.wifi,
            },
            camera: parts.camera,
            flash_led: Led::flash(parts.gpio4),
            red_led: Led::red(parts.gpio33),
            sd: parts.sd,
            bt: parts.bt,
        }
    }
}
