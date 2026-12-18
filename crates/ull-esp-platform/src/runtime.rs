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
    #[cfg(target_has_atomic = "ptr")]
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
    #[cfg(not(target_has_atomic = "ptr"))]
    #[allow(unsafe_code)]
    esp_println::with(|_| {
        // SAFETY: single-core target (`riscv32imc`) with interrupts masked by
        // `esp_println::with`.
        unsafe {
            if log::set_logger_racy(&LOGGER).is_ok() {
                log::set_max_level_racy(level);
            }
        }
    });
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

pub use crate::init_default_heap_sized;

/// Default `.bss` internal-RAM heap size when `ble` is disabled (64 KiB).
#[cfg(not(feature = "ble"))]
pub const DEFAULT_HEAP_BYTES: usize = 64 * 1024;
/// Default `.bss` internal-RAM heap size when `ble` is enabled (24 KiB),
/// leaving room for `esp-hal`'s 64 KiB `ESP_HAL_BT_RESERVED_DRAM` reservation.
#[cfg(feature = "ble")]
pub const DEFAULT_HEAP_BYTES: usize = 24 * 1024;

/// Adds the classic-ESP32 `reclaimed` (`dram2_seg`, 96 KiB) region to the
/// internal-RAM heap; no-op on other chips.
pub fn init_reclaimed_heap() {
    #[cfg(feature = "esp32")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 96 * 1024);
}

/// Initializes the internal-RAM heap from a caller-provided static buffer
/// (`storage`), plus the reclaimed `dram2_seg` region on classic `esp32`.
#[allow(unsafe_code)]
pub fn init_default_heap_with<const BYTES: usize>(
    storage: &'static mut core::mem::MaybeUninit<[u8; BYTES]>,
) {
    // SAFETY: `storage` is `'static` and exclusively borrowed, so adding its
    // backing `[u8; BYTES]` slice as an `Internal` heap region is sound.
    unsafe {
        esp_alloc::HEAP.add_region(esp_alloc::HeapRegion::new(
            storage.as_mut_ptr().cast::<u8>(),
            BYTES,
            esp_alloc::MemoryCapability::Internal.into(),
        ));
    }
    init_reclaimed_heap();
}

/// The internal-RAM heap: [`DEFAULT_HEAP_BYTES`] in `.bss` (`64 KiB` without
/// `ble`, `24 KiB` with `ble`), plus on the ESP32 the 96 KiB of `dram2_seg` the
/// second-stage bootloader used and nothing else does (esp-hal `memory.x`:
/// 98768 bytes from `0x3FFE7E30`). Wi-Fi buffers come from here.
///
/// Call [`init_default_heap_sized!`] (or [`init_default_heap_with`]) to pick a
/// custom `.bss` heap size.
pub fn init_default_heap() {
    init_default_heap_sized!(DEFAULT_HEAP_BYTES);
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

#[cfg(any(feature = "esp32", feature = "esp32s3"))]
pub use second_core::{app_stack_peak, start_second_core, start_second_core_with_setup};

#[cfg(any(feature = "esp32", feature = "esp32s3"))]
mod second_core {
    use core::alloc::Layout;
    use core::mem::ManuallyDrop;
    use core::sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering};

    use embassy_executor::Spawner;
    use esp_alloc::MemoryCapability;
    use esp_hal::peripherals::CPU_CTRL;
    use esp_hal::system::Stack;
    use esp_rtos::embassy::Executor;
    use static_cell::StaticCell;

    use super::PAINT;

    const PHASE_IDLE: u8 = 0;
    const PHASE_STARTING: u8 = 1;
    const PHASE_IN_RAM: u8 = 2;
    const PHASE_RELEASED: u8 = 3;

    static PHASE: AtomicU8 = AtomicU8::new(PHASE_IDLE);
    static PAYLOAD: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());
    static APP_STACK_END: AtomicUsize = AtomicUsize::new(0);
    static APP_STACK_TOP: AtomicUsize = AtomicUsize::new(0);

    /// Paints the second core's stack and holds the core in internal IRAM until
    /// `setup` finishes on the first core. Keeping the second core unstalled in
    /// IRAM with its cache enabled lets classic-ESP32 PSRAM bring-up configure
    /// `SPI0`/`SPI1`, probe all 4 MiB in `Evenodd`/`LowHigh` mode, and arm the
    /// WDT-3.15 cache-livelock workaround without a concurrent flash fetch.
    #[esp_hal::ram(unstable(checked))]
    #[allow(unsafe_code)]
    fn wait_in_ram_for_setup(base: usize, top: usize) {
        let here = core::hint::black_box(0u32);
        let below = core::ptr::from_ref(&here).addr().saturating_sub(256);
        let end: *mut u32 = core::ptr::with_exposed_provenance_mut(base);
        let mut word = end.wrapping_add(16);
        while word.addr() < below {
            // SAFETY: unused, aligned word of the second core's stack below this
            // frame and above `ESP_HAL_CONFIG_STACK_GUARD_OFFSET` (60 by default).
            unsafe { word.write_volatile(PAINT) };
            word = word.wrapping_add(1);
        }
        APP_STACK_TOP.store(top, Ordering::Release);

        // Mask Level 1-3 interrupts locally on AppCpu (leaving Level-4
        // `cache_livelock` unmasked, and never taking the global
        // critical-section spinlock which would deadlock ProCpu) so no
        // flash-resident RTOS/IPC/peripheral ISR runs while ProCpu's `setup`
        // reconfigures SPI0/SPI1/PSRAM.
        let ps: u32;
        // SAFETY: `rsil 3` masks Level 1-3 interrupts on this core and returns
        // the prior `PS`; `wsr.ps` + `rsync` restores it after the barrier.
        unsafe { core::arch::asm!("rsil {0}, 3", out(reg) ps, options(nostack)) };
        core::sync::atomic::compiler_fence(Ordering::SeqCst);

        PHASE.store(PHASE_IN_RAM, Ordering::Release);
        while PHASE.load(Ordering::Acquire) != PHASE_RELEASED {
            core::hint::spin_loop();
        }

        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        // SAFETY: restores the `PS` captured by `rsil` above on the same core.
        unsafe { core::arch::asm!("wsr.ps {0}", "rsync", in(reg) ps, options(nostack)) };
    }

    /// Starts `esp-rtos` and a thread-mode Embassy [`Executor`] on the second
    /// core (`AppCpu`), allocating an aligned `STACK_BYTES` stack from the
    /// internal SRAM heap without placing a large temporary on the first core's
    /// stack.
    pub fn start_second_core<const STACK_BYTES: usize>(
        cpu_ctrl: CPU_CTRL<'static>,
        init: impl FnOnce(Spawner) + Send + 'static,
    ) {
        start_second_core_with_setup::<STACK_BYTES, (), ()>(
            cpu_ctrl,
            || ((), ()),
            move |spawner, ()| init(spawner),
        );
    }

    /// Starts `esp-rtos` and a thread-mode Embassy [`Executor`] on the second
    /// core (`AppCpu`), running `setup` on the first core while the second core
    /// waits unstalled in internal IRAM with its cache enabled and Level 1–3
    /// interrupts masked locally.
    ///
    /// `setup` returns `(R, S)`: `R` is returned to the first core and `S` is
    /// handed to `init` on the second core.
    ///
    /// Because `AppCpu` has Level 1–3 interrupts masked during `setup`, `setup`
    /// must not perform flash erase/write or `CpuControl::park_core` (which
    /// rely on Level-1 IPC).
    #[allow(unsafe_code)]
    pub fn start_second_core_with_setup<const STACK_BYTES: usize, R, S>(
        cpu_ctrl: CPU_CTRL<'static>,
        setup: impl FnOnce() -> (R, S),
        init: impl FnOnce(Spawner, S) + Send + 'static,
    ) -> R
    where
        S: Send + 'static,
    {
        const {
            assert!(
                STACK_BYTES >= 2048 && STACK_BYTES.is_multiple_of(16),
                "second-core stack must be at least 2048 bytes and 16-byte aligned"
            );
        }
        assert!(
            PHASE
                .compare_exchange(
                    PHASE_IDLE,
                    PHASE_STARTING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok(),
            "second core already started"
        );

        let layout = Layout::new::<Stack<STACK_BYTES>>();
        // SAFETY: `layout` has non-zero size (`STACK_BYTES >= 2048`) and 16-byte
        // alignment; `Stack<STACK_BYTES>` wraps `MaybeUninit<[u8; STACK_BYTES]>`,
        // so raw internal SRAM is valid for `'static`. We expose and record the
        // allocation base and top before creating `&mut Stack<STACK_BYTES>` so
        // Stacked Borrows provenance stays valid for `wait_in_ram_for_setup`
        // and `app_stack_peak`.
        let (stack, base, top): (&'static mut Stack<STACK_BYTES>, usize, usize) = unsafe {
            let raw = esp_alloc::HEAP.alloc_caps(MemoryCapability::Internal.into(), layout);
            assert!(
                !raw.is_null(),
                "not enough internal heap for second-core stack"
            );
            let base = raw.expose_provenance();
            let top = base + STACK_BYTES;
            (&mut *raw.cast::<Stack<STACK_BYTES>>(), base, top)
        };
        APP_STACK_END.store(base, Ordering::Relaxed);

        esp_rtos::start_second_core(cpu_ctrl, stack, move || {
            static EXECUTOR: StaticCell<Executor> = StaticCell::new();
            wait_in_ram_for_setup(base, top);
            let ptr = PAYLOAD.swap(core::ptr::null_mut(), Ordering::AcqRel);
            // SAFETY: the first core wrote a valid `ManuallyDrop<S>` to `ptr`
            // before storing `PHASE_RELEASED` and waits until `PAYLOAD` is
            // cleared before returning from `start_second_core_with_setup`.
            let payload = unsafe { ManuallyDrop::take(&mut *ptr.cast::<ManuallyDrop<S>>()) };
            EXECUTOR
                .init(Executor::new())
                .run(move |spawner| init(spawner, payload));
        });

        while PHASE.load(Ordering::Acquire) != PHASE_IN_RAM {
            core::hint::spin_loop();
        }
        let (out, payload) = setup();
        let mut slot = ManuallyDrop::new(payload);
        PAYLOAD.store((&raw mut slot).cast::<()>(), Ordering::Release);
        PHASE.store(PHASE_RELEASED, Ordering::Release);
        while !PAYLOAD.load(Ordering::Acquire).is_null() {
            core::hint::spin_loop();
        }
        out
    }

    /// The deepest second-core main-stack use since [`start_second_core`]
    /// painted it, and the stack's size, in bytes; `(0, 0)` before the second
    /// core starts.
    #[allow(unsafe_code)]
    pub fn app_stack_peak() -> (usize, usize) {
        let top = APP_STACK_TOP.load(Ordering::Acquire);
        if top == 0 {
            return (0, 0);
        }
        let base = APP_STACK_END.load(Ordering::Relaxed);
        let end: *mut u32 = core::ptr::with_exposed_provenance_mut(base);
        let mut word = end.wrapping_add(16);
        // SAFETY: aligned words inside the second core's `'static` stack.
        while word.addr() < top && unsafe { word.read_volatile() } == PAINT {
            word = word.wrapping_add(1);
        }
        (top - word.addr(), top - base)
    }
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
