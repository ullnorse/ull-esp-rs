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
use core::sync::atomic::{Ordering, fence};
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
use ull_esp_core::camera::{Framer, Slots};

/// Bytes per DMA descriptor: the largest word-aligned size the 12-bit
/// `size` field holds (TRM §2.3.2).
pub const CHUNK: usize = 4092;
/// Descriptors in the ring: `RING * CHUNK / 4` camera bytes (8 KiB) of
/// slack for the handler.
pub const RING: usize = 8;
/// Frame buffers.
pub const FRAMES: usize = 3;
/// Readers that can wait for a frame at once; more are woken in turns.
const WAITERS: usize = 4;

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

/// What only the interrupt handler touches.
struct Isr {
    /// Descriptor the handler drains next.
    next: usize,
    framer: Framer,
    /// Buffer being filled, copied from `Shared` at every switch.
    fill: Buffer,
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

// SAFETY: the raw pointer in `fill` names a buffer `Slots` gives the
// handler alone; the value never leaves the static.
unsafe impl Send for Isr {}

static ISR: IsrOwned<Isr> = IsrOwned(UnsafeCell::new(Isr {
    next: 0,
    framer: Framer::new(),
    fill: Buffer {
        ptr: core::ptr::null_mut(),
        len: 0,
    },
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
/// [`Camera::frame`]. Dropping it stops the capture.
///
/// Not `Send`: its critical sections must mask the handler, which is bound
/// to the core that called [`Camera::new`].
pub struct Camera {
    _i2s: I2S0<'static>,
    _dma: DMA_I2S0<'static>,
    _core: PhantomData<*const ()>,
}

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

impl Drop for Frame<'_> {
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
        SHARED.lock(|shared| {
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
            let shared = shared.borrow();
            isr.fill = shared.buffers[shared.slots.filling()];
            restart(isr);
        });
    }

    /// Stops capturing. A frame in flight is lost.
    pub fn stop(&self) {
        stop();
    }

    /// Waits for the newest frame unless it is the one numbered `seen` (the
    /// last one this reader got, `None` for any) and holds it.
    pub async fn frame(&self, seen: Option<u32>) -> Frame<'_> {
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
                let data = unsafe { core::slice::from_raw_parts(buffer.ptr, finished.len) };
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

    /// Capture counters.
    #[must_use]
    pub fn stats(&self) -> Stats {
        SHARED.lock(|shared| {
            // SAFETY: `lock` holds a critical section on the handler's core.
            let isr = unsafe { ISR.get() };
            let shared = shared.borrow();
            let slots = &shared.slots;
            Stats {
                frames: slots.latest().map_or(0, |f| f.sequence),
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
}

impl Drop for Camera {
    fn drop(&mut self) {
        stop();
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
        // SAFETY: `Slots` gives `fill` to the handler alone.
        let mut out = unsafe { core::slice::from_raw_parts_mut(isr.fill.ptr, isr.fill.len) };
        loop {
            let done = isr.framer.feed(&mut bytes, out);
            if isr.framer.take_started() {
                isr.started = Instant::now();
            }
            let Some(len) = done else { break };
            isr.fill = publish(len, isr.started);
            out = unsafe { core::slice::from_raw_parts_mut(isr.fill.ptr, isr.fill.len) };
        }
        fence(Ordering::Release);
        unsafe { descriptor.write_volatile(OWNER_DMA | CHUNK as u32) };
        isr.next = (isr.next + 1) % RING;
        isr.chunks = isr.chunks.wrapping_add(1);
    }
    if status.in_dscr_empty().bit_is_set() || status.in_dscr_err().bit_is_set() {
        isr.overruns += 1;
        restart(isr);
    }
    let cycles = get_cycle_count().wrapping_sub(start);
    isr.cycles += u64::from(cycles);
    isr.max_cycles = isr.max_cycles.max(cycles);
}

/// Hands a finished frame of `len` bytes to readers and returns the buffer
/// to fill next.
fn publish(len: usize, started: Instant) -> Buffer {
    SHARED.lock(|shared| {
        let mut shared = shared.borrow_mut();
        let next = shared.slots.finish(len, started.as_micros());
        shared.waiters.wake();
        shared.buffers[next]
    })
}
