//! Parallel camera capture on the classic ESP32: I2S0 in camera slave mode,
//! a circular DMA ring in internal RAM, and JPEG frames assembled into
//! frame buffers anywhere in memory (PSRAM on the ESP32-CAM).
//!
//! # Why not zero-copy
//!
//! The ESP32 DMA engine reaches internal SRAM only (TRM v5.9 §2.2, §2.3.1:
//! "328 KB DMA address space"), so it cannot write a frame into PSRAM. In
//! camera mode each 8-bit sample also lands in a padded FIFO slot
//! (TRM §22.4.5 Table 22.4-3, `I2S_RX_FIFO_MOD`). One CPU pass per byte is
//! unavoidable; this module makes it the only one. The interrupt handler
//! unpacks each finished DMA chunk with word loads, tracks the JPEG markers
//! in the same loop and stores whole words into the frame buffer. Nothing
//! else touches the pixels until the network stack copies them into its
//! send buffer.
//!
//! # Data path
//!
//! - `RING` descriptors of `CHUNK` bytes form a circle (TRM §2.3.2
//!   descriptor layout). `I2S_RXEOF_NUM` is one chunk, so the DMA raises
//!   `IN_SUC_EOF` once per chunk (TRM §22.6.2) and records which descriptor
//!   it was in `I2S_IN_EOF_DES_ADDR`.
//! - The handler drains every descriptor up to that one, so coalesced
//!   interrupts lose nothing.
//! - A frame starts at JPEG SOI (`FF D8`) and ends at EOI (`FF D9`). JPEG
//!   stuffs every `FF` in entropy data with `00` (ITU T.81 §B.1.1.5), so
//!   neither pair can occur inside a frame.
//! - VSYNC gates capture in hardware: data is taken only while `V_SYNC`,
//!   `H_SYNC` and `H_ENABLE` are high (TRM §22.5.2), so blanking never reaches
//!   the ring.
//! - Three frame buffers rotate as a triple buffer. The handler always has
//!   one to fill, one holds the newest finished frame, and the reader holds
//!   the third. A newer frame replaces an unread one (latest-frame
//!   semantics), so a slow reader drops frames, never the camera.
//!
//! # Emulation
//!
//! The descriptor format, register sequence and sample layout here are the
//! whole hardware contract. An emulator needs I2S0 camera mode feeding words
//! with the byte at bits 23:16 into this ring, plus `IN_SUC_EOF` and
//! `IN_EOF_DES_ADDR`.
#![allow(unsafe_code)]

use core::cell::RefCell;
use core::future::poll_fn;
use core::sync::atomic::{Ordering, fence};
use core::task::Poll;

use embassy_sync::blocking_mutex::CriticalSectionMutex;
use embassy_sync::waitqueue::AtomicWaker;
use esp_hal::gpio::DriveMode;
use esp_hal::gpio::interconnect::PeripheralInput;
use esp_hal::gpio::interconnect::PeripheralOutput;
use esp_hal::gpio::{InputSignal, Level};
use esp_hal::interrupt::{InterruptHandler, Priority};
use esp_hal::ledc::channel::{self, ChannelIFace};
use esp_hal::ledc::timer::{self, TimerIFace};
use esp_hal::ledc::{HighSpeed, Ledc};
use esp_hal::peripherals::{DMA_I2S0, DPORT, I2S0, Interrupt, LEDC};
use esp_hal::time::Rate;
use static_cell::ConstStaticCell;

/// Bytes per DMA descriptor: the largest word-aligned size the 12-bit
/// `size` field holds (TRM §2.3.2).
pub const CHUNK: usize = 4092;
/// Descriptors in the ring. At 4 DMA bytes per camera byte (see
/// [`SAMPLE_SHIFT`]) the ring holds `RING * CHUNK / 4` camera bytes, the
/// handler's latency budget.
pub const RING: usize = 8;
/// The camera byte's position in each 32-bit FIFO word with
/// `I2S_RX_FIFO_MOD = 3` (32-bit single channel, TRM Table 22.4-3).
/// UNVERIFIED in the TRM, which does not show the camera-mode layout:
/// espressif/esp32-camera `ll_cam.c` reads `sample1` at bits 23:16; proven
/// on hardware by valid JPEG frames.
pub const SAMPLE_SHIFT: u32 = 16;

const WORDS: usize = CHUNK / 4;
/// `owner` (bit 31) set: the DMA may use the descriptor (TRM §2.3.2 DW0).
const OWNER_DMA: u32 = 1 << 31;

/// One linked-list descriptor (TRM §2.3.2): `DW0` owner\[31\], eof\[30\],
/// length\[23:12\], size\[11:0\]; `DW1` buffer address; `DW2` next
/// descriptor.
#[repr(C, align(4))]
struct Descriptor {
    dw0: u32,
    buffer: u32,
    next: u32,
}

struct Ring {
    descriptors: [Descriptor; RING],
    buffers: [[u32; WORDS]; RING],
}

static RING_MEM: ConstStaticCell<Ring> = ConstStaticCell::new(Ring {
    descriptors: [const {
        Descriptor {
            dw0: 0,
            buffer: 0,
            next: 0,
        }
    }; RING],
    buffers: [[0; WORDS]; RING],
});

/// A frame buffer handed to the capture by address. The capture writes only
/// the buffer it fills; the reader reads only the one it holds.
#[derive(Clone, Copy)]
struct Slot {
    ptr: *mut u8,
    cap: usize,
}

// SAFETY: a `Slot` is an address and a length. Who may touch the memory is
// decided by the triple-buffer indices, which only change under the lock.
unsafe impl Send for Slot {}

/// Capture counters, all since [`Camera::start`].
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Frames completed (EOI seen).
    pub frames: u32,
    /// Completed frames replaced before anyone read them.
    pub replaced: u32,
    /// Frames dropped because they outgrew a frame buffer.
    pub overflows: u32,
    /// DMA chunks drained.
    pub chunks: u32,
    /// Length of the last completed frame.
    pub last_len: u32,
}

struct Inner {
    ring: &'static mut Ring,
    /// Descriptor the handler drains next.
    next: usize,
    frames: Frames,
}

/// JPEG framing and the triple buffer.
struct Frames {
    slots: [Slot; 3],
    /// Slot being filled, newest finished `(slot, len)`, slot held by the
    /// reader.
    filling: usize,
    ready: Option<(usize, usize, u32)>,
    reading: Option<usize>,
    in_frame: bool,
    prev: u8,
    pos: usize,
    stats: Stats,
}

static STATE: CriticalSectionMutex<RefCell<Option<Inner>>> =
    CriticalSectionMutex::new(RefCell::new(None));
static FRAME_READY: AtomicWaker = AtomicWaker::new();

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
/// [`Camera::frame`].
pub struct Camera {
    _i2s: I2S0<'static>,
    _dma: DMA_I2S0<'static>,
}

/// A finished JPEG frame, held until dropped. While it is held the capture
/// keeps running into the other two buffers.
pub struct Frame<'a> {
    data: &'a [u8],
    /// Capture sequence number; gaps are frames nobody read.
    pub sequence: u32,
}

impl core::ops::Deref for Frame<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        with_state(|inner| inner.frames.reading = None);
    }
}

fn with_state<R>(f: impl FnOnce(&mut Inner) -> R) -> R {
    STATE.lock(|cell| f(cell.borrow_mut().as_mut().expect("camera not started")))
}

/// `rate` is not `APB / 2 / divider` with a divider the LEDC can hold.
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
#[error("no LEDC divider makes this camera clock")]
pub struct XclkRateError;

/// Drives a sensor clock (XVCLK) at `rate` on `pin` from LEDC high-speed
/// timer 0 and channel 0: 1-bit duty (50 %), APB source. Both keep running
/// after this returns.
///
/// esp-hal 1.3 derives this divider from a 160 MHz APB (it set 4.0 for
/// 20 MHz, read back on hardware, giving 10 MHz), so it is written here:
/// HS timers count APB_CLK, 80 MHz (TRM v5.9 §14.2.2), and
/// `f = APB / (div_num / 256) / 2^duty_res`, `div_num` 1.0..=1023.996.
///
/// # Errors
///
/// [`XclkRateError`] if `rate` is above 40 MHz or below ~39 kHz.
pub fn start_xclk(
    ledc: LEDC<'static>,
    pin: impl PeripheralOutput<'static>,
    rate: Rate,
) -> Result<(), XclkRateError> {
    const APB_HZ: u64 = 80_000_000;
    let divider = (APB_HZ << 8) / (u64::from(rate.as_hz()) * 2);
    if !(256..=0x3FFFF).contains(&divider) {
        return Err(XclkRateError);
    }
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
        .modify(|_, w| unsafe { w.div_num().bits(divider as u32) });
    let mut channel = ledc.channel(channel::Number::Channel0, pin);
    let config = channel::config::Config {
        timer: &timer,
        duty_pct: 50,
        drive_mode: DriveMode::PushPull,
    };
    channel.configure(config).map_err(|_| XclkRateError)
}

impl Camera {
    /// Routes the pins, enables and configures I2S0 for 8-bit camera slave
    /// receive, and builds the DMA ring. Capture starts with
    /// [`Self::start`].
    ///
    /// Each of `frames` must hold the largest JPEG frame expected; a larger
    /// one is dropped and counted in [`Stats::overflows`].
    pub fn new<'d, D, P, H, V>(
        i2s: I2S0<'static>,
        dma: DMA_I2S0<'static>,
        pins: Pins<D, P, H, V>,
        frames: [&'static mut [u8]; 3],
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

        let ring = RING_MEM.take();
        let base = (&raw const ring.descriptors[0]) as u32;
        for (i, d) in ring.descriptors.iter_mut().enumerate() {
            d.dw0 = OWNER_DMA | CHUNK as u32;
            d.buffer = ring.buffers[i].as_ptr() as u32;
            d.next = base + (((i + 1) % RING) * size_of::<Descriptor>()) as u32;
        }

        let slots = frames.map(|f| Slot {
            ptr: f.as_mut_ptr(),
            cap: f.len(),
        });
        STATE.lock(|cell| {
            *cell.borrow_mut() = Some(Inner {
                ring,
                next: 0,
                frames: Frames {
                    slots,
                    filling: 0,
                    ready: None,
                    reading: None,
                    in_frame: false,
                    prev: 0,
                    pos: 0,
                    stats: Stats::default(),
                },
            })
        });
        configure();
        esp_hal::interrupt::bind_handler(
            Interrupt::I2S0,
            InterruptHandler::new(i2s0_handler, Priority::Priority3),
        );
        Self {
            _i2s: i2s,
            _dma: dma,
        }
    }

    /// Resets the I2S receiver and DMA and starts capturing into the ring
    /// (TRM §22.6.1: reset, configure the DMA, then `I2S_RX_START`).
    pub fn start(&mut self) {
        let i2s = I2S0::regs();
        let base = with_state(|inner| {
            inner.next = 0;
            inner.frames.in_frame = false;
            inner.frames.stats = Stats::default();
            (&raw const inner.ring.descriptors[0]) as u32
        });
        stop();
        reset();
        // SAFETY: field widths per TRM Register 22.x: RXEOF_NUM is 32 bits of
        // words, INLINK_ADDR the low 20 bits of the descriptor address.
        i2s.rxeof_num()
            .write(|w| unsafe { w.rx_eof_num().bits(WORDS as u32) });
        i2s.in_link()
            .modify(|_, w| unsafe { w.inlink_addr().bits(base & 0xF_FFFF) });
        i2s.int_clr().write(|w| w.in_suc_eof().clear_bit_by_one());
        i2s.int_ena().modify(|_, w| w.in_suc_eof().set_bit());
        i2s.in_link().modify(|_, w| w.inlink_start().set_bit());
        i2s.conf().modify(|_, w| w.rx_start().set_bit());
    }

    /// Stops capturing. A frame in flight is lost.
    pub fn stop(&mut self) {
        stop();
    }

    /// Waits for a frame newer than the last one returned and holds it.
    pub async fn frame(&mut self) -> Frame<'_> {
        poll_fn(|cx| {
            FRAME_READY.register(cx.waker());
            let taken = with_state(|inner| {
                let frames = &mut inner.frames;
                let (slot, len, sequence) = frames.ready.take()?;
                frames.reading = Some(slot);
                Some((frames.slots[slot], len, sequence))
            });
            match taken {
                // SAFETY: the slot is the reader's until `Frame` drops; the
                // handler writes only `filling`, never `reading`.
                Some((slot, len, sequence)) => Poll::Ready(Frame {
                    data: unsafe { core::slice::from_raw_parts(slot.ptr, len) },
                    sequence,
                }),
                None => Poll::Pending,
            }
        })
        .await
    }

    /// Capture counters.
    pub fn stats(&self) -> Stats {
        with_state(|inner| inner.frames.stats)
    }
}

fn connect<'d>(signal: InputSignal, pin: impl PeripheralInput<'d>, invert: bool) {
    let pin: esp_hal::gpio::interconnect::InputSignal<'d> = pin.into();
    pin.set_input_enable(true);
    signal.connect_to(&pin.with_input_inverter(invert));
}

/// Camera slave receive, after TRM §22.5.2 and espressif/esp32-camera
/// `ll_cam_config`.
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
    // fI2S >= 8 * PCLK, so PCLK up to 10 MHz.
    i2s.clkm_conf().modify(|_, w| unsafe {
        w.clka_ena().clear_bit();
        w.clkm_div_a().bits(0);
        w.clkm_div_b().bits(0);
        w.clkm_div_num().bits(2)
    });
    // RX_FIFO_MOD 3: 32-bit single channel, one sample per word (TRM Table
    // 22.4-3). esp32-camera uses it for JPEG ("SM_0A00_0B00").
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
        w.in_rst()
            .clear_bit()
            .ahbm_fifo_rst()
            .clear_bit()
            .ahbm_rst()
            .clear_bit()
    });
}

fn stop() {
    let i2s = I2S0::regs();
    i2s.conf().modify(|_, w| w.rx_start().clear_bit());
    i2s.int_ena().modify(|_, w| w.in_suc_eof().clear_bit());
    i2s.in_link().modify(|_, w| w.inlink_stop().set_bit());
}

#[esp_hal::ram]
extern "C" fn i2s0_handler() {
    let i2s = I2S0::regs();
    i2s.int_clr().write(|w| w.in_suc_eof().clear_bit_by_one());
    let eof_addr = i2s.in_eof_des_addr().read().bits();
    fence(Ordering::Acquire);
    let woke = STATE.lock(|cell| {
        let mut cell = cell.borrow_mut();
        let Some(inner) = cell.as_mut() else {
            return false;
        };
        let base = (&raw const inner.ring.descriptors[0]) as u32;
        let last = (eof_addr.wrapping_sub(base) as usize / size_of::<Descriptor>()) % RING;
        // Chunks finished since the last call: `next..=last` around the ring.
        // Zero when this interrupt was raised again for a chunk already
        // drained.
        let pending = (last + 1 + RING - inner.next) % RING;
        let before = inner.frames.stats.frames;
        for _ in 0..pending {
            let i = inner.next;
            inner.next = (i + 1) % RING;
            inner.frames.drain(&inner.ring.buffers[i]);
        }
        inner.frames.stats.frames != before
    });
    if woke {
        FRAME_READY.wake();
    }
}

impl Frames {
    /// Unpacks one finished chunk into the frame being filled, finding SOI
    /// and EOI on the way.
    #[inline(always)]
    fn drain(&mut self, words: &[u32; WORDS]) {
        self.stats.chunks += 1;
        let mut slot = self.slots[self.filling];
        let (mut in_frame, mut prev, mut pos) = (self.in_frame, self.prev, self.pos);
        for &word in words.iter() {
            let byte = (word >> SAMPLE_SHIFT) as u8;
            if in_frame {
                if pos < slot.cap {
                    // SAFETY: `pos < cap` and the slot is the one being
                    // filled, which only this handler touches.
                    unsafe { slot.ptr.add(pos).write(byte) };
                    pos += 1;
                    if prev == 0xFF && byte == 0xD9 {
                        self.finish(pos);
                        slot = self.slots[self.filling];
                        in_frame = false;
                    }
                } else {
                    self.stats.overflows += 1;
                    in_frame = false;
                }
            } else if prev == 0xFF && byte == 0xD8 && slot.cap >= 2 {
                // SAFETY: as above, `cap >= 2`.
                unsafe {
                    slot.ptr.write(0xFF);
                    slot.ptr.add(1).write(0xD8);
                }
                pos = 2;
                in_frame = true;
            }
            prev = byte;
        }
        (self.in_frame, self.prev, self.pos) = (in_frame, prev, pos);
    }

    /// Publishes the filled slot as the newest frame and picks the next one
    /// to fill: the unread frame's slot if there is one, otherwise the slot
    /// nobody holds.
    fn finish(&mut self, len: usize) {
        let done = self.filling;
        self.filling = match self.ready.take() {
            Some((old, _, _)) => {
                self.stats.replaced += 1;
                old
            }
            None => (0..3)
                .find(|&s| s != done && Some(s) != self.reading)
                .unwrap_or(done),
        };
        self.stats.frames += 1;
        self.stats.last_len = len as u32;
        self.ready = Some((done, len, self.stats.frames));
    }
}
