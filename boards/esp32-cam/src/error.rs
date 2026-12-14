use thiserror::Error;

#[derive(Debug, Error)]
pub enum BoardError {
    #[error("flash init failed: {0}")]
    Flash(#[from] esp_hal::flash::ConfigError),
    #[error("SCCB bus init failed")]
    I2c(#[from] esp_hal::i2c::master::ConfigError),
    #[error("OV2640: {0}")]
    Ov2640(#[from] ull_ov2640::Error<esp_hal::i2c::master::Error>),
    #[error("OV3660: {0}")]
    Ov3660(#[from] ull_ov3660::Error<esp_hal::i2c::master::Error>),
    #[error("the sensor has no {0:?} mode")]
    FrameSize(ull_ov3660::FrameSize),
    #[error(transparent)]
    Xclk(#[from] ull_esp_platform::camera::XclkRateError),
    #[error(transparent)]
    Platform(#[from] ull_esp_platform::error::EspError),
    #[error("failed to spawn {0} task")]
    TaskSpawn(&'static str),
}
