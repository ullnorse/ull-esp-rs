//! Restarts the device when it stops making progress.
//!
//! Two layers:
//!
//! - A [`Pulse`] per task (or core, via [`spawn_core_heartbeat`]) that matters.
//!   The task promises its next beat within a deadline; a watchdog task checks
//!   the pulses every second and, when one is late, reboots with a
//!   [`NoteKind::Stall`] note naming it.
//! - A hardware watchdog fed by that same task ONLY while all registered pulses
//!   are fresh. If the executor itself stops (a task that never yields, an
//!   interrupt storm), nothing feeds it and the chip resets after
//!   [`HARDWARE_TIMEOUT`]:
//!   - Normally `TIMG1`'s main-system watchdog (`MWDT`).
//!   - On classic `esp32` with dual-core coherent PSRAM (`Evenodd` / `LowHigh`),
//!     `esp-hal` reserves `TIMG1` MWDT Stage 0 (Level-4 ISR) for the WDT-3.15
//!     cache-livelock workaround and auto-feeds `TIMG1` every 20 ms. When
//!     `TIMG1`'s WDT is already enabled, [`Watchdog::start`] leaves `TIMG1`
//!     completely untouched and automatically uses the RTC watchdog (`RWDT` via
//!     `LPWR`) configured with `Stage0 = ResetSystem`.
//!
//! ```ignore
//! watchdog::start(spawner, peripherals.TIMG1, peripherals.LPWR, &[&fleet::PULSE])?;
//! ```

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::peripherals::{LPWR, TIMG1};
#[cfg(feature = "esp32")]
use esp_hal::rtc_cntl::{Rtc, Rwdt, RwdtStage, RwdtStageAction};
use esp_hal::timer::timg::{MwdtStage, TimerGroup, Wdt};

use crate::error::EspError;
use crate::restart::{self, NoteKind};

/// The hardware watchdog resets the chip when not fed for this long.
pub const HARDWARE_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_PERIOD: Duration = Duration::from_secs(1);

/// A task's promise to report progress. Starts disarmed: a pulse is checked
/// only after its first beat.
pub struct Pulse {
    name: &'static str,
    armed: AtomicBool,
    /// Milliseconds since boot, wrapping.
    deadline_ms: AtomicU32,
}

impl Pulse {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            armed: AtomicBool::new(false),
            deadline_ms: AtomicU32::new(0),
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Promises the next beat within `within`. Keep it under 24 days.
    pub fn beat_within(&self, within: Duration) {
        let deadline = now_ms().wrapping_add(within.as_millis() as u32);
        self.deadline_ms.store(deadline, Ordering::Relaxed);
        self.armed.store(true, Ordering::Release);
    }

    /// Stops checking this pulse until its next beat.
    pub fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
    }

    fn is_late(&self, now: u32) -> bool {
        self.armed.load(Ordering::Acquire)
            && (now.wrapping_sub(self.deadline_ms.load(Ordering::Relaxed)) as i32) > 0
    }
}

fn now_ms() -> u32 {
    Instant::now().as_millis() as u32
}

/// Hardware watchdog peripherals (`TIMG1`, plus `LPWR` for automatic `RWDT`
/// fallback when `TIMG1` is reserved by `esp-hal`'s WDT-3.15 workaround on
/// dual-core PSRAM ESP32), held by a board until the app starts the watchdog.
pub struct Watchdog {
    timg1: TIMG1<'static>,
    lpwr: Option<LPWR<'static>>,
}

impl Watchdog {
    /// Creates a [`Watchdog`] owning both `TIMG1` and `LPWR`.
    pub fn new(timg1: TIMG1<'static>, lpwr: LPWR<'static>) -> Self {
        Self {
            timg1,
            lpwr: Some(lpwr),
        }
    }

    /// Creates a `TIMG1`-only [`Watchdog`] for single-core boards (such as
    /// `ull-pocket`) that keep `LPWR` free for deep sleep.
    ///
    /// Panics in [`Self::start`] on `esp32` if `TIMG1`'s WDT is already enabled.
    pub fn from_timg1(timg1: TIMG1<'static>) -> Self {
        Self { timg1, lpwr: None }
    }

    /// Starts the watchdog task and the hardware watchdog (`RWDT` when `TIMG1`
    /// is already in use by WDT-3.15 on `esp32`, otherwise `TIMG1` MWDT).
    pub fn start(
        self,
        spawner: Spawner,
        pulses: &'static [&'static Pulse],
    ) -> Result<(), EspError> {
        // Read the last restart before anything can leave a new note.
        let _ = restart::last();

        #[cfg(feature = "esp32")]
        if TIMG1::regs().wdtconfig0().read().wdt_en().bit_is_set() {
            let _lpwr = self.lpwr.expect(
                "TIMG1 watchdog is already enabled (esp-hal WDT-3.15 dual-core PSRAM cache-livelock workaround); pass LPWR to Watchdog::new so Watchdog can use RWDT",
            );
            // Leave `self.timg1` untouched: calling `TimerGroup::new` would
            // reset `TIMG1` and disarm the WDT-3.15 workaround.
            let _ = self.timg1;
            #[allow(unsafe_code)]
            // SAFETY: `_lpwr` proves exclusive ownership of `LPWR`, which holds
            // the RWDT registers on ESP32. `Rtc::new` only stores the zero-sized
            // `RTC_TIMER` token (dropped immediately) while `Rwdt` touches only
            // `LPWR`'s watchdog registers.
            let mut rwdt = Rtc::new(unsafe { esp_hal::peripherals::RTC_TIMER::steal() }).rwdt;
            rwdt.set_timeout(
                RwdtStage::Stage0,
                esp_hal::time::Duration::from_millis(HARDWARE_TIMEOUT.as_millis()),
            );
            rwdt.enable();
            rwdt.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetSystem);
            rwdt.feed();
            log::info!(
                "watchdog: TIMG1 reserved by WDT-3.15, armed RWDT ({} s)",
                HARDWARE_TIMEOUT.as_secs()
            );
            spawner.spawn(
                watchdog_task(HardwareWdt::Rwdt(rwdt), pulses)
                    .map_err(|_| EspError::TaskSpawn("watchdog"))?,
            );
            return Ok(());
        }

        let _ = self.lpwr;
        let mut wdt = TimerGroup::new(self.timg1).wdt;
        wdt.set_timeout(
            MwdtStage::Stage0,
            esp_hal::time::Duration::from_millis(HARDWARE_TIMEOUT.as_millis()),
        );
        wdt.enable();
        wdt.feed();
        spawner.spawn(
            watchdog_task(HardwareWdt::Timg1(wdt), pulses)
                .map_err(|_| EspError::TaskSpawn("watchdog"))?,
        );
        Ok(())
    }
}

/// Starts the watchdog task and the hardware watchdog (`RWDT` on dual-core
/// PSRAM `esp32` when `TIMG1` is already enabled by WDT-3.15, otherwise `TIMG1`
/// MWDT).
pub fn start(
    spawner: Spawner,
    timg1: TIMG1<'static>,
    lpwr: LPWR<'static>,
    pulses: &'static [&'static Pulse],
) -> Result<(), EspError> {
    Watchdog::new(timg1, lpwr).start(spawner, pulses)
}

/// Spawns a lightweight periodic heartbeat task on `spawner` (for instance
/// Core 1 / `AppCpu`'s executor) that arms and beats `pulse` every `period` so
/// Core 0's [`Watchdog`] reboots the chip if that executor stalls.
pub fn spawn_core_heartbeat(
    spawner: Spawner,
    pulse: &'static Pulse,
    period: Duration,
) -> Result<(), EspError> {
    let period = period.max(Duration::from_millis(50));
    let budget = (period * 3).max(CHECK_PERIOD * 3);
    pulse.beat_within(budget);
    spawner.spawn(
        core_heartbeat_task(pulse, period, budget)
            .map_err(|_| EspError::TaskSpawn("core-heartbeat"))?,
    );
    Ok(())
}

enum HardwareWdt {
    Timg1(Wdt<TIMG1<'static>>),
    #[cfg(feature = "esp32")]
    Rwdt(Rwdt),
}

impl HardwareWdt {
    fn feed(&mut self) {
        match self {
            Self::Timg1(wdt) => wdt.feed(),
            #[cfg(feature = "esp32")]
            Self::Rwdt(rwdt) => rwdt.feed(),
        }
    }
}

#[embassy_executor::task]
async fn watchdog_task(mut wdt: HardwareWdt, pulses: &'static [&'static Pulse]) {
    loop {
        let now = now_ms();
        if let Some(late) = pulses.iter().find(|pulse| pulse.is_late(now)) {
            log::error!("watchdog: {} stopped reporting progress", late.name);
            restart::reboot(NoteKind::Stall, late.name);
        }
        wdt.feed();
        Timer::after(CHECK_PERIOD).await;
    }
}

#[embassy_executor::task(pool_size = 2)]
async fn core_heartbeat_task(pulse: &'static Pulse, period: Duration, budget: Duration) {
    loop {
        pulse.beat_within(budget);
        Timer::after(period).await;
    }
}
