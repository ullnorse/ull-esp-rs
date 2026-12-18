//! Per-viewer bounded in-flight frame window with sequence wrap-around.

/// Decides which frames one client gets: only frames newer than the last one
/// sent, and at most `N` frames that the client has not yet acknowledged.
///
/// Sequence numbers count captured frames and may wrap around `u32::MAX`.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SendWindow<const N: usize = 2> {
    open: bool,
    last: Option<u32>,
    /// Unacknowledged frames, oldest first.
    sent: [u32; N],
    len: usize,
}

impl<const N: usize> Default for SendWindow<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> SendWindow<N> {
    /// Maximum unacknowledged frames allowed in flight (`N`).
    pub const CAPACITY: usize = N;

    /// Creates a closed window; call [`open`](Self::open) once the viewer is
    /// ready to receive frames.
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(N >= 1, "SendWindow capacity must be at least 1");
        }
        Self {
            open: false,
            last: None,
            sent: [0; N],
            len: 0,
        }
    }

    /// Opens the window (for example on the client's first clock-sync ping so
    /// the initial pong travels ahead of video frames).
    pub const fn open(&mut self) {
        self.open = true;
    }

    /// Whether [`open`](Self::open) has been called.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the newest captured frame, `seq`, may be sent now.
    #[must_use]
    pub fn can_send(&self, seq: u32) -> bool {
        self.open && self.len < N && self.last.is_none_or(|last| is_newer(seq, last))
    }

    /// Records `seq` as sent. Returns `false`, and records nothing, when
    /// [`can_send`](Self::can_send) would have refused it.
    #[must_use]
    pub fn send(&mut self, seq: u32) -> bool {
        if !self.can_send(seq) {
            return false;
        }
        self.sent[self.len] = seq;
        self.len += 1;
        self.last = Some(seq);
        true
    }

    /// Marks `seq` and every frame sent before it as acknowledged by the
    /// client. A sequence number not currently in flight is ignored.
    pub fn ack(&mut self, seq: u32) {
        if let Some(index) = self.sent[..self.len].iter().position(|&sent| sent == seq) {
            self.sent.copy_within(index + 1..self.len, 0);
            self.len -= index + 1;
        }
    }

    /// Drops `seq` from the unacknowledged window when a cut-through frame
    /// aborts mid-stream, since the viewer discards aborted frames without
    /// sending an acknowledgement. `seq` remains the newest attempted sequence
    /// so older frames are still refused.
    pub fn abort(&mut self, seq: u32) {
        if let Some(index) = self.sent[..self.len].iter().position(|&sent| sent == seq) {
            self.sent.copy_within(index + 1..self.len, 0);
            self.len -= 1;
        }
    }

    /// Clears the in-flight list without rewinding [`last_sent`](Self::last_sent),
    /// for example when TCP has already drained the outbound bytes and their
    /// application-level acknowledgements were lost during a brief outage.
    pub const fn release(&mut self) {
        self.len = 0;
    }

    /// Number of unacknowledged frames currently in flight (`0..=N`).
    #[must_use]
    pub const fn in_flight(&self) -> usize {
        self.len
    }

    /// Whether all `N` in-flight slots are currently occupied.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.len >= N
    }

    /// Sequence number of the most recently sent frame, if any.
    #[must_use]
    pub const fn last_sent(&self) -> Option<u32> {
        self.last
    }
}

const fn is_newer(seq: u32, than: u32) -> bool {
    seq != than && seq.wrapping_sub(than) <= u32::MAX / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened() -> SendWindow<2> {
        let mut window = SendWindow::new();
        window.open();
        window
    }

    #[test]
    fn nothing_goes_out_before_open() {
        let mut window = SendWindow::<2>::new();
        assert!(!window.is_open());
        assert!(!window.send(1));
        window.open();
        assert!(window.is_open());
        assert!(window.send(1));
        assert_eq!(window.last_sent(), Some(1));
    }

    #[test]
    fn a_silent_client_stops_the_stream() {
        let mut window = opened();
        assert!(window.send(1));
        assert!(!window.is_full());
        assert!(window.send(2));
        assert!(window.is_full());
        for seq in 3..1000 {
            assert!(!window.send(seq));
        }
        assert_eq!(window.in_flight(), 2);
    }

    #[test]
    fn an_ack_lets_the_newest_frame_through_not_the_skipped_ones() {
        let mut window = opened();
        assert!(window.send(1) && window.send(2));
        window.ack(1);
        assert!(window.send(9));
        window.ack(2);
        assert!(!window.can_send(5));
        assert!(!window.can_send(9), "the same frame twice");
        assert!(window.can_send(10));
    }

    #[test]
    fn an_ack_covers_the_frames_before_it() {
        let mut window = opened();
        assert!(window.send(1) && window.send(2));
        window.ack(2);
        assert_eq!(window.in_flight(), 0);
    }

    #[test]
    fn acks_for_frames_not_in_flight_open_nothing() {
        let mut window = opened();
        assert!(window.send(5) && window.send(6));
        for seq in [0, 4, 7, u32::MAX] {
            window.ack(seq);
        }
        assert_eq!(window.in_flight(), 2);
        window.ack(5);
        window.ack(5);
        assert_eq!(window.in_flight(), 1);
    }

    #[test]
    fn a_release_opens_the_window_and_late_acks_do_not_count() {
        let mut window = opened();
        assert!(window.send(5) && window.send(6));
        window.release();
        assert!(!window.can_send(6), "the same frame twice");
        assert!(window.send(7) && window.send(8));
        window.ack(6);
        assert_eq!(window.in_flight(), 2);
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut window = opened();
        assert!(window.send(u32::MAX));
        assert!(window.send(0));
        assert!(!window.can_send(u32::MAX));
        window.ack(0);
        assert_eq!(window.in_flight(), 0);
        assert!(window.can_send(1));
    }

    #[test]
    fn aborted_cut_through_frames_do_not_leak_window_slots() {
        let mut window = opened();
        assert!(window.send(4));
        assert!(window.send(5));
        assert_eq!(window.in_flight(), 2);
        // Frame 5 aborts mid-stream: slot frees up, frame 4 stays in flight,
        // and <= 5 cannot be sent again.
        window.abort(5);
        assert_eq!(window.in_flight(), 1);
        assert!(!window.can_send(4));
        assert!(!window.can_send(5));
        assert!(window.send(6));
        assert_eq!(window.in_flight(), 2);
        window.abort(6);
        assert_eq!(window.in_flight(), 1);
        window.ack(4);
        assert_eq!(window.in_flight(), 0);
    }

    #[test]
    fn supports_configurable_capacities() {
        let mut single = SendWindow::<1>::new();
        single.open();
        assert!(single.send(10));
        assert!(single.is_full());
        assert!(!single.send(11));
        single.ack(10);
        assert!(single.send(11));

        let mut quad = SendWindow::<4>::new();
        quad.open();
        for seq in 1..=4 {
            assert!(quad.send(seq));
        }
        assert!(!quad.send(5));
        quad.ack(3);
        assert_eq!(quad.in_flight(), 1);
        assert!(quad.send(5));
    }
}
