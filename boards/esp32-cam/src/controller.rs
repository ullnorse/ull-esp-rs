//! Managed cross-core camera controller for the AI-Thinker ESP32-CAM.
//!
//! One background driver task owns the `OV2640` / `OV3660` SCCB bus, flash LED,
//! and `PWDN` power switch on the core that called [`start`] (typically Core 1
//! / `AppCpu`, alongside `I2S0` DMA capture), while `READERS` cancellation-safe
//! relay tasks bridge [`Frame`] and cut-through [`StreamFrame`] requests to a
//! `static` [`CameraHandle`] shared with Core 0 network workers.

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, TimeoutError, Timer, with_timeout};
use esp_hal::system::Cpu;
use static_cell::StaticCell;
use ull_esp_platform::camera::Camera as Capture;
pub use ull_esp_platform::camera::{CaptureLosses, Frame, StreamFrame};
use ull_esp_platform::stream::{AdaptiveQuality, Quality};
use ull_esp_platform::watchdog::Pulse;
use ull_esp_platform::{
    __embassy_futures as embassy_futures, __embassy_sync as embassy_sync, __log as log,
};

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::CriticalSectionMutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;

use crate::pins::FlashLedPin;
use crate::{BoardError, CameraParts, Config, FrameSize, Led, Power, Sensor};

/// Watchdog progress pulse beaten by the managed camera driver task.
///
/// Register `&controller::PULSE` with [`ull_esp_platform::watchdog::Watchdog::start`]
/// so the `TIMG1` / `RWDT` hardware watchdog resets the chip if the camera core
/// or driver task locks up.
pub static PULSE: Pulse = Pulse::new("camera");

/// White flash LED handle controlled by the managed camera driver.
pub type FlashLed = Led;

impl From<FlashLedPin> for Led {
    fn from(pin: FlashLedPin) -> Self {
        Self::flash(pin)
    }
}

/// Maximum concurrent cross-core readers supported by [`CameraHandle`]
/// (matches `ull_esp_platform::camera`'s waiter capacity).
pub const MAX_READERS: usize = 8;

/// Default PSRAM capacity per frame slot (`2048 * 1536 / 5` = `629_145` bytes;
/// three slots use ~1.8 MiB of the ESP32-CAM's 4 MiB PSRAM).
pub const DEFAULT_FRAME_BYTES: usize = 2048 * 1536 / 5;

/// Cadence of capture FPS measurement and zero-frame stall checks.
const TICK: Duration = Duration::from_secs(1);

/// Consecutive 1 Hz ticks with zero completed frames before power-cycling the
/// sensor via `PWDN`.
const STALL_TICKS: u32 = 3;

/// `PWDN` power-off dwell during sensor stall recovery.
const POWER_OFF: Duration = Duration::from_millis(50);

/// Maximum duration allowed for one SCCB register transaction or full `reinit`.
const SENSOR_WAIT: Duration = Duration::from_secs(3);

/// Watchdog deadline promised on each driver loop iteration (exceeds
/// `SENSOR_WAIT` + `POWER_OFF` so a normal `PWDN` recovery never trips early).
const PULSE_BUDGET: Duration = Duration::from_secs(8);

const SENSOR_UNKNOWN: u8 = 0;
const SENSOR_OV2640: u8 = 1;
const SENSOR_OV3660: u8 = 2;

/// Bring-up parameters for [`start`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct ManagedCameraConfig {
    /// Initial output resolution.
    pub initial_size: FrameSize,
    /// Initial JPEG quantization scale (`4..=40` for [`AdaptiveQuality`];
    /// values outside `4..=40` are clamped).
    pub initial_quality: u8,
    /// Byte size allocated in external PSRAM for each of the 3 capture buffers.
    pub frame_bytes: usize,
    /// Automatically inverts vertical `flip` when an `OV3660` is detected so
    /// images match the `OV2640`'s upright orientation on AI-Thinker modules.
    pub correct_ov3660_orientation: bool,
}

impl ManagedCameraConfig {
    #[must_use]
    pub const fn new(
        initial_size: FrameSize,
        initial_quality: u8,
        frame_bytes: usize,
        correct_ov3660_orientation: bool,
    ) -> Self {
        Self {
            initial_size,
            initial_quality,
            frame_bytes,
            correct_ov3660_orientation,
        }
    }
}

impl Default for ManagedCameraConfig {
    /// SVGA (`800x600`), quality `12`, [`DEFAULT_FRAME_BYTES`], with `OV3660`
    /// upright orientation correction enabled.
    fn default() -> Self {
        Self {
            initial_size: FrameSize::Svga,
            initial_quality: Quality::DEFAULT.get(),
            frame_bytes: DEFAULT_FRAME_BYTES,
            correct_ov3660_orientation: true,
        }
    }
}

/// Snapshot of user-requested camera settings and live adaptive quality.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct CameraSettings {
    pub size: FrameSize,
    /// User-selected target JPEG quantization scale (`4..=40`).
    pub quality: u8,
    /// Live JPEG quantization scale currently chosen by [`AdaptiveQuality`].
    pub effective_quality: u8,
    pub mirror: bool,
    pub flip: bool,
    pub flash: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct WantedSettings {
    size: FrameSize,
    quality: Quality,
    mirror: bool,
    flip: bool,
    flash: bool,
}

impl WantedSettings {
    const fn default_const() -> Self {
        Self {
            size: FrameSize::Svga,
            quality: Quality::DEFAULT,
            mirror: false,
            flip: false,
            flash: false,
        }
    }
}

#[derive(Copy, Clone)]
struct Control {
    wanted: WantedSettings,
    adaptive: AdaptiveQuality,
}

impl Control {
    const fn new(wanted: WantedSettings) -> Self {
        Self {
            wanted,
            adaptive: AdaptiveQuality::new(wanted.quality),
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum WantedFrame {
    Completed(Option<u32>),
    Stream(Option<u32>),
}

enum ReadyFrame {
    Completed(Frame<'static>),
    Stream(StreamFrame<'static>),
}

struct ReaderSlot {
    wanted: Option<WantedFrame>,
    ready: Option<ReadyFrame>,
}

impl ReaderSlot {
    const fn new() -> Self {
        Self {
            wanted: None,
            ready: None,
        }
    }
}

struct ReaderChannel {
    slot: CriticalSectionMutex<RefCell<ReaderSlot>>,
    ask: Signal<CriticalSectionRawMutex, ()>,
    ready: Signal<CriticalSectionRawMutex, ()>,
    cancel: Signal<CriticalSectionRawMutex, ()>,
}

impl ReaderChannel {
    const fn new() -> Self {
        Self {
            slot: CriticalSectionMutex::new(RefCell::new(ReaderSlot::new())),
            ask: Signal::new(),
            ready: Signal::new(),
            cancel: Signal::new(),
        }
    }

    async fn request(&self, wanted: WantedFrame) -> ReadyFrame {
        struct RequestGuard<'a> {
            channel: &'a ReaderChannel,
        }

        impl Drop for RequestGuard<'_> {
            fn drop(&mut self) {
                let (stale, had_wanted) = self.channel.slot.lock(|cell| {
                    let mut slot = cell.borrow_mut();
                    (slot.ready.take(), slot.wanted.take().is_some())
                });
                drop(stale);
                if had_wanted {
                    self.channel.cancel.signal(());
                }
            }
        }

        self.ready.reset();
        let stale = self.slot.lock(|cell| {
            let mut slot = cell.borrow_mut();
            slot.wanted = Some(wanted);
            slot.ready.take()
        });
        drop(stale);
        self.ask.signal(());
        let _guard = RequestGuard { channel: self };

        loop {
            if let Some(ready) = self.slot.lock(|cell| cell.borrow_mut().ready.take()) {
                return ready;
            }
            self.ready.wait().await;
        }
    }
}

struct CameraCore {
    started: AtomicBool,
    sensor_kind: AtomicU8,
    control: CriticalSectionMutex<Cell<Control>>,
    changed: Signal<CriticalSectionRawMutex, ()>,
    fps_x10: AtomicU16,
    finished: AtomicU32,
    loss_too_large: AtomicU32,
    loss_cut_off: AtomicU32,
    loss_overruns: AtomicU32,
    loss_no_buffer: AtomicU32,
}

impl CameraCore {
    const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            sensor_kind: AtomicU8::new(SENSOR_UNKNOWN),
            control: CriticalSectionMutex::new(Cell::new(Control::new(
                WantedSettings::default_const(),
            ))),
            changed: Signal::new(),
            fps_x10: AtomicU16::new(0),
            finished: AtomicU32::new(0),
            loss_too_large: AtomicU32::new(0),
            loss_cut_off: AtomicU32::new(0),
            loss_overruns: AtomicU32::new(0),
            loss_no_buffer: AtomicU32::new(0),
        }
    }

    fn update_capture_counters(&self, capture: &Capture) -> u32 {
        let stats = capture.stats();
        let finished = stats
            .frames
            .wrapping_add(stats.dropped)
            .wrapping_add(stats.overflows);
        let losses = stats.losses();
        self.finished.store(finished, Ordering::Relaxed);
        self.loss_too_large
            .store(losses.too_large, Ordering::Relaxed);
        self.loss_cut_off.store(losses.cut_off, Ordering::Relaxed);
        self.loss_overruns.store(losses.overruns, Ordering::Relaxed);
        self.loss_no_buffer
            .store(losses.no_buffer, Ordering::Relaxed);
        finished
    }
}

/// Cross-core handle (`Send + Sync`) to a managed ESP32-CAM sensor and `I2S0`
/// DMA capture pipeline.
///
/// Construct in a `static` via [`CameraHandle::new`] and pass `&'static` to
/// [`start`] on the capture core (`AppCpu` or `ProCpu`).
pub struct CameraHandle<const READERS: usize> {
    core: CameraCore,
    readers: [ReaderChannel; READERS],
}

impl<const READERS: usize> Default for CameraHandle<READERS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const READERS: usize> CameraHandle<READERS> {
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(
                READERS >= 1 && READERS <= MAX_READERS,
                "CameraHandle supports between 1 and MAX_READERS (8) concurrent readers"
            );
        }
        Self {
            core: CameraCore::new(),
            readers: [const { ReaderChannel::new() }; READERS],
        }
    }

    /// Waits for the newest completed JPEG [`Frame`] in coherent PSRAM with
    /// sequence newer than `seen` (`None` for any available frame).
    ///
    /// Cancellation immediately releases any PSRAM slot already claimed by the
    /// relay task for `reader`.
    pub async fn frame(&self, reader: usize, seen: Option<u32>) -> Frame<'static> {
        assert!(reader < READERS, "camera reader index out of bounds");
        match self.readers[reader]
            .request(WantedFrame::Completed(seen))
            .await
        {
            ReadyFrame::Completed(frame) => frame,
            ReadyFrame::Stream(_) => unreachable!(),
        }
    }

    /// Waits for a pinned cut-through [`StreamFrame`] newer than `seen` once at
    /// least `4 KiB` of JPEG bytes have been captured (or a newer frame has
    /// already completed).
    ///
    /// Cancellation immediately unpins any PSRAM slot already claimed by the
    /// relay task for `reader`.
    pub async fn stream_frame(&self, reader: usize, seen: Option<u32>) -> StreamFrame<'static> {
        assert!(reader < READERS, "camera reader index out of bounds");
        match self.readers[reader]
            .request(WantedFrame::Stream(seen))
            .await
        {
            ReadyFrame::Stream(frame) => frame,
            ReadyFrame::Completed(_) => unreachable!(),
        }
    }

    /// Requests a new output [`FrameSize`]; unsupported sizes are rolled back
    /// automatically by the driver task.
    pub fn set_size(&self, size: FrameSize) {
        self.update_wanted(|control| {
            let changed = control.wanted.size != size;
            control.wanted.size = size;
            changed
        });
    }

    /// Sets the user's target JPEG quantization scale (clamped to
    /// `Quality::MIN..=Quality::MAX`, i.e. `4..=40`) and resets
    /// [`AdaptiveQuality`] to that target immediately.
    pub fn set_quality(&self, quality: u8) {
        let target = clamp_quality(quality);
        self.update_wanted(|control| {
            let changed =
                control.wanted.quality != target || control.adaptive.effective() != target;
            control.wanted.quality = target;
            control.adaptive.set_target(target);
            changed
        });
    }

    /// Requests horizontal mirror on or off.
    pub fn set_mirror(&self, mirror: bool) {
        self.update_wanted(|control| {
            let changed = control.wanted.mirror != mirror;
            control.wanted.mirror = mirror;
            changed
        });
    }

    /// Requests vertical flip on or off (relative to the upright orientation
    /// when `correct_ov3660_orientation` is active).
    pub fn set_flip(&self, flip: bool) {
        self.update_wanted(|control| {
            let changed = control.wanted.flip != flip;
            control.wanted.flip = flip;
            changed
        });
    }

    /// Turns the board's GPIO4 white flash LED on or off.
    pub fn set_flash(&self, flash: bool) {
        self.update_wanted(|control| {
            let changed = control.wanted.flash != flash;
            control.wanted.flash = flash;
            changed
        });
    }

    fn update_wanted(&self, f: impl FnOnce(&mut Control) -> bool) {
        let changed = self.core.control.lock(|cell| {
            let mut control = cell.get();
            let changed = f(&mut control);
            cell.set(control);
            changed
        });
        if changed {
            self.core.changed.signal(());
        }
    }

    /// Feeds frame delivery telemetry into [`AdaptiveQuality`] and wakes the
    /// driver task only when the effective sensor quality changes.
    pub fn observe_delivery(
        &self,
        skipped: u32,
        drain_ms: u32,
        stuck_ms: u32,
        active: bool,
        any_stalled: bool,
    ) {
        let now_ms = Instant::now().as_millis();
        let changed = self.core.control.lock(|cell| {
            let mut control = cell.get();
            let changed = control
                .adaptive
                .observe(now_ms, skipped, drain_ms, stuck_ms, active, any_stalled)
                .is_some();
            cell.set(control);
            changed
        });
        if changed {
            self.core.changed.signal(());
        }
    }

    /// Resets [`AdaptiveQuality`] back to the user's target quality (for
    /// instance when the last active viewer disconnects), waking the driver
    /// task if `effective_quality` changed.
    pub fn reset_adaptation(&self) {
        let changed = self.core.control.lock(|cell| {
            let mut control = cell.get();
            let changed = control.adaptive.reset().is_some();
            cell.set(control);
            changed
        });
        if changed {
            self.core.changed.signal(());
        }
    }

    /// Current user settings and live [`AdaptiveQuality`] scale.
    #[must_use]
    pub fn settings(&self) -> CameraSettings {
        self.core.control.lock(|cell| {
            let control = cell.get();
            CameraSettings {
                size: control.wanted.size,
                quality: control.wanted.quality.get(),
                effective_quality: control.adaptive.effective().get(),
                mirror: control.wanted.mirror,
                flip: control.wanted.flip,
                flash: control.wanted.flash,
            }
        })
    }

    /// Measured sensor capture frame rate in tenths of a frame per second
    /// (e.g. `275` = `27.5 fps`), or `0` before the first 1 Hz sample.
    #[must_use]
    pub fn fps_x10(&self) -> u16 {
        self.core.fps_x10.load(Ordering::Relaxed)
    }

    /// Total frames reaching EOI since boot (including frames dropped for lack
    /// of a free buffer or exceeding `frame_bytes`).
    #[must_use]
    pub fn finished(&self) -> u32 {
        self.core.finished.load(Ordering::Relaxed)
    }

    /// Snapshot of `I2S0` DMA capture-side loss counters since boot, safe to
    /// read from any core.
    #[must_use]
    pub fn losses(&self) -> CaptureLosses {
        CaptureLosses {
            too_large: self.core.loss_too_large.load(Ordering::Relaxed),
            cut_off: self.core.loss_cut_off.load(Ordering::Relaxed),
            overruns: self.core.loss_overruns.load(Ordering::Relaxed),
            no_buffer: self.core.loss_no_buffer.load(Ordering::Relaxed),
        }
    }

    /// Probed sensor model name (`"OV2640"` or `"OV3660"`, or `""` before
    /// [`start`] completes).
    #[must_use]
    pub fn sensor_name(&self) -> &'static str {
        match self.core.sensor_kind.load(Ordering::Acquire) {
            SENSOR_OV2640 => "OV2640",
            SENSOR_OV3660 => "OV3660",
            _ => "",
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CameraHandle<2>>();
};

const fn clamp_quality(raw: u8) -> Quality {
    let clamped = if raw < Quality::MIN {
        Quality::MIN
    } else if raw > Quality::MAX {
        Quality::MAX
    } else {
        raw
    };
    match Quality::new(clamped) {
        Some(q) => q,
        None => Quality::DEFAULT,
    }
}

#[derive(Debug, thiserror::Error)]
enum Fault {
    #[error("{0}")]
    Board(#[from] BoardError),
    #[error("sensor bus timed out")]
    Timeout(#[from] TimeoutError),
}

struct Driver {
    sensor: Sensor,
    power: Power,
    flash: Led,
    invert_flip: bool,
    applied: WantedSettings,
    applied_target: Quality,
}

/// Powers and probes the camera sensor, binds `Interrupt::I2S0` DMA capture to
/// the calling core (typically Core 1 / `AppCpu`), arms [`PULSE`], and spawns
/// the managed driver task plus `READERS` cancellation-safe frame relay tasks
/// onto `spawner`.
pub async fn start<const READERS: usize>(
    spawner: Spawner,
    handle: &'static CameraHandle<READERS>,
    camera: CameraParts,
    flash: impl Into<FlashLed>,
    config: ManagedCameraConfig,
) -> Result<(), BoardError> {
    static CAPTURE: StaticCell<Capture> = StaticCell::new();

    if handle.core.started.swap(true, Ordering::AcqRel) {
        return Err(BoardError::TaskSpawn("camera already started"));
    }

    let initial_quality = clamp_quality(config.initial_quality);
    let initial_wanted = WantedSettings {
        size: config.initial_size,
        quality: initial_quality,
        mirror: false,
        flip: false,
        flash: false,
    };
    let sensor_cfg = Config {
        size: initial_wanted.size,
        quality: initial_quality.get(),
        mirror: false,
        flip: false,
    };

    let mut running = match camera.start(&sensor_cfg, config.frame_bytes).await {
        Ok(running) => running,
        Err(err) => {
            handle.core.started.store(false, Ordering::Release);
            return Err(err);
        }
    };

    let is_ov3660 = matches!(running.sensor, Sensor::Ov3660(_));
    let invert_flip = config.correct_ov3660_orientation && is_ov3660;
    if invert_flip && let Err(err) = set_sensor_flip(&mut running.sensor, true).await {
        handle.core.started.store(false, Ordering::Release);
        return Err(err);
    }

    let kind = if is_ov3660 {
        SENSOR_OV3660
    } else {
        SENSOR_OV2640
    };
    handle.core.sensor_kind.store(kind, Ordering::Release);
    handle
        .core
        .control
        .lock(|cell| cell.set(Control::new(initial_wanted)));

    let (width, height) = initial_wanted.size.dimensions();
    log::info!(
        "camera: {} {width}x{height} quality {} on {:?}",
        running.sensor.name(),
        initial_quality.get(),
        Cpu::current(),
    );

    let mut flash = flash.into();
    flash.set(false);

    let capture = CAPTURE.init(running.capture);
    handle.core.update_capture_counters(capture);
    PULSE.beat_within(PULSE_BUDGET);

    let driver = Driver {
        sensor: running.sensor,
        power: running.power,
        flash,
        invert_flip,
        applied: initial_wanted,
        applied_target: initial_quality,
    };

    for reader in 0..READERS {
        spawner.spawn(
            relay_task(&handle.core, &handle.readers[reader], capture)
                .map_err(|_| BoardError::TaskSpawn("camera-relay"))?,
        );
    }
    spawner.spawn(
        driver_task(&handle.core, capture, driver).map_err(|_| BoardError::TaskSpawn("camera"))?,
    );
    Ok(())
}

#[embassy_executor::task(pool_size = MAX_READERS)]
async fn relay_task(
    core: &'static CameraCore,
    channel: &'static ReaderChannel,
    capture: &'static Capture,
) {
    loop {
        channel.cancel.reset();
        let wanted = channel.slot.lock(|cell| cell.borrow().wanted);
        let ready = match wanted {
            None => {
                channel.ask.wait().await;
                continue;
            }
            Some(WantedFrame::Completed(seen)) => {
                match select(capture.frame(seen), channel.cancel.wait()).await {
                    Either::First(frame) => ReadyFrame::Completed(frame),
                    Either::Second(()) => continue,
                }
            }
            Some(WantedFrame::Stream(seen)) => {
                match select(capture.stream_frame(seen), channel.cancel.wait()).await {
                    Either::First(frame) => ReadyFrame::Stream(frame),
                    Either::Second(()) => continue,
                }
            }
        };

        core.update_capture_counters(capture);
        let rejected = channel.slot.lock(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.wanted == wanted {
                slot.wanted = None;
                slot.ready.replace(ready)
            } else {
                Some(ready)
            }
        });
        let delivered = rejected.is_none();
        drop(rejected);
        if delivered {
            channel.ready.signal(());
        }
    }
}

#[embassy_executor::task]
async fn driver_task(core: &'static CameraCore, capture: &'static Capture, mut driver: Driver) {
    let mut last = (Instant::now(), core.update_capture_counters(capture));
    let mut quiet_ticks = 0u32;

    loop {
        PULSE.beat_within(PULSE_BUDGET);
        match select(core.changed.wait(), Timer::at(last.0 + TICK)).await {
            Either::First(()) => {
                PULSE.beat_within(PULSE_BUDGET);
                driver.follow(core, capture).await;
            }
            Either::Second(()) => {
                let (now, finished) = (Instant::now(), core.update_capture_counters(capture));
                let frames = finished.wrapping_sub(last.1);
                let millis = now.saturating_duration_since(last.0).as_millis().max(1);
                let fps_x10 = u64::from(frames) * 10_000 / millis;
                core.fps_x10.store(
                    u16::try_from(fps_x10).unwrap_or(u16::MAX),
                    Ordering::Relaxed,
                );
                last = (now, finished);
                quiet_ticks = if frames == 0 { quiet_ticks + 1 } else { 0 };
                if quiet_ticks >= STALL_TICKS {
                    log::warn!(
                        "camera: no frames for {STALL_TICKS}s, {:?}",
                        capture.stats()
                    );
                    PULSE.beat_within(PULSE_BUDGET);
                    driver.restart(capture).await;
                    quiet_ticks = 0;
                    last = (Instant::now(), core.update_capture_counters(capture));
                }
            }
        }
    }
}

impl Driver {
    /// Applies pending user settings and live [`AdaptiveQuality`] changes.
    ///
    /// Live `set_quality` I2C failures while streaming log a warning and skip
    /// the `PWDN` power-cycle so transient SCCB bus noise during edge-of-range
    /// Wi-Fi retries never induces a 3.3 V rail inrush spike; genuine sensor
    /// lockups are recovered after `STALL_TICKS` (3 s) of zero frames.
    async fn follow(&mut self, core: &CameraCore, capture: &Capture) {
        let (wanted, effective) = core.control.lock(|cell| {
            let control = cell.get();
            (control.wanted, control.adaptive.effective())
        });

        if wanted.flash != self.applied.flash {
            self.flash.set(wanted.flash);
            self.applied.flash = wanted.flash;
        }

        if wanted.size != self.applied.size {
            PULSE.beat_within(PULSE_BUDGET);
            capture.stop();
            let outcome = with_timeout(SENSOR_WAIT, self.sensor.set_frame_size(wanted.size)).await;
            capture.start();
            match outcome
                .map_err(Fault::from)
                .and_then(|r| r.map_err(Fault::from))
            {
                Ok(()) => {
                    self.applied.size = wanted.size;
                }
                Err(fault) => {
                    log::warn!("camera: cannot apply size {:?}: {fault}", wanted.size);
                    let prev_size = self.applied.size;
                    core.control.lock(|cell| {
                        let mut control = cell.get();
                        if control.wanted.size == wanted.size {
                            control.wanted.size = prev_size;
                            cell.set(control);
                        }
                    });
                    // `BoardError::FrameSize` fails before touching the SCCB
                    // bus; any bus error or timeout mid-table requires a clean
                    // PWDN reinit so partial register writes cannot linger.
                    if !matches!(fault, Fault::Board(BoardError::FrameSize(_))) {
                        PULSE.beat_within(PULSE_BUDGET);
                        self.restart(capture).await;
                    }
                    return;
                }
            }
        }

        let user_quality_changed = wanted.quality != self.applied_target;
        if effective != self.applied.quality {
            let prev_quality = self.applied.quality;
            PULSE.beat_within(PULSE_BUDGET);
            let outcome = with_timeout(SENSOR_WAIT, self.sensor.set_quality(effective.get())).await;
            match outcome
                .map_err(Fault::from)
                .and_then(|r| r.map_err(Fault::from))
            {
                Ok(()) => {
                    self.applied.quality = effective;
                    self.applied_target = wanted.quality;
                    if !user_quality_changed {
                        log::info!(
                            "camera: adaptive quality {} -> {}",
                            prev_quality.get(),
                            effective.get()
                        );
                    }
                }
                Err(fault) => {
                    // Skip PWDN power-cycle on transient live quality I2C
                    // failures to avoid 3.3 V inrush spikes while streaming;
                    // the 3 s zero-frame stall watchdog recovers real lockups.
                    log::warn!(
                        "camera: live set_quality({}) failed ({fault}); skipping power-cycle",
                        effective.get()
                    );
                }
            }
        } else {
            self.applied_target = wanted.quality;
        }

        if wanted.mirror != self.applied.mirror {
            PULSE.beat_within(PULSE_BUDGET);
            let outcome = with_timeout(
                SENSOR_WAIT,
                set_sensor_mirror(&mut self.sensor, wanted.mirror),
            )
            .await;
            match outcome
                .map_err(Fault::from)
                .and_then(|r| r.map_err(Fault::from))
            {
                Ok(()) => self.applied.mirror = wanted.mirror,
                Err(fault) => {
                    log::warn!("camera: set_mirror({}) failed: {fault}", wanted.mirror);
                    let prev_mirror = self.applied.mirror;
                    core.control.lock(|cell| {
                        let mut control = cell.get();
                        if control.wanted.mirror == wanted.mirror {
                            control.wanted.mirror = prev_mirror;
                            cell.set(control);
                        }
                    });
                }
            }
        }

        if wanted.flip != self.applied.flip {
            let hw_flip = wanted.flip ^ self.invert_flip;
            PULSE.beat_within(PULSE_BUDGET);
            let outcome =
                with_timeout(SENSOR_WAIT, set_sensor_flip(&mut self.sensor, hw_flip)).await;
            match outcome
                .map_err(Fault::from)
                .and_then(|r| r.map_err(Fault::from))
            {
                Ok(()) => self.applied.flip = wanted.flip,
                Err(fault) => {
                    log::warn!("camera: set_flip({}) failed: {fault}", wanted.flip);
                    let prev_flip = self.applied.flip;
                    core.control.lock(|cell| {
                        let mut control = cell.get();
                        if control.wanted.flip == wanted.flip {
                            control.wanted.flip = prev_flip;
                            cell.set(control);
                        }
                    });
                }
            }
        }
    }

    async fn restart(&mut self, capture: &Capture) {
        capture.stop();
        self.power.set(false).await;
        Timer::after(POWER_OFF).await;
        self.power.set(true).await;
        let sensor_cfg = Config {
            size: self.applied.size,
            quality: self.applied.quality.get(),
            mirror: self.applied.mirror,
            flip: self.applied.flip ^ self.invert_flip,
        };
        let done = with_timeout(SENSOR_WAIT, self.sensor.reinit(&sensor_cfg)).await;
        capture.start();
        match done
            .map_err(Fault::from)
            .and_then(|r| r.map_err(Fault::from))
        {
            Ok(()) => log::info!("camera: sensor restarted"),
            Err(fault) => log::warn!("camera: restart failed: {fault}"),
        }
    }
}

async fn set_sensor_mirror(sensor: &mut Sensor, mirror: bool) -> Result<(), BoardError> {
    match sensor {
        Sensor::Ov2640(s) => s.set_mirror(mirror).await?,
        Sensor::Ov3660(s) => s.set_mirror(mirror).await?,
    }
    Ok(())
}

async fn set_sensor_flip(sensor: &mut Sensor, flip: bool) -> Result<(), BoardError> {
    match sensor {
        Sensor::Ov2640(s) => s.set_flip(flip).await?,
        Sensor::Ov3660(s) => s.set_flip(flip).await?,
    }
    Ok(())
}
