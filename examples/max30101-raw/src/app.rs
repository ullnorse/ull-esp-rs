//! Streams raw MAX30101 red and IR samples over the console as CSV. No
//! heart-rate or SpO2 algorithm, no Wi-Fi, no updates.
//!
//! Output lines: `t_ms,red,ir` per sample, `# lost N` when the sensor FIFO
//! overflowed, and `# ...` comments at start. Nothing else is logged, so the
//! stream can be captured as is (`grep -E '^[0-9#]'` drops bootloader text).

use core::fmt;

use embassy_futures::select::{Either, select};
use embassy_time::{Delay, Instant, Timer};
use esp_hal::gpio::{Input, InputConfig, Pull};
use esp_println::println;
use ull_esp_board_s3_devkitc::{Board, BoardError};
use ull_max30101::{
    AdcRange, AlmostFull, Config, FifoConfig, InterruptEnable, LedAmplitudes, Max30101, Mode,
    PulseWidth, Sample, SampleAveraging, SampleRate, Spo2Config,
};

/// Sample rate 100 sps averaged by 4 gives 25 FIFO samples per second.
const SAMPLE_PERIOD_MS: u64 = 40;

/// LED pulse amplitude, 0.2 mA per step: 0x1F is 6.2 mA typical. Raise it if
/// the signal is weak; lower it if the ADC saturates (262143 at 18 bits).
const LED_AMPLITUDE: u8 = 0x1F;

/// How long to wait for INT before reading the FIFO anyway (and saying so).
const INT_TIMEOUT_MS: u64 = 2_000;

type Sensor = Max30101<esp_hal::i2c::master::I2c<'static, esp_hal::Async>>;

pub enum AppError {
    Board(BoardError),
    Sensor(ull_max30101::Error<esp_hal::i2c::master::Error>),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Board(e) => write!(f, "board: {e}"),
            Self::Sensor(e) => write!(f, "max30101: {e:?}"),
        }
    }
}

impl From<BoardError> for AppError {
    fn from(e: BoardError) -> Self {
        Self::Board(e)
    }
}

impl From<ull_max30101::Error<esp_hal::i2c::master::Error>> for AppError {
    fn from(e: ull_max30101::Error<esp_hal::i2c::master::Error>) -> Self {
        Self::Sensor(e)
    }
}

pub async fn run(_spawner: embassy_executor::Spawner) -> Result<(), AppError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0, peripherals.FROM_CPU_INTR0);
    let board = ull_esp_board_s3_devkitc::take_board!(peripherals);

    // Wiring for this setup, not a board feature: Heart rate 4 click INT to
    // GPIO4, open-drain active low. Enable the internal pull-up in case the
    // click has none.
    let mut int = Input::new(
        peripherals.GPIO4,
        InputConfig::default().with_pull(Pull::Up),
    );

    let mut sensor: Sensor = Max30101::new(board.i2c0.into_async()?);
    let mut delay = Delay;

    // Reset, then check PART_ID (0x15).
    sensor.init(&mut delay).await?;

    sensor
        .configure(&Config {
            mode: Mode::Spo2,
            spo2: Spo2Config {
                adc_range: AdcRange::Na4096,
                sample_rate: SampleRate::Hz100,
                pulse_width: PulseWidth::Us411, // 18-bit
            },
            leds: LedAmplitudes {
                red: LED_AMPLITUDE,
                ir: LED_AMPLITUDE,
                green: 0,
            },
            fifo: FifoConfig {
                averaging: SampleAveraging::X4,
                rollover: true,
                almost_full: AlmostFull::default(), // INT at 17 unread samples
            },
        })
        .await?;
    sensor
        .set_interrupt_enable(InterruptEnable {
            a_full: true,
            ..InterruptEnable::default()
        })
        .await?;
    // Temperature after configure: the conversion needs the sensor running,
    // not the post-reset MODE 000.
    let temperature = sensor.read_die_temperature(&mut delay).await?;
    println!("# die_temp_c {:.4}", temperature.celsius());
    let start_ms = Instant::now().as_millis();
    println!("# spo2 100 sps, 18 bit, averaging 4, 25 samples/s");
    println!("t_ms,red,ir");

    let mut buffer = [Sample::default(); 32];
    // Samples seen so far, lost ones included: t_ms is nominal sample time
    // from the sensor clock, not the time of the read.
    let mut index: u64 = 0;
    loop {
        let timed_out = matches!(
            select(int.wait_for_low(), Timer::after_millis(INT_TIMEOUT_MS)).await,
            Either::Second(())
        );
        if timed_out {
            println!("# no INT in {INT_TIMEOUT_MS} ms, reading anyway");
        }
        // Status first: reading it clears the flags and releases INT.
        sensor.interrupt_status().await?;
        loop {
            let read = sensor.read_fifo(&mut buffer).await?;
            if read.lost > 0 {
                println!("# lost {}", read.lost);
                index += u64::from(read.lost);
            }
            for sample in &buffer[..read.samples] {
                let t_ms = start_ms + SAMPLE_PERIOD_MS * (index + 1);
                println!(
                    "{},{},{}",
                    t_ms,
                    sample.red.unwrap_or(0),
                    sample.ir.unwrap_or(0)
                );
                index += 1;
            }
            if read.samples < buffer.len() {
                break;
            }
        }
    }
}
