//! Analog clock on a round 1.28" 240 x 240 GC9A01 TFT: the real-hardware
//! counterpart of jumperwire's simulated ESP32-C3 `round_clock`, with the same
//! driver, drawing, start time and console lines. Wiring: `../WIRING.md`.

use core::fmt;

use embassy_embedded_hal::shared_bus::asynch::spi::SpiDevice;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Delay, Instant, Timer};
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::spi::Mode;
use esp_hal::spi::master::Config as SpiConfig;
use esp_hal::time::Rate;
use esp_println::println;
use static_cell::ConstStaticCell;
use ull_esp_board_s3_devkitc::{Board, BoardError};
use ull_gc9a01::{Config, FRAME_LEN, Framebuffer, Gc9a01, Orientation};

use crate::clock_face;

/// The GC9A01 takes writes up to 100 MHz (10 ns cycle, datasheet Table 48) and
/// the simulated C3 clock runs at 40 MHz. 20 MHz leaves margin for the ringing
/// and crosstalk of breadboard jumper wires; a full frame still takes only
/// about 50 ms. The pixels are the same at any speed.
const SPI_MHZ: u32 = 20;

/// Panel settings: `Rotate180` renders upright with the 7-pin GC9A01 header at
/// the top (`board.json` in jumperwire and the breadboard mounting). Change
/// them here if your module is mounted another way: see `../WIRING.md`.
fn panel_config() -> Config {
    Config {
        orientation: Orientation::Rotate180,
        ..Config::default()
    }
}

/// The time the clock starts at, seconds after midnight.
const START_S: u64 = 10 * 3600 + 8 * 60;

/// One whole frame, 115 200 bytes: too large for the stack.
static FRAME: ConstStaticCell<[u8; FRAME_LEN]> = ConstStaticCell::new([0; FRAME_LEN]);

type DisplayError = ull_gc9a01::Error<
    embassy_embedded_hal::shared_bus::SpiDeviceError<
        esp_hal::spi::Error,
        core::convert::Infallible,
    >,
>;

pub enum AppError {
    Board(BoardError),
    Init(DisplayError),
    Flush(DisplayError),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Board(e) => write!(f, "board: {e}"),
            Self::Init(e) => write!(f, "gc9a01 init: {e:?}"),
            Self::Flush(e) => write!(f, "gc9a01 flush: {e:?}"),
        }
    }
}

impl From<BoardError> for AppError {
    fn from(e: BoardError) -> Self {
        Self::Board(e)
    }
}

pub async fn run(_spawner: embassy_executor::Spawner) -> Result<(), AppError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0);
    let board = ull_esp_board_s3_devkitc::take_board!(peripherals);

    // Wiring for this setup, not a board feature: the display's D/C, reset and
    // backlight lines.
    let dc = Output::new(peripherals.GPIO4, Level::High, OutputConfig::default());
    let rst = Output::new(peripherals.GPIO5, Level::High, OutputConfig::default());
    // Off until the first frame is in the panel's memory.
    let backlight = Output::new(peripherals.GPIO6, Level::Low, OutputConfig::default());

    let spi_config = SpiConfig::default()
        .with_frequency(Rate::from_mhz(SPI_MHZ))
        .with_mode(Mode::_0);
    let bus: Mutex<NoopRawMutex, _> = Mutex::new(board.spi2.into_async_with_config(spi_config)?);
    let spi = SpiDevice::new(&bus, board.spi2_cs.into_output());
    println!("gc9a01: SCL GPIO12, SDA GPIO11, DC GPIO4, CS GPIO10, RST GPIO5");

    let mut display =
        Gc9a01::with_config(spi, dc, rst, Delay, panel_config()).with_backlight(backlight);
    display.init().await.map_err(AppError::Init)?;
    println!("tft on");

    let mut frame = Framebuffer::full(FRAME.take());
    let mut shown = u64::MAX;
    loop {
        let t = Instant::now().as_secs();
        if t == shown {
            Timer::after_millis(10).await;
            continue;
        }
        let first = shown == u64::MAX;
        shown = t;
        let now = START_S + t;
        let (h, m, s) = (
            (now / 3600 % 24) as u8,
            (now / 60 % 60) as u8,
            (now % 60) as u8,
        );
        let Ok(()) = clock_face::draw_clock_face(&mut frame, h, m, s);
        display.flush(&frame).await.map_err(AppError::Flush)?;
        if first {
            display.set_backlight(true).map_err(AppError::Flush)?;
            println!("clock face");
        }
        println!("{:02}:{:02}:{:02}", h, m, s);
    }
}
