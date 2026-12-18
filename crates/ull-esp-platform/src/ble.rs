//! Opt-in Bluetooth Low Energy HCI controller bring-up and Wi-Fi/BT
//! coexistence tuning.

pub use esp_radio::ble::InvalidConfigError;
pub use esp_radio::ble::controller::{BleConnector, BleInitError};

/// Wi-Fi / Bluetooth coexistence scheduler preference.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub enum CoexPreference {
    PreferWifi,
    PreferBt,
    #[default]
    Balance,
}

/// Sets the coexistence preference between Wi-Fi and Bluetooth.
///
/// With the `coex` feature enabled, calls `coex_preference_set` in
/// `esp_wifi_sys_esp32*` across all supported chips (`esp32`, `esp32c3`,
/// `esp32c6`, `esp32s3`) and returns `true` when `ESP_OK` is returned. Without
/// `coex`, returns `true` as a safe no-op.
#[allow(unsafe_code)]
pub fn set_coex_preference(pref: CoexPreference) -> bool {
    #[cfg(feature = "coex")]
    {
        #[cfg(feature = "esp32")]
        use esp_wifi_sys_esp32 as wifi_sys;
        #[cfg(feature = "esp32c3")]
        use esp_wifi_sys_esp32c3 as wifi_sys;
        #[cfg(feature = "esp32c6")]
        use esp_wifi_sys_esp32c6 as wifi_sys;
        #[cfg(feature = "esp32s3")]
        use esp_wifi_sys_esp32s3 as wifi_sys;

        use wifi_sys::include::{
            ESP_OK, coex_prefer_t_COEX_PREFER_BALANCE, coex_prefer_t_COEX_PREFER_BT,
            coex_prefer_t_COEX_PREFER_WIFI, coex_preference_set, esp_err_t,
        };

        let raw = match pref {
            CoexPreference::PreferWifi => coex_prefer_t_COEX_PREFER_WIFI,
            CoexPreference::PreferBt => coex_prefer_t_COEX_PREFER_BT,
            CoexPreference::Balance => coex_prefer_t_COEX_PREFER_BALANCE,
        };
        // SAFETY: `coex_preference_set` takes a valid `coex_prefer_t` enum value.
        unsafe { coex_preference_set(raw) == (ESP_OK as esp_err_t) }
    }
    #[cfg(not(feature = "coex"))]
    {
        let _ = pref;
        true
    }
}

/// BLE controller configuration knobs relevant to internal-RAM sizing.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct BleConfig {
    /// Maximum number of simultaneous BLE connections.
    pub max_connections: u8,
    /// Maximum number of devices in the scan duplicate filtering list.
    pub scan_duplicate_list_count: u16,
}

impl BleConfig {
    /// Low-RAM profile (`max_connections: 1`, `scan_duplicate_list_count: 10`),
    /// suitable for Wi-Fi + BLE coexistence on RAM-constrained boards.
    pub const fn low_ram() -> Self {
        Self {
            max_connections: 1,
            scan_duplicate_list_count: 10,
        }
    }
}

impl Default for BleConfig {
    fn default() -> Self {
        Self {
            max_connections: 3,
            scan_duplicate_list_count: 100,
        }
    }
}

fn radio_config(config: BleConfig) -> esp_radio::ble::Config {
    #[cfg(any(feature = "esp32", feature = "esp32c3", feature = "esp32s3"))]
    {
        esp_radio::ble::Config::default()
            .with_max_connections(config.max_connections)
            .with_scan_duplicate_list_count(config.scan_duplicate_list_count)
    }
    #[cfg(feature = "esp32c6")]
    {
        esp_radio::ble::Config::default()
            .with_max_connections(u16::from(config.max_connections))
            .with_ll_adv_dup_list_count(config.scan_duplicate_list_count)
            .with_ll_rsp_dup_list_count(config.scan_duplicate_list_count)
    }
}

/// Initializes the BLE HCI controller (`esp_radio::ble::controller::BleConnector`).
pub fn init_ble<'d>(
    bt: esp_hal::peripherals::BT<'d>,
    config: BleConfig,
) -> Result<BleConnector<'d>, BleInitError> {
    BleConnector::new(bt, radio_config(config))
}
