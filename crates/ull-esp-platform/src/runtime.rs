use embassy_executor::Spawner;
use esp_hal::clock::CpuClock;
use esp_hal::peripherals::TIMG0;
use esp_hal::timer::timg::TimerGroup;

pub fn max_clock_config() -> esp_hal::Config {
    esp_hal::Config::default().with_cpu_clock(CpuClock::max())
}

/// Starts logging over the serial port, in esp-println's line format.
pub fn init_logger(level: log::LevelFilter) {
    static LOGGER: Logger = Logger;
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
}

/// esp-println's own logger writes a whole line with interrupts off, 13 ms
/// for 150 bytes at 115200 baud. That overran the camera's DMA ring at every
/// line, so this one lets interrupts in after every [`LOG_CHUNK`] bytes. Only
/// an interrupt or another thread that logs can split a line.
struct Logger;

/// 1.4 ms at 115200 baud.
const LOG_CHUNK: usize = 16;

struct ChunkedPrinter;

impl core::fmt::Write for ChunkedPrinter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for chunk in s.as_bytes().chunks(LOG_CHUNK) {
            esp_println::Printer::write_bytes(chunk);
        }
        Ok(())
    }
}

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        use core::fmt::Write as _;
        let color = match record.level() {
            log::Level::Error => "\x1b[31m",
            log::Level::Warn => "\x1b[33m",
            log::Level::Info => "\x1b[32m",
            log::Level::Debug => "\x1b[34m",
            log::Level::Trace => "\x1b[35m",
        };
        let _ = writeln!(
            ChunkedPrinter,
            "{color}{} ({}) - {}\x1b[0m",
            record.level(),
            _esp_println_timestamp(),
            record.args()
        );
    }

    fn flush(&self) {}
}

/// The internal-RAM heap: 64 KiB in `.bss`, plus on the ESP32 the 96 KiB of
/// `dram2_seg` the second-stage bootloader used and nothing else does
/// (esp-hal `memory.x`: 98768 bytes from `0x3FFE7E30`). Wi-Fi buffers come
/// from here.
pub fn init_default_heap() {
    esp_alloc::heap_allocator!(size: 64 * 1024);
    #[cfg(feature = "esp32")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 96 * 1024);
}

pub fn start(timg0: TIMG0<'static>) {
    let timg0 = TimerGroup::new(timg0);
    esp_rtos::start(timg0.timer0);
}

/// What [`run_app`] leaves on the unused main stack.
const PAINT: u32 = 0xA5A5_A5A5;

/// The main stack from `_stack_end_cpu0`, its lowest byte, to
/// `_stack_start_cpu0` (esp-hal linker scripts), and the lowest word past
/// esp-hal's guard word, which sits `ESP_HAL_CONFIG_STACK_GUARD_OFFSET` (60
/// by default) up from the end under a watchpoint and must not be written.
#[allow(unsafe_code)]
fn main_stack() -> (usize, usize, *mut u32) {
    unsafe extern "C" {
        static _stack_start_cpu0: u32;
        static _stack_end_cpu0: u32;
    }
    let end = (&raw const _stack_end_cpu0).cast_mut();
    let top = (&raw const _stack_start_cpu0).addr();
    (end.addr(), top, end.wrapping_add(16))
}

/// Fills the main stack from past the guard to 256 bytes below `here`. Not
/// inlined, so its own small frame is all that lies below `here`.
#[inline(never)]
#[allow(unsafe_code)]
fn paint_main_stack() {
    let here = core::hint::black_box(0u32);
    let below = core::ptr::from_ref(&here).addr() - 256;
    let mut word = main_stack().2;
    while word.addr() < below {
        // SAFETY: an unused, aligned word of the main stack below this frame.
        unsafe { word.write_volatile(PAINT) };
        word = word.wrapping_add(1);
    }
}

/// The deepest main-stack use since [`run_app`] painted it, and the stack's
/// size, in bytes. Interrupt handlers count when they interrupt the main
/// task, which polls every embassy task; esp-rtos threads have own stacks.
#[allow(unsafe_code)]
pub fn main_stack_peak() -> (usize, usize) {
    let (end, top, mut word) = main_stack();
    // SAFETY: aligned words of the main stack, below `top`.
    while word.addr() < top && unsafe { word.read_volatile() } == PAINT {
        word = word.wrapping_add(1);
    }
    (top - word.addr(), top - end)
}

/// Runs the app: paints the main stack for [`main_stack_peak`], starts logging, calls `app`, and when it fails logs the
/// error and panics, which resets the device with the reason kept.
///
/// ```ignore
/// #[esp_rtos::main]
/// async fn main(spawner: Spawner) {
///     runtime::run_app(spawner, app::run).await
/// }
/// ```
pub async fn run_app<F, Fut, E>(spawner: Spawner, app: F)
where
    F: FnOnce(Spawner) -> Fut,
    Fut: Future<Output = Result<(), E>>,
    E: core::fmt::Display,
{
    paint_main_stack();
    init_logger(log::LevelFilter::Info);
    if let Err(err) = app(spawner).await {
        log::error!("{err}");
        panic!("fatal startup error")
    }
}

/// Milliseconds since boot for esp-println's log lines. esp-println looks the
/// function up by name, which takes an unsafe attribute; it only exports the
/// symbol.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "Rust" fn _esp_println_timestamp() -> u64 {
    esp_hal::time::Instant::now()
        .duration_since_epoch()
        .as_millis()
}
