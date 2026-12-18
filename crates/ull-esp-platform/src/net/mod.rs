//! Tiered SRAM/PSRAM TCP socket pools, ascending-slot multi-listener
//! coordination ([`TcpAcceptPool`]), fair outbound airtime scheduling
//! ([`TurnScheduler`]), and tail-loss-probing socket writers
//! ([`TrackedWriter`]).

pub mod listen;
pub mod turns;
pub mod writer;

use embassy_net::Stack;
use embassy_net::raw::{IpProtocol, IpVersion, RawSocket};
use embassy_net::tcp::{State, TcpSocket};
use embassy_time::{Duration, with_timeout};

pub use listen::{HANDSHAKE_TIMEOUT, TcpAcceptPool};
pub use turns::{PATIENCE, STUCK_MS, Sending, TurnScheduler};
pub use ull_esp_core::net::{AcceptSlots, Recovery};
pub use writer::{PROBE_BYTES, PROBE_PAUSE, TrackedWriteError, TrackedWriter};

use crate::heap;

/// Default maximum wait for outbound FIN delivery and peer FIN drain during
/// [`finish_close`].
pub const LINGER: Duration = Duration::from_secs(2);

/// Maximum wait for `smoltcp` to emit a queued `TCP RST` during
/// [`abort_reset`].
pub const RESET_WAIT: Duration = Duration::from_millis(200);

/// Tiered memory layout for a pool of TCP server workers.
///
/// Workers `0..primary_workers` receive buffers strictly from internal SRAM
/// ([`heap::internal_buffer`]) so active streaming connections avoid external
/// SPI PSRAM wait states during payload copies, checksums, and retransmits.
/// Overflow workers (`primary_workers..`) allocate from external PSRAM
/// ([`heap::external_buffer`]), falling back to internal SRAM on chips or
/// boards without external RAM.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct SocketPoolConfig {
    /// Number of lowest-indexed workers (`0..primary_workers`) placed strictly
    /// in internal SRAM.
    pub primary_workers: usize,
    /// Receive buffer byte capacity per worker socket.
    pub rx_bytes: usize,
    /// Transmit buffer byte capacity for primary (`0..primary_workers`) sockets
    /// in internal SRAM.
    pub primary_tx_bytes: usize,
    /// Transmit buffer byte capacity for overflow (`primary_workers..`) sockets
    /// in external PSRAM (or internal SRAM when no PSRAM heap is registered).
    pub overflow_tx_bytes: usize,
}

impl SocketPoolConfig {
    #[must_use]
    pub const fn new(
        primary_workers: usize,
        rx_bytes: usize,
        primary_tx_bytes: usize,
        overflow_tx_bytes: usize,
    ) -> Self {
        Self {
            primary_workers,
            rx_bytes,
            primary_tx_bytes,
            overflow_tx_bytes,
        }
    }

    /// Whether worker `index` belongs to the guaranteed internal-SRAM primary
    /// tier (`index < self.primary_workers`).
    #[must_use]
    pub const fn is_primary(&self, index: usize) -> bool {
        index < self.primary_workers
    }

    /// Allocates zeroed `'static` RX and TX buffers for worker `index`
    /// according to its tier, returning `None` if the required heap capability
    /// cannot satisfy the allocation.
    #[must_use]
    pub fn allocate(&self, index: usize) -> Option<SocketBuffers> {
        if self.is_primary(index) {
            let total = self.rx_bytes.checked_add(self.primary_tx_bytes)?;
            let block = heap::internal_buffer(total)?;
            let (rx, tx) = block.split_at_mut(self.rx_bytes);
            Some(SocketBuffers {
                rx,
                tx,
                is_primary: true,
            })
        } else {
            let total = self.rx_bytes.checked_add(self.overflow_tx_bytes)?;
            let block = external_or_internal_buffer(total)?;
            let (rx, tx) = block.split_at_mut(self.rx_bytes);
            Some(SocketBuffers {
                rx,
                tx,
                is_primary: false,
            })
        }
    }

    /// Pairs a pre-allocated `'static` TX buffer (for instance a `.bss`
    /// `ConstStaticCell` slice on worker `0`) with a freshly allocated RX
    /// buffer in the matching tier.
    #[must_use]
    pub fn allocate_with_tx(&self, index: usize, tx: &'static mut [u8]) -> Option<SocketBuffers> {
        let is_primary = self.is_primary(index);
        let rx = if is_primary {
            heap::internal_buffer(self.rx_bytes)?
        } else {
            external_or_internal_buffer(self.rx_bytes)?
        };
        Some(SocketBuffers { rx, tx, is_primary })
    }
}

/// Leaked `'static` RX/TX ring buffers for one [`TcpSocket`].
pub struct SocketBuffers {
    pub rx: &'static mut [u8],
    pub tx: &'static mut [u8],
    /// `true` when allocated in the primary internal-SRAM tier.
    pub is_primary: bool,
}

impl SocketBuffers {
    /// Builds a [`TcpSocket`] over `stack` with Nagle's algorithm disabled
    /// (`TCP_NODELAY`) for low-latency framing and tail-loss probes.
    #[must_use]
    pub fn into_socket(self, stack: Stack<'static>) -> TcpSocket<'static> {
        let mut socket = TcpSocket::new(stack, self.rx, self.tx);
        socket.set_nagle_enabled(false);
        socket
    }
}

/// Allocates a zeroed `'static` buffer from external PSRAM when available,
/// falling back to internal SRAM on targets without external RAM.
#[must_use]
pub fn external_or_internal_buffer(bytes: usize) -> Option<&'static mut [u8]> {
    heap::external_buffer(bytes).or_else(|| heap::internal_buffer(bytes))
}

/// Performs an orderly 4-way TCP close with [`LINGER`] bounds: queues `FIN`
/// (piggybacking on any remaining send-ring tail), waits for outbound flush,
/// and drains incoming bytes until the peer's `FIN` arrives or [`LINGER`]
/// elapses.
///
/// Waiting for the peer's close prevents a subsequent socket reuse or `RST`
/// from overtaking the response in flight and causing the client OS to discard
/// unread response bytes.
pub async fn finish_close(socket: &mut TcpSocket<'_>) {
    finish_close_with(socket, LINGER, LINGER).await;
}

/// Like [`finish_close`] with explicit flush and peer-FIN linger timeouts.
pub async fn finish_close_with(
    socket: &mut TcpSocket<'_>,
    flush_timeout: Duration,
    linger_timeout: Duration,
) {
    socket.close();
    let _ = with_timeout(flush_timeout, socket.flush()).await;
    let _ = with_timeout(linger_timeout, async {
        let mut sink = [0u8; 64];
        while let Ok(1..) = socket.read(&mut sink).await {}
    })
    .await;
}

/// Aborts any remaining open TCP state and waits up to [`RESET_WAIT`] (`200 ms`)
/// for `smoltcp` to transmit the `RST` before the socket is reused.
///
/// Sockets that already reached [`State::Closed`] or [`State::TimeWait`] via
/// [`finish_close`] are left alone: `smoltcp` can re-enter `LISTEN` directly
/// from `TimeWait`, whereas calling `abort()` on a `TimeWait` socket would emit
/// a spurious `RST`.
pub async fn abort_reset(socket: &mut TcpSocket<'_>) {
    if !matches!(socket.state(), State::Closed | State::TimeWait) {
        socket.abort();
        let _ = with_timeout(RESET_WAIT, socket.flush()).await;
    }
}

/// Installs a permanent bufferless IPv4 TCP [`RawSocket`] in `stack` so
/// `smoltcp` silently drops incoming `SYN` segments when every worker socket is
/// busy instead of replying with `TCP RST`.
///
/// # Trade-off & `StackResources` sizing
///
/// - Consumes **1 socket slot** in `embassy_net::StackResources<SOCKETS>` for
///   the life of `stack` (include `+ 1` when sizing `SOCKETS`).
/// - Because `smoltcp` considers an IPv4 TCP packet delivered whenever a
///   matching raw socket is registered, an overflow `SYN` that finds no
///   available `LISTEN` worker is dropped silently rather than answered with
///   `Connection refused` (`RST`), allowing browsers and HTTP clients to retry
///   cleanly after their ~1 s RFC 6298 initial `SYN` retransmit timer.
/// - As a trade-off, TCP segments sent to unserved ports on the device are also
///   silently dropped instead of answered with `RST`.
pub fn install_syn_dropper(stack: Stack<'static>) {
    core::mem::forget(RawSocket::new(
        stack,
        Some(IpVersion::Ipv4),
        Some(IpProtocol::Tcp),
        &mut [],
        &mut [],
        &mut [],
        &mut [],
    ));
}
