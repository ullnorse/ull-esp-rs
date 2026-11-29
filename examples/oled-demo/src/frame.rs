//! Hand-off between the two cores.
//!
//! Core 1 renders frame N+1 while core 0 streams frame N over I2C. The
//! renderer publishes a finished frame only after core 0 has taken the
//! previous one, so it is never more than one frame ahead and no frame is
//! rendered for nothing.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

pub const W: usize = 128;
pub const H: usize = 64;
/// One bit per pixel in SSD1306 page order: 8 pages of 128 columns, bit 0 at the top.
pub const BYTES: usize = W * H / 8;
pub type Page = [u8; BYTES];

static SHARED: Mutex<CriticalSectionRawMutex, RefCell<Page>> =
    Mutex::new(RefCell::new([0; BYTES]));
static PUBLISHED: AtomicU32 = AtomicU32::new(0);
static TAKEN: AtomicU32 = AtomicU32::new(0);

/// Set by the BOOT button task; the renderer moves to the next scene.
pub static SKIP: AtomicBool = AtomicBool::new(false);
/// Frames per second reaching the panel, times 10. Written by core 0.
pub static DISPLAY_FPS_X10: AtomicU32 = AtomicU32::new(0);
/// I2C clock that passed the probe, in kHz. Written by core 0.
pub static I2C_KHZ: AtomicU32 = AtomicU32::new(0);
/// Set by core 0 once the display is running; the renderer waits for it.
pub static STREAMING: AtomicBool = AtomicBool::new(false);

/// Core 1: waits until core 0 has taken the last frame, then publishes `frame`.
pub fn publish(frame: &Page) {
    while PUBLISHED.load(Ordering::Acquire) != TAKEN.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    SHARED.lock(|shared| shared.borrow_mut().copy_from_slice(frame));
    PUBLISHED.fetch_add(1, Ordering::Release);
}

/// Core 0: copies a new frame into `into`. Returns false when there is none yet.
pub fn take(into: &mut [u8]) -> bool {
    let published = PUBLISHED.load(Ordering::Acquire);
    if published == TAKEN.load(Ordering::Acquire) {
        return false;
    }
    SHARED.lock(|shared| into.copy_from_slice(&shared.borrow()[..]));
    TAKEN.store(published, Ordering::Release);
    true
}
