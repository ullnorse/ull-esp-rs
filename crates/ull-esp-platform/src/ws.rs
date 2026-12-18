//! HTTP upgrade head reading, RAII viewer [`SeatPool`] management, and
//! split-socket RFC 6455 WebSocket sessions ([`WsSession`], [`WsReader`],
//! [`WsWriter`]) built on [`ull_esp_core::http`], [`ull_esp_core::ws`], and
//! [`crate::net`].

use core::cell::{Cell, RefCell};
use core::future::pending;
use core::str;

use embassy_futures::select::{Either3, select3};
use embassy_net::tcp::{TcpReader, TcpSocket, TcpWriter};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, with_deadline};
#[cfg(feature = "esp32")]
use embassy_time::{TimeoutError, with_timeout};
use portable_atomic::{AtomicU32, Ordering};
use ull_esp_core::http::{RequestHead, parse_request_head};

pub use ull_esp_core::ws::{
    CONTROL_MAX_PAYLOAD, Error as ProtocolError, FILLER, Frame as RawWsFrame, HandshakeError, Head,
    Opcode, Packet, Receiver, UPGRADE_RESPONSE_LEN, UpgradeResponse, binary_head,
    binary_head_with_prefix, binary_packet, close_packet, fragment_continue_head,
    fragment_end_head, fragment_start_head, fragment_start_head_with_prefix, pong_packet,
    text_head, upgrade, upgrade_into,
};

#[cfg(feature = "esp32")]
use crate::camera::{STREAM_CHUNK_MIN, StreamData, StreamFrame};
use crate::net::turns::{Sending, TurnScheduler};
use crate::net::writer::{TrackedWriteError, TrackedWriter};
use crate::wifi::{WifiLink, WifiMode};

/// Default deadline for receiving a complete HTTP/1.1 request head (`10 s`).
pub const REQUEST_WAIT: Duration = Duration::from_secs(10);

/// Default inbound WebSocket peer silence deadline (`5 s`).
pub const DEFAULT_SILENCE_TIMEOUT: Duration = Duration::from_secs(5);

/// Default outbound WebSocket frame/control stall deadline (`5 s`).
pub const DEFAULT_STALLED_TIMEOUT: Duration = Duration::from_secs(5);

/// Default TCP send-buffer pipelining threshold (`6 KiB`, ~4 MSS): keeps the
/// Wi-Fi link busy across ACK round-trips without queueing stale frames.
pub const DEFAULT_PIPELINE_BYTES: usize = 6 * 1024;

/// Maximum payload bytes per RFC 6455 fragment during cut-through streaming
/// (`16 KiB`).
pub const STREAM_FRAGMENT_MAX: usize = 16 * 1024;

#[cfg(feature = "esp32")]
const _: () = assert!(STREAM_FRAGMENT_MAX >= STREAM_CHUNK_MIN);

/// Maximum wait for the next camera DMA chunk inside an open fragmented
/// cut-through WebSocket stream before terminating the message cleanly with the
/// abort final frame (`250 ms`).
pub const STREAM_CAPTURE_WAIT: Duration = Duration::from_millis(250);

/// Atomic RAII slot allocator for up to `32` concurrent WebSocket viewers or
/// sessions.
pub struct SeatPool<const MAX_SEATS: usize> {
    occupied: AtomicU32,
    stalled: AtomicU32,
}

impl<const MAX_SEATS: usize> Default for SeatPool<MAX_SEATS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const MAX_SEATS: usize> SeatPool<MAX_SEATS> {
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(
                MAX_SEATS >= 1 && MAX_SEATS <= 32,
                "SeatPool supports between 1 and 32 seats"
            );
        }
        Self {
            occupied: AtomicU32::new(0),
            stalled: AtomicU32::new(0),
        }
    }

    /// Claims the lowest-numbered free seat (`0..MAX_SEATS`), or returns `None`
    /// when all `MAX_SEATS` slots are occupied.
    #[must_use]
    pub fn try_take(&self) -> Option<Seat<'_, MAX_SEATS>> {
        self.claim(None::<fn()>)
    }

    /// Claims the lowest-numbered free seat and runs `on_empty` automatically
    /// when this seat's release transitions [`Self::active_count`] to `0`.
    #[must_use]
    pub fn try_take_on_empty<F: FnOnce()>(&self, on_empty: F) -> Option<Seat<'_, MAX_SEATS, F>> {
        self.claim(Some(on_empty))
    }

    fn claim<F: FnOnce()>(&self, on_empty: Option<F>) -> Option<Seat<'_, MAX_SEATS, F>> {
        let mut index = 0;
        self.occupied
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |mask| {
                let free = (!mask).trailing_zeros() as usize;
                if free < MAX_SEATS {
                    index = free;
                    Some(mask | (1u32 << free))
                } else {
                    None
                }
            })
            .ok()?;
        self.set_stalled(index, false);
        Some(Seat {
            pool: self,
            index,
            on_empty,
            released: false,
        })
    }

    /// Number of currently occupied seats (`0..=MAX_SEATS`).
    #[must_use]
    pub fn active_count(&self) -> u32 {
        self.occupied.load(Ordering::Relaxed).count_ones()
    }

    /// Whether zero seats are currently occupied.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.occupied.load(Ordering::Relaxed) == 0
    }

    /// Marks occupied seat `index` as stalled or unstalled for multi-viewer
    /// adaptive quality coordination.
    pub fn set_stalled(&self, index: usize, stalled: bool) {
        assert!(index < MAX_SEATS, "seat index out of bounds");
        let bit = 1u32 << index;
        if stalled {
            self.stalled.fetch_or(bit, Ordering::Relaxed);
        } else {
            self.stalled.fetch_and(!bit, Ordering::Relaxed);
        }
    }

    /// Whether any currently occupied seat is marked stalled.
    #[must_use]
    pub fn any_stalled(&self) -> bool {
        let occupied = self.occupied.load(Ordering::Acquire);
        (self.stalled.load(Ordering::Relaxed) & occupied) != 0
    }

    fn release_slot(&self, index: usize) -> bool {
        let bit = 1u32 << index;
        self.stalled.fetch_and(!bit, Ordering::Relaxed);
        let prev = self.occupied.fetch_and(!bit, Ordering::AcqRel);
        prev == bit
    }
}

/// RAII handle to one claimed slot in a [`SeatPool`].
pub struct Seat<'a, const MAX_SEATS: usize, F: FnOnce() = fn()> {
    pool: &'a SeatPool<MAX_SEATS>,
    index: usize,
    on_empty: Option<F>,
    released: bool,
}

impl<'a, const MAX_SEATS: usize, F: FnOnce()> Seat<'a, MAX_SEATS, F> {
    /// Claimed seat index (`0..MAX_SEATS`), suitable as a dedicated reader slot
    /// index.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Parent [`SeatPool`].
    #[must_use]
    pub const fn pool(&self) -> &'a SeatPool<MAX_SEATS> {
        self.pool
    }

    /// Updates this seat's stalled flag in its parent [`SeatPool`].
    pub fn set_stalled(&self, stalled: bool) {
        self.pool.set_stalled(self.index, stalled);
    }

    /// Explicitly releases the seat early and returns `true` if releasing this
    /// seat transitioned [`SeatPool::active_count`] to `0` (also invoking any
    /// `on_empty` callback registered via [`SeatPool::try_take_on_empty`]).
    pub fn release(mut self) -> bool {
        self.release_inner()
    }

    fn release_inner(&mut self) -> bool {
        if self.released {
            return false;
        }
        self.released = true;
        let became_empty = self.pool.release_slot(self.index);
        if became_empty && let Some(callback) = self.on_empty.take() {
            callback();
        }
        became_empty
    }
}

impl<const MAX_SEATS: usize, F: FnOnce()> Drop for Seat<'_, MAX_SEATS, F> {
    fn drop(&mut self) {
        let _ = self.release_inner();
    }
}

/// Failure reading an initial HTTP/1.1 request head from an accepted socket.
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum RequestError {
    /// No complete request head arrived before the deadline (such as an unused
    /// browser preconnect socket); callers can proceed directly to
    /// [`crate::net::abort_reset`] instead of lingering in
    /// [`crate::net::finish_close`].
    #[error("timed out waiting for HTTP request head")]
    Timeout,
    /// Peer closed or reset the socket before sending a complete request head.
    #[error("connection closed before HTTP request head completed")]
    Closed,
    /// Request head did not fit in the caller's receive buffer.
    #[error("HTTP request head exceeded buffer capacity")]
    TooLarge,
    /// Request start line or headers failed [`parse_request_head`].
    #[error("malformed HTTP request head")]
    Malformed,
}

/// Reads an HTTP/1.1 request head from `socket` into `buffer` within `timeout`
/// (typically [`REQUEST_WAIT`]) using [`ull_esp_core::http::parse_request_head`].
///
/// Returns the parsed [`RequestHead`] together with any trailing body or
/// pipelined bytes already read past `\r\n\r\n`.
pub async fn read_http_request<'b>(
    socket: &mut TcpSocket<'_>,
    buffer: &'b mut [u8],
    timeout: Duration,
) -> Result<(RequestHead<'b>, &'b [u8]), RequestError> {
    let backstop = Duration::from_ticks(
        timeout
            .as_ticks()
            .saturating_add(Duration::from_secs(2).as_ticks()),
    );
    socket.set_timeout(Some(backstop));
    read_http_request_until(socket, buffer, Instant::now() + timeout).await
}

/// Like [`read_http_request`] with an explicit `deadline`.
pub async fn read_http_request_until<'b>(
    socket: &mut TcpSocket<'_>,
    buffer: &'b mut [u8],
    deadline: Instant,
) -> Result<(RequestHead<'b>, &'b [u8]), RequestError> {
    let mut received = 0;
    loop {
        if received == buffer.len() {
            return Err(RequestError::TooLarge);
        }
        if Instant::now() >= deadline {
            return Err(RequestError::Timeout);
        }
        let read = with_deadline(deadline, socket.read(&mut buffer[received..]))
            .await
            .map_err(|_| RequestError::Timeout)?;
        let count = read.map_err(|_| RequestError::Closed)?;
        if count == 0 {
            return Err(RequestError::Closed);
        }
        received += count;

        match parse_request_head(&buffer[..received]) {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => return Err(RequestError::Malformed),
        }
    }

    let filled: &'b [u8] = &buffer[..received];
    let head = parse_request_head(filled)
        .map_err(|_| RequestError::Malformed)?
        .ok_or(RequestError::Malformed)?;
    let trailing = &filled[head.header_end..];
    Ok((head, trailing))
}

/// Why a WebSocket session terminated with an error.
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum WsIoError {
    #[error("connection closed or reset")]
    Closed,
    #[error("no send progress before deadline")]
    Stalled,
    #[error("peer silent past deadline")]
    Silent,
    #[error("websocket protocol error: {0:?}")]
    Protocol(ProtocolError),
    #[error("radio peer disconnected")]
    ClientGone,
}

impl From<embassy_net::tcp::Error> for WsIoError {
    fn from(_: embassy_net::tcp::Error) -> Self {
        Self::Closed
    }
}

impl From<TrackedWriteError> for WsIoError {
    fn from(err: TrackedWriteError) -> Self {
        match err {
            TrackedWriteError::Closed => Self::Closed,
            TrackedWriteError::Stalled => Self::Stalled,
        }
    }
}

impl From<ProtocolError> for WsIoError {
    fn from(err: ProtocolError) -> Self {
        Self::Protocol(err)
    }
}

/// Result of streaming a cut-through camera frame over WebSocket fragments.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum StreamSendOutcome {
    /// Complete valid frame was delivered (and drained down to
    /// `pipeline_bytes`).
    Delivered {
        io_elapsed: Duration,
        bytes_sent: usize,
    },
    /// Capture aborted, timed out, or the peer started closing mid-frame; if
    /// an initial `FIN=0` fragment had already been written, `abort_final_frame`
    /// terminated the RFC 6455 message cleanly.
    Aborted {
        io_elapsed: Duration,
        bytes_sent: usize,
        congested: bool,
    },
}

/// Timeouts governing a [`WsSession`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct WsConfig {
    /// Maximum duration without receiving any bytes from the peer before
    /// returning [`WsIoError::Silent`].
    pub silence_timeout: Duration,
    /// Maximum duration for an outbound message or control reply to make
    /// progress / drain before returning [`WsIoError::Stalled`].
    pub stalled_timeout: Duration,
}

impl WsConfig {
    #[must_use]
    pub const fn new(silence_timeout: Duration, stalled_timeout: Duration) -> Self {
        Self {
            silence_timeout,
            stalled_timeout,
        }
    }
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            silence_timeout: DEFAULT_SILENCE_TIMEOUT,
            stalled_timeout: DEFAULT_STALLED_TIMEOUT,
        }
    }
}

/// Decoded application data frame yielded by [`WsReader`].
///
/// RFC 6455 `Ping`, `Pong`, and `Close` control frames are handled
/// automatically via [`WsControl`] without interleaving mid-fragment.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum WsMessage<'a> {
    Binary(&'a [u8]),
    Text(&'a str),
}

#[derive(Default)]
struct ControlQueue {
    pong: Option<Packet>,
    closing: Option<Packet>,
}

/// Single-task non-interleaving control-frame reply queue and wakeup channel
/// shared between [`WsReader`] and [`WsWriter`].
pub struct WsControl {
    queue: RefCell<ControlQueue>,
    heard_at: Cell<Instant>,
    wake_tx: Signal<NoopRawMutex, ()>,
}

impl Default for WsControl {
    fn default() -> Self {
        Self::new()
    }
}

impl WsControl {
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: RefCell::new(ControlQueue::default()),
            heard_at: Cell::new(Instant::now()),
            wake_tx: Signal::new(),
        }
    }

    /// Signals the TX loop to wake immediately.
    pub fn wake_tx(&self) {
        self.wake_tx.signal(());
    }

    /// Waits until [`Self::wake_tx`] or a queued control frame signals TX.
    pub async fn wait_wake(&self) {
        self.wake_tx.wait().await;
    }

    /// Timestamp when [`WsReader`] most recently received bytes from the peer.
    #[must_use]
    pub fn last_heard(&self) -> Instant {
        self.heard_at.get()
    }

    /// Whether the peer has sent an RFC 6455 `Close` frame awaiting echo by
    /// [`WsWriter::flush_control`].
    #[must_use]
    pub fn is_closing(&self) -> bool {
        self.queue.borrow().closing.is_some()
    }

    fn mark_heard(&self, now: Instant) {
        self.heard_at.set(now);
    }

    fn queue_pong(&self, packet: Packet) {
        self.queue.borrow_mut().pong = Some(packet);
        self.wake_tx.signal(());
    }

    fn queue_close(&self, packet: Packet) {
        self.queue.borrow_mut().closing = Some(packet);
        self.wake_tx.signal(());
    }

    fn take_closing(&self) -> Option<Packet> {
        self.queue.borrow_mut().closing.take()
    }

    fn take_pong(&self) -> Option<Packet> {
        self.queue.borrow_mut().pong.take()
    }
}

/// Inbound split half of a [`WsSession`], decoding client frames up to
/// `MAX_PAYLOAD` bytes with [`ull_esp_core::ws::Receiver`].
pub struct WsReader<'a, const MAX_PAYLOAD: usize = CONTROL_MAX_PAYLOAD> {
    rx: TcpReader<'a>,
    control: &'a WsControl,
    receiver: Receiver<MAX_PAYLOAD>,
    current: [u8; MAX_PAYLOAD],
    silence_timeout: Duration,
}

impl<'a, const MAX_PAYLOAD: usize> WsReader<'a, MAX_PAYLOAD> {
    #[must_use]
    pub fn new(rx: TcpReader<'a>, control: &'a WsControl, silence_timeout: Duration) -> Self {
        Self {
            rx,
            control,
            receiver: Receiver::new(),
            current: [0u8; MAX_PAYLOAD],
            silence_timeout,
        }
    }

    /// Feeds any trailing bytes that arrived alongside the HTTP upgrade request
    /// head into the WebSocket frame decoder before reading from the socket.
    pub fn seed_bytes(&mut self, mut bytes: &[u8]) {
        if !bytes.is_empty() {
            self.control.mark_heard(Instant::now());
        }
        while !bytes.is_empty() {
            let space = self.receiver.space();
            let take = space.len().min(bytes.len());
            if take == 0 {
                break;
            }
            space[..take].copy_from_slice(&bytes[..take]);
            self.receiver.advance(take);
            bytes = &bytes[take..];
        }
    }

    /// Wakes the paired [`WsWriter`] task loop.
    pub fn wake_tx(&self) {
        self.control.wake_tx();
    }

    /// Timestamp when bytes were last read from the peer.
    #[must_use]
    pub fn last_heard(&self) -> Instant {
        self.control.last_heard()
    }

    #[must_use]
    pub const fn control(&self) -> &'a WsControl {
        self.control
    }

    async fn read_more(&mut self) -> Result<usize, WsIoError> {
        let read = with_deadline(
            Instant::now() + self.silence_timeout,
            self.rx.read(self.receiver.space()),
        )
        .await
        .map_err(|_| WsIoError::Silent)?;
        let count = read?;
        if count > 0 {
            self.control.mark_heard(Instant::now());
            self.receiver.advance(count);
        }
        Ok(count)
    }

    /// Waits for the next decoded [`WsMessage`], returning `Ok(None)` on clean
    /// TCP EOF.
    ///
    /// Incoming `Ping` frames automatically queue a `Pong` for [`WsWriter`]; an
    /// incoming `Close` frame queues the echoed `Close` reply, wakes
    /// [`WsWriter`], and parks this future so [`WsWriter::flush_control`]
    /// completes the close handshake without interleaving mid-frame.
    pub async fn next_message(&mut self) -> Result<Option<WsMessage<'_>>, WsIoError> {
        enum Kind {
            Binary(usize),
            Text(usize),
        }

        let kind = loop {
            if let Some(frame) = self.receiver.next_frame()? {
                match frame {
                    RawWsFrame::Binary(payload) => {
                        let len = payload.len();
                        self.current[..len].copy_from_slice(payload);
                        break Kind::Binary(len);
                    }
                    RawWsFrame::Text(text) => {
                        let bytes = text.as_bytes();
                        let len = bytes.len();
                        self.current[..len].copy_from_slice(bytes);
                        break Kind::Text(len);
                    }
                    RawWsFrame::Ping(pong) => {
                        self.control.queue_pong(pong);
                    }
                    RawWsFrame::Close(close) => {
                        self.control.queue_close(close);
                        return pending().await;
                    }
                }
            } else if self.read_more().await? == 0 {
                return Ok(None);
            }
        };

        match kind {
            Kind::Binary(len) => Ok(Some(WsMessage::Binary(&self.current[..len]))),
            Kind::Text(len) => {
                let text =
                    str::from_utf8(&self.current[..len]).map_err(|_| ProtocolError::InvalidUtf8)?;
                Ok(Some(WsMessage::Text(text)))
            }
        }
    }

    /// Runs the receive loop to completion, invoking `on_message` zero-copy for
    /// every decoded [`WsMessage`] and automatically queueing `Ping` -> `Pong`
    /// and `Close` replies.
    pub async fn for_each(
        &mut self,
        mut on_message: impl FnMut(WsMessage<'_>),
    ) -> Result<(), WsIoError> {
        self.try_for_each(|msg| {
            on_message(msg);
            Ok(())
        })
        .await
    }

    /// Fallible variant of [`Self::for_each`] where `on_message` may terminate
    /// the session with a [`WsIoError`] or run side effects before waking TX.
    pub async fn try_for_each(
        &mut self,
        mut on_message: impl FnMut(WsMessage<'_>) -> Result<(), WsIoError>,
    ) -> Result<(), WsIoError> {
        loop {
            while let Some(frame) = self.receiver.next_frame()? {
                match frame {
                    RawWsFrame::Binary(payload) => on_message(WsMessage::Binary(payload))?,
                    RawWsFrame::Text(text) => on_message(WsMessage::Text(text))?,
                    RawWsFrame::Ping(pong) => self.control.queue_pong(pong),
                    RawWsFrame::Close(close) => {
                        self.control.queue_close(close);
                        return pending().await;
                    }
                }
            }
            if self.read_more().await? == 0 {
                return Ok(());
            }
        }
    }
}

/// Outbound split half of a [`WsSession`], serializing control replies,
/// unfragmented messages, and RFC 6455 fragmented cut-through streams without
/// interleaving frames.
pub struct WsWriter<'a, const WORKERS: usize> {
    writer: TrackedWriter<'a, WORKERS>,
    control: &'a WsControl,
    stalled_timeout: Duration,
}

impl<'a, const WORKERS: usize> WsWriter<'a, WORKERS> {
    #[must_use]
    pub const fn new(
        tx: TcpWriter<'a>,
        control: &'a WsControl,
        index: usize,
        scheduler: &'static TurnScheduler<WORKERS>,
        stalled_timeout: Duration,
    ) -> Self {
        Self {
            writer: TrackedWriter::new(tx, index, scheduler),
            control,
            stalled_timeout,
        }
    }

    #[must_use]
    pub const fn writer(&self) -> &TrackedWriter<'a, WORKERS> {
        &self.writer
    }

    pub fn writer_mut(&mut self) -> &mut TrackedWriter<'a, WORKERS> {
        &mut self.writer
    }

    #[must_use]
    pub const fn control(&self) -> &'a WsControl {
        self.control
    }

    #[must_use]
    pub const fn stalled_timeout(&self) -> Duration {
        self.stalled_timeout
    }

    /// Whether the peer has initiated an RFC 6455 `Close` handshake.
    #[must_use]
    pub fn is_closing(&self) -> bool {
        self.control.is_closing()
    }

    /// Timestamp when [`WsReader`] most recently received bytes from the peer.
    #[must_use]
    pub fn last_heard(&self) -> Instant {
        self.control.last_heard()
    }

    /// Clears any pending TX wakeup signal at the top of a TX loop iteration.
    pub fn reset_wake(&self) {
        self.control.wake_tx.reset();
    }

    /// Waits until [`WsReader`] or application control state signals TX.
    pub async fn wait_wake(&self) {
        self.control.wake_tx.wait().await;
    }

    /// Direct reference to the TX wakeup [`Signal`] for `select` / `select4`
    /// multiplexing.
    #[must_use]
    pub const fn wake_signal(&self) -> &'a Signal<NoopRawMutex, ()> {
        &self.control.wake_tx
    }

    /// Flushes any queued RFC 6455 `Close` or `Pong` control replies strictly
    /// between complete messages.
    ///
    /// Returns `Ok(true)` when a `Close` reply was sent (indicating the
    /// WebSocket close handshake is finished and the TX loop should exit with
    /// `Ok(())`), or `Ok(false)` when the session remains open.
    pub async fn flush_control(&mut self) -> Result<bool, WsIoError> {
        if let Some(close) = self.control.take_closing() {
            self.send_packet(&close).await?;
            return Ok(true);
        }
        if let Some(pong) = self.control.take_pong() {
            self.send_packet(&pong).await?;
        }
        Ok(false)
    }

    /// Emits [`FILLER`] (2-byte unsolicited `Pong`) tail-loss probes if
    /// unacknowledged bytes in the send buffer have stalled for
    /// [`ull_esp_core::net::Recovery::WAIT_MS`].
    pub async fn probe(&mut self) -> Result<bool, WsIoError> {
        Ok(self.writer.probe(&FILLER).await?)
    }

    /// Reactively waits until at most `max_queued` bytes remain in the TCP send
    /// buffer.
    pub async fn wait_drained(&mut self, max_queued: usize) -> Result<(), WsIoError> {
        Ok(self.writer.wait_drained(max_queued).await?)
    }

    /// Drains the TCP send buffer down to `max_queued` bytes before `deadline`,
    /// emitting [`FILLER`] tail-loss probes if ACKs stall.
    pub async fn drain(
        &mut self,
        sending: &Sending<'_, WORKERS>,
        max_queued: usize,
        deadline: Instant,
    ) -> Result<(), WsIoError> {
        Ok(self
            .writer
            .drain_with_probes(sending, max_queued, &FILLER, deadline)
            .await?)
    }

    /// Writes a pre-encoded small [`Packet`] (`<= 125` payload bytes) within
    /// [`Self::stalled_timeout`] without waiting for a [`TurnScheduler`] turn.
    pub async fn send_packet(&mut self, packet: &Packet) -> Result<(), WsIoError> {
        let deadline = Instant::now() + self.stalled_timeout;
        self.send_packet_until(packet, deadline).await
    }

    /// Like [`Self::send_packet`] with an explicit `deadline`.
    pub async fn send_packet_until(
        &mut self,
        packet: &Packet,
        deadline: Instant,
    ) -> Result<(), WsIoError> {
        Ok(self.writer.reply(packet, deadline).await?)
    }

    /// Sends an unfragmented binary WebSocket frame (`FIN=1, opcode=0x2`)
    /// carrying `prefix` + `payload` under a [`TurnScheduler`] [`Sending`]
    /// guard, drops `payload` as soon as its bytes are copied into the TCP send
    /// buffer, and drains down to `pipeline_bytes` before returning the total
    /// I/O + drain duration.
    ///
    /// Passing a [`crate::camera::Frame`] by value releases its PSRAM capture
    /// slot immediately before the pipelined TCP drain wait.
    pub async fn send_unfragmented_frame<P: AsRef<[u8]>>(
        &mut self,
        prefix: &[u8],
        payload: P,
        pipeline_bytes: usize,
    ) -> Result<Duration, WsIoError> {
        let deadline = Instant::now() + self.stalled_timeout;
        let sending = self.writer.sending();
        let io_at = Instant::now();
        {
            let body = payload.as_ref();
            if prefix.len() <= Head::MAX_PREFIX {
                let head = binary_head_with_prefix(prefix, body.len());
                self.writer
                    .send_with_probes(&sending, &head, deadline)
                    .await?;
            } else {
                let head = binary_head(prefix.len().saturating_add(body.len()));
                self.writer
                    .send_with_probes(&sending, &head, deadline)
                    .await?;
                self.writer
                    .send_with_probes(&sending, prefix, deadline)
                    .await?;
            }
            if !body.is_empty() {
                self.writer
                    .send_with_probes(&sending, body, deadline)
                    .await?;
            }
        }
        drop(payload);
        self.writer
            .drain_with_probes(&sending, pipeline_bytes, &FILLER, deadline)
            .await?;
        Ok(Instant::now().saturating_duration_since(io_at))
    }

    /// Sends an unfragmented UTF-8 text WebSocket frame (`FIN=1, opcode=0x1`)
    /// under a [`TurnScheduler`] [`Sending`] guard and drains down to
    /// `pipeline_bytes`.
    pub async fn send_text_frame<S: AsRef<str>>(
        &mut self,
        text: S,
        pipeline_bytes: usize,
    ) -> Result<Duration, WsIoError> {
        let deadline = Instant::now() + self.stalled_timeout;
        let sending = self.writer.sending();
        let io_at = Instant::now();
        {
            let body = text.as_ref().as_bytes();
            let head = text_head(body.len());
            self.writer
                .send_with_probes(&sending, &head, deadline)
                .await?;
            if !body.is_empty() {
                self.writer
                    .send_with_probes(&sending, body, deadline)
                    .await?;
            }
        }
        drop(text);
        self.writer
            .drain_with_probes(&sending, pipeline_bytes, &FILLER, deadline)
            .await?;
        Ok(Instant::now().saturating_duration_since(io_at))
    }

    /// Streams a cut-through [`StreamFrame`] as RFC 6455 binary fragments
    /// (`FIN=0 Binary` -> `FIN=0 Continue` -> `FIN=1 Continue`) while `I2S0`
    /// camera DMA is still filling coherent PSRAM.
    ///
    /// - Coalesces `prefix` (`<= Head::MAX_PREFIX`) into the opening fragment
    ///   header ([`fragment_start_head_with_prefix`]).
    /// - Bounds each DMA chunk wait by [`STREAM_CAPTURE_WAIT`] (`250 ms`) and
    ///   checks [`Self::is_closing`] between chunks.
    /// - Appends `valid_trailer` inside the final `FIN=1` fragment on
    ///   completion, drops `stream` immediately to free its PSRAM slot, and
    ///   drains down to `pipeline_bytes`.
    /// - Terminates an aborted open message cleanly with `abort_final_frame`
    ///   (e.g. `&[0x80, 0x01, 0x01]`) so subsequent WebSocket messages stay
    ///   valid.
    #[cfg(feature = "esp32")]
    pub async fn send_cut_through_stream(
        &mut self,
        mut stream: StreamFrame<'static>,
        prefix: &[u8],
        valid_trailer: &[u8],
        abort_final_frame: &[u8],
        pipeline_bytes: usize,
    ) -> Result<StreamSendOutcome, WsIoError> {
        if self.is_closing() {
            return Ok(StreamSendOutcome::Aborted {
                io_elapsed: Duration::from_ticks(0),
                bytes_sent: 0,
                congested: false,
            });
        }

        let deadline = Instant::now() + self.stalled_timeout;
        let sending = self.writer.sending();

        if let Some(jpeg) = stream.complete_bytes() {
            let bytes_sent = jpeg.len();
            let io_at = Instant::now();
            self.write_complete_stream_message(&sending, prefix, jpeg, valid_trailer, deadline)
                .await?;
            drop(stream);
            self.writer
                .drain_with_probes(&sending, pipeline_bytes, &FILLER, deadline)
                .await?;
            return Ok(StreamSendOutcome::Delivered {
                io_elapsed: Instant::now().saturating_duration_since(io_at),
                bytes_sent,
            });
        }

        let first = with_timeout(STREAM_CAPTURE_WAIT, stream.next_chunk(STREAM_FRAGMENT_MAX)).await;
        let first_chunk = match first {
            Ok(StreamData::Complete(jpeg)) => {
                let bytes_sent = jpeg.len();
                let io_at = Instant::now();
                self.write_complete_stream_message(&sending, prefix, jpeg, valid_trailer, deadline)
                    .await?;
                drop(stream);
                self.writer
                    .drain_with_probes(&sending, pipeline_bytes, &FILLER, deadline)
                    .await?;
                return Ok(StreamSendOutcome::Delivered {
                    io_elapsed: Instant::now().saturating_duration_since(io_at),
                    bytes_sent,
                });
            }
            Ok(StreamData::Aborted) | Err(TimeoutError) => {
                return Ok(StreamSendOutcome::Aborted {
                    io_elapsed: Duration::from_ticks(0),
                    bytes_sent: 0,
                    congested: false,
                });
            }
            Ok(StreamData::Part(chunk)) => chunk,
        };

        // Strict RFC 6455 non-interleaving zone: once `FIN=0, opcode=Binary` is
        // queued, no other data frame may be written until `FIN=1, opcode=Continue`.
        let mut bytes_sent = first_chunk.len();
        let io_at = Instant::now();
        if prefix.len() <= Head::MAX_PREFIX {
            let head = fragment_start_head_with_prefix(prefix, first_chunk.len());
            self.writer
                .send_with_probes(&sending, &head, deadline)
                .await?;
        } else {
            let head = fragment_start_head(prefix.len().saturating_add(first_chunk.len()));
            self.writer
                .send_with_probes(&sending, &head, deadline)
                .await?;
            self.writer
                .send_with_probes(&sending, prefix, deadline)
                .await?;
        }
        self.writer
            .send_with_probes(&sending, first_chunk, deadline)
            .await?;
        let mut io_elapsed = Instant::now().saturating_duration_since(io_at);

        let completed = loop {
            if self.is_closing() {
                break false;
            }
            let next =
                with_timeout(STREAM_CAPTURE_WAIT, stream.next_chunk(STREAM_FRAGMENT_MAX)).await;
            match next {
                Ok(StreamData::Part(chunk)) => {
                    bytes_sent = bytes_sent.saturating_add(chunk.len());
                    let head = fragment_continue_head(chunk.len());
                    let io_at = Instant::now();
                    self.writer
                        .send_with_probes(&sending, &head, deadline)
                        .await?;
                    self.writer
                        .send_with_probes(&sending, chunk, deadline)
                        .await?;
                    io_elapsed += Instant::now().saturating_duration_since(io_at);
                }
                Ok(StreamData::Complete(tail)) => {
                    bytes_sent = bytes_sent.saturating_add(tail.len());
                    let head = fragment_end_head(tail.len().saturating_add(valid_trailer.len()));
                    let io_at = Instant::now();
                    self.writer
                        .send_with_probes(&sending, &head, deadline)
                        .await?;
                    if !tail.is_empty() {
                        self.writer
                            .send_with_probes(&sending, tail, deadline)
                            .await?;
                    }
                    if !valid_trailer.is_empty() {
                        self.writer
                            .send_with_probes(&sending, valid_trailer, deadline)
                            .await?;
                    }
                    io_elapsed += Instant::now().saturating_duration_since(io_at);
                    break true;
                }
                Ok(StreamData::Aborted) | Err(TimeoutError) => break false,
            }
        };

        drop(stream);

        if completed {
            let io_at = Instant::now();
            self.writer
                .drain_with_probes(&sending, pipeline_bytes, &FILLER, deadline)
                .await?;
            io_elapsed += Instant::now().saturating_duration_since(io_at);
            Ok(StreamSendOutcome::Delivered {
                io_elapsed,
                bytes_sent,
            })
        } else {
            let io_at = Instant::now();
            if !abort_final_frame.is_empty() {
                self.writer
                    .send_with_probes(&sending, abort_final_frame, deadline)
                    .await?;
            }
            io_elapsed += Instant::now().saturating_duration_since(io_at);
            let drain_ms = u32::try_from(io_elapsed.as_millis()).unwrap_or(u32::MAX);
            let peak_stuck_ms = self.writer.peak_stuck_ms();
            let congested = drain_ms > ull_esp_core::stream::AdaptiveQuality::DRAIN_BACKOFF_MS
                || peak_stuck_ms >= ull_esp_core::stream::AdaptiveQuality::STUCK_BACKOFF_MS;
            Ok(StreamSendOutcome::Aborted {
                io_elapsed,
                bytes_sent,
                congested,
            })
        }
    }

    #[cfg(feature = "esp32")]
    async fn write_complete_stream_message(
        &mut self,
        sending: &Sending<'_, WORKERS>,
        prefix: &[u8],
        jpeg: &[u8],
        valid_trailer: &[u8],
        deadline: Instant,
    ) -> Result<(), WsIoError> {
        let body_len = jpeg.len().saturating_add(valid_trailer.len());
        if prefix.len() <= Head::MAX_PREFIX {
            let head = binary_head_with_prefix(prefix, body_len);
            self.writer
                .send_with_probes(sending, &head, deadline)
                .await?;
        } else {
            let head = binary_head(prefix.len().saturating_add(body_len));
            self.writer
                .send_with_probes(sending, &head, deadline)
                .await?;
            self.writer
                .send_with_probes(sending, prefix, deadline)
                .await?;
        }
        if !jpeg.is_empty() {
            self.writer
                .send_with_probes(sending, jpeg, deadline)
                .await?;
        }
        if !valid_trailer.is_empty() {
            self.writer
                .send_with_probes(sending, valid_trailer, deadline)
                .await?;
        }
        Ok(())
    }
}

/// Split-socket RFC 6455 WebSocket session tying an upgraded [`TcpSocket`] to a
/// [`TurnScheduler`], a non-interleaving [`WsControl`] reply queue, and a
/// mode-aware [`WifiLink`] disconnect race.
pub struct WsSession<
    's,
    'sock,
    const WORKERS: usize,
    const MAX_PAYLOAD: usize = CONTROL_MAX_PAYLOAD,
> {
    socket: &'s mut TcpSocket<'sock>,
    control: WsControl,
    index: usize,
    scheduler: &'static TurnScheduler<WORKERS>,
    link: WifiLink,
    config: WsConfig,
}

impl<'s, 'sock, const WORKERS: usize, const MAX_PAYLOAD: usize>
    WsSession<'s, 'sock, WORKERS, MAX_PAYLOAD>
{
    /// Wraps an upgraded `socket` for worker `index` and extends `smoltcp`'s
    /// backstop timeout above `config` so [`WsReader`] and [`WsWriter`] report
    /// accurate [`WsIoError::Silent`] and [`WsIoError::Stalled`] errors.
    #[must_use]
    pub fn new(
        socket: &'s mut TcpSocket<'sock>,
        index: usize,
        scheduler: &'static TurnScheduler<WORKERS>,
        link: WifiLink,
        config: WsConfig,
    ) -> Self {
        let max_timeout = config.silence_timeout.max(config.stalled_timeout);
        let backstop = Duration::from_ticks(
            max_timeout
                .as_ticks()
                .saturating_add(Duration::from_secs(5).as_ticks()),
        );
        socket.set_timeout(Some(backstop));
        Self {
            socket,
            control: WsControl::new(),
            index,
            scheduler,
            link,
            config,
        }
    }

    /// Splits the underlying [`TcpSocket`] into concurrent [`WsReader`] and
    /// [`WsWriter`] halves sharing this session's [`WsControl`], returning the
    /// [`WifiLink`] to pass to [`Self::drive`] (or [`drive_session`]).
    pub fn split(&mut self) -> (WifiLink, WsReader<'_, MAX_PAYLOAD>, WsWriter<'_, WORKERS>) {
        let (rx, tx) = self.socket.split();
        let control = &self.control;
        let reader = WsReader::new(rx, control, self.config.silence_timeout);
        let writer = WsWriter::new(
            tx,
            control,
            self.index,
            self.scheduler,
            self.config.stalled_timeout,
        );
        (self.link, reader, writer)
    }

    /// Races concurrent `rx_loop` and `tx_loop` futures against
    /// [`WifiLink::wait_disconnect_to_zero`] so a vanished SoftAP client or
    /// dropped station link tears down immediately with
    /// [`WsIoError::ClientGone`].
    pub async fn drive(
        link: WifiLink,
        rx_loop: impl Future<Output = Result<(), WsIoError>>,
        tx_loop: impl Future<Output = Result<(), WsIoError>>,
    ) -> Result<(), WsIoError> {
        drive_session(link, rx_loop, tx_loop).await
    }
}

/// Races concurrent WebSocket `rx_loop` and `tx_loop` futures against
/// [`WifiLink::wait_disconnect_to_zero`], returning [`WsIoError::ClientGone`]
/// immediately when the radio peer disappears.
pub async fn drive_session(
    link: WifiLink,
    rx_loop: impl Future<Output = Result<(), WsIoError>>,
    tx_loop: impl Future<Output = Result<(), WsIoError>>,
) -> Result<(), WsIoError> {
    if link.mode() == WifiMode::Station && !link.stack().is_link_up() {
        return Err(WsIoError::ClientGone);
    }
    match select3(rx_loop, tx_loop, link.wait_disconnect_to_zero()).await {
        Either3::First(result) | Either3::Second(result) => result,
        Either3::Third(()) => Err(WsIoError::ClientGone),
    }
}
