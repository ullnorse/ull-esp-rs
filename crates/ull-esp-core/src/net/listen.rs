//! Ascending-slot TCP listener coordinator for `smoltcp` worker pools.
//!
//! `smoltcp` delivers each incoming TCP segment to the first socket, in the
//! order the sockets were registered in the `SocketSet`, that accepts it, and a
//! `LISTEN` socket accepts any `SYN`. Consequently:
//!
//! 1. If an idle lower-indexed socket enters `LISTEN` while a higher-indexed
//!    socket is mid-handshake (`SYN-RECEIVED`), the lower listener would steal
//!    any retransmitted `SYN` meant for that handshake.
//! 2. Entering `LISTEN` strictly in ascending slot order (`0, 1, 2, ...`)
//!    ensures incoming connections always land on the lowest-numbered idle
//!    socket first — for example, handing active viewers to fast internal-SRAM
//!    primary sockets (`0..PRIMARY`) before external-PSRAM overflow sockets.
//!
//! [`AcceptSlots`] encapsulates this pure bitmask state machine for `1..=32`
//! worker sockets without depending on `embassy-net` or `embassy-sync`.

/// Ascending-slot accept coordinator for `N` TCP worker sockets (`1 <= N <= 32`)
/// sharing a single listening port.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct AcceptSlots<const N: usize> {
    /// Slots currently inside `accept` (`LISTEN` or `SYN-RECEIVED`).
    accepting: u32,
    /// Slots known to be mid-handshake (`SYN-RECEIVED`); subset of `accepting`.
    handshaking: u32,
    /// Idle slots waiting for their turn to enter `LISTEN`.
    waiting: u32,
}

impl<const N: usize> Default for AcceptSlots<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> AcceptSlots<N> {
    /// Total coordinated socket slots (`N`).
    pub const CAPACITY: usize = N;

    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(
                N >= 1 && N <= 32,
                "AcceptSlots supports between 1 and 32 sockets"
            );
        }
        Self {
            accepting: 0,
            handshaking: 0,
            waiting: 0,
        }
    }

    const fn bit(index: usize) -> u32 {
        assert!(index < N, "socket slot index out of bounds");
        1u32 << index
    }

    /// Waiting slots strictly above every slot currently in `handshaking`.
    const fn ready(&self) -> u32 {
        let above = u32::BITS - self.handshaking.leading_zeros();
        let mask = match u32::MAX.checked_shl(above) {
            Some(mask) => mask,
            None => 0,
        };
        self.waiting & mask
    }

    /// Marks `index` as idle and waiting to enter `LISTEN` (clearing any prior
    /// `accepting` or `handshaking` bits for `index`).
    pub const fn wait(&mut self, index: usize) {
        let bit = Self::bit(index);
        self.accepting &= !bit;
        self.handshaking &= !bit;
        self.waiting |= bit;
    }

    /// Whether a lower-indexed slot (`< index`) is waiting and unblocked by any
    /// in-progress handshake, requiring higher `LISTEN` sockets to step back so
    /// slots re-enter `LISTEN` in ascending order.
    #[must_use]
    pub const fn lower_is_ready(&self, index: usize) -> bool {
        let bit = Self::bit(index);
        self.ready() & (bit - 1) != 0
    }

    /// Whether an `accepting` (and not yet `handshaking`) listener at `index`
    /// should close its `LISTEN` state and yield to a newly idle lower slot.
    #[must_use]
    pub const fn should_step_back(&self, index: usize) -> bool {
        let bit = Self::bit(index);
        (self.accepting & bit) != 0 && (self.handshaking & bit) == 0 && self.lower_is_ready(index)
    }

    /// Whether waiting slot `index` may enter `LISTEN` right now:
    /// - `index` is waiting and strictly above every active `handshaking` slot,
    /// - no slot `>= index` is currently `accepting`, and
    /// - no lower waiting slot is also unblocked (`!lower_is_ready(index)`).
    #[must_use]
    pub const fn may_listen(&self, index: usize) -> bool {
        let bit = Self::bit(index);
        (self.accepting >> index) == 0 && (self.ready() & bit) != 0 && !self.lower_is_ready(index)
    }

    /// Lowest-indexed slot for which [`may_listen`](Self::may_listen) is
    /// currently `true`, if any.
    #[must_use]
    pub const fn next_ready(&self) -> Option<usize> {
        let ready = self.ready();
        if ready == 0 {
            return None;
        }
        let lowest = ready.trailing_zeros() as usize;
        if lowest < N && (self.accepting >> lowest) == 0 {
            Some(lowest)
        } else {
            None
        }
    }

    /// Transitions `index` from `waiting` to `accepting` (`LISTEN`).
    pub const fn begin_listen(&mut self, index: usize) {
        let bit = Self::bit(index);
        self.waiting &= !bit;
        self.accepting |= bit;
    }

    /// Atomically checks [`may_listen`](Self::may_listen) and transitions
    /// `index` into `accepting` when permitted.
    pub const fn try_begin_listen(&mut self, index: usize) -> bool {
        if self.may_listen(index) {
            self.begin_listen(index);
            true
        } else {
            false
        }
    }

    /// Marks `index` as mid-handshake (`SYN-RECEIVED`), keeping lower slots
    /// parked until [`release`](Self::release) clears the handshake.
    pub const fn begin_handshake(&mut self, index: usize) {
        let bit = Self::bit(index);
        self.waiting &= !bit;
        self.accepting |= bit;
        self.handshaking |= bit;
    }

    /// Clears `waiting`, `accepting`, and `handshaking` for `index` once a
    /// connection is accepted, aborted, or stepped back from `LISTEN`.
    pub const fn release(&mut self, index: usize) {
        let bit = Self::bit(index);
        self.waiting &= !bit;
        self.accepting &= !bit;
        self.handshaking &= !bit;
    }

    #[must_use]
    pub const fn is_waiting(&self, index: usize) -> bool {
        (self.waiting & Self::bit(index)) != 0
    }

    #[must_use]
    pub const fn is_accepting(&self, index: usize) -> bool {
        (self.accepting & Self::bit(index)) != 0
    }

    #[must_use]
    pub const fn is_handshaking(&self, index: usize) -> bool {
        (self.handshaking & Self::bit(index)) != 0
    }

    #[must_use]
    pub const fn waiting_mask(&self) -> u32 {
        self.waiting
    }

    #[must_use]
    pub const fn accepting_mask(&self) -> u32 {
        self.accepting
    }

    #[must_use]
    pub const fn handshaking_mask(&self) -> u32 {
        self.handshaking
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_waiting_slots_strictly_in_ascending_priority_order() {
        let mut slots = AcceptSlots::<6>::new();
        // Workers arrive out of order at startup: 4, 2, 5, 0, 3, 1.
        for idx in [4, 2, 5, 0, 3, 1] {
            slots.wait(idx);
        }
        assert_eq!(slots.waiting_mask(), 0b11_1111);

        // Even though all 6 are waiting simultaneously, only slot 0 (primary
        // internal-SRAM socket) may enter LISTEN first, then 1, 2, 3, 4, 5.
        for expected in 0..6 {
            assert_eq!(slots.next_ready(), Some(expected));
            for other in 0..6 {
                assert_eq!(slots.may_listen(other), other == expected);
            }
            assert!(slots.try_begin_listen(expected));
            assert!(slots.is_accepting(expected));
            assert!(!slots.is_waiting(expected));
        }
        assert_eq!(slots.next_ready(), None);
        assert_eq!(slots.accepting_mask(), 0b11_1111);
    }

    #[test]
    fn lower_returning_slot_preempts_higher_idle_listeners_and_reenters_first() {
        let mut slots = AcceptSlots::<4>::new();
        // Slots 0 and 1 are busy serving active connections; slots 2 and 3 are listening.
        slots.wait(2);
        assert!(slots.try_begin_listen(2));
        slots.wait(3);
        assert!(slots.try_begin_listen(3));

        // Primary slot 0 finishes serving its connection and becomes idle.
        slots.wait(0);
        // Slot 0 cannot jump into LISTEN until higher listeners (2 and 3) step
        // back or declare an in-progress SYN-RECEIVED handshake.
        assert!(!slots.may_listen(0));
        assert_eq!(slots.next_ready(), None);
        assert!(slots.should_step_back(2));
        assert!(slots.should_step_back(3));

        // Slots 3 and 2 close their idle LISTEN state and return to waiting.
        slots.release(3);
        slots.wait(3);
        assert!(!slots.may_listen(0)); // slot 2 is still accepting
        slots.release(2);
        slots.wait(2);

        // Now all three re-enter LISTEN strictly in ascending order: 0 -> 2 -> 3!
        for expected in [0, 2, 3] {
            assert_eq!(slots.next_ready(), Some(expected));
            assert!(slots.try_begin_listen(expected));
            assert!(!slots.should_step_back(expected));
        }
    }

    #[test]
    fn mid_handshake_slot_blocks_lower_slots_while_allowing_higher_overflow_slots() {
        let mut slots = AcceptSlots::<6>::new();
        // Slot 2 is listening when slot 0 returns to idle, and slot 2 discovers
        // a client SYN has already put it into SYN-RECEIVED.
        slots.wait(2);
        assert!(slots.try_begin_listen(2));
        slots.wait(0);
        slots.wait(1);
        assert!(slots.should_step_back(2));

        slots.begin_handshake(2);
        assert!(slots.is_handshaking(2));
        assert!(!slots.should_step_back(2));

        // Lower slots 0 and 1 MUST stay parked so they cannot steal a
        // retransmitted SYN meant for slot 2's handshake.
        assert!(!slots.may_listen(0));
        assert!(!slots.may_listen(1));

        // Meanwhile, higher slots 3 and 4 (> 2) CAN still listen above the handshake!
        slots.wait(4);
        slots.wait(3);
        assert_eq!(slots.next_ready(), Some(3));
        assert!(slots.try_begin_listen(3));
        assert_eq!(slots.next_ready(), Some(4));
        assert!(slots.try_begin_listen(4));

        // As soon as slot 2 completes its handshake into an active connection:
        slots.release(2);
        assert_eq!(slots.handshaking_mask(), 0);
        // Slots 3 and 4 are signaled to step back so primary slots 0 and 1 can
        // reclaim priority at the front of the listener queue.
        assert!(slots.should_step_back(3));
        assert!(slots.should_step_back(4));
        slots.wait(3);
        slots.wait(4);

        for expected in [0, 1, 3, 4] {
            assert_eq!(slots.next_ready(), Some(expected));
            assert!(slots.try_begin_listen(expected));
        }
    }

    #[test]
    fn max_thirty_two_slots_handles_slot_31_handshake_without_shift_overflow() {
        let mut slots = AcceptSlots::<32>::new();
        slots.wait(0);
        slots.wait(31);
        slots.begin_handshake(31);
        assert!(slots.is_handshaking(31));
        assert!(!slots.may_listen(0));
        assert!(!slots.may_listen(31));
        assert_eq!(slots.next_ready(), None);

        slots.release(31);
        assert_eq!(slots.next_ready(), Some(0));
        assert!(slots.try_begin_listen(0));
    }
}
