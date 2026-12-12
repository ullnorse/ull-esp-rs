//! Unified firmware for ull-pocket (ESP32-C6) built on `ull-esp-board-pocket`,
//! `pocket-logic`, `pocket-ui` and the `ull-*` sensor/display drivers.
//!
//! Reads SHT40, BMP580, MAX17048 and LIS2DW12 on the 100 kHz I2C0 sensor bus,
//! draws `pocket-ui` screens into `ull_ssd1681::Framebuffer`, drives full and
//! partial updates on the GDEY0154D67 (SSD1681) e-paper panel, handles UP / OK
//! / DN buttons and user LEDs while awake, and prepares pins + RTC saved state
//! before entering deep sleep on battery.

use core::fmt;

use embassy_embedded_hal::shared_bus::asynch::i2c::I2cDevice;
use embassy_embedded_hal::shared_bus::asynch::spi::SpiDevice;
use embassy_executor::Spawner;
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, NoopRawMutex};
use embassy_sync::mutex::Mutex;
use embassy_time::{Delay, Timer};
use esp_hal::Async;
use esp_hal::gpio::{Event as GpioEvent, Output, WakeupConfig};
use esp_hal::i2c::master::I2c;
use esp_hal::rtc_cntl::sleep::{LowPower, RtcSleepConfig};
use esp_hal::rtc_cntl::{Rtc, SocResetReason};
use esp_hal::spi::master::Spi;
use pocket_logic::config::{LOW_BATTERY_MV, SHAKE_THRESHOLD_MG};
use pocket_logic::{
    Battery, Button, Climate, Event, Next, Pocket, Readings, Refresh, RefreshPlanner, SavedState,
    View, Wake, WakeCause, WakeSources,
};
use portable_atomic::{AtomicU32, Ordering};
use static_cell::{ConstStaticCell, StaticCell};
use ull_bmp580::Bmp580;
use ull_esp_board_pocket::{Board, BoardError, Buttons, Epd, UserLed, WakeInputs};
use ull_esp_platform::i2c::SharedI2cBus;
use ull_lis2dw12::{
    Config as AccelConfig, FullScale, InterruptMode, InterruptOutput, InterruptPinConfig,
    InterruptPolarity, Lis2dw12, OutputDataRate, WakeUpConfig,
};
use ull_max17048::{Max17048, VoltageAlert};
use ull_sht4x::{Repeatability, Sht4x};
use ull_ssd1681::{Color, DeepSleepMode, FRAME_LEN, Framebuffer, Ssd1681};

const FIRMWARE: &str = env!("FIRMWARE_VERSION");
const POLL_MS: u64 = 10;
const SAVED_WORDS: usize = SavedState::ENCODED_LEN / 4;

/// 24-byte `SavedState` stored across deep sleep in RTC fast memory.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static RTC_SAVED: [AtomicU32; SAVED_WORDS] = [const { AtomicU32::new(0) }; SAVED_WORDS];

/// 5 000-byte 1-bit SSD1681 framebuffer kept off the async task stack.
static FRAME: ConstStaticCell<[u8; FRAME_LEN]> = ConstStaticCell::new([0xFF; FRAME_LEN]);
static SPI_BUS: StaticCell<Mutex<NoopRawMutex, Spi<'static, Async>>> = StaticCell::new();

type SharedI2cDev = I2cDevice<'static, CriticalSectionRawMutex, I2c<'static, Async>>;
type EpdSpiDev<'a> = SpiDevice<'static, NoopRawMutex, Spi<'static, Async>, &'a mut Output<'static>>;

pub enum AppError {
    Board(BoardError),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Board(err) => write!(f, "board: {err}"),
        }
    }
}

impl From<BoardError> for AppError {
    fn from(err: BoardError) -> Self {
        Self::Board(err)
    }
}

pub async fn run(_spawner: Spawner) -> Result<(), AppError> {
    let peripherals = esp_hal::init(Board::default_config());
    ull_esp_platform::runtime::init_default_heap();
    ull_esp_platform::runtime::start(peripherals.TIMG0);

    let rtc = Rtc::new(peripherals.RTC_TIMER);
    let lpwr = peripherals.LPWR;
    let mut board = ull_esp_board_pocket::take_board!(peripherals);

    board.charger.set_pad_hold(false);
    board.charger.resume();

    let mut epd_bus = board.epd.into_async()?;
    release_epd_holds(&mut epd_bus);

    let cause = detect_wake_cause(&board.buttons, &board.wake_inputs);
    let usb_present = board.wake_inputs.usb_power.is_low();
    let saved = load_saved_state();

    let i2c_bus = board.i2c0.into_shared()?;
    let mut sensors = Sensors::init(i2c_bus).await;

    let spi_bus = SPI_BUS.init(Mutex::new(epd_bus.spi));
    let mut panel = Panel::new(spi_bus, epd_bus.cs, epd_bus.dc, epd_bus.rst, epd_bus.busy);
    let mut inputs = InputPoller::new(board.buttons, board.wake_inputs, board.user_led);

    let (mut pocket, mut output) = Pocket::wake(Wake {
        cause,
        now_ms: now_ms(&rtc),
        usb_present,
        saved,
        firmware: FIRMWARE,
    });
    log::info!(
        "wake cause={cause:?} usb={usb_present} wakes={}",
        pocket.saved_state().wakes
    );

    let sources = loop {
        let readings = if output.read_sensors {
            Some(sensors.read().await)
        } else {
            None
        };
        if let Some(view) = output.show {
            panel.show(&view).await;
        }
        let until_ms = match output.next {
            Next::Sleep(sources) => break sources,
            Next::Wait { until_ms } => until_ms,
        };
        if let Some(readings) = readings {
            output = pocket.handle(Event::Readings(readings), now_ms(&rtc));
            continue;
        }
        let event = inputs.wait_event(&rtc, until_ms).await;
        output = pocket.handle(event, now_ms(&rtc));
    };

    store_saved_state(pocket.saved_state());
    panel.sleep_and_hold().await;
    sensors.prepare_sleep(sources).await;
    inputs.led.off();
    board.charger.resume();
    board.charger.set_pad_hold(true);

    log::info!("deep sleep sources={sources:?}");
    arm_and_sleep(lpwr, &mut inputs.buttons, &mut inputs.wake, sources)
}

fn now_ms(rtc: &Rtc<'_>) -> u64 {
    rtc.current_time_us() / 1_000
}

fn detect_wake_cause(buttons: &Buttons, wake: &WakeInputs) -> WakeCause {
    if esp_hal::system::reset_reason() != Some(SocResetReason::CoreDeepSleep) {
        return WakeCause::Reset;
    }
    if wake.battery_alert.caused_wakeup() {
        WakeCause::BatteryAlert
    } else if wake.usb_power.caused_wakeup() {
        WakeCause::UsbPlugged
    } else if buttons.up.caused_wakeup() {
        WakeCause::ButtonUp
    } else if buttons.ok.caused_wakeup() {
        WakeCause::ButtonOk
    } else if wake.accel_int1.caused_wakeup() {
        WakeCause::Shake
    } else {
        WakeCause::Reset
    }
}

fn release_epd_holds(epd: &mut Epd) {
    epd.cs.set_pad_hold(false);
    epd.dc.set_pad_hold(false);
    epd.rst.set_pad_hold(false);
    epd.cs.set_high();
    epd.dc.set_high();
    epd.rst.set_high();
}

fn load_saved_state() -> SavedState {
    let mut bytes = [0u8; SavedState::ENCODED_LEN];
    for (index, slot) in RTC_SAVED.iter().enumerate() {
        let word = slot.load(Ordering::SeqCst).to_le_bytes();
        bytes[index * 4..(index + 1) * 4].copy_from_slice(&word);
    }
    SavedState::decode(&bytes).unwrap_or_default()
}

fn store_saved_state(state: SavedState) {
    let bytes = state.encode();
    for (index, slot) in RTC_SAVED.iter().enumerate() {
        let mut word = [0u8; 4];
        word.copy_from_slice(&bytes[index * 4..(index + 1) * 4]);
        slot.store(u32::from_le_bytes(word), Ordering::SeqCst);
    }
}

fn accel_config() -> AccelConfig {
    AccelConfig {
        odr: OutputDataRate::Hz50,
        full_scale: FullScale::G4,
        ..AccelConfig::default()
    }
}

struct Sensors {
    sht40: Sht4x<SharedI2cDev>,
    bmp580: Bmp580<SharedI2cDev>,
    bmp_ready: bool,
    gauge: Max17048<SharedI2cDev>,
    accel: Lis2dw12<SharedI2cDev>,
    accel_ready: bool,
}

impl Sensors {
    async fn init(bus: &'static SharedI2cBus) -> Self {
        let sht40 = Sht4x::new(I2cDevice::new(bus));
        let mut bmp580 = Bmp580::new(I2cDevice::new(bus));
        let mut gauge = Max17048::new(I2cDevice::new(bus));
        let mut accel = Lis2dw12::new(I2cDevice::new(bus));

        let accel_ready = Self::setup_accel(&mut accel).await;
        let bmp_ready = Self::setup_bmp(&mut bmp580).await;
        let _ = gauge
            .set_voltage_alert(VoltageAlert {
                min_mv: LOW_BATTERY_MV,
                max_mv: 4_300,
            })
            .await;
        let _ = gauge.clear_alert().await;

        if accel_ready {
            // Let the first 50 Hz sample settle after soft reset.
            Timer::after_millis(25).await;
        }

        Self {
            sht40,
            bmp580,
            bmp_ready,
            gauge,
            accel,
            accel_ready,
        }
    }

    async fn setup_bmp(bmp: &mut Bmp580<SharedI2cDev>) -> bool {
        let result = async {
            bmp.init(&mut Delay).await?;
            bmp.configure(&mut Delay, &ull_bmp580::Config::default())
                .await
        }
        .await;
        if let Err(err) = &result {
            log::warn!("bmp580 init failed: {err:?}");
        }
        result.is_ok()
    }

    async fn setup_accel(accel: &mut Lis2dw12<SharedI2cDev>) -> bool {
        let cfg = accel_config();
        let result = async {
            accel.init(&mut Delay).await?;
            accel.configure(&cfg).await?;
            accel
                .set_interrupt_pin_config(&InterruptPinConfig {
                    polarity: InterruptPolarity::ActiveLow,
                    output: InterruptOutput::PushPull,
                    mode: InterruptMode::Latched,
                })
                .await?;
            if let Some(wake) =
                WakeUpConfig::from_milli_g(FullScale::G4, u32::from(SHAKE_THRESHOLD_MG), 0)
            {
                accel.enable_wake_up_interrupt(&wake).await?;
            }
            accel.clear_interrupts().await
        }
        .await;
        if let Err(err) = &result {
            log::warn!("lis2dw12 init failed: {err:?}");
        }
        result.is_ok()
    }

    async fn read(&mut self) -> Readings {
        let climate = match self
            .sht40
            .measure_raw(&mut Delay, Repeatability::High)
            .await
        {
            Ok(raw) => {
                let fp = raw.to_fixed_point();
                Some(Climate {
                    temperature_millicelsius: fp.temperature_millicelsius,
                    humidity_hundredths: fp.relative_humidity_hundredths,
                })
            }
            Err(err) => {
                log::warn!("sht40 read failed: {err:?}");
                None
            }
        };

        if !self.bmp_ready {
            self.bmp_ready = Self::setup_bmp(&mut self.bmp580).await;
        }
        let pressure_pa = if self.bmp_ready {
            match self.bmp580.measure_forced(&mut Delay).await {
                Ok(raw) => u32::try_from(raw.pressure_pa()).ok(),
                Err(err) => {
                    log::warn!("bmp580 read failed: {err:?}");
                    self.bmp_ready = false;
                    None
                }
            }
        } else {
            None
        };

        let battery = match (
            self.gauge.vcell_millivolts().await,
            self.gauge.soc_hundredths().await,
        ) {
            (Ok(millivolts), Ok(soc_hundredths)) => {
                let percent = ((soc_hundredths.saturating_add(50)) / 100).min(255) as u8;
                Some(Battery {
                    millivolts,
                    percent,
                })
            }
            (Err(err), _) | (_, Err(err)) => {
                log::warn!("max17048 read failed: {err:?}");
                None
            }
        };

        let accel_mg = if self.accel_ready {
            let cfg = accel_config();
            match self.accel.read_acceleration().await {
                Ok(raw) => {
                    let ug = raw.to_micro_g(cfg.full_scale, cfg.resolution());
                    Some([ug[0] / 1_000, ug[1] / 1_000, ug[2] / 1_000])
                }
                Err(err) => {
                    log::warn!("lis2dw12 read failed: {err:?}");
                    None
                }
            }
        } else {
            None
        };

        log_readings(climate, pressure_pa, battery, accel_mg);

        Readings {
            climate,
            pressure_pa,
            battery,
        }
    }

    async fn prepare_sleep(&mut self, sources: WakeSources) {
        let _ = self
            .gauge
            .set_voltage_alert(VoltageAlert {
                min_mv: LOW_BATTERY_MV,
                max_mv: 4_300,
            })
            .await;
        let _ = self.gauge.clear_alert().await;

        if self.bmp_ready {
            let _ = self.bmp580.interrupt_status().await;
        }

        if self.accel_ready {
            if sources.shake {
                let low_power_cfg = AccelConfig {
                    odr: OutputDataRate::Hz12_5,
                    full_scale: FullScale::G4,
                    ..AccelConfig::default()
                };
                let _ = self.accel.configure(&low_power_cfg).await;
                if let Some(wake) =
                    WakeUpConfig::from_milli_g(FullScale::G4, u32::from(SHAKE_THRESHOLD_MG), 0)
                {
                    let _ = self.accel.enable_wake_up_interrupt(&wake).await;
                }
            } else {
                let _ = self.accel.power_down().await;
            }
            let _ = self.accel.clear_interrupts().await;
        }
    }
}

fn log_readings(
    climate: Option<Climate>,
    pressure_pa: Option<u32>,
    battery: Option<Battery>,
    accel_mg: Option<[i32; 3]>,
) {
    match (climate, pressure_pa, battery, accel_mg) {
        (Some(c), Some(pa), Some(bat), Some([ax, ay, az])) => {
            let tenths = round_tenths(c.temperature_millicelsius);
            let sign = if tenths < 0 { "-" } else { "" };
            let abs = tenths.unsigned_abs();
            let rh = (u32::from(c.humidity_hundredths) + 50) / 100;
            let hpa = (pa + 50) / 100;
            log::info!(
                "sensors temp={sign}{}.{}C rh={rh}% pressure={hpa}hPa battery={}mV ({}%) accel=[{ax}, {ay}, {az}]mg",
                abs / 10,
                abs % 10,
                bat.millivolts,
                bat.percent.min(100),
            );
        }
        _ => {
            log::info!(
                "sensors climate={climate:?} pressure_pa={pressure_pa:?} battery={battery:?} accel_mg={accel_mg:?}"
            );
        }
    }
}

fn round_tenths(millicelsius: i32) -> i32 {
    if millicelsius >= 0 {
        (millicelsius + 50) / 100
    } else {
        -((-millicelsius + 50) / 100)
    }
}

struct Panel {
    spi_bus: &'static Mutex<NoopRawMutex, Spi<'static, Async>>,
    cs: Output<'static>,
    dc: Output<'static>,
    rst: Output<'static>,
    busy: esp_hal::gpio::Input<'static>,
    frame: Framebuffer<'static>,
    planner: RefreshPlanner,
    initialized: bool,
}

impl Panel {
    fn new(
        spi_bus: &'static Mutex<NoopRawMutex, Spi<'static, Async>>,
        cs: Output<'static>,
        dc: Output<'static>,
        rst: Output<'static>,
        busy: esp_hal::gpio::Input<'static>,
    ) -> Self {
        let mut frame = Framebuffer::new(FRAME.take());
        frame.clear(Color::White);
        Self {
            spi_bus,
            cs,
            dc,
            rst,
            busy,
            frame,
            planner: RefreshPlanner::new(),
            initialized: false,
        }
    }

    async fn show(&mut self, view: &View) {
        if let Err(err) = pocket_ui::draw(view, &mut self.frame) {
            log::error!("ui draw failed: {err}");
            return;
        }
        let refresh = self.planner.plan(view);
        let bytes = self.frame.as_bytes();
        let spi_dev: EpdSpiDev<'_> = SpiDevice::new(self.spi_bus, &mut self.cs);
        let mut epd = Ssd1681::new(spi_dev, &mut self.dc, &mut self.rst, &mut self.busy, Delay);

        let result = async {
            if !self.initialized {
                epd.init().await?;
                self.initialized = true;
            }
            match refresh {
                Refresh::Full => epd.display_full(bytes).await,
                Refresh::Partial => epd.display_partial(bytes).await,
            }
        }
        .await;

        let kind = match refresh {
            Refresh::Full => "full",
            Refresh::Partial => "partial",
        };
        let name = view_name(view);
        match result {
            Ok(()) => log::info!("epd {kind} view={name}"),
            Err(err) => log::error!("epd {kind} view={name} failed: {err:?}"),
        }
    }

    async fn sleep_and_hold(&mut self) {
        if self.initialized {
            let spi_dev: EpdSpiDev<'_> = SpiDevice::new(self.spi_bus, &mut self.cs);
            let mut epd = Ssd1681::new(spi_dev, &mut self.dc, &mut self.rst, &mut self.busy, Delay);
            if let Err(err) = epd.deep_sleep(DeepSleepMode::Mode1).await {
                log::warn!("epd deep_sleep failed: {err:?}");
            }
            self.initialized = false;
        }
        self.dc.set_low();
        self.cs.set_high();
        self.rst.set_high();
        self.dc.set_pad_hold(true);
        self.cs.set_pad_hold(true);
        self.rst.set_pad_hold(true);
    }
}

fn view_name(view: &View) -> &'static str {
    match view {
        View::Main(_) => "main",
        View::Info(_) => "info",
        View::ChargeMe { .. } => "charge-me",
        View::Blank => "blank",
    }
}

struct InputPoller {
    buttons: Buttons,
    wake: WakeInputs,
    led: UserLed,
    was_down: [bool; 3],
    was_usb: bool,
}

impl InputPoller {
    fn new(buttons: Buttons, wake: WakeInputs, mut led: UserLed) -> Self {
        let down = [
            buttons.up.is_low(),
            buttons.ok.is_low(),
            buttons.dn.is_low(),
        ];
        led.set(down[0] || down[2], down[1] || down[2]);
        let was_usb = wake.usb_power.is_low();
        Self {
            buttons,
            wake,
            led,
            was_down: down,
            was_usb,
        }
    }

    async fn wait_event(&mut self, rtc: &Rtc<'_>, until_ms: Option<u64>) -> Event {
        loop {
            let down = [
                self.buttons.up.is_low(),
                self.buttons.ok.is_low(),
                self.buttons.dn.is_low(),
            ];
            self.led.set(down[0] || down[2], down[1] || down[2]);

            let edges = [
                (down[0] && !self.was_down[0], Button::Up),
                (down[1] && !self.was_down[1], Button::Ok),
                (down[2] && !self.was_down[2], Button::Down),
            ];
            self.was_down = down;

            for (pressed, button) in edges {
                if pressed {
                    log::info!("button {button:?}");
                    return Event::Button(button);
                }
            }

            let usb = self.wake.usb_power.is_low();
            if usb != self.was_usb {
                self.was_usb = usb;
                log::info!("usb present={usb}");
                return Event::UsbChanged(usb);
            }

            if until_ms.is_some_and(|deadline| now_ms(rtc) >= deadline) {
                return Event::Timeout;
            }

            Timer::after_millis(POLL_MS).await;
        }
    }
}

fn arm_and_sleep(
    lpwr: esp_hal::peripherals::LPWR<'static>,
    buttons: &mut Buttons,
    wake: &mut WakeInputs,
    sources: WakeSources,
) -> ! {
    let lp_wake = WakeupConfig::default().with_low_power_path(true);
    let candidates = [
        (sources.battery_alert, &mut wake.battery_alert),
        (sources.usb_plug, &mut wake.usb_power),
        (sources.button_up, &mut buttons.up),
        (sources.shake, &mut wake.accel_int1),
        (sources.button_ok, &mut buttons.ok),
    ];
    for (armed, pin) in candidates {
        if armed {
            pin.listen(GpioEvent::LowLevel);
            let _ = pin.apply_wakeup_config(&lp_wake);
        }
    }
    LowPower::new(lpwr).sleep_deep(RtcSleepConfig::deep())
}
