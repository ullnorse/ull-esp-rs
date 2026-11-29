use esp_hal::{
    Async,
    uart::{Config, Uart},
};

use crate::BoardError;
use crate::pins::{Uart2RxPin, Uart2TxPin};

/// UART2 on GPIO17 (TX) and GPIO16 (RX), not yet configured.
pub struct Uart2 {
    controller: esp_hal::peripherals::UART2<'static>,
    tx: Uart2TxPin,
    rx: Uart2RxPin,
}

impl Uart2 {
    pub(crate) fn new(
        controller: esp_hal::peripherals::UART2<'static>,
        tx: Uart2TxPin,
        rx: Uart2RxPin,
    ) -> Self {
        Self { controller, tx, rx }
    }

    pub fn into_async(self) -> Result<Uart<'static, Async>, BoardError> {
        self.into_async_with_config(Config::default())
    }

    pub fn into_async_with_config(
        self,
        config: Config,
    ) -> Result<Uart<'static, Async>, BoardError> {
        Ok(ull_esp_platform::uart::init_uart_with_config(
            self.controller,
            self.tx,
            self.rx,
            config,
        )?)
    }
}
