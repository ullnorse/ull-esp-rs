#![no_std]
#![cfg_attr(
    any(feature = "esp32", feature = "esp32s3"),
    feature(asm_experimental_arch)
)]

#[cfg(feature = "ble")]
pub mod ble;
#[cfg(feature = "esp32")]
pub mod camera;
pub mod config;
pub mod error;
pub mod flash;
pub mod fleet;
pub mod heap;
pub mod http;
pub mod i2c;
#[cfg(any(feature = "esp32", feature = "esp32s3"))]
pub mod mcpwm;
pub mod net;
pub mod ota;
pub mod restart;
pub mod runtime;
pub mod settings;
pub mod setup;
pub mod spi;
pub mod uart;
pub mod watchdog;
pub mod wifi;
pub mod ws;

pub use ull_esp_core::{hex, stream};

#[doc(hidden)]
pub use esp_alloc as __esp_alloc;
#[doc(hidden)]
pub use esp_bootloader_esp_idf as __bootloader;
#[doc(hidden)]
pub use {embassy_futures as __embassy_futures, embassy_sync as __embassy_sync, log as __log};

/// Initializes the internal-RAM heap with a caller-chosen `.bss` block size
/// (`$bytes` bytes), plus the reclaimed `dram2_seg` region on classic `esp32`.
///
/// This is a macro because Rust `static` heap storage inside
/// `esp_alloc::heap_allocator!` cannot depend on a function's `const` generic
/// parameter.
#[macro_export]
macro_rules! init_default_heap_sized {
    ($bytes:expr) => {{
        $crate::__esp_alloc::heap_allocator!(size: $bytes);
        $crate::runtime::init_reclaimed_heap();
    }};
}

/// Defines the ESP app descriptor from the release identity that
/// `examples/build_support.rs` (`export_firmware_identity`) exports:
/// version string, build date/time and anti-rollback `secure_version`.
#[macro_export]
macro_rules! firmware_app_desc {
    () => {
        $crate::__bootloader::esp_app_desc!(
            env!("FIRMWARE_VERSION"),
            env!("CARGO_PKG_NAME"),
            env!("FIRMWARE_BUILD_TIME"),
            env!("FIRMWARE_BUILD_DATE"),
            $crate::__bootloader::ESP_IDF_COMPATIBLE_VERSION,
            $crate::__bootloader::MMU_PAGE_SIZE,
            0,
            u16::MAX,
            $crate::parse_u32(env!("FIRMWARE_SECURE_VERSION"))
        );
    };
}

/// Builds [`settings::Settings`] from the caller's compile-time `WIFI_SSID`,
/// `WIFI_PASSWORD` and `FLEET_BASE_URL` environment variables (exported by the
/// application's `build.rs`). Empty when unset or invalid.
#[macro_export]
macro_rules! built_in_settings {
    () => {
        $crate::settings::from_env(
            ::core::option_env!("WIFI_SSID"),
            ::core::option_env!("WIFI_PASSWORD"),
            ::core::option_env!("FLEET_BASE_URL"),
        )
    };
}

/// Decodes the caller's compile-time `OTA_PUBLIC_KEY` environment variable
/// (64 hex digits) into `Option<[u8; ota::PUBLIC_KEY_LEN]>`. A non-empty
/// malformed key fails the build.
#[macro_export]
macro_rules! built_in_update_key {
    () => {
        const {
            match ::core::option_env!("OTA_PUBLIC_KEY") {
                ::core::option::Option::None => ::core::option::Option::None,
                ::core::option::Option::Some(key) => {
                    if key.is_empty() {
                        ::core::option::Option::None
                    } else {
                        ::core::option::Option::Some($crate::hex::decode_const::<
                            { $crate::ota::PUBLIC_KEY_LEN },
                        >(key))
                    }
                }
            }
        }
    };
}

/// Compile-time decimal parse for [`firmware_app_desc!`].
#[doc(hidden)]
pub const fn parse_u32(value: &str) -> u32 {
    let bytes = value.as_bytes();
    assert!(!bytes.is_empty(), "empty number");
    let mut result: u32 = 0;
    let mut index = 0;
    while index < bytes.len() {
        assert!(bytes[index].is_ascii_digit(), "not a decimal number");
        result = result * 10 + (bytes[index] - b'0') as u32;
        index += 1;
    }
    result
}
