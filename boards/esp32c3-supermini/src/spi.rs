use esp_hal::{
    Async,
    gpio::{Level, Output, OutputConfig},
    spi::master::{Config, Spi},
};

use crate::BoardError;
use crate::pins::{Spi2CsPin, Spi2MisoPin, Spi2MosiPin, Spi2SckPin};

/// SPI2 and its FSPI IO MUX bus pins (GPIO6 SCK, GPIO2 MISO, GPIO7 MOSI), not
/// yet configured. The chip select is separate: [`Spi2Cs`].
pub struct Spi2 {
    controller: esp_hal::peripherals::SPI2<'static>,
    sck: Spi2SckPin,
    miso: Spi2MisoPin,
    mosi: Spi2MosiPin,
}

impl Spi2 {
    pub(crate) fn new(
        controller: esp_hal::peripherals::SPI2<'static>,
        sck: Spi2SckPin,
        miso: Spi2MisoPin,
        mosi: Spi2MosiPin,
    ) -> Self {
        Self {
            controller,
            sck,
            miso,
            mosi,
        }
    }

    pub fn into_async(self) -> Result<Spi<'static, Async>, BoardError> {
        self.into_async_with_config(Config::default())
    }

    pub fn into_async_with_config(self, config: Config) -> Result<Spi<'static, Async>, BoardError> {
        Ok(ull_esp_platform::spi::init_spi_with_config(
            self.controller,
            self.sck,
            self.miso,
            self.mosi,
            config,
        )?)
    }
}

/// The default SPI2 chip select, GPIO10.
pub struct Spi2Cs {
    pin: Spi2CsPin,
}

impl Spi2Cs {
    pub(crate) fn new(pin: Spi2CsPin) -> Self {
        Self { pin }
    }

    /// An output driven high: the device starts deselected.
    pub fn into_output(self) -> Output<'static> {
        Output::new(self.pin, Level::High, OutputConfig::default())
    }
}
