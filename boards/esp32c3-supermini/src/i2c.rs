use esp_hal::{
    Async,
    i2c::master::{Config, I2c},
    time::Rate,
};
use ull_esp_platform::i2c::{SharedI2cBus, SharedI2cResources};

use crate::BoardError;
use crate::pins::{I2c0SclPin, I2c0SdaPin};

static SHARED_I2C0_RESOURCES: SharedI2cResources = SharedI2cResources::new();

/// I2C0 and its pins (GPIO4 SDA, GPIO5 SCL), not yet configured.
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

    /// 400 kHz fast mode. The C3 SuperMini has no I2C pull-ups of its own; this
    /// relies on the usual 4.7-10 kOhm pull-ups on breakout modules. Use
    /// [`I2c0::into_async_with_config`] for 100 kHz parts or long wires.
    pub fn default_config() -> Config {
        Config::default().with_frequency(Rate::from_khz(400))
    }

    pub fn into_async(self) -> Result<I2c<'static, Async>, BoardError> {
        self.into_async_with_config(Self::default_config())
    }

    pub fn into_async_with_config(self, config: Config) -> Result<I2c<'static, Async>, BoardError> {
        Ok(ull_esp_platform::i2c::init_i2c_with_config(
            self.controller,
            self.scl,
            self.sda,
            config,
        )?)
    }

    /// The bus behind a mutex, for one driver per task.
    pub fn into_shared(self) -> Result<&'static SharedI2cBus, BoardError> {
        self.into_shared_with_config(Self::default_config())
    }

    pub fn into_shared_with_config(
        self,
        config: Config,
    ) -> Result<&'static SharedI2cBus, BoardError> {
        let i2c = self.into_async_with_config(config)?;
        Ok(SHARED_I2C0_RESOURCES.init(i2c))
    }
}
