//! The board's pin map as types: one alias per pin the board wires to
//! something. See the crate docs for the table and the pins to avoid.

use esp_hal::gpio::AnyPin;
use esp_hal::peripherals as p;

/// BOOT button, low while pressed; strapping pin.
pub type BootButtonPin = p::GPIO0<'static>;
pub type I2c0SdaPin = p::GPIO8<'static>;
pub type I2c0SclPin = p::GPIO9<'static>;
pub type Spi2CsPin = p::GPIO10<'static>;
pub type Spi2MosiPin = p::GPIO11<'static>;
pub type Spi2SckPin = p::GPIO12<'static>;
pub type Spi2MisoPin = p::GPIO13<'static>;
/// Addressable RGB LED data line, GPIO [`RGB_LED_GPIO`].
pub type RgbLedPin = AnyPin<'static>;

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
        $crate::pins::__degrade($peripherals.GPIO48)
    };
}

#[doc(hidden)]
#[macro_export]
#[cfg(feature = "rgb-led-gpio38")]
macro_rules! __rgb_led_pin {
    ($peripherals:ident) => {
        $crate::pins::__degrade($peripherals.GPIO38)
    };
}

#[doc(hidden)]
pub fn __degrade(pin: impl esp_hal::gpio::Pin + 'static) -> AnyPin<'static> {
    pin.degrade()
}
