use core::sync::atomic::{AtomicI32, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{
    Config as NetConfig, Ipv4Address, Ipv4Cidr, Stack, StackResources, StaticConfigV4,
};
use embassy_time::{Duration, Timer};
use esp_hal::peripherals::WIFI;
use esp_radio::wifi::ap::{AccessPointConfig, EventInfo};
use esp_radio::wifi::{Config as WifiConfiguration, Interface as WifiDevice, WifiController};
use static_cell::StaticCell;
use ull_esp_core::setup::dhcp;
pub use ull_esp_core::setup::dhcp::Gateway;

use crate::config::{WifiConfig, access_point_configuration, station_wifi_configuration};
use crate::error::EspError;

pub type WifiRunner = embassy_net::Runner<'static, WifiDevice>;

pub struct StationNetworkConfig {
    stack: NetConfig,
}

pub struct WifiStackParts {
    pub controller: WifiController<'static>,
    pub stack: Stack<'static>,
    pub runner: WifiRunner,
}

pub struct WifiStackResources<const SOCKETS: usize> {
    stack: StaticCell<StackResources<SOCKETS>>,
}

impl<const SOCKETS: usize> WifiStackResources<SOCKETS> {
    pub const fn new() -> Self {
        Self {
            stack: StaticCell::new(),
        }
    }
}

impl<const SOCKETS: usize> Default for WifiStackResources<SOCKETS> {
    fn default() -> Self {
        Self::new()
    }
}

impl StationNetworkConfig {
    pub fn new(stack: NetConfig) -> Self {
        Self { stack }
    }

    pub fn dhcpv4() -> Self {
        Self::new(NetConfig::dhcpv4(Default::default()))
    }

    pub fn ipv4_static(config: StaticConfigV4) -> Self {
        Self::new(NetConfig::ipv4_static(config))
    }
}

impl Default for StationNetworkConfig {
    fn default() -> Self {
        Self::dhcpv4()
    }
}

pub fn init_station<const SOCKETS: usize>(
    wifi: WIFI<'static>,
    seed: u64,
    resources: &'static WifiStackResources<SOCKETS>,
    config: StationNetworkConfig,
) -> Result<WifiStackParts, EspError> {
    let controller = WifiController::new(wifi, Default::default())?;
    let (stack, runner) = embassy_net::new(
        WifiDevice::station(),
        config.stack,
        resources.stack.init(StackResources::new()),
        seed,
    );

    Ok(WifiStackParts {
        controller,
        stack,
        runner,
    })
}

pub fn init_station_dhcp<const SOCKETS: usize>(
    wifi: WIFI<'static>,
    seed: u64,
    resources: &'static WifiStackResources<SOCKETS>,
) -> Result<WifiStackParts, EspError> {
    init_station(wifi, seed, resources, StationNetworkConfig::default())
}

/// Starts a Wi-Fi station: configures the radio, spawns the connection and
/// network tasks, and returns the stack. It connects in the background and
/// reconnects after every drop.
pub fn start_station<const SOCKETS: usize>(
    spawner: Spawner,
    wifi: WIFI<'static>,
    config: &WifiConfig<'_>,
    net_config: StationNetworkConfig,
    resources: &'static WifiStackResources<SOCKETS>,
) -> Result<Stack<'static>, EspError> {
    let mut parts = init_station(wifi, random_seed(), resources, net_config)?;
    configure(&mut parts.controller, config)?;
    spawner.spawn(connection_task(parts.controller).map_err(|_| EspError::TaskSpawn("wifi"))?);
    spawner.spawn(runner_task(parts.runner).map_err(|_| EspError::TaskSpawn("net"))?);
    Ok(parts.stack)
}

/// The board's side of its own network.
#[derive(Debug, Copy, Clone)]
pub struct AccessPointNetwork {
    /// The board's address, ending in `.1`; the network is its /24.
    pub ip: Ipv4Address,
    /// What DHCP tells clients about reaching other networks.
    pub gateway: Gateway,
    /// The 2.4 GHz channel, 1 to 11 in every country.
    pub channel: u8,
}

/// Opens a WPA2 network named and protected by `config`, with the board at a
/// fixed address and a DHCP server, and returns the stack. Takes one of the
/// `SOCKETS` for DHCP. Clients joining and leaving are logged.
///
/// There is no DNS server. The signal strength of a client is not available:
/// esp-radio 1.0.0-rc.0 reports only a client's MAC address and association
/// ID, and [`rssi_dbm`] stays `None`.
///
/// # Errors
///
/// [`EspError::Wifi`] for an empty or over-long name, a password outside
/// WPA2's 8 to 63 characters, or a radio error.
pub fn start_access_point<const SOCKETS: usize>(
    spawner: Spawner,
    wifi: WIFI<'static>,
    config: &WifiConfig<'_>,
    network: AccessPointNetwork,
    resources: &'static WifiStackResources<SOCKETS>,
) -> Result<Stack<'static>, EspError> {
    let config = access_point_configuration(config)?;
    let mut controller = WifiController::new(wifi, Default::default())?;
    let stack = open_access_point(
        spawner,
        &mut controller,
        config,
        network,
        resources,
        random_seed(),
    )?;
    spawner.spawn(clients_task(controller).map_err(|_| EspError::TaskSpawn("wifi"))?);
    Ok(stack)
}

/// The part setup mode and [`start_access_point`] share: the radio in
/// access-point mode, the stack at a fixed address, and DHCP. The caller
/// keeps `controller`: dropping it stops the radio.
pub(crate) fn open_access_point<const SOCKETS: usize>(
    spawner: Spawner,
    controller: &mut WifiController<'static>,
    config: AccessPointConfig,
    network: AccessPointNetwork,
    resources: &'static WifiStackResources<SOCKETS>,
    seed: u64,
) -> Result<Stack<'static>, EspError> {
    controller.set_config(&WifiConfiguration::AccessPoint(
        config
            .with_channel(network.channel)
            .with_max_connections(MAX_CLIENTS),
    ))?;
    let (stack, runner) = embassy_net::new(
        WifiDevice::access_point(),
        NetConfig::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(network.ip, 24),
            gateway: Some(network.ip),
            dns_servers: Default::default(),
        }),
        resources.stack.init(StackResources::new()),
        seed,
    );
    spawner.spawn(runner_task(runner).map_err(|_| EspError::TaskSpawn("net"))?);
    spawner.spawn(dhcp_task(stack, network).map_err(|_| EspError::TaskSpawn("dhcp"))?);
    Ok(stack)
}

/// Clients that can be joined at once.
const MAX_CLIENTS: u16 = 4;

/// Logs clients coming and going, and keeps the controller: dropping it
/// stops the radio.
#[embassy_executor::task]
async fn clients_task(controller: WifiController<'static>) {
    loop {
        match controller
            .wait_for_access_point_connected_event_async()
            .await
        {
            Ok(EventInfo::Connected(client)) => {
                log::info!("wifi: client {} joined", client.aid);
            }
            Ok(EventInfo::Disconnected(client)) => {
                log::info!("wifi: client {} left: {:?}", client.aid, client.reason);
            }
            Err(err) => {
                log::warn!("wifi: waiting for clients failed: {err:?}");
                Timer::after(Duration::from_secs(2)).await;
            }
        }
    }
}

#[embassy_executor::task]
async fn dhcp_task(stack: Stack<'static>, network: AccessPointNetwork) {
    let mut rx_meta = [PacketMetadata::EMPTY; 4];
    let mut tx_meta = [PacketMetadata::EMPTY; 4];
    let mut rx = [0u8; 2 * dhcp::PACKET_MAX];
    let mut tx = [0u8; 2 * dhcp::PACKET_MAX];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    if let Err(err) = socket.bind(dhcp::SERVER_PORT) {
        log::error!("dhcp: bind failed: {err:?}");
        return;
    }
    let mut server = dhcp::DhcpServer::with_gateway(network.ip, network.gateway);
    let mut request = [0u8; dhcp::PACKET_MAX];
    let mut reply = [0u8; dhcp::PACKET_MAX];
    loop {
        let Ok((len, _)) = socket.recv_from(&mut request).await else {
            continue;
        };
        if let Some(reply_len) = server.handle(&request[..len], &mut reply) {
            let to = (Ipv4Address::BROADCAST, dhcp::CLIENT_PORT);
            if let Err(err) = socket.send_to(&reply[..reply_len], to).await {
                log::warn!("dhcp: reply failed: {err:?}");
            }
        }
    }
}

/// A random seed for the network stack, from the hardware RNG.
pub fn random_seed() -> u64 {
    let rng = esp_hal::rng::Rng::new();
    (u64::from(rng.random()) << 32) | u64::from(rng.random())
}

pub fn configure(
    controller: &mut WifiController<'static>,
    config: &WifiConfig<'_>,
) -> Result<(), EspError> {
    let config = station_wifi_configuration(config)?;
    controller.set_config(&config)?;
    Ok(())
}

/// Last RSSI of the station link in dBm; 0 while unknown or disconnected.
static RSSI_DBM: AtomicI32 = AtomicI32::new(0);
const RSSI_SAMPLE_PERIOD: Duration = Duration::from_secs(10);

/// Signal strength of the current Wi-Fi link, sampled by [`connection_task`].
pub fn rssi_dbm() -> Option<i32> {
    match RSSI_DBM.load(Ordering::Relaxed) {
        0 => None,
        rssi => Some(rssi),
    }
}

fn sample_rssi(controller: &WifiController<'static>) {
    RSSI_DBM.store(controller.rssi().unwrap_or(0), Ordering::Relaxed);
}

#[embassy_executor::task]
pub async fn connection_task(mut controller: WifiController<'static>) {
    loop {
        match controller.connect_async().await {
            Ok(_) => {
                log::info!("wifi connected");
                sample_rssi(&controller);
                loop {
                    let disconnect = controller.wait_for_disconnect_async();
                    match select(disconnect, Timer::after(RSSI_SAMPLE_PERIOD)).await {
                        Either::First(Ok(_)) => log::warn!("wifi disconnected"),
                        Either::First(Err(err)) => {
                            log::warn!("wifi disconnect wait failed: {err:?}");
                            Timer::after(Duration::from_secs(2)).await;
                        }
                        Either::Second(()) => {
                            sample_rssi(&controller);
                            continue;
                        }
                    }
                    break;
                }
                RSSI_DBM.store(0, Ordering::Relaxed);
            }
            Err(err) => {
                log::warn!("wifi connect failed: {err:?}");
                Timer::after(Duration::from_secs(5)).await;
            }
        }
    }
}

#[embassy_executor::task]
pub async fn runner_task(mut runner: WifiRunner) {
    runner.run().await;
}
