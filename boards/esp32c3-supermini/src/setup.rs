use embassy_executor::Spawner;
use ull_esp_platform::flash::FlashStorageDevice;
use ull_esp_platform::settings::Settings;
use ull_esp_platform::setup;

use crate::{BoardError, BootButton, Wifi, WifiStation};

impl Wifi {
    /// Runs setup mode (see `ull_esp_platform::setup`) until it reboots:
    /// the board opens the `ull-setup-xxxx` network with a settings page.
    pub async fn run_setup(
        self,
        spawner: Spawner,
        flash: FlashStorageDevice,
        current: &'static Settings,
        firmware: &'static str,
    ) -> Result<core::convert::Infallible, BoardError> {
        setup::run(
            spawner,
            self.peripheral,
            flash,
            current,
            firmware,
            ull_esp_platform::wifi::random_seed(),
        )
        .await
    }
}

impl BootButton {
    /// Holding the button for 3 seconds reboots into setup mode.
    pub fn watch_for_setup(self, spawner: Spawner) -> Result<(), BoardError> {
        spawner.spawn(
            setup::button_task(self.into_input())
                .map_err(|_| BoardError::TaskSpawn("setup button"))?,
        );
        Ok(())
    }
}

impl WifiStation {
    /// Reboots into setup mode after 5 minutes without Wi-Fi.
    pub fn watch_for_setup(&self, spawner: Spawner) -> Result<(), BoardError> {
        spawner.spawn(
            setup::fallback_task(self.stack())
                .map_err(|_| BoardError::TaskSpawn("setup fallback"))?,
        );
        Ok(())
    }
}
