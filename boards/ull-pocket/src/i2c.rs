use esp_hal::Async;
use esp_hal::i2c::master::{Config, I2c};
use esp_hal::time::Rate;
use ull_esp_platform::i2c::{SharedI2cBus, SharedI2cResources};

use crate::BoardError;
use crate::pins::{I2c0SclPin, I2c0SdaPin};

static SHARED_I2C0_RESOURCES: SharedI2cResources = SharedI2cResources::new();

/// The sensor bus: SHT40 0x44, BMP580 0x46, LIS2DW12 0x19, MAX17048 0x36.
/// It always runs at [`I2c0::default_config`], so there is no
/// `_with_config` variant.
pub struct I2c0 {
    controller: esp_hal::peripherals::I2C0<'static>,
    scl: I2c0SclPin,
    sda: I2c0SdaPin,
}

impl I2c0 {
    pub(crate) fn new(
        controller: esp_hal::peripherals::I2C0<'static>,
        scl: I2c0SclPin,
        sda: I2c0SdaPin,
    ) -> Self {
        Self {
            controller,
            scl,
            sda,
        }
    }

    /// 100 kHz: the board's 10k pull-ups are too slow for 400 kHz.
    pub fn default_config() -> Config {
        Config::default().with_frequency(Rate::from_khz(100))
    }

    pub fn into_async(self) -> Result<I2c<'static, Async>, BoardError> {
        Ok(ull_esp_platform::i2c::init_i2c_with_config(
            self.controller,
            self.scl,
            self.sda,
            Self::default_config(),
        )?)
    }

    /// The bus behind a mutex, for one driver per task.
    pub fn into_shared(self) -> Result<&'static SharedI2cBus, BoardError> {
        let i2c = self.into_async()?;
        Ok(SHARED_I2C0_RESOURCES.init(i2c))
    }
}
