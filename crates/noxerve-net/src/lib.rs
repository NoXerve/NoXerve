//! Links between NoXerve workers and clients: how one sends a frame to another.
//!
//! The runtime library assumes only one thing about the network: it can send
//! a bounded byte frame to a neighbour and receive frames back. Every way of
//! doing that is a **link driver**, which implements [`Link`] and declares
//! what it provides in [`LinkProperties`]. See `docs/platform.md`.
//!
//! Every connection is authenticated: whichever driver carries it,
//! [`Connection::peer_id`] is the [`PeerId`] the other side proved it holds
//! the peer key for.
//!
//! Drivers in this crate:
//!
//! | Driver | Address | Properties |
//! |---|---|---|
//! | [`QuicLink`] | `quic://host:port` | reliable, ordered, encrypted, authenticated (mutual TLS 1.3) |
//! | [`UnixLink`] (Unix only) | `unix:///path` | reliable, ordered, authenticated (signed challenge), same node only |
//! | [`ShmLink`] (Unix only) | `shm:///path` | reliable, ordered, authenticated (signed challenge), same node only; frames go through memory shared by the two processes |
//!
//! A frame is one message of at most [`LinkProperties::max_frame_size`]
//! bytes. A connection delivers frames whole, in order, or not at all.
//!
//! Two workers that cannot open a link to each other talk through a member
//! that links to both: a **relayed link**. The bytes the member passes on
//! are a [`Carrier`]; [`RelaySession`] runs TLS 1.3 between the two ends
//! over it and gives a [`Connection`] like any other, which the member in
//! between can neither read nor change.

// Only the shared-memory region (`shm::region`), the Windows access lists
// of private directories (`private::windows`) and the Windows job object
// that limits a process's memory (`job`) allow `unsafe` code.
#![deny(unsafe_code)]

mod addr;
mod frame;
#[cfg(windows)]
#[allow(unsafe_code)]
mod job;
mod peer;
mod private;
mod quic;
mod relay;
#[cfg(unix)]
mod shm;
#[cfg(unix)]
mod unix;

/// The handshakes of the Unix-socket link over any byte stream, for the
/// fuzz targets in `fuzz/`. Not part of the API.
#[cfg(all(unix, feature = "fuzzing"))]
#[doc(hidden)]
pub mod fuzzing {
    use tokio::io::{AsyncRead, AsyncWrite};

    use crate::{Admission, LinkError, PeerId, PeerKey};

    /// The connecting side of the Unix-socket handshake (section 4.3).
    pub async fn unix_connecting<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
        key: &PeerKey,
        expected: Option<PeerId>,
        admission: &dyn Admission,
    ) -> Result<PeerId, LinkError> {
        crate::unix::handshake_connecting(stream, *b"NXU1", key, expected, admission)
            .await
            .map(|shaken| shaken.peer)
    }

    /// The accepting side of the Unix-socket handshake (section 4.3).
    pub async fn unix_accepting<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
        key: &PeerKey,
        admission: &dyn Admission,
    ) -> Result<PeerId, LinkError> {
        crate::unix::handshake_accepting(stream, *b"NXU1", key, admission)
            .await
            .map(|shaken| shaken.peer)
    }
}

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

pub use addr::LinkAddr;
#[cfg(windows)]
pub use job::ProcessJob;
pub use peer::{KeyError, PeerId, PeerKey};
pub use private::create_private_dir;
pub use quic::QuicLink;
pub use relay::{Carrier, MAX_CHUNK, RELAY_ALPN, RELAY_HEADER, RelaySession};
#[cfg(unix)]
pub use shm::ShmLink;
#[cfg(unix)]
pub use unix::UnixLink;

/// The default largest frame a driver accepts: 1 MiB.
pub const DEFAULT_MAX_FRAME_SIZE: usize = 1 << 20;

/// What a link driver provides. The runtime library adds only what is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkProperties {
    /// Frames are not lost while the connection is up.
    pub reliable: bool,
    /// Frames arrive in the order they were sent.
    pub ordered: bool,
    /// Frames are encrypted and integrity-protected end to end.
    pub encrypted: bool,
    /// [`Connection::peer_id`] is authenticated: the peer proved it holds
    /// the peer key behind that ID.
    pub authenticated: bool,
    /// The largest frame, in bytes, the driver sends or accepts.
    pub max_frame_size: usize,
    /// The link only reaches workers on the same node.
    pub same_node_only: bool,
}

/// Decides which authenticated peers may hold a connection.
///
/// Every driver calls the hook once per connection, in either direction,
/// right after the peer's ID is authenticated and before the connection is
/// handed out. This is where admission control (an admission credential, or
/// the current membership view) plugs in. Until that exists, use
/// [`AdmitAll`].
pub trait Admission: Send + Sync + 'static {
    /// Whether `peer` may hold a connection with this worker.
    fn admit(&self, peer: &PeerId) -> bool;
}

/// Admits every authenticated peer.
#[derive(Clone, Copy, Debug, Default)]
pub struct AdmitAll;

impl Admission for AdmitAll {
    fn admit(&self, _peer: &PeerId) -> bool {
        true
    }
}

impl<F> Admission for F
where
    F: Fn(&PeerId) -> bool + Send + Sync + 'static,
{
    fn admit(&self, peer: &PeerId) -> bool {
        self(peer)
    }
}

/// A link driver: opens connections of one kind, such as QUIC.
#[async_trait]
pub trait Link: Send + Sync {
    /// The address scheme this driver handles, such as `"quic"`.
    fn scheme(&self) -> &'static str;

    /// What the driver provides.
    fn properties(&self) -> LinkProperties;

    /// Starts listening on `addr`.
    async fn listen(&self, addr: &LinkAddr) -> Result<Box<dyn Listener>, LinkError>;

    /// Connects to the worker at `addr`.
    ///
    /// With `expected_peer`, the connection fails with
    /// [`LinkError::PeerMismatch`] unless the other side proves it holds the
    /// peer key behind that ID. Without it, any authenticated peer that the
    /// admission hook accepts will do.
    async fn connect(
        &self,
        addr: &LinkAddr,
        expected_peer: Option<PeerId>,
    ) -> Result<Box<dyn Connection>, LinkError>;
}

/// Accepts incoming connections on one address.
///
/// Handshakes run in the background, so a slow or failing peer never holds
/// up the others. Dropping the listener stops accepting; connections already
/// accepted stay open.
#[async_trait]
pub trait Listener: Send + Sync {
    /// The address actually listened on (with port 0 resolved).
    fn local_addr(&self) -> LinkAddr;

    /// Waits for the next authenticated, admitted connection.
    async fn accept(&self) -> Result<Box<dyn Connection>, LinkError>;

    /// Stops listening, closes the connections accepted here, and returns
    /// once the address is free for another listener. By then the driver's
    /// own socket is closed, once the connections on it have ended as their
    /// protocol has them end, not after a wait of its own, and also if a
    /// handle of one of them is still held. Such a connection sends and
    /// receives nothing more. Dropping a listener stops it too, but leaves
    /// the connections open, and the address taken while they are.
    /// The QUIC driver dials from sockets of one family each, so none of
    /// its own sockets takes the port meanwhile. On macOS, a socket bound
    /// to `[::]` for both families can be given a port that a socket on an
    /// IPv4 address holds, and keep it after that socket is closed.
    async fn release(self: Box<Self>) {}
}

/// An authenticated connection to one peer, carrying frames both ways.
///
/// Methods take `&self`, so one task can send while another receives.
/// After an error other than [`LinkError::FrameTooLarge`] from `send`, the
/// connection is broken and should be dropped.
#[async_trait]
pub trait Connection: Send + Sync {
    /// The peer's ID, as authenticated by the handshake.
    fn peer_id(&self) -> PeerId;

    /// Sends one frame. Fails with [`LinkError::FrameTooLarge`], sending
    /// nothing, if the frame is larger than the link's `max_frame_size`.
    async fn send(&self, frame: Bytes) -> Result<(), LinkError>;

    /// Receives the next frame, or `Ok(None)` once the peer has closed the
    /// connection. Cancel-safe: a frame is never half read.
    async fn recv(&self) -> Result<Option<Bytes>, LinkError>;

    /// Closes the connection once the peer has every frame already sent
    /// (on QUIC, once it acknowledged them), then the peer's `recv` returns
    /// `Ok(None)`. Sending after `close` fails. It waits as long as that
    /// takes, also for a peer that stopped: a caller that cannot wait
    /// races it with an event of its own, and calls
    /// [`abort`](Self::abort) on that event.
    async fn close(&self);

    /// Ends the connection at once, without waiting for the peer: a send
    /// that waits for room fails, frames the peer has not taken yet may be
    /// lost, and both ends' `recv` end. For a link with nothing left to
    /// deliver, and for a peer that takes no frame, where
    /// [`close`](Self::close) would wait.
    fn abort(&self);

    /// 32 bytes of this connection, from its handshake and `label`: on the
    /// QUIC and relayed links the TLS exporter (RFC 8446, section 7.5, with
    /// an empty context), which only the two ends can derive; on the
    /// Unix-socket and shared-memory links a hash of the handshake's fresh
    /// challenges and keys, which is new for every connection but which a
    /// process that reads the traffic can derive as well (docs/protocol.md,
    /// sections 4.2.3, 4.3.6 and 4.4.2). A value bound to it is good for
    /// this connection only.
    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError>;

    /// The operating-system identity of the process at the other end, as
    /// the kernel reported it when the connection was set up: only on links
    /// within one node that can ask the kernel (the Unix-socket link on
    /// Linux, macOS and the BSDs). `None` on every other link.
    fn local_peer(&self) -> Option<LocalPeer> {
        None
    }
}

/// Who the process at the other end of a connection within one node is,
/// according to the kernel: never from anything the process sent.
///
/// On Linux it comes from `SO_PEERCRED`, on macOS from `getpeereid` and
/// `LOCAL_PEEREPID`, read when the connection was set up. The user and group
/// are the effective ones of the process that opened the connection. A
/// process id names a process only while it runs: after it exits, the
/// system may give the same id to another process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LocalPeer {
    /// The effective user id.
    pub uid: u32,
    /// The effective group id.
    pub gid: u32,
    /// The process id, where the system reports one.
    pub pid: Option<i32>,
}

/// What can go wrong on a link.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LinkError {
    /// An operating-system or socket error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The address could not be parsed.
    #[error("invalid link address {addr:?}: {reason}")]
    InvalidAddr {
        /// The address as given.
        addr: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The address belongs to another driver.
    #[error("the {driver} driver cannot use address {addr}")]
    WrongScheme {
        /// The driver asked.
        driver: &'static str,
        /// The address given.
        addr: LinkAddr,
    },
    /// The peer authenticated, but with another peer ID than expected.
    #[error("expected peer {expected}, but the peer is {actual}")]
    PeerMismatch {
        /// The peer ID the caller asked for.
        expected: PeerId,
        /// The peer ID the other side proved.
        actual: PeerId,
    },
    /// The admission hook refused the peer (on either side).
    #[error("peer {0} is not admitted")]
    NotAdmitted(PeerId),
    /// A frame to send is larger than the link allows. Nothing was sent.
    #[error("frame of {size} bytes exceeds the maximum of {max}")]
    FrameTooLarge {
        /// The frame's size.
        size: usize,
        /// The link's `max_frame_size`.
        max: usize,
    },
    /// The peer announced a frame larger than the link allows.
    #[error("the peer sent a frame larger than the maximum of {max} bytes")]
    OversizedFrameReceived {
        /// The link's `max_frame_size`.
        max: usize,
    },
    /// The handshake failed: bad certificate, bad signature, protocol error
    /// or timeout.
    #[error("handshake failed: {0}")]
    Handshake(String),
    /// The connection or listener is closed.
    #[error("closed")]
    Closed,
}

/// A shared, type-erased admission hook.
pub(crate) type SharedAdmission = Arc<dyn Admission>;
