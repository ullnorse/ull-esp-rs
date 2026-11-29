use esp_hal::gpio::{Input, InputConfig, Pull};

use crate::pins::BootButtonPin;

/// The BOOT button on GPIO0: low while pressed. It has an on-board pull-up;
/// the internal one is enabled as well. Holding it during reset enters the
/// ROM download mode, so only read it after boot.
pub struct BootButton {
    input: Input<'static>,
}

impl BootButton {
    pub(crate) fn new(pin: BootButtonPin) -> Self {
        Self {
            input: Input::new(pin, InputConfig::default().with_pull(Pull::Up)),
        }
    }

    pub fn is_pressed(&self) -> bool {
        self.input.is_low()
    }

    /// Waits until the button is pressed.
    pub async fn wait_for_press(&mut self) {
        self.input.wait_for_low().await;
    }

    pub fn into_input(self) -> Input<'static> {
        self.input
    }
}
