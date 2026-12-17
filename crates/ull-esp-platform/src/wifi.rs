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
use esp_radio::wifi::{
    Bandwidth, Config as WifiConfiguration, ControllerConfig, Interface as WifiDevice,
    WifiController, WifiError,
};
use static_cell::StaticCell;
use ull_esp_core::setup::dhcp;
pub use ull_esp_core::setup::dhcp::Gateway;

use crate::config::{WifiConfig, access_point_configuration, station_wifi_configuration};
use crate::error::EspError;

pub type WifiRunner = embassy_net::Runner<'static, WifiDevice>;

pub struct StationNetworkConfig {
    stack: NetConfig,
    max_tx_power_qdbm: Option<i8>,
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
        Self {
            stack,
            max_tx_power_qdbm: None,
        }
    }

    pub fn dhcpv4() -> Self {
        Self::new(NetConfig::dhcpv4(Default::default()))
    }

    pub fn ipv4_static(config: StaticConfigV4) -> Self {
        Self::new(NetConfig::ipv4_static(config))
    }

    /// Caps transmit power in 0.25 dBm steps (`8..=84`, i.e. 2..=21 dBm).
    ///
    /// Radio PHY tuning (`HT20` bandwidth and `max_tx_power_qdbm`) is applied
    /// by [`start_station`] (or [`tune_station`]) after [`configure`] sets the
    /// station configuration; [`init_station`] alone does not apply it.
    pub fn with_max_tx_power_qdbm(mut self, qdbm: i8) -> Self {
        self.max_tx_power_qdbm = Some(qdbm);
        self
    }
}

impl Default for StationNetworkConfig {
    fn default() -> Self {
        Self::dhcpv4()
    }
}

/// Creates the Wi-Fi station controller and network stack without starting
/// or configuring the radio.
///
/// `config.max_tx_power_qdbm` and `HT20` bandwidth tuning are **not** applied
/// here because `esp-radio` requires a station configuration first.
/// [`start_station`] applies them automatically after [`configure`]; callers
/// using [`init_station`] + [`configure`] directly can call [`tune_station`].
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
    let max_tx_power_qdbm = net_config.max_tx_power_qdbm;
    let mut parts = init_station(wifi, random_seed(), resources, net_config)?;
    configure(&mut parts.controller, config)?;
    tune_station(&mut parts.controller, max_tx_power_qdbm)?;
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
    /// Optional transmit power cap in 0.25 dBm steps (`8..=84`, i.e. 2..=21 dBm).
    pub max_tx_power_qdbm: Option<i8>,
}

impl AccessPointNetwork {
    pub const fn new(ip: Ipv4Address, gateway: Gateway, channel: u8) -> Self {
        Self {
            ip,
            gateway,
            channel,
            max_tx_power_qdbm: None,
        }
    }

    /// Caps transmit power in 0.25 dBm steps (`8..=84`, i.e. 2..=21 dBm).
    pub const fn with_max_tx_power_qdbm(mut self, qdbm: i8) -> Self {
        self.max_tx_power_qdbm = Some(qdbm);
        self
    }
}

/// Opens a WPA2 network named and protected by `config`, with the board at a
/// fixed address and a DHCP server, and returns the stack. Takes one of the
/// `SOCKETS` for DHCP. Clients joining and leaving are logged.
///
/// There is no DNS server. [`access_point_rssi_dbm`] reports the signal
/// strength of joined clients; [`rssi_dbm`] is for a station link and stays
/// `None`.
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
    let config = prepare_access_point_config(access_point_configuration(config)?, network);
    let controller_config =
        ControllerConfig::default().with_initial_config(WifiConfiguration::AccessPoint(config));
    let mut controller = WifiController::new(wifi, controller_config)?;
    tune_radio(&mut controller, true, network.max_tx_power_qdbm)?;
    let stack = start_access_point_stack(spawner, network, resources, random_seed())?;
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
        prepare_access_point_config(config, network),
    ))?;
    tune_radio(controller, true, network.max_tx_power_qdbm)?;
    start_access_point_stack(spawner, network, resources, seed)
}

fn prepare_access_point_config(
    config: AccessPointConfig,
    network: AccessPointNetwork,
) -> AccessPointConfig {
    config
        .with_channel(network.channel)
        .with_max_connections(MAX_CLIENTS)
        .with_dtim_period(1)
}

fn start_access_point_stack<const SOCKETS: usize>(
    spawner: Spawner,
    network: AccessPointNetwork,
    resources: &'static WifiStackResources<SOCKETS>,
    seed: u64,
) -> Result<Stack<'static>, EspError> {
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

/// Locks station 2.4 GHz bandwidth to 20 MHz (`HT20`) and applies an optional
/// transmit power cap in 0.25 dBm steps (`8..=84`). Call after [`configure`].
pub fn tune_station(
    controller: &mut WifiController<'static>,
    max_tx_power_qdbm: Option<i8>,
) -> Result<(), EspError> {
    tune_radio(controller, false, max_tx_power_qdbm)
}

/// Locks 2.4 GHz to 20 MHz (`HT20`) and applies an optional transmit power cap.
fn tune_radio(
    controller: &mut WifiController<'static>,
    access_point: bool,
    max_tx_power_qdbm: Option<i8>,
) -> Result<(), EspError> {
    match controller.bandwidths() {
        Ok(bw) => controller.set_bandwidths(bw.with_2_4(Bandwidth::_20MHz))?,
        Err(WifiError::Other) => sys::set_20mhz_bandwidth(access_point)?,
        Err(err) => return Err(err.into()),
    }
    if let Some(qdbm) = max_tx_power_qdbm {
        controller.set_max_tx_power(qdbm)?;
    }
    Ok(())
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

/// Signal strength in dBm of the weakest client joined to the board's access
/// point, or `None` when no client is associated or the radio has not measured
/// a non-zero RSSI yet.
pub fn access_point_rssi_dbm() -> Option<i8> {
    sys::access_point_rssi_dbm()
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

#[allow(unsafe_code)]
mod sys {
    use core::ffi::{c_int, c_uint};

    use esp_radio::wifi::WifiError;

    const WIFI_IF_STA: c_uint = 0;
    const WIFI_IF_AP: c_uint = 1;
    const WIFI_BW20: c_uint = 1;

    /// Matches `ESP_WIFI_MAX_CONN_NUM` in `esp-wifi-sys-*` (`15` on ESP32/S3,
    /// `10` on C3/C6).
    #[cfg(any(feature = "esp32", feature = "esp32s3"))]
    const MAX_STA_LIST: usize = 15;
    #[cfg(any(feature = "esp32c3", feature = "esp32c6"))]
    const MAX_STA_LIST: usize = 10;
    #[cfg(not(any(
        feature = "esp32",
        feature = "esp32s3",
        feature = "esp32c3",
        feature = "esp32c6"
    )))]
    compile_error!(
        "MAX_STA_LIST must match ESP_WIFI_MAX_CONN_NUM for the selected ESP chip feature"
    );

    #[repr(C, align(4))]
    #[derive(Copy, Clone)]
    struct WifiStaInfo {
        mac: [u8; 6],
        rssi: i8,
        _pad: u8,
        _flags: u32,
    }

    impl WifiStaInfo {
        const ZERO: Self = Self {
            mac: [0; 6],
            rssi: 0,
            _pad: 0,
            _flags: 0,
        };
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct WifiStaList {
        sta: [WifiStaInfo; MAX_STA_LIST],
        num: c_int,
    }

    #[repr(C)]
    struct WifiBandwidths {
        ghz_2g: c_uint,
        ghz_5g: c_uint,
    }

    unsafe extern "C" {
        fn esp_wifi_ap_get_sta_list(sta: *mut WifiStaList) -> c_int;
        fn esp_wifi_set_bandwidths(ifx: c_uint, bw: *mut WifiBandwidths) -> c_int;
    }

    pub(super) fn set_20mhz_bandwidth(access_point: bool) -> Result<(), WifiError> {
        let ifx = if access_point {
            WIFI_IF_AP
        } else {
            WIFI_IF_STA
        };
        let mut bw = WifiBandwidths {
            ghz_2g: WIFI_BW20,
            ghz_5g: 0,
        };
        let rc = unsafe { esp_wifi_set_bandwidths(ifx, &raw mut bw) };
        if rc == 0 {
            Ok(())
        } else {
            Err(WifiError::Other)
        }
    }

    pub(super) fn access_point_rssi_dbm() -> Option<i8> {
        let mut list = WifiStaList {
            sta: [WifiStaInfo::ZERO; MAX_STA_LIST],
            num: 0,
        };
        let rc = unsafe { esp_wifi_ap_get_sta_list(&raw mut list) };
        if rc != 0 {
            return None;
        }
        let count = usize::try_from(list.num).ok()?.min(MAX_STA_LIST);
        if count == 0 {
            return None;
        }
        list.sta[..count]
            .iter()
            .map(|sta| sta.rssi)
            .filter(|&rssi| rssi != 0)
            .min()
    }
}
