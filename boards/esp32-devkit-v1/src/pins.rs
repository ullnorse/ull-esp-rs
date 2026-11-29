//! The board's pin map as types: one alias per pin the board wires to
//! something or assigns a default use.

use esp_hal::peripherals as p;

/// BOOT button: low while pressed. Holding it during reset enters the ROM
/// download mode, so the firmware only reads it after boot.
pub type BootButtonPin = p::GPIO0<'static>;
/// Blue status LED, high = on.
pub type StatusLedPin = p::GPIO2<'static>;
pub type I2c0SclPin = p::GPIO22<'static>;
pub type I2c0SdaPin = p::GPIO21<'static>;
pub type Spi2SckPin = p::GPIO18<'static>;
pub type Spi2MisoPin = p::GPIO19<'static>;
pub type Spi2MosiPin = p::GPIO23<'static>;
/// Default SPI2 chip select; strapping pin.
pub type Spi2CsPin = p::GPIO5<'static>;
pub type Uart2TxPin = p::GPIO17<'static>;
pub type Uart2RxPin = p::GPIO16<'static>;
