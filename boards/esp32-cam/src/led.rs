use esp_hal::gpio::{Level, Output, OutputConfig};

use crate::pins::{FlashLedPin, RedLedPin};

/// An LED on one GPIO, started off.
pub struct Led {
    pin: Output<'static>,
    on: Level,
}

impl Led {
    fn new(pin: impl esp_hal::gpio::OutputPin + 'static, on: Level) -> Self {
        Self {
            pin: Output::new(pin, !on, OutputConfig::default()),
            on,
        }
    }

    pub(crate) fn flash(pin: FlashLedPin) -> Self {
        Self::new(pin, Level::High)
    }

    pub(crate) fn red(pin: RedLedPin) -> Self {
        Self::new(pin, Level::Low)
    }

    pub fn set(&mut self, on: bool) {
        self.pin.set_level(if on { self.on } else { !self.on });
    }

    pub fn toggle(&mut self) {
        self.pin.toggle();
    }
}
