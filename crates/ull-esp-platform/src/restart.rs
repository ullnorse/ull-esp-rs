//! Restart reasons that survive the reset, an emergency shutdown hook, and a
//! dual-core-safe panic handler.
//!
//! Reset on purpose with [`reboot`] instead of `software_reset`, so the next
//! boot knows why. Register an actuator / strapping-pin cutoff with
//! [`set_emergency_shutdown`] so panics and reboots drive outputs safe in
//! microseconds before logging or resetting. The next boot reads the reason
//! with [`last`] and the fleet agent reports it.

use core::cell::RefCell;
use core::fmt::Write as _;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use esp_hal::rtc_cntl::SocResetReason;
use portable_atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use ull_esp_core::restart::{self as core_restart, ChipReset, DetailWriter, NOTE_WORDS};

pub use ull_esp_core::restart::{Cause, NoteKind, Restart};

/// Survives software and watchdog resets; zeroed on power-on.
#[cfg_attr(feature = "esp32", esp_hal::ram(unstable(rtc_slow, persistent)))]
#[cfg_attr(not(feature = "esp32"), esp_hal::ram(unstable(rtc_fast, persistent)))]
static NOTE: [AtomicU32; NOTE_WORDS] = [const { AtomicU32::new(0) }; NOTE_WORDS];

static LAST: Mutex<CriticalSectionRawMutex, RefCell<Option<Restart>>> =
    Mutex::new(RefCell::new(None));

static EMERGENCY_SHUTDOWN: AtomicUsize = AtomicUsize::new(0);
static PANICKING: AtomicBool = AtomicBool::new(false);

/// How long the first panicking core waits for UART FIFO drain before reset.
const PANIC_RESET_DELAY_US: u32 = 200_000;
/// How long a second panicking core spins before reset while the first writes
/// its RTC note and log line.
const SECOND_PANIC_RESET_DELAY_US: u32 = 100_000;

/// Registers a lock-free emergency shutdown hook invoked immediately at the
/// start of [`on_panic`] (before any logging, mutex acquisition, or delay) and
/// before [`reboot`] resets the SoC.
pub fn set_emergency_shutdown(hook: fn()) {
    EMERGENCY_SHUTDOWN.store(hook as usize, Ordering::Release);
}

#[inline(always)]
fn run_emergency_shutdown() {
    let raw = EMERGENCY_SHUTDOWN.load(Ordering::Acquire);
    if raw != 0 {
        #[allow(unsafe_code)]
        // SAFETY: `EMERGENCY_SHUTDOWN` holds either `0` or a valid `fn()`
        // pointer stored by `set_emergency_shutdown`.
        let hook: fn() = unsafe { core::mem::transmute::<usize, fn()>(raw) };
        hook();
    }
}

/// Why this boot happened. The first call reads and clears the note, so a
/// later reset that leaves none is not blamed on an old one; call it early
/// (the board and the fleet agent do).
pub fn last() -> Restart {
    LAST.lock(|last| {
        last.borrow_mut()
            .get_or_insert_with(|| {
                let words = read_note();
                write_note(&[0; NOTE_WORDS]);
                Restart::new(chip_reset(), core_restart::decode(&words))
            })
            .clone()
    })
}

/// Leaves a note, runs any registered emergency shutdown hook, and resets the
/// device.
pub fn reboot(kind: NoteKind, detail: &str) -> ! {
    // Read the previous note first, or this one would be cleared by it.
    let _ = last();
    note_and_reset(kind, detail)
}

/// Without touching [`LAST`], which a panic may have left borrowed.
fn note_and_reset(kind: NoteKind, detail: &str) -> ! {
    run_emergency_shutdown();
    record_note(kind, detail);
    esp_hal::system::software_reset()
}

fn record_note(kind: NoteKind, detail: &str) {
    let mut words = [0u32; NOTE_WORDS];
    core_restart::encode(kind, detail, &mut words);
    write_note(&words);
}

/// The panic handler: guard dual-core and hook re-entrancy, kill actuators
/// immediately, persist the RTC note before logging, drain UART briefly, and
/// reset.
#[panic_handler]
fn on_panic(info: &core::panic::PanicInfo<'_>) -> ! {
    if PANICKING.swap(true, Ordering::AcqRel) {
        esp_hal::rom::ets_delay_us(SECOND_PANIC_RESET_DELAY_US);
        esp_hal::system::software_reset();
    }

    run_emergency_shutdown();

    let mut detail = DetailWriter::new();
    if let Some(location) = info.location() {
        let _ = write!(
            detail,
            "{}:{}: ",
            core_restart::short_path(location.file()),
            location.line()
        );
    }
    let _ = write!(detail, "{}", info.message());
    record_note(NoteKind::Panic, detail.as_str());

    log::error!("PANIC: {info}");
    esp_hal::rom::ets_delay_us(PANIC_RESET_DELAY_US);
    esp_hal::system::software_reset()
}

fn read_note() -> [u32; NOTE_WORDS] {
    core::array::from_fn(|index| NOTE[index].load(Ordering::SeqCst))
}

fn write_note(words: &[u32; NOTE_WORDS]) {
    for (slot, word) in NOTE.iter().zip(words) {
        slot.store(*word, Ordering::SeqCst);
    }
}

fn chip_reset() -> ChipReset {
    let reason = esp_hal::system::reset_reason();
    if let Some(reset) = reason.and_then(cpu_reset) {
        return reset;
    }
    match reason {
        Some(SocResetReason::ChipPowerOn) => ChipReset::PowerOn,
        Some(SocResetReason::CoreSw) => ChipReset::Software,
        Some(
            SocResetReason::CoreMwdt0
            | SocResetReason::CoreMwdt1
            | SocResetReason::CoreRtcWdt
            | SocResetReason::SysRtcWdt,
        ) => ChipReset::Watchdog,
        Some(SocResetReason::SysBrownOut) => ChipReset::Brownout,
        Some(SocResetReason::CoreDeepSleep) => ChipReset::DeepSleep,
        _ => ChipReset::Other,
    }
}

// The CPU-level reset variants are named differently on each chip: the ESP32,
// ESP32-C3 and ESP32-C6 number the core (`Cpu0*`), while the ESP32-S3 does not
// (`Cpu*`, one value shared by both cores) and has a CPU software reset of its own.

#[cfg(feature = "esp32")]
fn cpu_reset(reason: SocResetReason) -> Option<ChipReset> {
    match reason {
        SocResetReason::CpuMwdt0 | SocResetReason::Cpu0RtcWdt => Some(ChipReset::Watchdog),
        SocResetReason::Cpu0Sw => Some(ChipReset::Software),
        _ => None,
    }
}

#[cfg(any(feature = "esp32c3", feature = "esp32c6"))]
fn cpu_reset(reason: SocResetReason) -> Option<ChipReset> {
    match reason {
        SocResetReason::Cpu0Mwdt0
        | SocResetReason::Cpu0Mwdt1
        | SocResetReason::Cpu0RtcWdt
        | SocResetReason::SysSuperWdt => Some(ChipReset::Watchdog),
        SocResetReason::Cpu0Sw => Some(ChipReset::Software),
        _ => None,
    }
}

#[cfg(feature = "esp32s3")]
fn cpu_reset(reason: SocResetReason) -> Option<ChipReset> {
    match reason {
        SocResetReason::CpuMwdt0
        | SocResetReason::CpuMwdt1
        | SocResetReason::CpuRtcWdt
        | SocResetReason::SysSuperWdt => Some(ChipReset::Watchdog),
        SocResetReason::CpuSw => Some(ChipReset::Software),
        _ => None,
    }
}
