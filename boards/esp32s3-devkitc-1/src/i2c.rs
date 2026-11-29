use esp_hal::{
    Async,
    i2c::master::{Config, I2c},
    time::Rate,
};

use crate::{Board, BoardError};

static SHARED_I2C0_RESOURCES: ull_esp_platform::i2c::SharedI2cResources =
    ull_esp_platform::i2c::SharedI2cResources::new();

pub(crate) struct I2c0Parts {
    pub(crate) controller: esp_hal::peripherals::I2C0<'static>,
    pub(crate) scl: esp_hal::peripherals::GPIO9<'static>,
    pub(crate) sda: esp_hal::peripherals::GPIO8<'static>,
}

impl Board {
    /// The default I2C0 config: 400 kHz fast mode. The DevKitC-1 has no I2C
    /// pull-ups on GPIO8/9, so this relies on the pull-ups of the module on
    /// the bus. Use `take_i2c0_with_config` for 100 kHz parts or long wires.
    pub fn i2c0_default_config() -> Config {
        Config::default().with_frequency(Rate::from_khz(400))
    }

    pub fn take_i2c0(&mut self) -> Result<I2c<'static, Async>, BoardError> {
        self.take_i2c0_with_config(Self::i2c0_default_config())
    }

    pub fn take_i2c0_with_config(
        &mut self,
        config: Config,
    ) -> Result<I2c<'static, Async>, BoardError> {
        let parts = self.i2c0.take().ok_or(BoardError::AlreadyTaken("i2c0"))?;
        Ok(ull_esp_platform::i2c::init_i2c_with_config(
            parts.controller,
            parts.scl,
            parts.sda,
            config,
        )?)
    }

    pub fn take_i2c0_shared(
        &mut self,
    ) -> Result<&'static ull_esp_platform::i2c::SharedI2cBus, BoardError> {
        self.take_i2c0_shared_with_config(Self::i2c0_default_config())
    }

    pub fn take_i2c0_shared_with_config(
        &mut self,
        config: Config,
    ) -> Result<&'static ull_esp_platform::i2c::SharedI2cBus, BoardError> {
        let i2c = self.take_i2c0_with_config(config)?;
        Ok(SHARED_I2C0_RESOURCES.init(i2c))
    }
}
