use allocator_api2::vec::Vec;
use embassy_time::{Delay, Timer};
use esp_alloc::ExternalMemory;
use esp_hal::gpio::{AnyPin, DriveStrength, Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::time::Rate;
use esp_hal::{Async, peripherals as p};
use ull_esp_platform::camera::{self, Camera as Capture, Pins};
use ull_ov2640::Ov2640;
use ull_ov3660::Ov3660;

use crate::BoardError;
use crate::pins::*;

/// The SCCB bus.
pub type Bus = I2c<'static, Async>;

/// Output size; every size of [`ull_ov3660::FrameSize`]. The OV2640 takes the
/// ones up to UXGA.
pub use ull_ov3660::FrameSize;

/// Camera settings. Output is always JPEG: the capture finds frames by their
/// SOI/EOI markers.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Config {
    /// Output size.
    pub size: FrameSize,
    /// JPEG quantization scale, 0..=63; lower is better and larger.
    pub quality: u8,
    /// Horizontal mirror.
    pub mirror: bool,
    /// Vertical flip.
    pub flip: bool,
}

impl Default for Config {
    /// SVGA, quality 12.
    fn default() -> Self {
        Self {
            size: FrameSize::Svga,
            quality: 12,
            mirror: false,
            flip: false,
        }
    }
}

/// The board's sensor. AI-Thinker ESP32-CAM boards ship with either an
/// OV2640 (SCCB `0x30`) or an OV3660 (`0x3C`); [`CameraParts::start`] probes
/// both.
#[derive(Debug)]
pub enum Sensor {
    /// `OmniVision` OV2640, 2 MP.
    Ov2640(Ov2640<Bus>),
    /// `OmniVision` OV3660, 3 MP.
    Ov3660(Ov3660<Bus>),
}

impl Sensor {
    /// Probes `0x3C`, then `0x30`, and initialises the sensor that answers.
    async fn init(bus: Bus, config: &Config) -> Result<Self, BoardError> {
        let mut ov3660 = Ov3660::new(bus);
        let mut sensor = if ov3660.read_id().await.is_ok() {
            Self::Ov3660(ov3660)
        } else {
            Self::Ov2640(Ov2640::new(ov3660.release()))
        };
        sensor.reinit(config).await?;
        Ok(sensor)
    }

    /// Resets the sensor and applies `config`, as at power-up. Needed after
    /// [`Power::set`] turns it back on: the OV3660 keeps its registers in
    /// hardware standby (DS v1.3 §2.6.1) but, seen on hardware, sends no
    /// frames after waking until it is initialised again.
    ///
    /// # Errors
    ///
    /// [`BoardError::FrameSize`] if the OV2640 lacks the size, or a bus error.
    pub async fn reinit(&mut self, config: &Config) -> Result<(), BoardError> {
        match self {
            Self::Ov3660(s) => {
                let sensor = ull_ov3660::Config {
                    size: config.size,
                    quality: config.quality,
                    mirror: config.mirror,
                    flip: config.flip,
                    xclk_hz: XCLK.as_hz(),
                    ..ull_ov3660::Config::DEFAULT
                };
                s.init(&mut Delay, &sensor).await?;
                s.set_output_drive(1).await?;
            }
            Self::Ov2640(s) => {
                let sensor = ull_ov2640::Config {
                    size: ov2640_size(config.size)?,
                    quality: config.quality,
                    mirror: config.mirror,
                    flip: config.flip,
                    ..ull_ov2640::Config::DEFAULT
                };
                s.init(&mut Delay, &sensor).await?;
            }
        }
        Ok(())
    }

    /// The sensor's name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Ov2640(_) => "OV2640",
            Self::Ov3660(_) => "OV3660",
        }
    }

    /// Changes the output size.
    ///
    /// # Errors
    ///
    /// [`BoardError::FrameSize`] if the OV2640 lacks `size`, or a bus error.
    pub async fn set_frame_size(&mut self, size: FrameSize) -> Result<(), BoardError> {
        match self {
            Self::Ov2640(s) => s.set_frame_size(&mut Delay, ov2640_size(size)?).await?,
            Self::Ov3660(s) => s.set_frame_size(&mut Delay, size).await?,
        }
        Ok(())
    }

    /// Sets the JPEG quantization scale, 0..=63.
    ///
    /// # Errors
    ///
    /// A bus error.
    pub async fn set_quality(&mut self, quality: u8) -> Result<(), BoardError> {
        match self {
            Self::Ov2640(s) => s.set_quality(quality).await?,
            Self::Ov3660(s) => s.set_quality(quality).await?,
        }
        Ok(())
    }
}

fn ov2640_size(size: FrameSize) -> Result<ull_ov2640::FrameSize, BoardError> {
    let found = ull_ov2640::FrameSize::ALL
        .into_iter()
        .find(|s| s.dimensions() == size.dimensions());
    found.ok_or(BoardError::FrameSize(size))
}

/// Sensor XVCLK: 10 MHz, inside both sensors' ranges (OV2640 DS v1.6 Table 8:
/// 6-24 MHz; OV3660 DS v1.3 figure 2-7: 6-27 MHz); APB (80 MHz) / 4.0 / 2^1.
///
/// Not esp32-camera's 20 MHz: on this board 20 MHz XVCLK with the OV3660's
/// pixel pads at 4x drive drops a -84 dBm Wi-Fi link within seconds, so the
/// OV3660 runs at 10 MHz and 1x drive, which keeps it. The JPEG frame rate
/// is unchanged: the PLL is set from this clock. esp32-camera lists 10 MHz
/// for the OV2640 too; that path is not tried on hardware.
pub const XCLK: Rate = Rate::from_mhz(10);
/// XVCLK pad drive. esp-hal's default (20 mA) is kept until a lower one is
/// measured against the Wi-Fi link.
const XCLK_DRIVE: DriveStrength = DriveStrength::_20mA;
/// SCCB clock. Both DSs allow 400 kHz; 100 kHz is esp32-camera's default for
/// the board's weak pull-ups.
pub const SCCB: Rate = Rate::from_khz(100);
/// Wait after PWDN goes low before SCCB access: 20 ms (OV3660 DS v1.3 §2.4;
/// the OV2640 DS gives none, esp32-camera waits 10 ms).
const POWER_UP_MS: u64 = 20;

/// Everything the camera needs, not yet powered.
pub struct CameraParts {
    pub(crate) i2s: p::I2S0<'static>,
    pub(crate) dma: p::DMA_I2S0<'static>,
    pub(crate) ledc: p::LEDC<'static>,
    pub(crate) i2c: p::I2C0<'static>,
    pub(crate) xclk: XclkPin,
    pub(crate) pwdn: PwdnPin,
    pub(crate) siod: SiodPin,
    pub(crate) sioc: SiocPin,
    pub(crate) data: (D0Pin, D1Pin, D2Pin, D3Pin, D4Pin, D5Pin, D6Pin, D7Pin),
    pub(crate) vsync: VsyncPin,
    pub(crate) href: HrefPin,
    pub(crate) pclk: PclkPin,
}

/// A running camera: the sensor for settings, the capture for frames, the
/// power switch.
pub struct Camera {
    pub sensor: Sensor,
    pub capture: Capture,
    pub power: Power,
}

/// Sensor power through PWDN, with XVCLK stopped while it is off.
pub struct Power(Output<'static>);

impl Power {
    /// Off is hardware standby (OV3660 DS v1.3 §2.6.1); on waits the 20 ms
    /// before SCCB access (§2.4), after which the sensor needs
    /// [`Sensor::reinit`]. Stop the capture first: a frame cut off by
    /// power-down is dropped.
    pub async fn set(&mut self, on: bool) {
        if on {
            camera::pause_xclk(false);
            self.0.set_low();
            Timer::after_millis(POWER_UP_MS).await;
        } else {
            self.0.set_high();
            camera::pause_xclk(true);
        }
    }
}

impl CameraParts {
    /// Used by [`crate::take_board!`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        i2s: p::I2S0<'static>,
        dma: p::DMA_I2S0<'static>,
        ledc: p::LEDC<'static>,
        i2c: p::I2C0<'static>,
        xclk: XclkPin,
        pwdn: PwdnPin,
        siod: SiodPin,
        sioc: SiocPin,
        data: (D0Pin, D1Pin, D2Pin, D3Pin, D4Pin, D5Pin, D6Pin, D7Pin),
        vsync: VsyncPin,
        href: HrefPin,
        pclk: PclkPin,
    ) -> Self {
        Self {
            i2s,
            dma,
            ledc,
            i2c,
            xclk,
            pwdn,
            siod,
            sioc,
            data,
            vsync,
            href,
            pclk,
        }
    }

    /// Powers the sensor, starts XVCLK, finds and configures the sensor and
    /// starts capturing into three PSRAM frame buffers of `frame_bytes`
    /// each. A JPEG frame larger than `frame_bytes` is dropped.
    ///
    /// # Errors
    ///
    /// An XVCLK, SCCB or sensor error, or [`BoardError::FrameSize`] if the
    /// OV2640 lacks `config.size`.
    pub async fn start(self, config: &Config, frame_bytes: usize) -> Result<Camera, BoardError> {
        let pwdn = Output::new(self.pwdn, Level::Low, OutputConfig::default());
        camera::start_xclk(self.ledc, self.xclk, XCLK_DRIVE, XCLK)?;
        Timer::after_millis(POWER_UP_MS).await;
        let i2c = I2c::new(self.i2c, I2cConfig::default().with_frequency(SCCB))?
            .with_sda(self.siod)
            .with_scl(self.sioc)
            .into_async();
        let sensor = Sensor::init(i2c, config).await?;

        let (d0, d1, d2, d3, d4, d5, d6, d7) = self.data;
        let data: [AnyPin; 8] = [
            d0.into(),
            d1.into(),
            d2.into(),
            d3.into(),
            d4.into(),
            d5.into(),
            d6.into(),
            d7.into(),
        ];
        let pins = Pins {
            data,
            pclk: self.pclk,
            href: self.href,
            vsync: self.vsync,
            invert_vsync: false,
        };
        let frames = [0; 3].map(|_| psram_buffer(frame_bytes));
        let capture = Capture::new(self.i2s, self.dma, pins, frames);
        capture.start();
        Ok(Camera {
            sensor,
            capture,
            power: Power(pwdn),
        })
    }
}

/// A zeroed buffer in PSRAM, kept for the life of the program. Needs the
/// PSRAM heap [`crate::Board`] sets up.
#[must_use]
pub fn psram_buffer(bytes: usize) -> &'static mut [u8] {
    let mut buffer = Vec::with_capacity_in(bytes, ExternalMemory);
    buffer.resize(bytes, 0);
    buffer.leak()
}
