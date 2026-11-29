use esp_hal::peripherals::FLASH;
use esp_storage::FlashStorage;

pub type FlashStorageDevice = FlashStorage<'static>;

/// Flash storage that parks the app core during writes and erases.
///
/// The ESP32 and ESP32-S3 are dual-core. Without a strategy, esp-storage refuses to write
/// (`OtherCoreRunning`) while the second core runs, because that core could be
/// executing from flash. Auto-park stops it for the duration of the operation.
#[cfg(any(feature = "esp32", feature = "esp32s3"))]
pub fn init_flash_storage(flash: FLASH<'static>) -> FlashStorageDevice {
    FlashStorage::new(flash).multicore_auto_park()
}

/// Flash storage. Single-core chips need no core parking.
#[cfg(not(any(feature = "esp32", feature = "esp32s3")))]
pub fn init_flash_storage(flash: FLASH<'static>) -> FlashStorageDevice {
    FlashStorage::new(flash)
}

/// The flash peripheral, held by a board until the app turns it into storage.
pub struct Flash {
    flash: FLASH<'static>,
}

impl Flash {
    pub fn new(flash: FLASH<'static>) -> Self {
        Self { flash }
    }

    pub fn into_storage(self) -> FlashStorageDevice {
        init_flash_storage(self.flash)
    }
}
