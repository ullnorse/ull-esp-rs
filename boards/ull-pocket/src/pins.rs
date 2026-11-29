//! The board's pin map as types: one alias per net the schematic wires to a
//! chip pin. See the crate docs for the table and the firmware rules.

use esp_hal::peripherals as p;

pub type BatAlertPin = p::GPIO0<'static>;
pub type UsbPgoodPin = p::GPIO1<'static>;
pub type BtnUpPin = p::GPIO2<'static>;
pub type AccInt1Pin = p::GPIO3<'static>;
pub type BaroIntPin = p::GPIO4<'static>;
pub type BtnOkPin = p::GPIO5<'static>;
pub type I2c0SdaPin = p::GPIO6<'static>;
pub type I2c0SclPin = p::GPIO7<'static>;
/// Boot strap pin (R16 pull-up).
pub type LedRedPin = p::GPIO8<'static>;
/// Also BOOT: held low at power-up it starts the ROM download mode.
pub type BtnDnPin = p::GPIO9<'static>;
pub type LedBluePin = p::GPIO14<'static>;
pub type ChgDisPin = p::GPIO15<'static>;
pub type EpdBusyPin = p::GPIO18<'static>;
pub type EpdRstPin = p::GPIO19<'static>;
pub type EpdDcPin = p::GPIO20<'static>;
pub type EpdCsPin = p::GPIO21<'static>;
pub type EpdSckPin = p::GPIO22<'static>;
pub type EpdMosiPin = p::GPIO23<'static>;
