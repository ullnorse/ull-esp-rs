//! Fair outbound TX airtime scheduler across concurrent connections.
//!
//! `smoltcp` polls sockets in fixed `SocketSet` registration order, so on a
//! constrained Wi-Fi link one heavy stream can starve higher-indexed sockets
//! behind it. [`TurnScheduler`] lets streaming workers yield briefly (up to
//! [`PATIENCE`]) before claiming their next frame whenever another connection
//! is actively making send progress or started waiting earlier. Connections
//! without progress for [`STUCK_MS`] stop holding others back.

use embassy_futures::select::select;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, Instant, Timer};
use portable_atomic::{AtomicU32, Ordering};

const PATIENCE_MS: u32 = 300;

/// Maximum time a connection waits for ahead or actively sending peers before
/// taking its turn (`300 ms`).
pub const PATIENCE: Duration = Duration::from_millis(PATIENCE_MS as u64);

/// Milliseconds without outbound progress after which an active [`Sending`]
/// guard no longer holds back waiting peers (`1000 ms`).
pub const STUCK_MS: u32 = 1000;

/// Non-zero millisecond timestamp wrapping after ~49 days, reserving `0` as the
/// idle sentinel.
const fn nonzero_ms(instant: Instant) -> u32 {
    (instant.as_millis() as u32) | 1
}

fn now_ms() -> u32 {
    nonzero_ms(Instant::now())
}

const fn peer_is_ahead(my_since_ms: u32, my_seq: u32, other_since_ms: u32, other_seq: u32) -> bool {
    if other_since_ms == my_since_ms {
        my_seq != other_seq && my_seq.wrapping_sub(other_seq) < 0x8000_0000
    } else {
        my_since_ms.wrapping_sub(other_since_ms) < 0x8000_0000
    }
}

/// RAII guard marking worker `index` as actively sending on a
/// [`TurnScheduler`].
///
/// Call [`Sending::progress`] whenever bytes are written or acknowledged;
/// dropping the guard clears the slot and wakes any waiting peers immediately.
pub struct Sending<'a, const WORKERS: usize> {
    scheduler: &'a TurnScheduler<WORKERS>,
    index: usize,
}

impl<'a, const WORKERS: usize> Sending<'a, WORKERS> {
    /// Marks worker `index` as actively sending until dropped.
    #[must_use]
    pub fn new(scheduler: &'a TurnScheduler<WORKERS>, index: usize) -> Self {
        assert!(index < WORKERS, "worker slot index out of bounds");
        let guard = Self { scheduler, index };
        guard.progress();
        guard
    }

    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Records that outbound data moved on this connection right now.
    pub fn progress(&self) {
        self.scheduler.progress[self.index].store(now_ms(), Ordering::Relaxed);
    }
}

impl<const WORKERS: usize> Drop for Sending<'_, WORKERS> {
    fn drop(&mut self) {
        self.scheduler.progress[self.index].store(0, Ordering::Release);
        self.scheduler.finished.sender().send(());
    }
}

struct Waiting<'a, const WORKERS: usize> {
    scheduler: &'a TurnScheduler<WORKERS>,
    index: usize,
}

impl<'a, const WORKERS: usize> Waiting<'a, WORKERS> {
    fn new(scheduler: &'a TurnScheduler<WORKERS>, index: usize, since_ms: u32, seq: u32) -> Self {
        scheduler.wait_seq[index].store(seq, Ordering::Relaxed);
        scheduler.waiting[index].store(since_ms, Ordering::Release);
        Self { scheduler, index }
    }
}

impl<const WORKERS: usize> Drop for Waiting<'_, WORKERS> {
    fn drop(&mut self) {
        self.scheduler.waiting[self.index].store(0, Ordering::Release);
        self.scheduler.finished.sender().send(());
    }
}

/// Fair TX turn coordinator shared across `WORKERS` connections.
pub struct TurnScheduler<const WORKERS: usize> {
    /// Last outbound progress timestamp per worker (`0` while idle).
    progress: [AtomicU32; WORKERS],
    /// Non-zero `since_ms` while a worker is inside [`Self::wait`]; `0` otherwise.
    waiting: [AtomicU32; WORKERS],
    /// Monotonic sequence number breaking equal-millisecond `since_ms` ties fairly.
    wait_seq: [AtomicU32; WORKERS],
    next_seq: AtomicU32,
    /// Wakes waiting workers as soon as a [`Sending`] or [`Waiting`] guard drops.
    finished: Watch<CriticalSectionRawMutex, (), WORKERS>,
}

impl<const WORKERS: usize> Default for TurnScheduler<WORKERS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const WORKERS: usize> TurnScheduler<WORKERS> {
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(WORKERS >= 1, "TurnScheduler requires at least 1 worker");
        }
        Self {
            progress: [const { AtomicU32::new(0) }; WORKERS],
            waiting: [const { AtomicU32::new(0) }; WORKERS],
            wait_seq: [const { AtomicU32::new(0) }; WORKERS],
            next_seq: AtomicU32::new(1),
            finished: Watch::new_with(()),
        }
    }

    /// Marks worker `index` as actively sending until the returned [`Sending`]
    /// guard drops.
    #[must_use]
    pub fn sending(&self, index: usize) -> Sending<'_, WORKERS> {
        Sending::new(self, index)
    }

    fn next_deadline(
        &self,
        index: usize,
        my_since_ms: u32,
        my_seq: u32,
        end: Instant,
    ) -> Option<Instant> {
        let now_instant = Instant::now();
        let now = nonzero_ms(now_instant);
        let mut earliest: Option<u32> = None;

        for other in 0..WORKERS {
            if other == index {
                continue;
            }
            let at = self.progress[other].load(Ordering::Relaxed);
            if at != 0 {
                let elapsed = now.wrapping_sub(at);
                if elapsed < STUCK_MS {
                    let left = STUCK_MS - elapsed;
                    earliest = Some(earliest.map_or(left, |min| min.min(left)));
                }
            }
            let other_since = self.waiting[other].load(Ordering::Acquire);
            if other_since != 0 {
                let other_seq = self.wait_seq[other].load(Ordering::Relaxed);
                if peer_is_ahead(my_since_ms, my_seq, other_since, other_seq) {
                    let elapsed = now.wrapping_sub(other_since);
                    if elapsed < PATIENCE_MS {
                        let left = PATIENCE_MS - elapsed;
                        earliest = Some(earliest.map_or(left, |min| min.min(left)));
                    }
                }
            }
        }

        earliest.map(|ms| end.min(now_instant + Duration::from_millis(u64::from(ms))))
    }

    /// Waits for peers that are actively making send progress or started
    /// waiting earlier than `index`, bounded by `since + PATIENCE`.
    pub async fn wait(&self, index: usize, since: Instant) {
        assert!(index < WORKERS, "worker slot index out of bounds");
        let since_ms = nonzero_ms(since);
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting::new(self, index, since_ms, seq);
        let mut rx = self.finished.receiver();
        let end = since + PATIENCE;

        while let Some(wake) = self.next_deadline(index, since_ms, seq, end) {
            if Instant::now() >= end {
                return;
            }
            if Instant::now() >= wake {
                continue;
            }
            let Some(finished) = rx.as_mut() else {
                return;
            };
            let _ = select(
                finished.get_and(|()| self.next_deadline(index, since_ms, seq, end).is_none()),
                Timer::at(wake),
            )
            .await;
            if Instant::now() >= end {
                return;
            }
        }
    }
}
