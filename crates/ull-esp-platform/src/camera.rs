//! Parallel camera capture on the classic ESP32: I2S0 in camera slave mode,
//! a circular DMA ring in internal RAM, and JPEG frames assembled into
//! frame buffers anywhere in memory (PSRAM on the ESP32-CAM).
//!
//! # Why one copy
//!
//! The ESP32 DMA engine reaches internal SRAM only (TRM v5.9 §2.2, §2.3.1:
//! "328 KB DMA address space"), so it cannot write a frame into PSRAM, and
//! in camera mode each 8-bit sample lands in a padded FIFO slot
//! ([`sample`]). The interrupt handler therefore unpacks every finished
//! DMA chunk and copies the bytes from JPEG SOI to EOI into a frame buffer
//! (`ull_esp_core::camera::Framer`). Nothing else touches the pixels until
//! the network stack copies them into its send buffer. Measured on an
//! ESP32-CAM (PSRAM at 40 MHz), the handler costs about 30 CPU cycles per
//! camera byte at SVGA and 44 at QXGA, most of it PSRAM cache-line fills.
//!
//! # Data path
//!
//! - [`RING`] descriptors of [`CHUNK`] bytes form a circle (TRM §2.3.2).
//!   `I2S_RXEOF_NUM` is one chunk, so the DMA raises `IN_SUC_EOF` once per
//!   chunk (TRM §22.6.2). On every finished in-link descriptor the DMA clears
//!   `owner` and writes `eof` and `length` (read back on hardware:
//!   `0x80000FFC` becomes `0x40FFCFFC`).
//! - The handler drains descriptors in ring order while their `owner` bit is
//!   clear and gives each back to the DMA. `I2S_CHECK_OWNER` makes the DMA
//!   stop at a descriptor not yet given back instead of overwriting it; the
//!   handler counts that as an overrun and restarts the receiver.
//! - VSYNC gates capture in hardware: data is taken only while `V_SYNC`,
//!   `H_SYNC` and `H_ENABLE` are high (TRM §22.5.2), so blanking never reaches
//!   the ring.
//! - Three frame buffers rotate (`ull_esp_core::camera::Slots`): the handler
//!   fills one, the newest finished frame waits in another, and any number of
//!   [`Frame`] readers share it. A slow reader costs frames, never the
//!   capture.
//!
//! # Concurrency
//!
//! The handler owns the ring and the framer ([`IsrOwned`]); thread code
//! touches them only inside a critical section, which on the ESP32 masks
//! interrupt levels 1 to 3 (esp-sync `rsil 3`), the handler's included. The
//! buffer table is shared under the same lock but only for a few
//! instructions per frame, so the per-byte loop never blocks other
//! interrupts beyond its own priority.
//!
//! # Emulation
//!
//! The descriptor format, register sequence and sample layout here are the
//! whole hardware contract. An emulator needs I2S0 camera mode feeding words
//! as in [`sample`] into this ring, the owner/length write-back,
//! `IN_SUC_EOF` and `IN_DSCR_EMPTY`.
#![allow(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    reason = "32-bit target: DMA addresses and sizes fit u32; `sample` takes one byte"
)]

use core::cell::{RefCell, UnsafeCell};
use core::future::poll_fn;
use core::marker::PhantomData;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering, fence};
use core::task::Poll;

use embassy_sync::blocking_mutex::CriticalSectionMutex;
use embassy_sync::waitqueue::MultiWakerRegistration;
use embassy_time::Instant;
use esp_hal::gpio::interconnect::PeripheralInput;
use esp_hal::gpio::{
    DriveMode, DriveStrength, InputSignal, Level, Output, OutputConfig, OutputPin,
};
use esp_hal::interrupt::{InterruptHandler, Priority};
use esp_hal::ledc::channel::{self, ChannelIFace};
use esp_hal::ledc::timer::{self, TimerIFace};
use esp_hal::ledc::{HighSpeed, Ledc};
use esp_hal::peripherals::{DMA_I2S0, DPORT, I2S0, Interrupt, LEDC};
use esp_hal::time::Rate;
use esp_hal::xtensa_lx::timer::get_cycle_count;
use ull_esp_core::camera::{Framer, Slots, Step};

/// Bytes per DMA descriptor: the largest word-aligned size the 12-bit
/// `size` field holds (TRM §2.3.2).
pub const CHUNK: usize = 4092;
/// Descriptors in the ring: `RING * CHUNK / 4` camera bytes (8 KiB) of
/// slack for the handler.
pub const RING: usize = 8;
/// Frame buffers.
pub const FRAMES: usize = 3;
/// Minimum newly captured JPEG bytes before waking cut-through stream readers
/// (except on frame completion or abort). Sized to `3 * 1460 - 4` (`4376` bytes)
/// so each cut-through WebSocket continuation fragment packs three full TCP MSS
/// segments.
pub const STREAM_CHUNK_MIN: usize = 3 * 1460 - 4;
/// Readers that can wait for a frame at once; more are woken in turns.
const WAITERS: usize = 8;
/// Internal-SRAM staging buffer used by the interrupt handler to burst-copy
/// unpacked JPEG bytes into coherent PSRAM (16 full 32-byte cache lines).
const STAGE_BYTES: usize = 512;

const STATE_IDLE: u8 = 0;
const STATE_STREAMING: u8 = 1;
const STATE_COMPLETE: u8 = 2;
const STATE_ABORTED: u8 = 3;

/// The camera byte in a 32-bit DMA word, at bits 23:16 with
/// `I2S_RX_FIFO_MOD` = 3 (32-bit single channel, one sample per word, TRM
/// Table 22.4-3), as espressif/esp32-camera `ll_cam.c` reads JPEG
/// (`SM_0A00_0B00`). Proven on hardware by valid JPEG frames. Mode 1 (two
/// samples per word, TRM §22.5.2) was tried: it repeats and drops bytes.
const fn sample(word: u32) -> u8 {
    (word >> 16) as u8
}

const WORDS: usize = CHUNK / 4;
/// DW0 `owner` (bit 31): the DMA may use the descriptor (TRM §2.3.2).
const OWNER_DMA: u32 = 1 << 31;
/// DW0 `length` (bits 23:12): bytes the DMA wrote (TRM §2.3.2).
const LENGTH_SHIFT: u32 = 12;
const LENGTH_MASK: u32 = 0xFFF;

/// One linked-list descriptor (TRM §2.3.2): `DW0` owner\[31\], eof\[30\],
/// length\[23:12\], size\[11:0\]; `DW1` buffer address; `DW2` next
/// descriptor.
#[repr(C, align(4))]
struct Descriptor {
    dw0: u32,
    buffer: u32,
    next: u32,
}

/// The DMA ring. `.bss` is internal DRAM, which the DMA reaches. The DMA
/// writes it behind the compiler's back, so descriptors are only touched
/// through raw pointers and volatile accesses. A chunk is read as a slice
/// only between seeing its owner bit clear and re-arming it, while the DMA
/// leaves it alone.
#[repr(C)]
struct Ring {
    descriptors: [Descriptor; RING],
    buffers: [[u32; WORDS]; RING],
}

struct DmaRing(UnsafeCell<Ring>);

// SAFETY: accessed only through raw pointers by the handler or under a
// critical section (see `IsrOwned`), and by the DMA.
unsafe impl Sync for DmaRing {}

static RING_MEM: DmaRing = DmaRing(UnsafeCell::new(Ring {
    descriptors: [const {
        Descriptor {
            dw0: 0,
            buffer: 0,
            next: 0,
        }
    }; RING],
    buffers: [[0; WORDS]; RING],
}));

/// A frame buffer by address and length. Who may touch it is decided by
/// `Slots`, which changes only under the lock.
#[derive(Clone, Copy)]
struct Buffer {
    ptr: *mut u8,
    len: usize,
}

#[derive(Clone, Copy)]
struct FillSlot {
    slot: usize,
    buffer: Buffer,
}

/// Lock-free progress counters for each PSRAM slot so Core 0 cut-through
/// readers can read `[0..len]` with `Acquire` while Core 1's DMA interrupt
/// burst-copies subsequent bytes to `[write_pos..]` and stores `len`/`state`
/// with `Release`.
struct SlotAtomics {
    len: AtomicUsize,
    wake_at: AtomicUsize,
    state: AtomicU8,
}

impl SlotAtomics {
    const fn new() -> Self {
        Self {
            len: AtomicUsize::new(0),
            wake_at: AtomicUsize::new(usize::MAX),
            state: AtomicU8::new(STATE_IDLE),
        }
    }

    fn reset(&self) {
        self.wake_at.store(usize::MAX, Ordering::Relaxed);
        self.len.store(0, Ordering::Release);
        self.state.store(STATE_IDLE, Ordering::Release);
    }
}

static SLOT_ATOMICS: [SlotAtomics; FRAMES] = [const { SlotAtomics::new() }; FRAMES];

/// Capture counters since [`Camera::new`].
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Frames published to readers.
    pub frames: u32,
    /// Published frames no reader took before a newer one.
    pub replaced: u32,
    /// Finished frames thrown away because readers held every other buffer.
    pub dropped: u32,
    /// Frames dropped because they outgrew a frame buffer.
    pub overflows: u32,
    /// Frames dropped because a new SOI came before their EOI.
    pub truncated: u32,
    /// Times the DMA caught up with the handler; the frame in flight is lost.
    pub overruns: u32,
    /// DMA chunks drained.
    pub chunks: u32,
    /// Length of the newest frame.
    pub last_len: u32,
    /// CPU cycles spent in the interrupt handler (a `u32` would wrap
    /// within seconds at 240 MHz).
    pub isr_cycles: u64,
    /// Most cycles one interrupt took.
    pub isr_max: u32,
}

impl Stats {
    /// Summarizes capture-side frame loss counters from this snapshot.
    #[must_use]
    pub const fn losses(&self) -> CaptureLosses {
        CaptureLosses {
            too_large: self.overflows,
            cut_off: self.truncated,
            overruns: self.overruns,
            no_buffer: self.dropped,
        }
    }
}

/// Breakdown of frames lost inside the `I2S0` DMA capture pipeline since boot.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
pub struct CaptureLosses {
    /// Frames dropped because their JPEG payload exceeded a frame buffer.
    pub too_large: u32,
    /// Frames dropped because a new SOI arrived before their EOI marker.
    pub cut_off: u32,
    /// Times the DMA ring caught up with the interrupt handler.
    pub overruns: u32,
    /// Finished frames discarded because readers held every other slot.
    pub no_buffer: u32,
}

impl CaptureLosses {
    /// Whether all four loss counters are zero.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.too_large == 0 && self.cut_off == 0 && self.overruns == 0 && self.no_buffer == 0
    }
}

/// What only the interrupt handler touches.
struct Isr {
    /// Descriptor the handler drains next.
    next: usize,
    framer: Framer,
    /// Unpinned buffer owned for writing, copied from `Shared` at every switch.
    fill: Option<FillSlot>,
    /// Current write offset inside `fill`.
    write_pos: usize,
    /// Whether the active frame has reached [`STREAM_CHUNK_MIN`] and been
    /// exposed to cut-through readers.
    stream_published: bool,
    /// Internal-SRAM staging buffer for unpacking DMA bytes before burst-copy
    /// into PSRAM (kept in static `.bss` rather than on the Core 1 ISR stack).
    stage: [u8; STAGE_BYTES],
    /// When the handler saw the SOI of the frame being filled.
    started: Instant,
    overruns: u32,
    chunks: u32,
    cycles: u64,
    max_cycles: u32,
}

/// Interrupt-owned state. The handler runs at [`Priority::Priority1`] on the
/// core that bound it; a critical section on that core masks it, and
/// [`Camera`] is not `Send`, so its methods run there.
struct IsrOwned<T>(UnsafeCell<T>);

// SAFETY: see `get`.
unsafe impl<T: Send> Sync for IsrOwned<T> {}

impl<T> IsrOwned<T> {
    /// # Safety
    ///
    /// Call only from the I2S0 handler, or inside a critical section taken
    /// on the core the handler is bound to, and let the reference go before
    /// returning from either. Then no two of these references live at once.
    #[allow(clippy::mut_from_ref)]
    unsafe fn get(&self) -> &mut T {
        // SAFETY: the caller upholds the contract above.
        unsafe { &mut *self.0.get() }
    }
}

// SAFETY: the raw pointer in `fill` names an unpinned buffer `Slots` gives the
// handler for writing `[write_pos..]`; the value never leaves the static.
unsafe impl Send for Isr {}

static ISR: IsrOwned<Isr> = IsrOwned(UnsafeCell::new(Isr {
    next: 0,
    framer: Framer::new(),
    fill: None,
    write_pos: 0,
    stream_published: false,
    stage: [0u8; STAGE_BYTES],
    started: Instant::MIN,
    overruns: 0,
    chunks: 0,
    cycles: 0,
    max_cycles: 0,
}));

/// State the handler and readers share under the lock.
struct Shared {
    slots: Slots<FRAMES>,
    buffers: [Buffer; FRAMES],
    waiters: MultiWakerRegistration<WAITERS>,
    stream_waiters: MultiWakerRegistration<WAITERS>,
}

// SAFETY: as `Isr`: the pointers are handed out only as `Slots` allows.
unsafe impl Send for Shared {}

static SHARED: CriticalSectionMutex<RefCell<Shared>> =
    CriticalSectionMutex::new(RefCell::new(Shared {
        slots: Slots::new(),
        buffers: [Buffer {
            ptr: core::ptr::null_mut(),
            len: 0,
        }; FRAMES],
        waiters: MultiWakerRegistration::new(),
        stream_waiters: MultiWakerRegistration::new(),
    }));

/// The camera's parallel bus. VSYNC must be high while a frame is sent;
/// set `invert_vsync` for a sensor whose VSYNC is low during data
/// (TRM §22.5.2).
pub struct Pins<D, P, H, V> {
    /// D0..D7 (the sensor's Y2..Y9).
    pub data: [D; 8],
    /// Pixel clock, sampled on the I2S WS input.
    pub pclk: P,
    /// Line valid.
    pub href: H,
    /// Frame valid.
    pub vsync: V,
    /// Route VSYNC through the GPIO matrix inverter.
    pub invert_vsync: bool,
}

/// I2S0 camera capture. Owns I2S0 and its DMA; frames come out through
/// [`Camera::frame`], [`Camera::stream_frame`], or a `Send + Sync`
/// [`CaptureReader`] returned by [`Camera::reader`]. Dropping it stops the
/// capture.
///
/// Not `Send`: its critical sections must mask the handler, which is bound
/// to the core that called [`Camera::new`].
pub struct Camera {
    _i2s: I2S0<'static>,
    _dma: DMA_I2S0<'static>,
    _core: PhantomData<*const ()>,
}

/// `Send + Sync` read-only handle for awaiting [`Frame`] and cut-through
/// [`StreamFrame`] values from any core while [`Camera`] remains owned on the
/// interrupt core.
#[derive(Copy, Clone)]
pub struct CaptureReader<'a> {
    _camera: PhantomData<&'a Camera>,
}

// SAFETY: `CaptureReader` only accesses `SHARED` (a `CriticalSectionMutex`)
// and `SLOT_ATOMICS` (atomic progress counters), never `ISR` or I2S/DMA
// registers; returned `Frame` / `StreamFrame` handles release their slot pin
// under `SHARED.lock` on drop.
unsafe impl Send for CaptureReader<'_> {}
// SAFETY: `&CaptureReader` methods only lock `SHARED` or perform atomic ops.
unsafe impl Sync for CaptureReader<'_> {}

/// A finished JPEG frame, shared with other readers of the same frame and
/// held until dropped. The capture keeps running into the other buffers.
pub struct Frame<'a> {
    data: &'a [u8],
    slot: usize,
    /// Capture sequence number; gaps are frames this reader did not get.
    pub sequence: u32,
    /// When the interrupt handler found the frame's SOI marker: the first
    /// software sight of the frame. The ESP32's I2S has no VSYNC interrupt,
    /// and the DMA raises one only per full [`CHUNK`], so this is later than
    /// the sensor sending the frame's first byte by the time the sensor takes
    /// for up to [`CHUNK`]` / 4` (1023) bytes, plus the interrupt latency.
    /// Exposure, and the sensor's own delay before the first byte, come
    /// before that and are not included.
    pub started: Instant,
}

impl core::ops::Deref for Frame<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data
    }
}

impl AsRef<[u8]> for Frame<'_> {
    fn as_ref(&self) -> &[u8] {
        self.data
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        SHARED.lock(|shared| shared.borrow_mut().slots.release(self.slot));
    }
}

/// Next piece of an in-progress or completed [`StreamFrame`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum StreamData<'a> {
    /// More bytes are still coming after this slice.
    Part(&'a [u8]),
    /// Final bytes of a complete valid JPEG (ending at `FF D9`).
    Complete(&'a [u8]),
    /// Capture aborted this frame (truncated, overflowed, overrun, or stopped).
    Aborted,
}

/// A refcounted cut-through JPEG frame reader that streams coherent PSRAM
/// chunks while `I2S0` DMA capture is still in progress.
///
/// Its PSRAM slot stays pinned until this handle is dropped, so the interrupt
/// handler never overwrites or reuses the slot across completion or abort.
pub struct StreamFrame<'a> {
    ptr: *const u8,
    cap: usize,
    slot: usize,
    cursor: usize,
    finished_len: Option<usize>,
    /// Capture sequence number; matches [`Frame::sequence`].
    pub sequence: u32,
    /// When the interrupt handler found the frame's SOI marker; identical to
    /// [`Frame::started`].
    pub started: Instant,
    _lifetime: PhantomData<&'a [u8]>,
}

// SAFETY: `ptr` points into a `'a` frame buffer pinned in `SHARED` until
// `Drop`; readers only ever inspect `[0..avail]` synchronized via `Acquire` on
// `SLOT_ATOMICS`, while the ISR only ever writes disjoint higher offsets
// `[write_pos..]` (`write_pos >= avail`), and `Drop` releases the pin under
// `CriticalSectionMutex`.
unsafe impl Send for StreamFrame<'_> {}
// SAFETY: `&StreamFrame` methods (`complete_bytes`) only perform `Acquire`
// atomic loads and return immutable slices bounded by `&self` over already
// finalized bytes.
unsafe impl Sync for StreamFrame<'_> {}

impl StreamFrame<'_> {
    fn load_progress(&self) -> (u8, usize) {
        if let Some(len) = self.finished_len {
            return (STATE_COMPLETE, len.min(self.cap));
        }
        let atomics = &SLOT_ATOMICS[self.slot];
        let mut state = atomics.state.load(Ordering::Acquire);
        let mut avail = atomics.len.load(Ordering::Acquire);
        if state == STATE_STREAMING {
            let state2 = atomics.state.load(Ordering::Acquire);
            if state2 != STATE_STREAMING {
                state = state2;
                avail = atomics.len.load(Ordering::Acquire);
            }
        }
        (state, avail.min(self.cap))
    }

    /// If the entire JPEG finished before any chunk was consumed, returns the
    /// complete JPEG slice so callers can send an unfragmented frame directly.
    #[must_use]
    pub fn complete_bytes(&self) -> Option<&[u8]> {
        if self.cursor != 0 {
            return None;
        }
        let (state, avail) = self.load_progress();
        if state == STATE_COMPLETE {
            // SAFETY: `slot` is pinned until `self` drops, and `STATE_COMPLETE`
            // loaded with `Acquire` guarantees `[0..avail]` is finalized and
            // immutable while pinned.
            Some(unsafe { core::slice::from_raw_parts(self.ptr, avail) })
        } else {
            None
        }
    }

    /// Waits until at least [`STREAM_CHUNK_MIN`] (capped at `max_len`) unread
    /// bytes are ready, or the frame completes or aborts, and advances the read
    /// cursor over the returned slice.
    pub async fn next_chunk(&mut self, max_len: usize) -> StreamData<'_> {
        enum ReadyStep {
            Part(usize, usize),
            Complete(usize, usize),
            Aborted,
        }

        let max_len = max_len.max(1);
        let min_chunk = STREAM_CHUNK_MIN.min(max_len);
        let step = poll_fn(|cx| {
            let check_ready = |cursor: usize| -> Option<ReadyStep> {
                let (state, avail) = self.load_progress();
                match state {
                    STATE_ABORTED => Some(ReadyStep::Aborted),
                    STATE_COMPLETE => Some(ReadyStep::Complete(cursor, avail)),
                    _ => {
                        let rem = avail.saturating_sub(cursor);
                        if rem >= min_chunk {
                            let take = rem.min(max_len);
                            Some(ReadyStep::Part(cursor, cursor + take))
                        } else {
                            None
                        }
                    }
                }
            };

            if let Some(ready) = check_ready(self.cursor) {
                return Poll::Ready(ready);
            }

            let cursor = self.cursor;
            let atomics = &SLOT_ATOMICS[self.slot];
            SHARED.lock(|shared| {
                shared.borrow_mut().stream_waiters.register(cx.waker());
                atomics
                    .wake_at
                    .fetch_min(cursor.saturating_add(min_chunk), Ordering::SeqCst);
                fence(Ordering::SeqCst);
                if let Some(ready) = check_ready(cursor) {
                    Poll::Ready(ready)
                } else {
                    Poll::Pending
                }
            })
        })
        .await;

        match step {
            ReadyStep::Aborted => StreamData::Aborted,
            ReadyStep::Part(start, end) => {
                self.cursor = end;
                // SAFETY: `slot` is pinned until `self` drops; `end <= avail <= cap`
                // was synchronized via `Acquire` on `SLOT_ATOMICS`, and the ISR
                // only writes disjoint offsets `>= avail`.
                let slice =
                    unsafe { core::slice::from_raw_parts(self.ptr.add(start), end - start) };
                StreamData::Part(slice)
            }
            ReadyStep::Complete(start, end) => {
                self.cursor = end;
                // SAFETY: as above, and `STATE_COMPLETE` means the ISR has
                // finished writing this slot completely.
                let slice =
                    unsafe { core::slice::from_raw_parts(self.ptr.add(start), end - start) };
                StreamData::Complete(slice)
            }
        }
    }
}

impl Drop for StreamFrame<'_> {
    fn drop(&mut self) {
        SHARED.lock(|shared| shared.borrow_mut().slots.release(self.slot));
    }
}

/// `rate` is not `APB / 2 / divider` with a divider the LEDC can hold.
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
#[error("no LEDC divider makes this camera clock")]
pub struct XclkRateError;

/// Drives a sensor clock (XVCLK) at `rate` on `pin` from LEDC high-speed
/// timer 0 and channel 0: 1-bit duty (50 %), APB source, the pad at `drive`.
/// Both keep running after this returns.
///
/// esp-hal 1.3 derives this divider from a 160 MHz APB (it set 4.0 for
/// 20 MHz, read back on hardware, giving 10 MHz), so it is written here:
/// HS timers count `APB_CLK`, 80 MHz (TRM v5.9 §28.2.2), and
/// `f = APB / (div_num / 256) / 2^duty_res`, `div_num` 1.0..=1023.996.
///
/// # Errors
///
/// [`XclkRateError`] if `rate` is above 40 MHz or below ~39 kHz.
pub fn start_xclk(
    ledc: LEDC<'static>,
    pin: impl OutputPin + 'static,
    drive: DriveStrength,
    rate: Rate,
) -> Result<(), XclkRateError> {
    const APB_HZ: u64 = 80_000_000;
    let divider = (APB_HZ << 8) / (u64::from(rate.as_hz()) * 2);
    let divider = u32::try_from(divider)
        .ok()
        .filter(|d| (256..=0x3FFFF).contains(d))
        .ok_or(XclkRateError)?;
    let ledc = Ledc::new(ledc);
    let mut timer = ledc.timer::<HighSpeed>(timer::Number::Timer0);
    let config = timer::config::Config {
        duty: timer::config::Duty::Duty1Bit,
        clock_source: timer::HSClockSource::APBClk,
        frequency: rate,
    };
    timer.configure(config).map_err(|_| XclkRateError)?;
    // SAFETY: `divider` is range-checked to the 18-bit field above.
    LEDC::regs()
        .hstimer(0)
        .conf()
        .modify(|_, w| unsafe { w.div_num().bits(divider) });
    let pad = Output::new(
        pin,
        Level::Low,
        OutputConfig::default().with_drive_strength(drive),
    );
    let mut channel = ledc.channel(channel::Number::Channel0, pad.into_peripheral_output());
    let config = channel::config::Config {
        timer: &timer,
        duty_pct: 50,
        drive_mode: DriveMode::PushPull,
    };
    channel.configure(config).map_err(|_| XclkRateError)
}

/// Stops or resumes the clock [`start_xclk`] started (`LEDC_TIMER0_PAUSE`,
/// TRM v5.9 Register 28.11 `LEDC_HSTIMERx_CONF_REG` bit 23); the pin holds
/// its level while paused.
pub fn pause_xclk(paused: bool) {
    LEDC::regs()
        .hstimer(0)
        .conf()
        .modify(|_, w| w.pause().bit(paused));
}

impl Camera {
    /// Routes the pins, enables and configures I2S0 for 8-bit camera slave
    /// receive and installs the interrupt handler. Capture starts with
    /// [`Self::start`].
    ///
    /// Each of `frames` must hold the largest JPEG frame expected; a larger
    /// one is dropped and counted in [`Stats::overflows`].
    #[must_use]
    pub fn new<'d, D, P, H, V>(
        i2s: I2S0<'static>,
        dma: DMA_I2S0<'static>,
        pins: Pins<D, P, H, V>,
        frames: [&'static mut [u8]; FRAMES],
    ) -> Self
    where
        D: PeripheralInput<'d>,
        P: PeripheralInput<'d>,
        H: PeripheralInput<'d>,
        V: PeripheralInput<'d>,
    {
        // ESP32 GPIO matrix input signals (TRM Table 4.3-2 / esp-hal
        // `InputSignal`): I2S0I_DATA_IN0..7, I2S0I_WS (PCLK),
        // I2S0I_H_SYNC, I2S0I_V_SYNC, I2S0I_H_ENABLE tied high.
        const DATA: [InputSignal; 8] = [
            InputSignal::I2S0I_DATA_0,
            InputSignal::I2S0I_DATA_1,
            InputSignal::I2S0I_DATA_2,
            InputSignal::I2S0I_DATA_3,
            InputSignal::I2S0I_DATA_4,
            InputSignal::I2S0I_DATA_5,
            InputSignal::I2S0I_DATA_6,
            InputSignal::I2S0I_DATA_7,
        ];
        for (signal, pin) in DATA.into_iter().zip(pins.data) {
            connect(signal, pin, false);
        }
        connect(InputSignal::I2S0I_WS, pins.pclk, false);
        connect(InputSignal::I2S0I_H_SYNC, pins.href, false);
        connect(InputSignal::I2S0I_V_SYNC, pins.vsync, pins.invert_vsync);
        InputSignal::I2S0I_H_ENABLE.connect_to(&Level::High);

        // DPORT_PERIP_CLK_EN_REG / DPORT_PERIP_RST_EN_REG I2S0 bits
        // (TRM §5.3 Table 5.3-1 peripheral clock gating).
        let dport = DPORT::regs();
        dport
            .perip_clk_en()
            .modify(|_, w| w.i2s0_clk_en().set_bit());
        dport.perip_rst_en().modify(|_, w| w.i2s0_rst().clear_bit());

        let buffers = frames.map(|f| Buffer {
            ptr: f.as_mut_ptr(),
            len: f.len(),
        });
        for slot in &SLOT_ATOMICS {
            slot.reset();
        }
        SHARED.lock(|shared| {
            // SAFETY: `I2S0` handler is not bound yet.
            let isr = unsafe { ISR.get() };
            isr.fill = None;
            isr.write_pos = 0;
            isr.stream_published = false;
            isr.framer.reset();
            let mut shared = shared.borrow_mut();
            shared.buffers = buffers;
            shared.slots = Slots::new();
        });
        configure();
        esp_hal::interrupt::bind_handler(
            Interrupt::I2S0,
            InterruptHandler::new(i2s0_handler, Priority::Priority1),
        );
        Self {
            _i2s: i2s,
            _dma: dma,
            _core: PhantomData,
        }
    }

    /// Resets the I2S receiver and DMA and starts capturing into the ring
    /// (TRM §22.6.1: reset, configure the DMA, then `I2S_RX_START`). Frames
    /// already finished stay readable.
    pub fn start(&self) {
        SHARED.lock(|shared| {
            // SAFETY: `lock` holds a critical section on the handler's core.
            let isr = unsafe { ISR.get() };
            let mut shared = shared.borrow_mut();
            abort_in_flight_locked(isr, &mut shared);
            let slot = shared.slots.try_filling().or_else(|| shared.slots.abort());
            isr.fill = slot.map(|s| FillSlot {
                slot: s,
                buffer: shared.buffers[s],
            });
            restart(isr);
        });
    }

    /// Stops capturing. Any in-flight cut-through stream frame is marked
    /// [`StreamData::Aborted`] and woken immediately.
    pub fn stop(&self) {
        SHARED.lock(|shared| {
            stop();
            // SAFETY: `lock` holds a critical section on the handler's core.
            let isr = unsafe { ISR.get() };
            let mut shared = shared.borrow_mut();
            abort_in_flight_locked(isr, &mut shared);
            isr.framer.reset();
        });
    }

    /// Returns a `Send + Sync` [`CaptureReader`] that can await [`Frame`] and
    /// [`StreamFrame`] from any core without touching `ISR` or DMA state.
    #[must_use]
    pub const fn reader(&self) -> CaptureReader<'_> {
        CaptureReader {
            _camera: PhantomData,
        }
    }

    /// Waits for the newest finished frame newer than `seen` (`None` for any)
    /// and holds it.
    pub async fn frame(&self, seen: Option<u32>) -> Frame<'_> {
        self.reader().frame(seen).await
    }

    /// Waits until an in-progress frame newer than `seen` reaches
    /// [`STREAM_CHUNK_MIN`] bytes (or a newer frame has already completed) and
    /// returns a pinned cut-through [`StreamFrame`].
    pub async fn stream_frame(&self, seen: Option<u32>) -> StreamFrame<'_> {
        self.reader().stream_frame(seen).await
    }

    /// Capture counters.
    #[must_use]
    pub fn stats(&self) -> Stats {
        SHARED.lock(|shared| {
            // SAFETY: `lock` holds a critical section on the handler's core.
            let isr = unsafe { ISR.get() };
            let shared = shared.borrow();
            let slots = &shared.slots;
            Stats {
                frames: slots.published(),
                replaced: slots.replaced,
                dropped: slots.dropped,
                overflows: isr.framer.overflows,
                truncated: isr.framer.truncated,
                overruns: isr.overruns,
                chunks: isr.chunks,
                last_len: slots.latest().map_or(0, |f| f.len as u32),
                isr_cycles: isr.cycles,
                isr_max: isr.max_cycles,
            }
        })
    }

    /// Capture-side frame loss counters since [`Camera::new`].
    #[must_use]
    pub fn losses(&self) -> CaptureLosses {
        self.stats().losses()
    }
}

impl<'a> CaptureReader<'a> {
    /// Waits for the newest finished frame newer than `seen` (`None` for any)
    /// and holds it.
    pub async fn frame(&self, seen: Option<u32>) -> Frame<'a> {
        poll_fn(|cx| {
            SHARED.lock(|shared| {
                let mut shared = shared.borrow_mut();
                let Some(finished) = shared.slots.take(seen) else {
                    shared.waiters.register(cx.waker());
                    return Poll::Pending;
                };
                let buffer = shared.buffers[finished.slot];
                // SAFETY: `Slots` gives this slot to readers only, until the
                // `Frame` releases it; the handler fills another one.
                let data =
                    unsafe { core::slice::from_raw_parts(buffer.ptr.cast_const(), finished.len) };
                Poll::Ready(Frame {
                    data,
                    slot: finished.slot,
                    sequence: finished.sequence,
                    started: Instant::from_micros(finished.started),
                })
            })
        })
        .await
    }

    /// Waits until an in-progress frame newer than `seen` reaches
    /// [`STREAM_CHUNK_MIN`] bytes (or a newer frame has already completed) and
    /// returns a pinned cut-through [`StreamFrame`].
    pub async fn stream_frame(&self, seen: Option<u32>) -> StreamFrame<'a> {
        poll_fn(|cx| {
            SHARED.lock(|shared| {
                let mut shared = shared.borrow_mut();
                let Some(streaming) = shared.slots.take_stream(seen) else {
                    shared.stream_waiters.register(cx.waker());
                    return Poll::Pending;
                };
                let buffer = shared.buffers[streaming.slot];
                Poll::Ready(StreamFrame {
                    ptr: buffer.ptr.cast_const(),
                    cap: buffer.len,
                    slot: streaming.slot,
                    cursor: 0,
                    finished_len: streaming.finished_len,
                    sequence: streaming.sequence,
                    started: Instant::from_micros(streaming.started),
                    _lifetime: PhantomData,
                })
            })
        })
        .await
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop();
        esp_hal::interrupt::disable(esp_hal::system::Cpu::current(), Interrupt::I2S0);
    }
}

fn connect<'d>(signal: InputSignal, pin: impl PeripheralInput<'d>, invert: bool) {
    let pin: esp_hal::gpio::interconnect::InputSignal<'d> = pin.into();
    pin.set_input_enable(true);
    signal.connect_to(&pin.with_input_inverter(invert));
}

/// Camera slave receive, after TRM §22.5.2.
fn configure() {
    let i2s = I2S0::regs();
    reset();
    i2s.conf().modify(|_, w| {
        w.rx_slave_mod().set_bit();
        w.rx_right_first().clear_bit();
        w.rx_msb_right().clear_bit();
        w.rx_msb_shift().clear_bit();
        w.rx_mono().clear_bit();
        w.rx_short_sync().clear_bit()
    });
    i2s.conf2()
        .modify(|_, w| w.lcd_en().set_bit().camera_en().set_bit());
    // SAFETY (all `bits` below): values inside each field's width.
    // fI2S = 160 MHz PLL_F160M / 2 = 80 MHz (TRM §22.3); slave mode needs
    // fI2S >= 8 * PCLK (TRM §22.3 notice), so PCLK up to 10 MHz.
    i2s.clkm_conf().modify(|_, w| unsafe {
        w.clka_ena().clear_bit();
        w.clkm_div_a().bits(0);
        w.clkm_div_b().bits(0);
        w.clkm_div_num().bits(2)
    });
    i2s.fifo_conf().modify(|_, w| unsafe {
        w.dscr_en().set_bit();
        w.rx_fifo_mod().bits(3);
        w.rx_fifo_mod_force_en().set_bit()
    });
    i2s.conf_chan()
        .modify(|_, w| unsafe { w.rx_chan_mod().bits(1) });
    i2s.sample_rate_conf()
        .modify(|_, w| unsafe { w.rx_bits_mod().bits(0) });
    i2s.timing().write(|w| w.rx_dsync_sw().set_bit());
    // Stop at a descriptor the handler has not given back (TRM Register
    // 22.24 `I2S_CHECK_OWNER`) instead of overwriting it.
    i2s.lc_conf().modify(|_, w| w.check_owner().set_bit());
}

fn reset() {
    let i2s = I2S0::regs();
    i2s.conf()
        .modify(|_, w| w.rx_reset().set_bit().rx_fifo_reset().set_bit());
    i2s.conf()
        .modify(|_, w| w.rx_reset().clear_bit().rx_fifo_reset().clear_bit());
    i2s.lc_conf().modify(|_, w| {
        w.in_rst()
            .set_bit()
            .ahbm_fifo_rst()
            .set_bit()
            .ahbm_rst()
            .set_bit()
    });
    i2s.lc_conf().modify(|_, w| {
        w.in_rst().clear_bit();
        w.ahbm_fifo_rst().clear_bit();
        w.ahbm_rst().clear_bit()
    });
}

fn stop() {
    let i2s = I2S0::regs();
    i2s.conf().modify(|_, w| w.rx_start().clear_bit());
    i2s.int_ena().write(|w| w);
    i2s.in_link().modify(|_, w| w.inlink_stop().set_bit());
}

/// Stops the receiver, gives every descriptor to the DMA and starts again
/// from the first. Only with `isr` borrowed as `IsrOwned` requires.
fn restart(isr: &mut Isr) {
    stop();
    reset();
    let ring = RING_MEM.0.get();
    // SAFETY: the DMA is stopped and reset, and `isr` proves the handler is
    // not running; the pointers stay inside the static.
    let base = unsafe {
        for i in 0..RING {
            let next = addr_of!((*ring).descriptors[(i + 1) % RING]);
            addr_of_mut!((*ring).descriptors[i]).write_volatile(Descriptor {
                dw0: OWNER_DMA | CHUNK as u32,
                buffer: addr_of!((*ring).buffers[i]) as u32,
                next: next as u32,
            });
        }
        addr_of!((*ring).descriptors[0]) as u32
    };
    isr.next = 0;
    isr.framer.reset();
    // The descriptors must be in memory before the DMA reads them.
    fence(Ordering::SeqCst);
    let i2s = I2S0::regs();
    // SAFETY: field widths per TRM Registers 22.10 and 22.14: RXEOF_NUM is 32 bits of
    // words, INLINK_ADDR the low 20 bits of the descriptor address.
    i2s.rxeof_num()
        .write(|w| unsafe { w.rx_eof_num().bits(WORDS as u32) });
    i2s.in_link()
        .modify(|_, w| unsafe { w.inlink_addr().bits(base & 0xF_FFFF) });
    i2s.int_clr().write(|w| {
        w.in_suc_eof().clear_bit_by_one();
        w.in_dscr_empty().clear_bit_by_one();
        w.in_dscr_err().clear_bit_by_one()
    });
    i2s.int_ena().write(|w| {
        w.in_suc_eof().set_bit();
        w.in_dscr_empty().set_bit();
        w.in_dscr_err().set_bit()
    });
    i2s.in_link().modify(|_, w| w.inlink_start().set_bit());
    i2s.conf().modify(|_, w| w.rx_start().set_bit());
}

#[esp_hal::ram]
extern "C" fn i2s0_handler() {
    let start = get_cycle_count();
    let i2s = I2S0::regs();
    let status = i2s.int_st().read();
    i2s.int_clr().write(|w| unsafe { w.bits(status.bits()) });
    // SAFETY: this is the handler.
    let isr = unsafe { ISR.get() };
    let ring = RING_MEM.0.get();
    loop {
        // SAFETY: `next < RING`; the DMA has finished with a descriptor
        // whose owner bit is clear and leaves it alone until it is set.
        let descriptor = unsafe { addr_of_mut!((*ring).descriptors[isr.next].dw0) };
        let dw0 = unsafe { descriptor.read_volatile() };
        if dw0 & OWNER_DMA != 0 {
            break;
        }
        fence(Ordering::Acquire);
        let words = (((dw0 >> LENGTH_SHIFT) & LENGTH_MASK) as usize / 4).min(WORDS);
        // SAFETY: `words <= WORDS`; the DMA released this chunk and leaves
        // it alone until the descriptor is re-armed below.
        let chunk = unsafe {
            core::slice::from_raw_parts(addr_of!((*ring).buffers[isr.next]).cast::<u32>(), words)
        };
        let mut bytes = chunk.iter().map(|&word| sample(word));
        loop {
            let cap = isr.fill.map_or(0, |f| f.buffer.len);
            match isr.framer.step(&mut bytes, &mut isr.stage, cap) {
                Step::Idle => break,
                Step::Start => {
                    let _ = isr.framer.take_started();
                    isr.started = Instant::now();
                    isr.write_pos = 0;
                    isr.stream_published = false;
                    if isr.fill.is_none() {
                        isr.fill = acquire_fill();
                    }
                    if let Some(fill) = isr.fill {
                        let atomics = &SLOT_ATOMICS[fill.slot];
                        atomics.wake_at.store(usize::MAX, Ordering::Relaxed);
                        atomics.len.store(0, Ordering::Release);
                        atomics.state.store(STATE_STREAMING, Ordering::Release);
                    }
                }
                Step::Chunk(n) => {
                    if let Some(fill) = isr.fill {
                        // SAFETY: `fill.slot` is owned exclusively for writing at
                        // `[write_pos..buffer.len]`; concurrent stream readers only
                        // ever read `[0..avail]` where `avail <= write_pos`.
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                isr.stage.as_ptr(),
                                fill.buffer.ptr.add(isr.write_pos),
                                n,
                            );
                        }
                        isr.write_pos += n;
                        let atomics = &SLOT_ATOMICS[fill.slot];
                        atomics.len.store(isr.write_pos, Ordering::Release);
                        fence(Ordering::SeqCst);
                        if !isr.stream_published && isr.write_pos >= STREAM_CHUNK_MIN {
                            isr.stream_published = true;
                            publish_stream(isr.started);
                        } else if isr.stream_published
                            && isr.write_pos >= atomics.wake_at.load(Ordering::Acquire)
                        {
                            wake_stream(fill.slot);
                        }
                    }
                }
                Step::Complete(n) => {
                    if let Some(fill) = isr.fill {
                        // SAFETY: as in `Step::Chunk`.
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                isr.stage.as_ptr(),
                                fill.buffer.ptr.add(isr.write_pos),
                                n,
                            );
                        }
                        isr.write_pos += n;
                        let atomics = &SLOT_ATOMICS[fill.slot];
                        atomics.len.store(isr.write_pos, Ordering::Release);
                        atomics.state.store(STATE_COMPLETE, Ordering::Release);
                        isr.fill = publish_complete(isr.write_pos, isr.started);
                    }
                    isr.write_pos = 0;
                    isr.stream_published = false;
                }
                Step::Abort => {
                    if let Some(fill) = isr.fill {
                        isr.fill = abort_active(fill.slot, isr.write_pos);
                    }
                    isr.write_pos = 0;
                    isr.stream_published = false;
                }
            }
        }
        fence(Ordering::Release);
        unsafe { descriptor.write_volatile(OWNER_DMA | CHUNK as u32) };
        isr.next = (isr.next + 1) % RING;
        isr.chunks = isr.chunks.wrapping_add(1);
    }
    if status.in_dscr_empty().bit_is_set() || status.in_dscr_err().bit_is_set() {
        isr.overruns += 1;
        if (isr.framer.in_frame() || isr.stream_published)
            && let Some(fill) = isr.fill
        {
            isr.fill = abort_active(fill.slot, isr.write_pos);
        }
        isr.write_pos = 0;
        isr.stream_published = false;
        restart(isr);
    }
    let cycles = get_cycle_count().wrapping_sub(start);
    isr.cycles += u64::from(cycles);
    isr.max_cycles = isr.max_cycles.max(cycles);
}

fn acquire_fill() -> Option<FillSlot> {
    SHARED.lock(|shared| {
        let mut shared = shared.borrow_mut();
        shared.slots.ensure_filling().map(|slot| FillSlot {
            slot,
            buffer: shared.buffers[slot],
        })
    })
}

fn publish_stream(started: Instant) {
    SHARED.lock(|shared| {
        let mut shared = shared.borrow_mut();
        if shared.slots.publish_stream(started.as_micros()).is_some() {
            shared.stream_waiters.wake();
        }
    });
}

fn wake_stream(slot: usize) {
    SHARED.lock(|shared| {
        SLOT_ATOMICS[slot]
            .wake_at
            .store(usize::MAX, Ordering::Relaxed);
        shared.borrow_mut().stream_waiters.wake();
    });
}

/// Hands a finished frame of `len` bytes to readers and returns the buffer
/// to fill next (`None` if every buffer is currently pinned by readers).
fn publish_complete(len: usize, started: Instant) -> Option<FillSlot> {
    SHARED.lock(|shared| {
        let mut shared = shared.borrow_mut();
        let next = shared.slots.finish_frame(len, started.as_micros());
        shared.waiters.wake();
        shared.stream_waiters.wake();
        next.map(|slot| FillSlot {
            slot,
            buffer: shared.buffers[slot],
        })
    })
}

fn abort_active(slot: usize, write_pos: usize) -> Option<FillSlot> {
    let atomics = &SLOT_ATOMICS[slot];
    atomics.len.store(write_pos, Ordering::Release);
    atomics.state.store(STATE_ABORTED, Ordering::Release);
    SHARED.lock(|shared| {
        let mut shared = shared.borrow_mut();
        let next = shared.slots.abort();
        shared.stream_waiters.wake();
        next.map(|s| FillSlot {
            slot: s,
            buffer: shared.buffers[s],
        })
    })
}

fn abort_in_flight_locked(isr: &mut Isr, shared: &mut Shared) {
    if (isr.framer.in_frame() || isr.stream_published)
        && let Some(fill) = isr.fill
    {
        let atomics = &SLOT_ATOMICS[fill.slot];
        atomics.len.store(isr.write_pos, Ordering::Release);
        atomics.state.store(STATE_ABORTED, Ordering::Release);
        let next = shared.slots.abort();
        shared.stream_waiters.wake();
        isr.fill = next.map(|s| FillSlot {
            slot: s,
            buffer: shared.buffers[s],
        });
    }
    isr.write_pos = 0;
    isr.stream_published = false;
}
