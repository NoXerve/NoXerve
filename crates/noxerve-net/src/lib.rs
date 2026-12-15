//! Peer-to-peer transport between NoXerve runtimes.
//!
//! **Status: interface only.** The plan (see `docs/security.md` and
//! `docs/architecture.md`):
//!
//! * One authenticated, encrypted connection per pair of runtimes:
//!   QUIC with mutual TLS 1.3 (quinn + rustls). This replaces the Node.js
//!   prototype's homemade RSA-2048 + AES-256-CBC scheme, which had no forward
//!   secrecy and no authenticated encryption.
//! * Many logical streams multiplexed on that connection (worker sockets,
//!   scope broadcasts, group traffic, NoxDataType calls). The prototype opened a
//!   fresh tunnel and handshake for every socket.
//! * Same-machine traffic never touches the network.

#![forbid(unsafe_code)]

use noxerve_placement::WorkerId;

/// Identifies a runtime (one per machine). Derived from its public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeId(pub [u8; 32]);

/// Where a runtime can be reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// QUIC over UDP.
    Quic(std::net::SocketAddr),
    /// The local runtime (in-process delivery).
    Local,
}

/// What a runtime announces about itself to its peers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    /// The runtime.
    pub runtime: RuntimeId,
    /// How to reach it.
    pub addresses: Vec<Address>,
    /// The workers it currently hosts.
    pub workers: Vec<WorkerId>,
}

/// A logical, ordered, reliable message stream to a peer runtime.
pub trait Stream: Send {
    /// Sends one message.
    fn send(&mut self, message: &[u8]) -> std::io::Result<()>;
    /// Receives one message, or `None` when the stream is closed.
    fn recv(&mut self) -> std::io::Result<Option<Vec<u8>>>;
}

/// A connection to one peer runtime, carrying many streams.
pub trait Connection: Send + Sync {
    /// The peer's identity, as authenticated by the handshake.
    fn peer(&self) -> RuntimeId;
    /// Opens a new logical stream.
    fn open_stream(&self) -> std::io::Result<Box<dyn Stream>>;
}

/// Something that can connect to peer runtimes.
pub trait Transport: Send + Sync {
    /// Connects (or reuses the existing connection) to a peer.
    fn connect(&self, peer: &PeerInfo) -> std::io::Result<std::sync::Arc<dyn Connection>>;
}
