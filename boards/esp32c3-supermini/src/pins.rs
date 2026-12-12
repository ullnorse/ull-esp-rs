//! The ESP32-C3 SuperMini header pins (`GPIO0..=10`, `GPIO20`, `GPIO21`) as
//! type aliases.

use esp_hal::peripherals as p;

/// Free header pin `GPIO0` (`ADC1_CH0`).
pub type Gpio0Pin = p::GPIO0<'static>;
/// Free header pin `GPIO1` (`ADC1_CH1`).
pub type Gpio1Pin = p::GPIO1<'static>;
/// Default SPI2 MISO (`FSPIQ` IO MUX); strapping pin.
pub type Spi2MisoPin = p::GPIO2<'static>;
/// Free header pin `GPIO3` (`ADC1_CH3`).
pub type Gpio3Pin = p::GPIO3<'static>;
/// Default I2C0 SDA (`ADC1_CH4`).
pub type I2c0SdaPin = p::GPIO4<'static>;
/// Default I2C0 SCL.
pub type I2c0SclPin = p::GPIO5<'static>;
/// Default SPI2 SCK (`FSPICLK` IO MUX).
pub type Spi2SckPin = p::GPIO6<'static>;
/// Default SPI2 MOSI (`FSPID` IO MUX).
pub type Spi2MosiPin = p::GPIO7<'static>;
/// Onboard blue status LED, active-low (low = on); strapping pin.
pub type StatusLedPin = p::GPIO8<'static>;
/// BOOT button: low while pressed; strapping pin (low during reset enters ROM
/// download mode, so read only after boot).
pub type BootButtonPin = p::GPIO9<'static>;
/// Default SPI2 chip select (`FSPICS0` IO MUX).
pub type Spi2CsPin = p::GPIO10<'static>;
/// UART0 RX header pin (`U0RXD`).
pub type Uart0RxPin = p::GPIO20<'static>;
/// UART0 TX header pin (`U0TXD`).
pub type Uart0TxPin = p::GPIO21<'static>;
