//! Frame-delivery stall diagnostics tracking why a viewer saw no new picture.

use core::fmt;

/// Watches one stream viewer for gaps between acknowledged frames and records
/// worst-case link, buffer, and memory indicators across each interval.
///
/// Times are in milliseconds from any monotonic start.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GapWatch {
    shown_ms: u64,
    captured: u32,
    stuck_ms: u64,
    queued: usize,
    unread_ms: u64,
    silent_ms: u64,
    heap_free: usize,
}

/// Instantaneous link and device metrics sampled by the server.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Moment {
    /// Unconfirmed bytes sitting in the TCP send buffer.
    pub queued: usize,
    /// Time since the peer last confirmed outbound TCP bytes.
    pub stuck_ms: u64,
    /// Time that delivered frames have waited for an application acknowledgement;
    /// `0` when none are waiting.
    pub unread_ms: u64,
    /// Time since any inbound traffic was last received from the viewer.
    pub silent_ms: u64,
    /// Free internal heap in bytes.
    pub heap_free: usize,
}

/// Summary of an interval without a newly acknowledged frame. Formats as a
/// single diagnostic log line via [`fmt::Display`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Gap {
    pub length_ms: u64,
    /// Frames captured during the interval.
    pub captured: u32,
    /// Longest TCP send-buffer stall observed during the interval.
    pub stuck_ms: u64,
    /// Peak unconfirmed bytes queued in the TCP send buffer.
    pub queued: usize,
    /// Longest time delivered frames waited for an application acknowledgement.
    pub unread_ms: u64,
    /// Longest silence without inbound messages from the viewer.
    pub silent_ms: u64,
    /// Lowest free internal heap observed during the interval.
    pub heap_free: usize,
}

impl GapWatch {
    /// Minimum interval duration (in milliseconds) considered a reportable gap.
    pub const MIN_MS: u64 = 700;

    #[must_use]
    pub const fn new(now_ms: u64, captured: u32) -> Self {
        Self {
            shown_ms: now_ms,
            captured,
            stuck_ms: 0,
            queued: 0,
            unread_ms: 0,
            silent_ms: 0,
            heap_free: usize::MAX,
        }
    }

    /// Incorporates one instantaneous [`Moment`] into the current interval's
    /// high/low watermarks.
    pub fn observe(&mut self, moment: &Moment) {
        self.stuck_ms = self.stuck_ms.max(moment.stuck_ms);
        self.queued = self.queued.max(moment.queued);
        self.unread_ms = self.unread_ms.max(moment.unread_ms);
        self.silent_ms = self.silent_ms.max(moment.silent_ms);
        self.heap_free = self.heap_free.min(moment.heap_free);
    }

    /// Snapshot of the interval elapsed since the last acknowledged frame
    /// without resetting watermarks.
    #[must_use]
    pub const fn so_far(&self, now_ms: u64, captured: u32) -> Gap {
        Gap {
            length_ms: now_ms.saturating_sub(self.shown_ms),
            captured: captured.wrapping_sub(self.captured),
            stuck_ms: self.stuck_ms,
            queued: self.queued,
            unread_ms: self.unread_ms,
            silent_ms: self.silent_ms,
            heap_free: self.heap_free,
        }
    }

    /// Records that a frame was acknowledged at `now_ms`, returning the
    /// completed [`Gap`] and starting a fresh interval.
    pub const fn shown(&mut self, now_ms: u64, captured: u32) -> Gap {
        let gap = self.so_far(now_ms, captured);
        *self = Self::new(now_ms, captured);
        gap
    }
}

impl Gap {
    #[must_use]
    pub const fn is_long(&self) -> bool {
        self.length_ms >= GapWatch::MIN_MS
    }
}

impl fmt::Display for Gap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no new picture for {} ms: captured {}, sending stuck {} ms with {} bytes, \
             unacknowledged {} ms, viewer silent {} ms, lowest free heap {} KiB",
            self.length_ms,
            self.captured,
            self.stuck_ms,
            self.queued,
            self.unread_ms,
            self.silent_ms,
            self.heap_free / 1024,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALM: Moment = Moment {
        queued: 0,
        stuck_ms: 0,
        unread_ms: 0,
        silent_ms: 0,
        heap_free: 100 << 10,
    };

    #[test]
    fn a_gap_keeps_the_worst_of_each_and_starts_over() {
        let mut watch = GapWatch::new(1000, u32::MAX);
        watch.observe(&Moment {
            queued: 20_000,
            stuck_ms: 900,
            heap_free: 40 << 10,
            ..CALM
        });
        watch.observe(&Moment {
            queued: 5000,
            unread_ms: 150,
            silent_ms: 400,
            ..CALM
        });
        assert!(!watch.so_far(1699, 30).is_long());
        assert!(watch.so_far(1700, 30).is_long());

        let gap = watch.shown(2200, 31);
        assert!(gap.is_long());
        assert_eq!(
            gap.to_string(),
            "no new picture for 1200 ms: captured 32, sending stuck 900 ms with 20000 bytes, \
             unacknowledged 150 ms, viewer silent 400 ms, lowest free heap 40 KiB"
        );
        watch.observe(&CALM);
        let next = watch.shown(2240, 32);
        assert!(!next.is_long());
        assert_eq!(
            (next.captured, next.stuck_ms, next.queued, next.unread_ms),
            (1, 0, 0, 0)
        );
    }
}
