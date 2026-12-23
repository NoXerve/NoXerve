//! The shared-memory link driver, between two worker processes on the same
//! node.
//!
//! # Setup
//!
//! A connection starts on a Unix socket, at the path in the `shm:///path`
//! address, with the signed-challenge handshake of the Unix-socket driver
//! (header `NXS1`). So `peer_id()` is authenticated and the admission hook
//! decides, exactly as on that driver. Then:
//!
//! 1. The connecting side sends the capacity of the ring it will send on
//!    (`u32`, big-endian).
//! 2. The accepting side creates the region: an anonymous file (a sealed
//!    memfd on Linux, an unlinked POSIX shared memory object elsewhere)
//!    holding both rings. It also creates a socket pair for the second
//!    doorbell (below). It sends one message: the byte `M` and both ring
//!    capacities, with the file and one end of the socket pair attached
//!    (`SCM_RIGHTS`).
//! 3. The connecting side checks the capacities and the file, maps it,
//!    answers with the byte `R`, and is connected. The accepting side is
//!    connected when it reads that byte. Until then it keeps its own copy
//!    of the end it passed: a socket referenced only from a message in
//!    flight can be flushed by the kernel's collector of unreachable
//!    descriptors.
//!
//! The file has no name, so only the two processes can map it.
//!
//! # Frames
//!
//! Each direction has its own single-producer, single-consumer ring of
//! length-prefixed frames (see `region`). Each side sizes the ring it sends
//! on, and its `max_frame_size` is bounded by that ring, so every frame it
//! accepts to send fits. As on the other links, the receiver refuses a frame
//! above its own maximum before reading it.
//!
//! # Wake-ups
//!
//! Both sides poll the ring first, for up to [`SPIN`]. When nothing comes,
//! the waiting side announces it in a flag in the region, checks the ring
//! once more, and sleeps reading a socket. The other side, after each
//! frame it writes or frees, takes that flag and, only when it was set,
//! writes one byte to the socket. So while both sides keep up, frames
//! cost the link no system calls, and a side that sleeps is woken by one
//! byte per batch of frames. Polling costs CPU time: up to [`SPIN`] each
//! time a side runs out of frames or room.
//!
//! There are two doorbells, so that `send` and `recv` never read each
//! other's bytes:
//!
//! * the handshake socket: "a frame is in your ring", read only by `recv`;
//! * the socket pair: "there is room in your ring", read only by `send`.
//!
//! Sockets rather than a futex or an eventfd: they integrate with the async
//! executor on Linux and macOS alike, they need no thread blocked in the
//! kernel, and they tell when the peer is gone. A process that exits or
//! crashes closes its sockets, so the sleeping side wakes on end of file:
//! `recv` returns the frames still in the ring, then `Ok(None)`, and a
//! `send` waiting for room fails with [`LinkError::Closed`]. `close` shuts
//! down the handshake socket's sending half, which the peer's `recv` sees
//! the same way.

mod os;
mod region;

use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

use crate::unix::{HANDSHAKE_TIMEOUT, Shaken, handshake_connecting, listen_authenticated};
use crate::{
    Admission, AdmitAll, Connection, DEFAULT_MAX_FRAME_SIZE, Link, LinkAddr, LinkError,
    LinkProperties, Listener, PeerId, PeerKey, SharedAdmission,
};
use region::{Consumer, FRAME_HEADER, MAX_RING, MIN_RING, Pop, Producer};

/// The handshake header of the shared-memory link.
const HEADER: [u8; 4] = *b"NXS1";
/// The first byte of the message that carries the region.
const REGION_MESSAGE: u8 = b'M';
/// The connecting side's answer once it has mapped the region.
const READY: u8 = b'R';
/// How long `send` and `recv` poll the ring before they sleep on a socket.
const SPIN: Duration = Duration::from_micros(50);
/// Ring checks between two looks at the clock and two yields to the
/// executor while polling.
const SPIN_BURST: u32 = 128;

/// The shared-memory link driver. Same node only, authenticated, not
/// encrypted.
///
/// A connection maps one region shared by the two processes, with a ring
/// per direction. Each side's `max_frame_size` is bounded by the capacity
/// of the ring it sends on, less the 4-byte length.
pub struct ShmLink {
    key: Arc<PeerKey>,
    admission: SharedAdmission,
    max_frame_size: usize,
    ring_size: usize,
}

impl std::fmt::Debug for ShmLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmLink")
            .field("peer", &self.key.peer_id())
            .field("max_frame_size", &self.max_frame_size())
            .field("ring_size", &self.ring_size)
            .finish_non_exhaustive()
    }
}

impl ShmLink {
    /// The default capacity of the ring each side sends on: 2 MiB, room for
    /// two frames of [`DEFAULT_MAX_FRAME_SIZE`].
    pub const DEFAULT_RING_SIZE: usize = 2 << 20;

    /// A shared-memory driver that authenticates as `key`, admits every
    /// authenticated peer, sends on a ring of [`ShmLink::DEFAULT_RING_SIZE`] bytes
    /// and carries frames up to [`DEFAULT_MAX_FRAME_SIZE`].
    pub fn new(key: Arc<PeerKey>) -> Self {
        ShmLink {
            key,
            admission: Arc::new(AdmitAll),
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            ring_size: Self::DEFAULT_RING_SIZE,
        }
    }

    /// Replaces the admission hook (by default, [`AdmitAll`]).
    pub fn with_admission(mut self, admission: impl Admission) -> Self {
        self.admission = Arc::new(admission);
        self
    }

    /// Sets the largest frame this side sends or accepts. The ring this
    /// side sends on bounds it: see [`ShmLink::with_ring_size`].
    pub fn with_max_frame_size(mut self, max_frame_size: usize) -> Self {
        self.max_frame_size = max_frame_size;
        self
    }

    /// Sets the capacity of the ring this side sends on, rounded up to a
    /// power of two between 4 KiB and 1 GiB. The largest frame is then at
    /// most the capacity less 4 bytes.
    pub fn with_ring_size(mut self, ring_size: usize) -> Self {
        self.ring_size = ring_size.clamp(MIN_RING, MAX_RING).next_power_of_two();
        self
    }

    /// The largest frame, as set and as bounded by the ring.
    fn max_frame_size(&self) -> usize {
        self.max_frame_size.min(self.ring_size - FRAME_HEADER)
    }

    fn path_of<'a>(&self, addr: &'a LinkAddr) -> Result<&'a Path, LinkError> {
        match addr {
            LinkAddr::Shm { path } => Ok(path),
            other => Err(LinkError::WrongScheme {
                driver: "shm",
                addr: other.clone(),
            }),
        }
    }
}

#[async_trait]
impl Link for ShmLink {
    fn scheme(&self) -> &'static str {
        "shm"
    }

    fn properties(&self) -> LinkProperties {
        LinkProperties {
            reliable: true,
            ordered: true,
            encrypted: false,
            authenticated: true,
            max_frame_size: self.max_frame_size(),
            same_node_only: true,
        }
    }

    async fn listen(&self, addr: &LinkAddr) -> Result<Box<dyn Listener>, LinkError> {
        let path = self.path_of(addr)?.to_path_buf();
        let (ring_size, max_frame_size) = (self.ring_size, self.max_frame_size());
        listen_authenticated(
            LinkAddr::shm(path.clone()),
            path,
            HEADER,
            self.key.clone(),
            self.admission.clone(),
            move |stream, shaken| async move {
                let conn: Box<dyn Connection> =
                    Box::new(setup_accepting(stream, shaken, ring_size, max_frame_size).await?);
                Ok(conn)
            },
        )
    }

    async fn connect(
        &self,
        addr: &LinkAddr,
        expected_peer: Option<PeerId>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        let path = self.path_of(addr)?;
        let attempt = async {
            let mut stream = UnixStream::connect(path).await?;
            let shaken = handshake_connecting(
                &mut stream,
                HEADER,
                &self.key,
                expected_peer,
                &*self.admission,
            )
            .await?;
            setup_connecting(stream, shaken, self.ring_size, self.max_frame_size()).await
        };
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
            Ok(result) => Ok(Box::new(result?)),
            Err(_) => Err(LinkError::Handshake("timed out".into())),
        }
    }
}

/// The accepting side's setup, after `handshake_accepting`.
async fn setup_accepting(
    mut stream: UnixStream,
    shaken: Shaken,
    ring_size: usize,
    max_frame_size: usize,
) -> Result<ShmConnection, LinkError> {
    let theirs = stream.read_u32().await?;
    if !region::valid_capacity(theirs as usize) {
        return Err(LinkError::Handshake("bad ring size from the peer".into()));
    }
    let capacities = [ring_size as u32, theirs];
    let file = os::anonymous_file(region::region_len(capacities))?;
    let (producer, consumer) = region::create(&file, capacities)?;
    let (space_bell, their_space_bell) = std::os::unix::net::UnixStream::pair()?;

    let mut message = vec![REGION_MESSAGE];
    message.extend_from_slice(&capacities[0].to_be_bytes());
    message.extend_from_slice(&capacities[1].to_be_bytes());
    os::send_fds(
        &mut stream,
        &message,
        &[file.as_fd(), their_space_bell.as_fd()],
    )
    .await?;
    // Keep our copy of the peer's end until the peer has it: a socket that
    // is only referenced from inside a message in flight can be flushed by
    // the kernel's collector of unreachable descriptors.
    if stream.read_u8().await? != READY {
        return Err(LinkError::Handshake("bad ready byte".into()));
    }
    // Now the peer alone holds its end, so its death closes it.
    drop((file, their_space_bell));
    ShmConnection::new(
        shaken,
        producer,
        consumer,
        stream,
        space_bell,
        max_frame_size,
    )
}

/// The connecting side's setup, after `handshake_connecting`.
async fn setup_connecting(
    mut stream: UnixStream,
    shaken: Shaken,
    ring_size: usize,
    max_frame_size: usize,
) -> Result<ShmConnection, LinkError> {
    stream.write_u32(ring_size as u32).await?;
    let mut message = [0u8; 9];
    let mut fds = os::recv_fds(&mut stream, &mut message, 2).await?;
    let bad = |reason: &str| LinkError::Handshake(reason.into());
    if message[0] != REGION_MESSAGE {
        return Err(bad("bad region message"));
    }
    let capacities = [
        u32::from_be_bytes(message[1..5].try_into().expect("4 bytes")),
        u32::from_be_bytes(message[5..9].try_into().expect("4 bytes")),
    ];
    if !region::valid_capacity(capacities[0] as usize) || capacities[1] as usize != ring_size {
        return Err(bad("bad ring sizes from the peer"));
    }
    let space_bell = std::os::unix::net::UnixStream::from(fds.pop().expect("two descriptors"));
    let file = fds.pop().expect("two descriptors");
    os::check_file(&file, region::region_len(capacities))?;
    let (producer, consumer) = region::open(&file, capacities)?;
    stream.write_u8(READY).await?;
    ShmConnection::new(
        shaken,
        producer,
        consumer,
        stream,
        space_bell,
        max_frame_size,
    )
}

/// The sending half: the ring this side produces into.
struct Sending {
    producer: Producer,
    closed: bool,
}

/// The receiving half: the ring this side consumes from.
struct Receiving {
    consumer: Consumer,
    peer_closed: bool,
}

/// An authenticated shared-memory connection.
struct ShmConnection {
    shaken: Shaken,
    max_frame_size: usize,
    sending: Mutex<Sending>,
    receiving: Mutex<Receiving>,
    /// The handshake socket: this side writes a byte when the peer sleeps
    /// waiting for a frame, and `recv` sleeps reading it.
    frame_bell: UnixStream,
    /// One end of the socket pair: this side writes a byte when the peer
    /// sleeps waiting for room, and `send` sleeps reading it.
    space_bell: UnixStream,
}

impl ShmConnection {
    fn new(
        shaken: Shaken,
        producer: Producer,
        consumer: Consumer,
        frame_bell: UnixStream,
        space_bell: std::os::unix::net::UnixStream,
        max_frame_size: usize,
    ) -> Result<Self, LinkError> {
        debug_assert!(max_frame_size + FRAME_HEADER <= producer.capacity());
        space_bell.set_nonblocking(true)?;
        Ok(ShmConnection {
            shaken,
            max_frame_size,
            sending: Mutex::new(Sending {
                producer,
                closed: false,
            }),
            receiving: Mutex::new(Receiving {
                consumer,
                peer_closed: false,
            }),
            frame_bell,
            space_bell: UnixStream::from_std(space_bell)?,
        })
    }
}

#[async_trait]
impl Connection for ShmConnection {
    fn peer_id(&self) -> PeerId {
        self.shaken.peer
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        if frame.len() > self.max_frame_size {
            return Err(LinkError::FrameTooLarge {
                size: frame.len(),
                max: self.max_frame_size,
            });
        }
        let mut sending = self.sending.lock().await;
        if sending.closed {
            return Err(LinkError::Closed);
        }
        let producer = &mut sending.producer;
        while !producer.try_push(&frame)? {
            if spin(|| producer.has_room(frame.len()).unwrap_or(true)).await {
                continue;
            }
            producer.announce_waiting();
            if producer.has_room(frame.len())? {
                continue;
            }
            if !wait_for_bell(&self.space_bell).await? {
                return Err(LinkError::Closed);
            }
        }
        if producer.take_consumer_waiting() {
            ring_bell(&self.frame_bell)?;
        }
        Ok(())
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let mut receiving = self.receiving.lock().await;
        let Receiving {
            consumer,
            peer_closed,
        } = &mut *receiving;
        loop {
            match consumer.try_pop(self.max_frame_size)? {
                Pop::Frame(frame) => {
                    if consumer.take_producer_waiting() {
                        // The frame is ours either way; a peer that is gone
                        // shows up on the next `recv`.
                        let _ = ring_bell(&self.space_bell);
                    }
                    return Ok(Some(frame));
                }
                Pop::TooLarge => {
                    return Err(LinkError::OversizedFrameReceived {
                        max: self.max_frame_size,
                    });
                }
                Pop::Empty => {}
            }
            if *peer_closed {
                return Ok(None);
            }
            if spin(|| !consumer.is_empty()).await {
                continue;
            }
            consumer.announce_waiting();
            if !consumer.is_empty() {
                continue;
            }
            if !wait_for_bell(&self.frame_bell).await? {
                // Frames written before the peer closed are in the ring:
                // the loop returns them before `Ok(None)`.
                *peer_closed = true;
            }
        }
    }

    async fn close(&self) {
        let mut sending = self.sending.lock().await;
        if !sending.closed {
            sending.closed = true;
            let _ = rustix::net::shutdown(&self.frame_bell, rustix::net::Shutdown::Write);
        }
    }

    /// A send that waits for room sleeps on the space bell: shut down, it
    /// reads the end and fails. The peer reads the end on the frame bell.
    fn abort(&self) {
        let _ = rustix::net::shutdown(&self.space_bell, rustix::net::Shutdown::Both);
        let _ = rustix::net::shutdown(&self.frame_bell, rustix::net::Shutdown::Both);
    }

    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok(self.shaken.export(label))
    }
}

/// Polls `ready` for up to [`SPIN`], yielding to the executor between
/// bursts. Returns whether it became true.
async fn spin(mut ready: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        for _ in 0..SPIN_BURST {
            if ready() {
                return true;
            }
            std::hint::spin_loop();
        }
        if start.elapsed() >= SPIN {
            return false;
        }
        tokio::task::yield_now().await;
    }
}

/// Wakes the peer: writes one byte, unless bytes are already waiting.
///
/// The byte is written straight to the socket, which is non-blocking. The
/// executor's `try_write` is not used: it writes only once the executor has
/// seen the socket become writable, and fails without writing before that,
/// as it does for a socket registered moments ago.
fn ring_bell(bell: &UnixStream) -> Result<(), LinkError> {
    match rustix::io::write(bell, &[1]).map_err(std::io::Error::from) {
        Ok(_) => Ok(()),
        // The socket's buffer is full of unread bytes: the peer wakes anyway.
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
        Err(e) if peer_gone(&e) => Err(LinkError::Closed),
        Err(e) => Err(e.into()),
    }
}

/// Sleeps until a byte arrives on `bell`, and reads all that are waiting.
/// Returns `false` once the peer has closed its end.
async fn wait_for_bell(bell: &UnixStream) -> Result<bool, LinkError> {
    let mut bytes = [0u8; 64];
    loop {
        bell.readable().await?;
        match bell.try_read(&mut bytes) {
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) if peer_gone(&e) => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
}

/// Whether a socket error means the peer's end is closed. Linux reports a
/// reset when the peer closed with bytes it had not read.
fn peer_gone(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionReset, NotConnected};
    matches!(e.kind(), BrokenPipe | ConnectionReset | NotConnected)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    /// A bell rung as soon as it is registered with the executor, before
    /// the executor has looked at the socket, still wakes the peer.
    #[tokio::test(flavor = "current_thread")]
    async fn a_new_bell_rings() {
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        theirs.set_nonblocking(true).unwrap();
        let ours = UnixStream::from_std(ours).unwrap();
        ring_bell(&ours).unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(theirs.read(&mut byte).unwrap(), 1, "the peer was not woken");
    }
}
