use embassy_executor::Spawner;
use embassy_net::Stack;
use ull_esp_platform::config::WifiConfig;
use ull_esp_platform::wifi::{
    AccessPointNetwork, StationNetworkConfig, WifiLink, WifiStackResources,
};

use crate::BoardError;

/// Sockets reserved by [`Wifi::into_station`]: DHCP plus two TCP
/// connections. Apps that need more pass their own `WifiStackResources` to
/// [`Wifi::into_station_with`].
pub const DEFAULT_WIFI_SOCKETS: usize = 3;

static DEFAULT_WIFI_STACK_RESOURCES: WifiStackResources<DEFAULT_WIFI_SOCKETS> =
    WifiStackResources::new();

/// The Wi-Fi radio, not yet started: a station ([`Wifi::into_station`]), the
/// board's own network ([`Wifi::into_access_point`] /
/// [`Wifi::into_access_point_link`]) or setup mode ([`Wifi::run_setup`] /
/// [`Wifi::into_station_or_setup`]).
pub struct Wifi {
    pub(crate) peripheral: esp_hal::peripherals::WIFI<'static>,
}

#[derive(Copy, Clone)]
pub struct WifiStation {
    stack: Stack<'static>,
}

impl WifiStation {
    pub fn stack(&self) -> Stack<'static> {
        self.stack
    }

    pub fn link(&self) -> WifiLink {
        WifiLink::station(self.stack)
    }
}

impl From<WifiStation> for WifiLink {
    fn from(station: WifiStation) -> Self {
        station.link()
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
        let link = self.into_station_link_with(spawner, config, net_config, resources)?;
        Ok(WifiStation {
            stack: link.stack(),
        })
    }

    /// Like [`Wifi::into_station_with`], returning a mode-aware [`WifiLink`].
    pub fn into_station_link_with<const SOCKETS: usize>(
        self,
        spawner: Spawner,
        config: &WifiConfig<'_>,
        net_config: StationNetworkConfig,
        resources: &'static WifiStackResources<SOCKETS>,
    ) -> Result<WifiLink, BoardError> {
        Ok(ull_esp_platform::wifi::start_station_link(
            spawner,
            self.peripheral,
            config,
            net_config,
            resources,
        )?)
    }

    /// The board's own WPA2 network with a DHCP server. DHCP takes one of
    /// `SOCKETS`. See [`ull_esp_platform::wifi::start_access_point`].
    ///
    /// # Errors
    ///
    /// A name or password WPA2 does not allow, or a radio error.
    pub fn into_access_point<const SOCKETS: usize>(
        self,
        spawner: Spawner,
        config: &WifiConfig<'_>,
        network: AccessPointNetwork,
        resources: &'static WifiStackResources<SOCKETS>,
    ) -> Result<Stack<'static>, BoardError> {
        Ok(self
            .into_access_point_link(spawner, config, network, resources)?
            .stack())
    }

    /// Like [`Wifi::into_access_point`], returning a mode-aware [`WifiLink`].
    pub fn into_access_point_link<const SOCKETS: usize>(
        self,
        spawner: Spawner,
        config: &WifiConfig<'_>,
        network: AccessPointNetwork,
        resources: &'static WifiStackResources<SOCKETS>,
    ) -> Result<WifiLink, BoardError> {
        Ok(ull_esp_platform::wifi::start_access_point_link(
            spawner,
            self.peripheral,
            config,
            network,
            resources,
        )?)
    }
}
