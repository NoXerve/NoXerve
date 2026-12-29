//! The UDP socket of a QUIC listener, which the listener closes when it is
//! released, whoever still holds a connection of it.
//!
//! quinn's own socket stays open while any handle of a connection on it
//! does, and a program may keep such a handle long after the link ended.
//! This one holds the operating system's socket in a slot that
//! [`Socket::close`] empties. A connection that outlives the close sends
//! and receives nothing more.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll, ready};

use quinn::udp::{RecvMeta, Transmit, UdpSocketState};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::io::Interest;

/// A wait for room to send.
type Wait = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

/// A listener's UDP socket.
pub(super) struct Socket {
    /// The operating system's socket, until it is closed. Besides this
    /// slot, only the waits hold it.
    io: RwLock<Option<Arc<tokio::net::UdpSocket>>>,
    state: UdpSocketState,
    /// The waits for room to send, by poller. The close drops them, so
    /// that none keeps the socket open.
    waits: Mutex<Waits>,
}

#[derive(Default)]
struct Waits {
    /// The number of the last poller.
    last: u64,
    by: BTreeMap<u64, Wait>,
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
            waits: Mutex::default(),
        })
    }

    /// Closes the operating system's socket before it returns, so that
    /// its address is free.
    pub(super) fn close(&self) {
        let io = self.io.write().expect("socket lock").take();
        // A poller takes the socket for a wait under this lock, so every
        // wait that holds it is among these.
        let waits = std::mem::take(&mut self.waits.lock().expect("waits lock").by);
        drop(waits);
        drop(io);
    }
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        let id = {
            let mut waits = self.waits.lock().expect("waits lock");
            waits.last += 1;
            waits.last
        };
        Box::pin(Poller { socket: self, id })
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
#[derive(Debug)]
struct Poller {
    socket: Arc<Socket>,
    id: u64,
}

impl UdpPoller for Poller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut waits = self.socket.waits.lock().expect("waits lock");
        let wait = match waits.by.entry(self.id) {
            std::collections::btree_map::Entry::Occupied(wait) => wait.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                let io = self.socket.io.read().expect("socket lock").clone();
                let Some(io) = io else {
                    return Poll::Ready(Err(closed()));
                };
                slot.insert(Box::pin(async move { io.writable().await }))
            }
        };
        let ready = wait.as_mut().poll(cx);
        if ready.is_ready() {
            waits.by.remove(&self.id);
        }
        ready
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.socket
            .waits
            .lock()
            .expect("waits lock")
            .by
            .remove(&self.id);
    }
}
