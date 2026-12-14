//! The board's pin map as types.
//!
//! Camera pins: espressif/esp32-camera `examples/camera_example/main/
//! camera_pinout.h`, `BOARD_ESP32CAM_AITHINKER`. UNVERIFIED against an
//! AI-Thinker schematic (none read); proven on the unit on hand by frames
//! coming off the sensor. LEDs and SD slot: the AI-Thinker ESP32-CAM
//! product page pinout, UNVERIFIED for the same reason.

use esp_hal::peripherals as p;

/// Sensor XVCLK, driven by LEDC. Strapping pin (boot mode), so it is only
/// driven after boot.
pub type XclkPin = p::GPIO0<'static>;
/// Sensor PWDN, high = power down.
pub type PwdnPin = p::GPIO32<'static>;
/// SCCB data (SIO_D).
pub type SiodPin = p::GPIO26<'static>;
/// SCCB clock (SIO_C).
pub type SiocPin = p::GPIO27<'static>;
/// D0..D7 are the sensor's Y2..Y9.
pub type D0Pin = p::GPIO5<'static>;
pub type D1Pin = p::GPIO18<'static>;
pub type D2Pin = p::GPIO19<'static>;
pub type D3Pin = p::GPIO21<'static>;
pub type D4Pin = p::GPIO36<'static>;
pub type D5Pin = p::GPIO39<'static>;
pub type D6Pin = p::GPIO34<'static>;
pub type D7Pin = p::GPIO35<'static>;
pub type VsyncPin = p::GPIO25<'static>;
pub type HrefPin = p::GPIO23<'static>;
pub type PclkPin = p::GPIO22<'static>;
/// White flash LED through a transistor, high = on. Shared with SD D1.
pub type FlashLedPin = p::GPIO4<'static>;
/// Red LED on the back, low = on.
pub type RedLedPin = p::GPIO33<'static>;
/// microSD on the HS2 pins (SD/SPI: CLK/SCK, CMD/MOSI, D0/MISO, D3/CS).
pub type SdClkPin = p::GPIO14<'static>;
pub type SdCmdPin = p::GPIO15<'static>;
pub type SdD0Pin = p::GPIO2<'static>;
pub type SdD2Pin = p::GPIO12<'static>;
pub type SdD3Pin = p::GPIO13<'static>;
