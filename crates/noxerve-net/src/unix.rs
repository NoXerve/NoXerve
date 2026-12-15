//! The Unix-socket link driver, between workers on the same node.
//!
//! # Authentication
//!
//! The socket itself proves nothing about who is on the other end, so both
//! sides prove their peer keys with a signed challenge before any frame:
//!
//! 1. The connecting side sends the header `NXU1`, its public key and a
//!    fresh 32-byte random challenge.
//! 2. The accepting side answers with the header, its public key, its own
//!    challenge, and its signature over both challenges and both keys.
//! 3. The connecting side checks that signature and the expected peer ID,
//!    then sends its own signature.
//! 4. The accepting side checks it, asks the admission hook, and sends one
//!    status byte: admitted or not.
//!
//! Each signature covers a label naming the signer's role, so one side's
//! signature can never be replayed as the other's, and the fresh challenges
//! keep an old handshake from being replayed.
//!
//! The link does not encrypt. It relies on the operating system: only
//! processes on the node can reach the socket, and the socket's directory
//! should be readable by the worker's account only. A process that can
//! bind the socket path could relay a handshake; that is a process on the
//! node, which the threat model trusts (see `docs/security.md`).
//!
//! # Frames
//!
//! After the handshake, each frame is a 4-byte big-endian length and the
//! frame's bytes, as on the QUIC link.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::frame::Framed;
use crate::{
    Admission, AdmitAll, Connection, DEFAULT_MAX_FRAME_SIZE, Link, LinkAddr, LinkError,
    LinkProperties, Listener, PeerId, PeerKey, SharedAdmission,
};

const HEADER: [u8; 4] = *b"NXU1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const LABEL_ACCEPTING: &[u8] = b"noxerve unix link v1: accepting side";
const LABEL_CONNECTING: &[u8] = b"noxerve unix link v1: connecting side";
const ADMITTED: u8 = 0;
const NOT_ADMITTED: u8 = 1;

/// The Unix-socket link driver. Same node only, authenticated, not
/// encrypted.
pub struct UnixLink {
    key: Arc<PeerKey>,
    admission: SharedAdmission,
    max_frame_size: usize,
}

impl std::fmt::Debug for UnixLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnixLink")
            .field("peer", &self.key.peer_id())
            .field("max_frame_size", &self.max_frame_size)
            .finish_non_exhaustive()
    }
}

impl UnixLink {
    /// A Unix-socket driver that authenticates as `key`, admits every
    /// authenticated peer and carries frames up to
    /// [`DEFAULT_MAX_FRAME_SIZE`].
    pub fn new(key: Arc<PeerKey>) -> Self {
        UnixLink {
            key,
            admission: Arc::new(AdmitAll),
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
        }
    }

    /// Replaces the admission hook (by default, [`AdmitAll`]).
    pub fn with_admission(mut self, admission: impl Admission) -> Self {
        self.admission = Arc::new(admission);
        self
    }

    /// Sets the largest frame this side sends or accepts.
    pub fn with_max_frame_size(mut self, max_frame_size: usize) -> Self {
        self.max_frame_size = max_frame_size;
        self
    }

    fn path_of<'a>(&self, addr: &'a LinkAddr) -> Result<&'a Path, LinkError> {
        match addr {
            LinkAddr::Unix { path } => Ok(path),
            other => Err(LinkError::WrongScheme {
                driver: "unix",
                addr: other.clone(),
            }),
        }
    }
}

#[async_trait]
impl Link for UnixLink {
    fn scheme(&self) -> &'static str {
        "unix"
    }

    fn properties(&self) -> LinkProperties {
        LinkProperties {
            reliable: true,
            ordered: true,
            encrypted: false,
            authenticated: true,
            max_frame_size: self.max_frame_size,
            same_node_only: true,
        }
    }

    async fn listen(&self, addr: &LinkAddr) -> Result<Box<dyn Listener>, LinkError> {
        let path = self.path_of(addr)?.to_path_buf();
        let listener = UnixListener::bind(&path)?;
        let (tx, rx) = mpsc::channel(16);
        let task = tokio::spawn(accept_loop(
            listener,
            tx,
            self.key.clone(),
            self.admission.clone(),
            self.max_frame_size,
        ));
        Ok(Box::new(UnixLinkListener {
            path,
            incoming: tokio::sync::Mutex::new(rx),
            task,
        }))
    }

    async fn connect(
        &self,
        addr: &LinkAddr,
        expected_peer: Option<PeerId>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        let path = self.path_of(addr)?;
        let stream = UnixStream::connect(path).await?;
        let attempt = handshake_connecting(
            stream,
            &self.key,
            expected_peer,
            &*self.admission,
            self.max_frame_size,
        );
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
            Ok(result) => Ok(Box::new(result?)),
            Err(_) => Err(LinkError::Handshake("timed out".into())),
        }
    }
}

async fn accept_loop(
    listener: UnixListener,
    tx: mpsc::Sender<Box<dyn Connection>>,
    key: Arc<PeerKey>,
    admission: SharedAdmission,
    max_frame_size: usize,
) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // Out of file descriptors and the like: back off and retry.
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let (tx, key, admission) = (tx.clone(), key.clone(), admission.clone());
        tokio::spawn(async move {
            let attempt = handshake_accepting(stream, &key, &*admission, max_frame_size);
            // A failed or slow handshake only drops that one connection.
            if let Ok(Ok(conn)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
                let _ = tx.send(Box::new(conn)).await;
            }
        });
    }
}

fn challenge() -> Result<[u8; 32], LinkError> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| LinkError::Handshake("random source failed".into()))?;
    Ok(bytes)
}

/// What a side signs: its role, both challenges and both keys, its own first.
fn transcript(
    label: &[u8],
    own_challenge: &[u8; 32],
    other_challenge: &[u8; 32],
    own_key: &[u8; 32],
    other_key: &[u8; 32],
) -> Vec<u8> {
    [label, own_challenge, other_challenge, own_key, other_key].concat()
}

/// The first message of each side: header, public key, challenge.
async fn read_hello(stream: &mut UnixStream) -> Result<([u8; 32], [u8; 32]), LinkError> {
    let mut hello = [0u8; 4 + 32 + 32];
    stream.read_exact(&mut hello).await?;
    if hello[..4] != HEADER {
        return Err(LinkError::Handshake("bad header".into()));
    }
    let key = hello[4..36].try_into().expect("32 bytes");
    let challenge = hello[36..].try_into().expect("32 bytes");
    Ok((key, challenge))
}

fn hello(key: &[u8; 32], challenge: &[u8; 32]) -> Vec<u8> {
    [&HEADER[..], key, challenge].concat()
}

async fn handshake_connecting(
    mut stream: UnixStream,
    key: &PeerKey,
    expected: Option<PeerId>,
    admission: &dyn Admission,
    max_frame_size: usize,
) -> Result<UnixConnection, LinkError> {
    let own_key = key.public_key();
    let own_challenge = challenge()?;
    stream.write_all(&hello(&own_key, &own_challenge)).await?;

    let (their_key, their_challenge) = read_hello(&mut stream).await?;
    let mut their_signature = [0u8; 64];
    stream.read_exact(&mut their_signature).await?;
    let signed = transcript(
        LABEL_ACCEPTING,
        &their_challenge,
        &own_challenge,
        &their_key,
        &own_key,
    );
    if !crate::peer::verify(&their_key, &signed, &their_signature) {
        return Err(LinkError::Handshake("bad signature from the peer".into()));
    }
    let peer = PeerId::from_public_key(&their_key);
    if let Some(expected) = expected
        && expected != peer
    {
        return Err(LinkError::PeerMismatch {
            expected,
            actual: peer,
        });
    }
    if !admission.admit(&peer) {
        return Err(LinkError::NotAdmitted(peer));
    }

    let signature = key.sign(&transcript(
        LABEL_CONNECTING,
        &own_challenge,
        &their_challenge,
        &own_key,
        &their_key,
    ));
    stream.write_all(&signature).await?;
    match stream.read_u8().await? {
        ADMITTED => Ok(UnixConnection::new(stream, peer, max_frame_size)),
        NOT_ADMITTED => Err(LinkError::NotAdmitted(key.peer_id())),
        _ => Err(LinkError::Handshake("bad status byte".into())),
    }
}

async fn handshake_accepting(
    mut stream: UnixStream,
    key: &PeerKey,
    admission: &dyn Admission,
    max_frame_size: usize,
) -> Result<UnixConnection, LinkError> {
    let own_key = key.public_key();
    let own_challenge = challenge()?;
    let (their_key, their_challenge) = read_hello(&mut stream).await?;

    let signature = key.sign(&transcript(
        LABEL_ACCEPTING,
        &own_challenge,
        &their_challenge,
        &own_key,
        &their_key,
    ));
    let mut reply = hello(&own_key, &own_challenge);
    reply.extend_from_slice(&signature);
    stream.write_all(&reply).await?;

    let mut their_signature = [0u8; 64];
    stream.read_exact(&mut their_signature).await?;
    let signed = transcript(
        LABEL_CONNECTING,
        &their_challenge,
        &own_challenge,
        &their_key,
        &own_key,
    );
    if !crate::peer::verify(&their_key, &signed, &their_signature) {
        return Err(LinkError::Handshake("bad signature from the peer".into()));
    }
    let peer = PeerId::from_public_key(&their_key);
    if !admission.admit(&peer) {
        stream.write_u8(NOT_ADMITTED).await?;
        return Err(LinkError::NotAdmitted(peer));
    }
    stream.write_u8(ADMITTED).await?;
    Ok(UnixConnection::new(stream, peer, max_frame_size))
}

/// A listening Unix socket. Dropping it removes the socket file.
struct UnixLinkListener {
    path: PathBuf,
    incoming: tokio::sync::Mutex<mpsc::Receiver<Box<dyn Connection>>>,
    task: JoinHandle<()>,
}

#[async_trait]
impl Listener for UnixLinkListener {
    fn local_addr(&self) -> LinkAddr {
        LinkAddr::unix(self.path.clone())
    }

    async fn accept(&self) -> Result<Box<dyn Connection>, LinkError> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .ok_or(LinkError::Closed)
    }
}

impl Drop for UnixLinkListener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// An authenticated Unix-socket connection.
struct UnixConnection {
    peer: PeerId,
    framed: Framed<OwnedReadHalf, OwnedWriteHalf>,
}

impl UnixConnection {
    fn new(stream: UnixStream, peer: PeerId, max_frame_size: usize) -> Self {
        let (read, write) = stream.into_split();
        UnixConnection {
            peer,
            framed: Framed::new(read, write, max_frame_size),
        }
    }
}

#[async_trait]
impl Connection for UnixConnection {
    fn peer_id(&self) -> PeerId {
        self.peer
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        self.framed.send(frame).await
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        self.framed.recv().await
    }

    async fn close(&self) {
        let _ = self.framed.shutdown().await;
    }
}
