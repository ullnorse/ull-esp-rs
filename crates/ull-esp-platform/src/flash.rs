use esp_hal::Blocking;
use esp_hal::flash::{Config, ConfigError, Flash as HalFlash};
use esp_hal::peripherals::FLASH;

pub type FlashStorageDevice = HalFlash<'static, Blocking>;

/// Initializes internal SPI flash storage.
///
/// On dual-core chips (ESP32, ESP32-S3), [`Config::default`] automatically
/// parks the other core during flash operations so it cannot fetch from flash
/// while caches are suspended.
pub fn init_flash_storage(flash: FLASH<'static>) -> Result<FlashStorageDevice, ConfigError> {
    init_flash_storage_with_config(flash, Config::default())
}

pub fn init_flash_storage_with_config(
    flash: FLASH<'static>,
    config: Config,
) -> Result<FlashStorageDevice, ConfigError> {
    HalFlash::new(flash, config)
}

/// The flash peripheral, held by a board until the app turns it into storage.
pub struct Flash {
    flash: FLASH<'static>,
}

impl Flash {
    pub fn new(flash: FLASH<'static>) -> Self {
        Self { flash }
    }

    pub fn into_storage(self) -> Result<FlashStorageDevice, ConfigError> {
        init_flash_storage(self.flash)
    }

    pub fn into_storage_with_config(
        self,
        config: Config,
    ) -> Result<FlashStorageDevice, ConfigError> {
        init_flash_storage_with_config(self.flash, config)
    }
}
