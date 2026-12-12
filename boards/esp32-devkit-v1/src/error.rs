use thiserror::Error;

#[derive(Debug, Error)]
pub enum BoardError {
    #[error("flash init failed: {0}")]
    Flash(#[from] esp_hal::flash::ConfigError),
    #[error("i2c init failed")]
    I2c(#[from] esp_hal::i2c::master::ConfigError),
    #[error("spi init failed: {0}")]
    Spi(#[from] esp_hal::spi::master::ConfigError),
    #[error("uart init failed: {0}")]
    Uart(#[from] esp_hal::uart::ConfigError),
    #[error(transparent)]
    Platform(#[from] ull_esp_platform::error::EspError),
    #[error("failed to spawn {0} task")]
    TaskSpawn(&'static str),
    #[error("cannot start a task: {0:?}")]
    Spawn(#[from] embassy_executor::SpawnError),
}
