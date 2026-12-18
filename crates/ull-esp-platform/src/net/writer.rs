//! Outbound TCP writer pairing `embassy-net`'s [`TcpWriter`] with
//! [`ull_esp_core::net::Recovery`] tail-loss probing and [`TurnScheduler`]
//! fairness.

use core::future::{Future as _, poll_fn};
use core::pin::pin;
use core::task::Poll;

use embassy_futures::select::{Either, select};
use embassy_net::tcp::TcpWriter;
use embassy_time::{Duration, Instant, TimeoutError, Timer, with_deadline};
use ull_esp_core::net::Recovery;

use crate::net::turns::{Sending, TurnScheduler};

/// Headroom kept free in the TCP send buffer during [`TrackedWriter::send_with_probes`]
/// so 1-byte or filler tail-loss probes always fit when outbound acknowledgements
/// stall.
pub const PROBE_BYTES: usize = 512;

/// Spacing between consecutive segments in a tail-loss probe burst so `smoltcp`
/// transmits separate TCP segments rather than coalescing them.
pub const PROBE_PAUSE: Duration = Duration::from_millis(2);

/// Outbound TCP write or drain failure on a [`TrackedWriter`].
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum TrackedWriteError {
    #[error("connection closed or reset")]
    Closed,
    #[error("no send progress before deadline")]
    Stalled,
}

impl From<embassy_net::tcp::Error> for TrackedWriteError {
    fn from(_: embassy_net::tcp::Error) -> Self {
        Self::Closed
    }
}

impl From<TimeoutError> for TrackedWriteError {
    fn from(_: TimeoutError) -> Self {
        Self::Stalled
    }
}

/// Wraps a split [`TcpWriter`] with [`Recovery`] tail-loss probing and a
/// [`TurnScheduler`] reference.
pub struct TrackedWriter<'a, const WORKERS: usize> {
    tx: TcpWriter<'a>,
    recovery: Recovery,
    scheduler: &'static TurnScheduler<WORKERS>,
    index: usize,
    peak_stuck_ms: u32,
}

impl<'a, const WORKERS: usize> TrackedWriter<'a, WORKERS> {
    #[must_use]
    pub const fn new(
        tx: TcpWriter<'a>,
        index: usize,
        scheduler: &'static TurnScheduler<WORKERS>,
    ) -> Self {
        assert!(index < WORKERS, "worker slot index out of bounds");
        Self {
            tx,
            recovery: Recovery::new(),
            scheduler,
            index,
            peak_stuck_ms: 0,
        }
    }

    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    #[must_use]
    pub const fn scheduler(&self) -> &'static TurnScheduler<WORKERS> {
        self.scheduler
    }

    /// Acquires an active [`Sending`] turn guard for this writer's worker slot.
    #[must_use]
    pub fn sending(&self) -> Sending<'static, WORKERS> {
        self.scheduler.sending(self.index)
    }

    /// Waits on [`TurnScheduler::wait`] for this writer's worker slot.
    pub async fn wait_turn(&self, since: Instant) {
        self.scheduler.wait(self.index, since).await;
    }

    #[must_use]
    pub const fn inner(&self) -> &TcpWriter<'a> {
        &self.tx
    }

    pub fn inner_mut(&mut self) -> &mut TcpWriter<'a> {
        &mut self.tx
    }

    #[must_use]
    pub fn into_inner(self) -> TcpWriter<'a> {
        self.tx
    }

    #[must_use]
    pub const fn recovery(&self) -> &Recovery {
        &self.recovery
    }

    pub fn recovery_mut(&mut self) -> &mut Recovery {
        &mut self.recovery
    }

    /// Current unconfirmed byte count queued in `smoltcp`'s TCP send buffer.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.tx.send_queue()
    }

    /// Total capacity of `smoltcp`'s TCP send buffer in bytes.
    #[must_use]
    pub fn send_capacity(&self) -> usize {
        self.tx.send_capacity()
    }

    /// Milliseconds the current send queue has gone without acknowledgement
    /// progress (`0` when the queue is empty).
    #[must_use]
    pub fn stuck_ms(&self) -> u64 {
        self.recovery.stuck_ms(Instant::now().as_millis())
    }

    /// Highest [`Self::stuck_ms`] observed since creation or the last
    /// [`Self::take_peak_stuck_ms`].
    #[must_use]
    pub const fn peak_stuck_ms(&self) -> u32 {
        self.peak_stuck_ms
    }

    /// Reads and resets [`Self::peak_stuck_ms`] to `0`.
    pub fn take_peak_stuck_ms(&mut self) -> u32 {
        core::mem::take(&mut self.peak_stuck_ms)
    }

    /// Instant when the next [`Recovery`] tail-loss probe becomes due, or
    /// `None` while the send buffer is empty.
    #[must_use]
    pub fn next_probe_at(&self) -> Option<Instant> {
        self.recovery.next_probe_ms().map(Instant::from_millis)
    }

    /// Synchronizes [`Recovery`] with `tx.send_queue()` right now and returns
    /// `true` if the peer acknowledged at least one byte since the previous
    /// observation.
    pub fn observe(&mut self) -> bool {
        let now_ms = Instant::now().as_millis();
        let queued = self.tx.send_queue();
        let progress = self.recovery.observe(now_ms, queued);
        let stuck = u32::try_from(self.recovery.stuck_ms(now_ms)).unwrap_or(u32::MAX);
        if stuck > self.peak_stuck_ms {
            self.peak_stuck_ms = stuck;
        }
        progress
    }

    async fn write_chunk(&mut self, bytes: &[u8]) -> Result<usize, TrackedWriteError> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let count = self.tx.write(bytes).await?;
        if count == 0 {
            return Err(TrackedWriteError::Closed);
        }
        self.recovery.wrote(Instant::now().as_millis(), count);
        Ok(count)
    }

    /// Appends all of `bytes` into the TCP send buffer while recording every
    /// write in [`Recovery`].
    pub async fn write_all(&mut self, bytes: &[u8]) -> Result<(), TrackedWriteError> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let _ = self.observe();
            let count = self.write_chunk(rest).await?;
            rest = &rest[count..];
        }
        Ok(())
    }

    /// Writes a short response or control frame before `deadline` without
    /// waiting for a [`TurnScheduler`] turn.
    pub async fn reply(
        &mut self,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), TrackedWriteError> {
        if Instant::now() >= deadline {
            return Err(TrackedWriteError::Stalled);
        }
        with_deadline(deadline, self.write_all(bytes))
            .await
            .map_err(|_| TrackedWriteError::Stalled)?
    }

    /// Reactively waits on `smoltcp`'s `tx_waker` (via [`TcpWriter::flush`])
    /// until at most `max_queued` unacknowledged bytes remain in the send
    /// buffer.
    pub async fn wait_drained(&mut self, max_queued: usize) -> Result<(), TrackedWriteError> {
        let tx = &mut self.tx;
        poll_fn(|cx| {
            if tx.send_queue() <= max_queued {
                return Poll::Ready(Ok(()));
            }
            let outcome = {
                let mut flush = pin!(tx.flush());
                flush.as_mut().poll(cx)
            };
            match outcome {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Ok(())) => {
                    if tx.send_queue() > max_queued {
                        Poll::Ready(Err(TrackedWriteError::Closed))
                    } else {
                        Poll::Ready(Ok(()))
                    }
                }
                Poll::Ready(Err(err)) => Poll::Ready(Err(TrackedWriteError::from(err))),
            }
        })
        .await
    }

    async fn wait_until_drained_or_due(
        &mut self,
        max_queued: usize,
        deadline: Instant,
    ) -> Result<(), TrackedWriteError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(TrackedWriteError::Stalled);
        }
        let wake = match self.next_probe_at() {
            Some(at) => deadline.min(at),
            None => deadline,
        };
        match select(self.wait_drained(max_queued), Timer::at(wake)).await {
            Either::First(res) => res,
            Either::Second(()) => {
                if Instant::now() >= deadline {
                    Err(TrackedWriteError::Stalled)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Writes `bytes` into the TCP send buffer before `deadline`, keeping
    /// [`PROBE_BYTES`] headroom so up to [`Recovery::PROBES`] 1-byte segments
    /// spaced by [`PROBE_PAUSE`] (`2 ms`) can trigger fast retransmit whenever
    /// outbound ACKs stall for [`Recovery::WAIT_MS`] (`100 ms`).
    pub async fn send_with_probes(
        &mut self,
        sending: &Sending<'_, WORKERS>,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), TrackedWriteError> {
        let limit = self.tx.send_capacity().saturating_sub(PROBE_BYTES).max(1);
        let mut rest = bytes;
        while !rest.is_empty() {
            if self.observe() {
                sending.progress();
            }
            let room = limit.saturating_sub(self.tx.send_queue());
            if room > 0 {
                let count = self.write_chunk(&rest[..room.min(rest.len())]).await?;
                sending.progress();
                rest = &rest[count..];
                continue;
            }
            if self.recovery.probe(Instant::now().as_millis()) {
                for _ in 0..Recovery::PROBES.min(rest.len()) {
                    if self.tx.send_queue() < self.tx.send_capacity() {
                        let count = self.write_chunk(&rest[..1]).await?;
                        rest = &rest[count..];
                        if rest.is_empty() {
                            return Ok(());
                        }
                        Timer::after(PROBE_PAUSE).await;
                    }
                }
            }
            self.wait_until_drained_or_due(limit.saturating_sub(1), deadline)
                .await?;
        }
        Ok(())
    }

    /// Emits up to [`Recovery::PROBES`] `filler` segments spaced by
    /// [`PROBE_PAUSE`] (`2 ms`) when unacknowledged bytes have stalled for
    /// [`Recovery::WAIT_MS`] (`100 ms`), returning `Ok(true)` if a probe burst
    /// was triggered.
    ///
    /// Pass protocol-neutral framing filler (such as
    /// [`ull_esp_core::ws::FILLER`] between complete WebSocket frames), or `&[]`
    /// to skip filler probes.
    pub async fn probe(&mut self, filler: &[u8]) -> Result<bool, TrackedWriteError> {
        let _ = self.observe();
        if filler.is_empty() || !self.recovery.probe(Instant::now().as_millis()) {
            return Ok(false);
        }
        for _ in 0..Recovery::PROBES {
            if self.tx.send_capacity().saturating_sub(self.tx.send_queue()) >= filler.len() {
                let mut rest = filler;
                while !rest.is_empty() {
                    let count = self.write_chunk(rest).await?;
                    rest = &rest[count..];
                }
                Timer::after(PROBE_PAUSE).await;
            }
        }
        Ok(true)
    }

    /// Waits until at most `max_queued` bytes remain in the TCP send buffer
    /// before `deadline` without injecting filler probe bytes (suitable for
    /// plain HTTP responses).
    pub async fn drain(
        &mut self,
        sending: &Sending<'_, WORKERS>,
        max_queued: usize,
        deadline: Instant,
    ) -> Result<(), TrackedWriteError> {
        self.drain_with_probes(sending, max_queued, &[], deadline)
            .await
    }

    /// Waits until at most `max_queued` bytes remain in the TCP send buffer
    /// before `deadline`, sending `filler` tail-loss probes if outbound ACKs
    /// stall while draining.
    pub async fn drain_with_probes(
        &mut self,
        sending: &Sending<'_, WORKERS>,
        max_queued: usize,
        filler: &[u8],
        deadline: Instant,
    ) -> Result<(), TrackedWriteError> {
        while self.tx.send_queue() > max_queued {
            if self.observe() {
                sending.progress();
            }
            let _ = self.probe(filler).await?;
            if self.tx.send_queue() <= max_queued {
                break;
            }
            self.wait_until_drained_or_due(max_queued, deadline).await?;
        }
        if self.observe() {
            sending.progress();
        }
        Ok(())
    }
}
