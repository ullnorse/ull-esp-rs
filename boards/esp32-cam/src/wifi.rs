use embassy_executor::Spawner;
use embassy_net::Stack;
use ull_esp_platform::config::WifiConfig;
use ull_esp_platform::wifi::{StationNetworkConfig, WifiStackResources};

use crate::BoardError;

/// Sockets reserved by [`Wifi::into_station`]: DHCP plus two TCP
/// connections. Apps that need more pass their own `WifiStackResources` to
/// [`Wifi::into_station_with`].
pub const DEFAULT_WIFI_SOCKETS: usize = 3;

static DEFAULT_WIFI_STACK_RESOURCES: WifiStackResources<DEFAULT_WIFI_SOCKETS> =
    WifiStackResources::new();

/// The Wi-Fi radio, not yet started: a station ([`Wifi::into_station`]) or
/// setup mode ([`Wifi::run_setup`]).
pub struct Wifi {
    pub(crate) peripheral: esp_hal::peripherals::WIFI<'static>,
}

pub struct WifiStation {
    stack: Stack<'static>,
}

impl WifiStation {
    pub fn stack(&self) -> Stack<'static> {
        self.stack
    }
}

impl Wifi {
    /// Wi-Fi station with DHCP and [`DEFAULT_WIFI_SOCKETS`] sockets.
    pub fn into_station(
        self,
        spawner: Spawner,
        config: &WifiConfig<'_>,
    ) -> Result<WifiStation, BoardError> {
        self.into_station_with(
            spawner,
            config,
            StationNetworkConfig::default(),
            &DEFAULT_WIFI_STACK_RESOURCES,
        )
    }

    /// Wi-Fi station with an explicit network config and socket count:
    ///
    /// ```ignore
    /// static RESOURCES: WifiStackResources<6> = WifiStackResources::new();
    /// board.wifi.into_station_with(spawner, &config, StationNetworkConfig::dhcpv4(), &RESOURCES)?;
    /// ```
    pub fn into_station_with<const SOCKETS: usize>(
        self,
        spawner: Spawner,
        config: &WifiConfig<'_>,
        net_config: StationNetworkConfig,
        resources: &'static WifiStackResources<SOCKETS>,
    ) -> Result<WifiStation, BoardError> {
        let stack = ull_esp_platform::wifi::start_station(
            spawner,
            self.peripheral,
            config,
            net_config,
            resources,
        )?;
        Ok(WifiStation { stack })
    }
}
