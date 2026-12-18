use core::sync::atomic::{AtomicI32, AtomicU8, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{
    Config as NetConfig, Ipv4Address, Ipv4Cidr, Stack, StackResources, StaticConfigV4,
};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, Timer, with_timeout};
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
use crate::watchdog::Pulse;

pub type WifiRunner = embassy_net::Runner<'static, WifiDevice>;

/// Progress pulse of the active Wi-Fi supervisor task ([`connection_task`] in
/// station mode or [`clients_task`] in access-point mode).
pub static PULSE: Pulse = Pulse::new("wifi");

/// Progress pulse of the SoftAP DHCP server task ([`dhcp_task`]).
pub static DHCP_PULSE: Pulse = Pulse::new("dhcp");

/// Maximum idle sleep before Wi-Fi / DHCP tasks wake to beat their pulses
/// (`<= HARDWARE_TIMEOUT / 2`).
const PULSE_STEP: Duration = Duration::from_secs(4);
/// Deadline promised on each normal Wi-Fi / DHCP heartbeat.
const PULSE_BUDGET: Duration = Duration::from_secs(15);
/// Deadline promised across `controller.connect_async()`, which scans channels
/// and completes WPA2 association before returning.
const CONNECT_PULSE_BUDGET: Duration = Duration::from_secs(30);
/// SoftAP station inactivity timeout in seconds (`10` is ESP-IDF's minimum
/// valid AP value; `< 10` returns `ESP_ERR_INVALID_ARG`).
const AP_INACTIVE_TIME_SECS: u16 = 10;

/// Bounded exponential backoff schedule between station reconnect attempts.
const RECONNECT_BACKOFFS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

const AP_STATE_WATCHERS: usize = 16;

/// Operating mode of a started [`WifiLink`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum WifiMode {
    AccessPoint,
    Station,
}

/// Live SoftAP association state tracked from `esp-radio` AP station events.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub struct ApState {
    pub associated_clients: u8,
    pub disconnect_epoch: u32,
    pub zero_epoch: u32,
}

/// Copyable handle to a started Wi-Fi network stack and its mode-aware link
/// queries.
#[derive(Copy, Clone)]
pub struct WifiLink {
    stack: Stack<'static>,
    mode: WifiMode,
}

impl WifiLink {
    pub const fn new(stack: Stack<'static>, mode: WifiMode) -> Self {
        Self { stack, mode }
    }

    pub const fn access_point(stack: Stack<'static>) -> Self {
        Self::new(stack, WifiMode::AccessPoint)
    }

    pub const fn station(stack: Stack<'static>) -> Self {
        Self::new(stack, WifiMode::Station)
    }

    pub const fn stack(self) -> Stack<'static> {
        self.stack
    }

    pub const fn mode(self) -> WifiMode {
        self.mode
    }

    /// Current link RSSI in dBm: weakest associated client in
    /// [`WifiMode::AccessPoint`], or the router RSSI in [`WifiMode::Station`].
    pub fn rssi_dbm(self) -> Option<i8> {
        match self.mode {
            WifiMode::AccessPoint => access_point_rssi_dbm(),
            WifiMode::Station => rssi_dbm().and_then(|dbm| i8::try_from(dbm).ok()),
        }
    }

    /// Current SoftAP association state in [`WifiMode::AccessPoint`], or `None`
    /// in [`WifiMode::Station`].
    pub fn ap_state(self) -> Option<ApState> {
        match self.mode {
            WifiMode::AccessPoint => Some(ap_state()),
            WifiMode::Station => None,
        }
    }

    /// Waits until the radio link has no peer:
    ///
    /// - In [`WifiMode::AccessPoint`], waits until an AP station-disconnect
    ///   event transitions `associated_clients` to `0` (`zero_epoch` changes
    ///   from its value when this method was called, so it never fires
    ///   spuriously on startup before any client has connected and never misses
    ///   coalesced rapid `1 -> 0 -> 1` SoftAP reconnects).
    /// - In [`WifiMode::Station`], waits until `!stack.is_link_up()`.
    pub fn wait_disconnect_to_zero(self) -> impl Future<Output = ()> {
        let initial_zero_epoch = match self.mode {
            WifiMode::AccessPoint => ap_state().zero_epoch,
            WifiMode::Station => 0,
        };
        async move {
            match self.mode {
                WifiMode::AccessPoint => {
                    let disconnected_to_zero =
                        |state: &ApState| state.zero_epoch != initial_zero_epoch;
                    if let Some(mut rx) = AP_STATE.receiver() {
                        rx.get_and(disconnected_to_zero).await;
                    } else {
                        while !disconnected_to_zero(&ap_state()) {
                            Timer::after(Duration::from_millis(100)).await;
                        }
                    }
                }
                WifiMode::Station => {
                    self.stack.wait_link_down().await;
                }
            }
        }
    }
}

/// Wi-Fi driver buffer profile for [`ControllerConfig`].
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub enum WifiMemoryProfile {
    /// `esp-radio` default buffer counts (`10` static RX, `32` dynamic RX,
    /// `32` dynamic TX).
    #[default]
    Standard,
    /// Trimmed internal-SRAM buffer profile for Wi-Fi + BLE coexistence
    /// (`6` static RX, `16` dynamic RX, `16` dynamic TX, `rx_queue_size = 16`).
    CoexLowRam,
}

impl WifiMemoryProfile {
    /// Builds a [`ControllerConfig`] for this memory profile, always preserving
    /// the SoftAP `tx_queue_size = usize::MAX / 2` deadlock fix.
    pub(crate) fn controller_config(self) -> ControllerConfig {
        let base = ControllerConfig::default().with_tx_queue_size(usize::MAX / 2);
        match self {
            Self::Standard => base,
            Self::CoexLowRam => base
                .with_static_rx_buf_num(6)
                .with_dynamic_rx_buf_num(16)
                .with_dynamic_tx_buf_num(16)
                .with_rx_queue_size(16),
        }
    }
}

pub struct StationNetworkConfig {
    stack: NetConfig,
    max_tx_power_qdbm: Option<i8>,
    memory_profile: WifiMemoryProfile,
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
            memory_profile: WifiMemoryProfile::Standard,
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

    /// Selects the Wi-Fi driver buffer profile (default [`WifiMemoryProfile::Standard`]).
    pub const fn with_memory_profile(mut self, memory_profile: WifiMemoryProfile) -> Self {
        self.memory_profile = memory_profile;
        self
    }
}

impl Default for StationNetworkConfig {
    fn default() -> Self {
        Self::dhcpv4()
    }
}

/// Builds the base [`ControllerConfig`] used across station, SoftAP, and setup
/// modes.
///
/// Sets `tx_queue_size` to `usize::MAX / 2` so `WIFI_TX_INFLIGHT` counts leaked
/// by `libnet80211.a`'s non-PP `ic_ebuf_recycle_tx` paths (`ieee80211_pwrsave`
/// / `pwrsave_flushq`) can never reach `TX_QUEUE_SIZE` and permanently wedge
/// `rx_token()` / `tx_token()`. ESP-IDF's C driver still enforces
/// `dynamic_tx_buf_num` directly.
pub(crate) fn default_controller_config() -> ControllerConfig {
    WifiMemoryProfile::Standard.controller_config()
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
    let controller = WifiController::new(wifi, config.memory_profile.controller_config())?;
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
    Ok(start_station_link(spawner, wifi, config, net_config, resources)?.stack())
}

/// Like [`start_station`], returning a mode-aware [`WifiLink`].
pub fn start_station_link<const SOCKETS: usize>(
    spawner: Spawner,
    wifi: WIFI<'static>,
    config: &WifiConfig<'_>,
    net_config: StationNetworkConfig,
    resources: &'static WifiStackResources<SOCKETS>,
) -> Result<WifiLink, EspError> {
    let max_tx_power_qdbm = net_config.max_tx_power_qdbm;
    let mut parts = init_station(wifi, random_seed(), resources, net_config)?;
    configure(&mut parts.controller, config)?;
    tune_station(&mut parts.controller, max_tx_power_qdbm)?;
    PULSE.beat_within(CONNECT_PULSE_BUDGET);
    spawner.spawn(connection_task(parts.controller).map_err(|_| EspError::TaskSpawn("wifi"))?);
    spawner.spawn(runner_task(parts.runner).map_err(|_| EspError::TaskSpawn("net"))?);
    Ok(WifiLink::station(parts.stack))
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
    /// Wi-Fi driver buffer profile (default [`WifiMemoryProfile::Standard`]).
    pub memory_profile: WifiMemoryProfile,
}

impl AccessPointNetwork {
    pub const fn new(ip: Ipv4Address, gateway: Gateway, channel: u8) -> Self {
        Self {
            ip,
            gateway,
            channel,
            max_tx_power_qdbm: None,
            memory_profile: WifiMemoryProfile::Standard,
        }
    }

    /// Caps transmit power in 0.25 dBm steps (`8..=84`, i.e. 2..=21 dBm).
    pub const fn with_max_tx_power_qdbm(mut self, qdbm: i8) -> Self {
        self.max_tx_power_qdbm = Some(qdbm);
        self
    }

    /// Selects the Wi-Fi driver buffer profile (default [`WifiMemoryProfile::Standard`]).
    pub const fn with_memory_profile(mut self, memory_profile: WifiMemoryProfile) -> Self {
        self.memory_profile = memory_profile;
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
    Ok(start_access_point_link(spawner, wifi, config, network, resources)?.stack())
}

/// Like [`start_access_point`], returning a mode-aware [`WifiLink`].
pub fn start_access_point_link<const SOCKETS: usize>(
    spawner: Spawner,
    wifi: WIFI<'static>,
    config: &WifiConfig<'_>,
    network: AccessPointNetwork,
    resources: &'static WifiStackResources<SOCKETS>,
) -> Result<WifiLink, EspError> {
    let config = prepare_access_point_config(access_point_configuration(config)?, network);
    let controller_config = network
        .memory_profile
        .controller_config()
        .with_initial_config(WifiConfiguration::AccessPoint(config));
    let mut controller = WifiController::new(wifi, controller_config)?;
    tune_radio(&mut controller, true, network.max_tx_power_qdbm)?;
    let stack = start_access_point_stack(spawner, network, resources, random_seed())?;
    PULSE.beat_within(PULSE_BUDGET);
    spawner.spawn(clients_task(controller).map_err(|_| EspError::TaskSpawn("wifi"))?);
    Ok(WifiLink::access_point(stack))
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
    reset_ap_associated_clients();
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
    DHCP_PULSE.beat_within(PULSE_BUDGET);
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

/// Locks 2.4 GHz to 20 MHz (`HT20`), tunes SoftAP station inactivity eviction
/// when `access_point` is `true`, and applies an optional transmit power cap.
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
    if access_point {
        // ESP-IDF 5.x `wifi_softap_set_config` unconditionally forces
        // `ap_pmf_capable = 1` for WPA2-PSK, so `set_ap_inactive_time(10)` is
        // the effective recovery bound.
        if let Err(rc) = sys::set_ap_inactive_time(AP_INACTIVE_TIME_SECS) {
            log::warn!(
                "wifi: failed to set SoftAP inactive time to {AP_INACTIVE_TIME_SECS}s (esp_err={rc})"
            );
        }
    }
    if let Some(qdbm) = max_tx_power_qdbm {
        controller.set_max_tx_power(qdbm)?;
    }
    Ok(())
}

/// Clients that can be joined at once.
const MAX_CLIENTS: u16 = 4;

static AP_ASSOCIATED_CLIENTS: AtomicU8 = AtomicU8::new(0);
static AP_STATE: Watch<CriticalSectionRawMutex, ApState, AP_STATE_WATCHERS> =
    Watch::new_with(ApState {
        associated_clients: 0,
        disconnect_epoch: 0,
        zero_epoch: 0,
    });

fn reset_ap_associated_clients() {
    AP_STATE.sender().send_modify(|slot| {
        let state = slot.get_or_insert_with(ApState::default);
        state.associated_clients = 0;
        AP_ASSOCIATED_CLIENTS.store(0, Ordering::Release);
    });
}

/// Current SoftAP association count and monotonic disconnect epoch.
pub fn ap_state() -> ApState {
    AP_STATE.try_get().unwrap_or_default()
}

/// Logs clients coming and going, updates [`ApState`], beats [`PULSE`], and
/// keeps the controller alive: dropping it stops the radio.
#[embassy_executor::task]
async fn clients_task(controller: WifiController<'static>) {
    loop {
        PULSE.beat_within(PULSE_BUDGET);
        let Ok(event) = with_timeout(
            PULSE_STEP,
            controller.wait_for_access_point_connected_event_async(),
        )
        .await
        else {
            continue;
        };
        match event {
            Ok(EventInfo::Connected(client)) => {
                AP_STATE.sender().send_modify(|slot| {
                    let state = slot.get_or_insert_with(ApState::default);
                    state.associated_clients = state.associated_clients.saturating_add(1);
                    AP_ASSOCIATED_CLIENTS.store(state.associated_clients, Ordering::Release);
                });
                log::info!("wifi: client {} joined", client.aid);
            }
            Ok(EventInfo::Disconnected(client)) => {
                AP_STATE.sender().send_modify(|slot| {
                    let state = slot.get_or_insert_with(ApState::default);
                    state.associated_clients = state.associated_clients.saturating_sub(1);
                    state.disconnect_epoch = state.disconnect_epoch.wrapping_add(1);
                    if state.associated_clients == 0 {
                        state.zero_epoch = state.zero_epoch.wrapping_add(1);
                    }
                    AP_ASSOCIATED_CLIENTS.store(state.associated_clients, Ordering::Release);
                });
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
        DHCP_PULSE.beat_within(PULSE_BUDGET);
        let Ok(Ok((len, _))) = with_timeout(PULSE_STEP, socket.recv_from(&mut request)).await
        else {
            continue;
        };
        if let Some(reply_len) = server.handle(&request[..len], &mut reply) {
            let to = (Ipv4Address::BROADCAST, dhcp::CLIENT_PORT);
            match with_timeout(PULSE_STEP, socket.send_to(&reply[..reply_len], to)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => log::warn!("dhcp: reply failed: {err:?}"),
                Err(_) => log::warn!("dhcp: reply timed out"),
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
/// Sample RSSI every other [`PULSE_STEP`] wakeup (~8 s).
const RSSI_SAMPLE_TICKS: u8 = 2;

/// Signal strength of the current Wi-Fi station link, sampled by
/// [`connection_task`].
pub fn rssi_dbm() -> Option<i32> {
    match RSSI_DBM.load(Ordering::Relaxed) {
        0 => None,
        rssi => Some(rssi),
    }
}

/// Signal strength in dBm of the weakest client joined to the board's access
/// point, or `None` when no client is associated or the radio has not measured
/// a non-zero RSSI yet.
///
/// Fast-paths to `None` when `associated_clients == 0` so we never call
/// blocking `esp_wifi_ap_get_sta_list` (`ieee80211_ioctl` on `ppTask`) while
/// no station is associated.
pub fn access_point_rssi_dbm() -> Option<i8> {
    if AP_ASSOCIATED_CLIENTS.load(Ordering::Acquire) == 0 {
        return None;
    }
    sys::access_point_rssi_dbm()
}

fn sample_rssi(controller: &WifiController<'static>) {
    RSSI_DBM.store(controller.rssi().unwrap_or(0), Ordering::Relaxed);
}

#[embassy_executor::task]
pub async fn connection_task(mut controller: WifiController<'static>) {
    let mut attempt: usize = 0;
    loop {
        PULSE.beat_within(CONNECT_PULSE_BUDGET);
        match controller.connect_async().await {
            Ok(_) => {
                attempt = 0;
                log::info!("wifi connected");
                sample_rssi(&controller);
                let mut rssi_ticks: u8 = 0;
                loop {
                    PULSE.beat_within(PULSE_BUDGET);
                    let disconnect = controller.wait_for_disconnect_async();
                    match select(disconnect, Timer::after(PULSE_STEP)).await {
                        Either::First(Ok(_)) => log::warn!("wifi disconnected"),
                        Either::First(Err(err)) => {
                            log::warn!("wifi disconnect wait failed: {err:?}");
                            Timer::after(Duration::from_secs(2)).await;
                        }
                        Either::Second(()) => {
                            rssi_ticks = rssi_ticks.wrapping_add(1);
                            if rssi_ticks >= RSSI_SAMPLE_TICKS {
                                rssi_ticks = 0;
                                sample_rssi(&controller);
                            }
                            continue;
                        }
                    }
                    break;
                }
                RSSI_DBM.store(0, Ordering::Relaxed);
            }
            Err(err) => {
                let backoff = RECONNECT_BACKOFFS[attempt];
                attempt = (attempt + 1).min(RECONNECT_BACKOFFS.len() - 1);
                log::warn!(
                    "wifi connect failed: {err:?}; retrying in {} ms",
                    backoff.as_millis()
                );
                PULSE.beat_within(PULSE_BUDGET);
                Timer::after(backoff).await;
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
    use esp_radio::wifi::WifiError;
    #[cfg(feature = "esp32")]
    use esp_wifi_sys_esp32 as wifi_sys;
    #[cfg(feature = "esp32c3")]
    use esp_wifi_sys_esp32c3 as wifi_sys;
    #[cfg(feature = "esp32c6")]
    use esp_wifi_sys_esp32c6 as wifi_sys;
    #[cfg(feature = "esp32s3")]
    use esp_wifi_sys_esp32s3 as wifi_sys;

    #[cfg(not(any(
        feature = "esp32",
        feature = "esp32s3",
        feature = "esp32c3",
        feature = "esp32c6"
    )))]
    compile_error!("select one of the ESP chip features: esp32, esp32s3, esp32c3, esp32c6");

    use wifi_sys::include::{
        ESP_OK, esp_err_t, esp_wifi_ap_get_sta_list, esp_wifi_set_bandwidths,
        esp_wifi_set_inactive_time, wifi_bandwidth_t_WIFI_BW20, wifi_bandwidths_t,
        wifi_interface_t_WIFI_IF_AP, wifi_interface_t_WIFI_IF_STA, wifi_sta_list_t,
    };

    const OK: esp_err_t = ESP_OK as esp_err_t;

    pub(super) fn set_20mhz_bandwidth(access_point: bool) -> Result<(), WifiError> {
        let ifx = if access_point {
            wifi_interface_t_WIFI_IF_AP
        } else {
            wifi_interface_t_WIFI_IF_STA
        };
        let mut bw = wifi_bandwidths_t {
            ghz_2g: wifi_bandwidth_t_WIFI_BW20,
            ghz_5g: 0,
        };
        // SAFETY: `bw` is a valid initialized `wifi_bandwidths_t` on the stack.
        let rc = unsafe { esp_wifi_set_bandwidths(ifx, &raw mut bw) };
        if rc == OK {
            Ok(())
        } else {
            Err(WifiError::Other)
        }
    }

    pub(super) fn set_ap_inactive_time(secs: u16) -> Result<(), esp_err_t> {
        // SAFETY: `WIFI_IF_AP` is initialized and started before `tune_radio`.
        let rc = unsafe { esp_wifi_set_inactive_time(wifi_interface_t_WIFI_IF_AP, secs) };
        if rc == OK { Ok(()) } else { Err(rc) }
    }

    pub(super) fn access_point_rssi_dbm() -> Option<i8> {
        // SAFETY: `wifi_sta_list_t` is a plain C struct of POD fields.
        let mut list: wifi_sta_list_t = unsafe { core::mem::zeroed() };
        // SAFETY: `list` is a valid writable `wifi_sta_list_t` on the stack.
        let rc = unsafe { esp_wifi_ap_get_sta_list(&raw mut list) };
        if rc != OK {
            return None;
        }
        let count = usize::try_from(list.num).ok()?.min(list.sta.len());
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
