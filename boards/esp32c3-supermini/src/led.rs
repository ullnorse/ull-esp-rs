use esp_hal::gpio::{Level, Output, OutputConfig};

use crate::pins::StatusLedPin;

/// The onboard blue status LED on GPIO8 (active-low: low = on).
pub struct StatusLed {
    pin: Output<'static>,
}

impl StatusLed {
    /// Starts off (driven high).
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
        Level::Low
    }

    const fn off_level() -> Level {
        Level::High
    }
}
