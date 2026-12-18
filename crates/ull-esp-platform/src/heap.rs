//! Capability-aware heap queries, zeroed `'static` buffer allocators, and
//! [`SystemHealth`] stack/heap telemetry snapshots.

use core::alloc::Layout;

use esp_alloc::MemoryCapability;
use portable_atomic::{AtomicUsize, Ordering};

static LOWEST_INTERNAL: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Free bytes in `MemoryCapability::Internal` SRAM right now, updating the
/// [`lowest_internal`] watermark.
pub fn free_internal() -> usize {
    let free = esp_alloc::HEAP.free_caps(MemoryCapability::Internal.into());
    LOWEST_INTERNAL.fetch_min(free, Ordering::Relaxed);
    free
}

/// Minimum free internal SRAM observed by [`free_internal`] (and
/// [`internal_buffer`]) since boot.
pub fn lowest_internal() -> usize {
    let lowest = LOWEST_INTERNAL.load(Ordering::Relaxed);
    if lowest == usize::MAX {
        free_internal()
    } else {
        lowest
    }
}

/// Free bytes in `MemoryCapability::External` PSRAM right now, or `0` when no
/// external PSRAM heap region has been initialized.
pub fn free_external() -> usize {
    esp_alloc::HEAP.free_caps(MemoryCapability::External.into())
}

/// Allocates a zeroed `'static` buffer strictly from
/// `MemoryCapability::Internal` SRAM (never spilling into PSRAM), returning
/// `None` if internal SRAM cannot satisfy `bytes`.
#[must_use]
pub fn internal_buffer(bytes: usize) -> Option<&'static mut [u8]> {
    let buf = alloc_zeroed(MemoryCapability::Internal, bytes)?;
    let _ = free_internal();
    Some(buf)
}

/// Allocates a zeroed `'static` buffer strictly from
/// `MemoryCapability::External` PSRAM, returning `None` when PSRAM is not
/// enabled or cannot satisfy `bytes`.
#[must_use]
pub fn external_buffer(bytes: usize) -> Option<&'static mut [u8]> {
    alloc_zeroed(MemoryCapability::External, bytes)
}

#[allow(unsafe_code)]
fn alloc_zeroed(capability: MemoryCapability, bytes: usize) -> Option<&'static mut [u8]> {
    if bytes == 0 {
        return Some(&mut []);
    }
    let layout = Layout::array::<u8>(bytes).ok()?;
    // SAFETY: `layout.size() == bytes > 0`. If `alloc_caps` succeeds, `ptr`
    // points to an unaliased `'static` allocation of `bytes` bytes, which we
    // zero-initialize before forming `&'static mut [u8]`.
    unsafe {
        let ptr = esp_alloc::HEAP.alloc_caps(capability.into(), layout);
        if ptr.is_null() {
            return None;
        }
        ptr.write_bytes(0, bytes);
        Some(core::slice::from_raw_parts_mut(ptr, bytes))
    }
}

/// Point-in-time internal/external heap and per-core main-stack high-water
/// telemetry.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct SystemHealth {
    pub free_internal: usize,
    pub lowest_internal: usize,
    pub free_external: usize,
    pub main_stack_peak: usize,
    pub main_stack_size: usize,
    pub app_stack_peak: Option<usize>,
    pub app_stack_size: Option<usize>,
}

impl SystemHealth {
    /// Samples current internal/PSRAM free bytes, updates [`lowest_internal`],
    /// and scans painted main-stack high-water marks on active cores.
    pub fn snapshot() -> Self {
        let free_internal = free_internal();
        let lowest_internal = lowest_internal();
        let free_external = free_external();
        let (main_stack_peak, main_stack_size) = crate::runtime::main_stack_peak();
        let (app_stack_peak, app_stack_size) = app_stack_snapshot();
        Self {
            free_internal,
            lowest_internal,
            free_external,
            main_stack_peak,
            main_stack_size,
            app_stack_peak,
            app_stack_size,
        }
    }
}

#[cfg(any(feature = "esp32", feature = "esp32s3"))]
fn app_stack_snapshot() -> (Option<usize>, Option<usize>) {
    let (peak, size) = crate::runtime::app_stack_peak();
    if size == 0 {
        (None, None)
    } else {
        (Some(peak), Some(size))
    }
}

#[cfg(not(any(feature = "esp32", feature = "esp32s3")))]
fn app_stack_snapshot() -> (Option<usize>, Option<usize>) {
    (None, None)
}
