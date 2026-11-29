use crate::pins::StatusLedPin;

use esp_hal::gpio::{Level, Output, OutputConfig};

/// The blue status LED on GPIO2.
pub struct StatusLed {
    pin: Output<'static>,
}

impl StatusLed {
    /// Starts off.
    pub(crate) fn new(pin: StatusLedPin) -> Self {
        Self {
            pin: Output::new(pin, Self::off_level(), OutputConfig::default()),
        }
    }

    pub fn on(&mut self) {
        self.pin.set_level(Self::on_level());
    }

    pub fn off(&mut self) {
        self.pin.set_level(Self::off_level());
    }

    pub fn toggle(&mut self) {
        self.pin.toggle();
    }

    const fn on_level() -> Level {
        Level::High
    }

    const fn off_level() -> Level {
        Level::Low
    }
}
