//! Ascending-slot TCP accept pool over `embassy-net` and [`WifiLink`].
//!
//! Wraps [`ull_esp_core::net::AcceptSlots`] in an `embassy-sync` [`Watch`] so
//! idle worker tasks enter `LISTEN` strictly in ascending slot order above any
//! in-progress `SYN-RECEIVED` handshake:
//!
//! - Primary internal-SRAM sockets (`0..primary_workers`) always take incoming
//!   connections ahead of external-PSRAM overflow sockets.
//! - Lower-numbered sockets never steal retransmitted `SYN`s from a
//!   higher-numbered socket mid-handshake.
//! - Racing handshakes against [`WifiLink::wait_disconnect_to_zero`] aborts
//!   half-open `SYN-RECEIVED` sockets immediately when a SoftAP station or
//!   upstream link vanishes, instead of stalling the listener queue for
//!   [`HANDSHAKE_TIMEOUT`] (`10 s`).

use core::cell::Cell;

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_net::tcp::{State, TcpSocket};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;
use embassy_time::{Duration, Timer, with_timeout};
use ull_esp_core::net::AcceptSlots;

use crate::wifi::{WifiLink, WifiMode};

/// Maximum duration allowed for a half-open `SYN-RECEIVED` handshake before
/// aborting and unblocking lower-indexed workers.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Coordinated multi-worker TCP listener pool for `1 <= WORKERS <= 32` sockets
/// sharing one port.
///
/// Create the worker [`TcpSocket`]s in ascending `index` order (`0..WORKERS`)
/// so their registration order in `smoltcp`'s `SocketSet` matches `index`.
pub struct TcpAcceptPool<const WORKERS: usize> {
    slots: Watch<CriticalSectionRawMutex, AcceptSlots<WORKERS>, WORKERS>,
}

impl<const WORKERS: usize> Default for TcpAcceptPool<WORKERS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const WORKERS: usize> TcpAcceptPool<WORKERS> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: Watch::new_with(AcceptSlots::new()),
        }
    }

    fn update(&self, change: impl Fn(&mut AcceptSlots<WORKERS>)) {
        self.slots.sender().send_modify(|slot| {
            if let Some(slots) = slot {
                change(slots);
            }
        });
    }

    /// Snapshot of the current [`AcceptSlots`] bitmasks.
    #[must_use]
    pub fn snapshot(&self) -> AcceptSlots<WORKERS> {
        self.slots.try_get().unwrap_or_default()
    }

    /// Waits until worker `index` accepts an established TCP connection on
    /// `port`.
    ///
    /// Enforces ascending-slot listener priority, configures
    /// `socket.set_timeout(Some(HANDSHAKE_TIMEOUT))`, and races `LISTEN` /
    /// `SYN-RECEIVED` against [`WifiLink::wait_disconnect_to_zero`] so a
    /// vanished SoftAP client's half-open handshake is aborted immediately.
    pub async fn accept(
        &self,
        socket: &mut TcpSocket<'_>,
        index: usize,
        port: u16,
        link: WifiLink,
    ) {
        struct SlotGuard<'a, const W: usize> {
            pool: &'a TcpAcceptPool<W>,
            index: usize,
        }

        impl<const W: usize> Drop for SlotGuard<'_, W> {
            fn drop(&mut self) {
                self.pool.update(|s| s.release(self.index));
            }
        }

        assert!(index < WORKERS, "worker slot index out of bounds");
        let _guard = SlotGuard { pool: self, index };
        let mut rx = self
            .slots
            .receiver()
            .expect("one Watch receiver per worker in TcpAcceptPool");

        loop {
            self.update(|s| s.wait(index));
            rx.get_and(|s| s.may_listen(index)).await;

            let started = Cell::new(false);
            self.update(|s| {
                started.set(s.try_begin_listen(index));
            });
            if !started.get() {
                continue;
            }

            socket.set_timeout(Some(HANDSHAKE_TIMEOUT));
            let step_back = rx.get_and(|s| s.should_step_back(index));
            match select3(socket.accept(port), step_back, wait_peer_lost(link)).await {
                Either3::First(_) => {}
                Either3::Second(_) => match socket.state() {
                    State::Listen => {
                        // Local Listen -> Closed transition sends no packet on the wire.
                        socket.close();
                        self.update(|s| s.release(index));
                        continue;
                    }
                    State::SynReceived => {
                        self.update(|s| s.begin_handshake(index));
                        let finish_handshake = with_timeout(HANDSHAKE_TIMEOUT, async {
                            while socket.state() == State::SynReceived {
                                Timer::after_millis(20).await;
                            }
                        });
                        if let Either::Second(()) =
                            select(finish_handshake, wait_peer_lost(link)).await
                        {
                            socket.abort();
                        }
                    }
                    _ => {}
                },
                Either3::Third(()) => match socket.state() {
                    State::Listen => {
                        socket.close();
                        self.update(|s| s.release(index));
                        continue;
                    }
                    State::SynReceived => {
                        socket.abort();
                        self.update(|s| s.release(index));
                        continue;
                    }
                    _ => {
                        if !link_has_peer(link) {
                            socket.abort();
                            self.update(|s| s.release(index));
                            continue;
                        }
                    }
                },
            }

            self.update(|s| s.release(index));
            if socket.may_send() {
                return;
            }
            if socket.state() != State::Closed {
                socket.abort();
            }
        }
    }
}

async fn wait_peer_lost(link: WifiLink) {
    if link.mode() == WifiMode::Station && !link.stack().is_link_up() {
        link.stack().wait_link_up().await;
    }
    link.wait_disconnect_to_zero().await;
}

fn link_has_peer(link: WifiLink) -> bool {
    match link.mode() {
        WifiMode::AccessPoint => link
            .ap_state()
            .is_some_and(|state| state.associated_clients > 0),
        WifiMode::Station => link.stack().is_link_up(),
    }
}
