//! The UDP socket of a QUIC listener, which the listener closes when it is
//! released, whoever still holds a connection of it.
//!
//! quinn's own socket stays open while any handle of a connection on it
//! does, and a program may keep such a handle long after the link ended.
//! This one holds the operating system's socket in a slot that
//! [`Socket::close`] empties. A connection that outlives the close sends
//! and receives nothing more.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::task::{Context, Poll, ready};

use quinn::udp::{RecvMeta, Transmit, UdpSocketState};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::io::Interest;

/// A wait for room to send.
type Wait = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

/// Where a poller keeps its wait. Only its own poller takes it for each
/// send, and the close once.
type Slot = Arc<Mutex<Option<Wait>>>;

/// A listener's UDP socket.
pub(super) struct Socket {
    /// The operating system's socket, until it is closed. Besides this
    /// slot, only the waits hold it.
    io: RwLock<Option<Arc<tokio::net::UdpSocket>>>,
    state: UdpSocketState,
    /// The slot of each poller, for the close to empty, so that no wait
    /// keeps the socket open. A poller adds its slot once, as it is made.
    slots: Mutex<Slots>,
}

/// The slots of the pollers, among them those of pollers gone.
#[derive(Default)]
struct Slots {
    all: Vec<Weak<Mutex<Option<Wait>>>>,
    /// How many were left after the last time the gone were taken out.
    kept: usize,
}

impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Socket").finish_non_exhaustive()
    }
}

/// What a send or a wait on a closed socket gets.
fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the listener was released")
}

impl Socket {
    /// Takes `socket` over. Must be called within a Tokio runtime.
    pub(super) fn new(socket: std::net::UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        let state = UdpSocketState::new((&socket).into())?;
        let io = tokio::net::UdpSocket::from_std(socket)?;
        Ok(Self {
            io: RwLock::new(Some(Arc::new(io))),
            state,
            slots: Mutex::default(),
        })
    }

    /// Closes the operating system's socket before it returns, so that
    /// its address is free.
    pub(super) fn close(&self) {
        let io = self.io.write().expect("socket lock").take();
        // A poller takes the socket for a wait under the lock of its slot,
        // and from here on finds none, so every wait that holds it is in
        // one of these slots.
        let slots = self.slots.lock().expect("slots lock").all.clone();
        for slot in slots.iter().filter_map(Weak::upgrade) {
            let wait = slot.lock().expect("slot lock").take();
            drop(wait);
        }
        drop(io);
    }
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        let slot = Slot::default();
        {
            let mut slots = self.slots.lock().expect("slots lock");
            // The gone are taken out once they could be half the list, so
            // that each poller made costs the same on average.
            if slots.all.len() >= 2 * slots.kept.max(1) {
                slots.all.retain(|s| s.strong_count() > 0);
                slots.kept = slots.all.len();
            }
            slots.all.push(Arc::downgrade(&slot));
        }
        Box::pin(Poller { socket: self, slot })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let io = self.io.read().expect("socket lock");
        let io = io.as_ref().ok_or_else(closed)?;
        io.try_io(Interest::WRITABLE, || {
            self.state.send((&**io).into(), transmit)
        })
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let io = self.io.read().expect("socket lock");
        // A closed socket has nothing more to read, ever. The endpoint
        // that reads it has no handle left by then, and ends.
        let Some(io) = io.as_ref() else {
            return Poll::Pending;
        };
        loop {
            ready!(io.poll_recv_ready(cx))?;
            let read = io.try_io(Interest::READABLE, || {
                self.state.recv((&**io).into(), bufs, meta)
            });
            if let Ok(n) = read {
                return Poll::Ready(Ok(n));
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        let io = self.io.read().expect("socket lock");
        io.as_ref().ok_or_else(closed)?.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.state.max_gso_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.state.gro_segments()
    }

    fn may_fragment(&self) -> bool {
        self.state.may_fragment()
    }
}

/// What one connection, or the endpoint, waits for room to send through.
/// Each has a wait of its own, since the socket wakes one waiter of each
/// wait.
struct Poller {
    socket: Arc<Socket>,
    slot: Slot,
}

impl std::fmt::Debug for Poller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Poller").finish_non_exhaustive()
    }
}

/// The wait goes under the lock of its slot, so that a close that finds
/// the slot finds it empty or waits for this, and one that does not find
/// it any more comes after this.
impl Drop for Poller {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().expect("slot lock");
        *slot = None;
    }
}

impl UdpPoller for Poller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut slot = self.slot.lock().expect("slot lock");
        if slot.is_none() {
            let io = self.socket.io.read().expect("socket lock").clone();
            let Some(io) = io else {
                return Poll::Ready(Err(closed()));
            };
            *slot = Some(Box::pin(async move { io.writable().await }));
        }
        let wait = slot.as_mut().expect("a wait in the slot");
        let ready = wait.as_mut().poll(cx);
        if ready.is_ready() {
            *slot = None;
        }
        ready
    }
}
