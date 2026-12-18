use embassy_executor::Spawner;
use ull_esp_platform::flash::FlashStorageDevice;
use ull_esp_platform::settings::{Settings, Source};
use ull_esp_platform::setup;
use ull_esp_platform::wifi::{StationNetworkConfig, WifiLink, WifiStackResources};

use crate::{BoardError, Wifi, WifiStation};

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

    /// Loads saved or built-in [`Settings`] from `flash` and joins the
    /// configured station network (spawning the 5-minute setup fallback
    /// monitor), or opens the `ull-setup-xxxx` setup portal when credentials
    /// are missing or setup mode was requested on the previous boot.
    pub async fn into_station_or_setup<const SOCKETS: usize>(
        self,
        spawner: Spawner,
        flash: FlashStorageDevice,
        built_in: Settings,
        firmware: &'static str,
        net_config: StationNetworkConfig,
        resources: &'static WifiStackResources<SOCKETS>,
    ) -> Result<(WifiLink, &'static Settings, Source, FlashStorageDevice), BoardError> {
        Ok(setup::start_station_or_setup(
            spawner,
            self.peripheral,
            flash,
            built_in,
            firmware,
            net_config,
            resources,
        )
        .await?)
    }
}

impl WifiStation {
    /// Reboots into setup mode after 5 minutes without Wi-Fi. The board has
    /// no free button (GPIO0 is the camera clock), so this is the only way
    /// in besides empty settings.
    pub fn watch_for_setup(&self, spawner: Spawner) -> Result<(), BoardError> {
        spawner.spawn(
            setup::fallback_task(self.stack())
                .map_err(|_| BoardError::TaskSpawn("setup fallback"))?,
        );
        Ok(())
    }
}
