//! TCP tail-loss probe scheduler for stalled outbound buffers.

/// Tracks unconfirmed bytes in a TCP send buffer and decides when to emit small
/// probe segments.
///
/// `smoltcp` fast-retransmits lost data immediately once the peer reports a
/// sequence gap with three duplicate ACKs. When the tail of a burst is lost,
/// however, no further segments follow to trigger duplicate ACKs, leaving the
/// connection waiting on a `>= 1 s` exponential RTO timer. Sending
/// [`PROBES`](Self::PROBES) tiny segments after [`WAIT_MS`](Self::WAIT_MS)
/// without send-queue progress makes the peer report the hole immediately; if
/// nothing was lost, the probes simply arrive as normal framing filler.
///
/// Times are in milliseconds from any monotonic start.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub struct Recovery {
    queued: usize,
    progress_ms: u64,
    probed_ms: u64,
}

impl Recovery {
    /// Milliseconds without outbound progress before probing, and minimum
    /// interval between consecutive probe bursts.
    pub const WAIT_MS: u64 = 100;
    /// Segments per probe burst (`smoltcp` fast-retransmits on 3 duplicate ACKs).
    pub const PROBES: usize = 3;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            queued: 0,
            progress_ms: 0,
            probed_ms: 0,
        }
    }

    /// Last observed unconfirmed byte count in the send buffer.
    #[must_use]
    pub const fn queued(&self) -> usize {
        self.queued
    }

    /// Records that `count` bytes were appended to the send buffer.
    pub const fn wrote(&mut self, now_ms: u64, count: usize) {
        if self.queued == 0 {
            self.progress_ms = now_ms;
        }
        self.queued += count;
    }

    /// Updates the send buffer's current unconfirmed byte count `queued` and
    /// returns `true` when the peer acknowledged at least one byte since the
    /// previous observation.
    pub const fn observe(&mut self, now_ms: u64, queued: usize) -> bool {
        let progress = queued < self.queued;
        if progress || queued == 0 {
            self.progress_ms = now_ms;
        }
        self.queued = queued;
        progress
    }

    /// How long unconfirmed data has been waiting without progress.
    #[must_use]
    pub const fn stuck_ms(&self, now_ms: u64) -> u64 {
        if self.queued == 0 {
            0
        } else {
            now_ms.saturating_sub(self.progress_ms)
        }
    }

    /// Returns whether a probe burst is due now, advancing the probe timer if so.
    pub const fn probe(&mut self, now_ms: u64) -> bool {
        let due = self.stuck_ms(now_ms) >= Self::WAIT_MS
            && now_ms.saturating_sub(self.probed_ms) >= Self::WAIT_MS;
        if due {
            self.probed_ms = now_ms;
        }
        due
    }

    /// Timestamp when [`probe`](Self::probe) will next become `true` if no
    /// bytes are acknowledged meanwhile, or `None` while the send buffer is
    /// empty.
    #[must_use]
    pub const fn next_probe_ms(&self) -> Option<u64> {
        if self.queued == 0 {
            None
        } else if self.progress_ms >= self.probed_ms {
            Some(self.progress_ms + Self::WAIT_MS)
        } else {
            Some(self.probed_ms + Self::WAIT_MS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_that_delivers_is_not_probed() {
        let mut recovery = Recovery::new();
        recovery.wrote(1000, 5000);
        assert_eq!(recovery.queued(), 5000);
        for step in 1..50 {
            assert!(recovery.observe(1000 + step * 90, 5000 - step as usize));
            assert!(!recovery.probe(1000 + step * 90));
        }
    }

    #[test]
    fn an_empty_buffer_is_not_probed() {
        let mut recovery = Recovery::default();
        assert_eq!(recovery.next_probe_ms(), None);
        assert!(!recovery.probe(10_000));
        recovery.wrote(10_000, 10);
        assert_eq!(recovery.next_probe_ms(), Some(10_100));
        assert!(!recovery.probe(10_099));
        assert!(recovery.observe(10_099, 0));
        assert_eq!(recovery.next_probe_ms(), None);
        assert!(!recovery.probe(20_000));
        assert_eq!(recovery.stuck_ms(20_000), 0);
    }

    #[test]
    fn a_stuck_connection_is_probed_at_the_interval() {
        let mut recovery = Recovery::default();
        recovery.wrote(1000, 10);
        let probes = (1000..2000).filter(|&now| recovery.probe(now)).count();
        assert_eq!(probes, 9);
        // Appending new data (including probe bytes) does not count as progress.
        recovery.wrote(2000, 3);
        assert!(!recovery.observe(2000, 13));
        assert_eq!(recovery.stuck_ms(2000), 1000);
        assert_eq!(recovery.next_probe_ms(), Some(2000));
        assert!(recovery.probe(2000));
        assert_eq!(recovery.next_probe_ms(), Some(2100));

        // Partial acknowledgement resets stuck_ms and schedules from progress_ms.
        assert!(recovery.observe(2030, 8));
        assert_eq!(recovery.stuck_ms(2030), 0);
        assert_eq!(recovery.next_probe_ms(), Some(2130));
    }
}
