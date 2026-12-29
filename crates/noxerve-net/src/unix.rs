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
//! keep an old handshake from being replayed. Both sides check signatures
//! by the strict rules of the protocol (section 2.1), which refuse a public
//! key of small order: no one holds such a key, yet the plain check of
//! RFC 8032 accepts a forged signature by it for about one message in four.
//!
//! The shared-memory driver runs the same handshake, with its own header,
//! before it sets up its memory region (see `shm`).
//!
//! The link does not encrypt. It relies on the operating system: only
//! processes on the node can reach the socket, and only the worker's
//! account can connect to it: the socket file has mode `0600` before the
//! socket listens. Its directory should be the account's alone too. A
//! process that can bind the socket path could relay a handshake; that is
//! a process on the node, which the threat model trusts (see
//! `docs/security.md`).
//!
//! # Frames
//!
//! After the handshake, each frame is a 4-byte big-endian length and the
//! frame's bytes, as on the QUIC link.
//!
//! # The process at the other end
//!
//! Each connection also records what the kernel says about the process at
//! the other end, its effective user and group and its process id
//! ([`Connection::local_peer`]), read once when the connection is set up.
//! The process cannot change or forge it.

use std::future::Future;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use noxerve_credential::verify_signature;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};

use crate::frame::Framed;
use crate::{
    Admission, AdmitAll, Connection, DEFAULT_MAX_FRAME_SIZE, Link, LinkAddr, LinkError,
    LinkProperties, Listener, LocalPeer, PeerId, PeerKey, SharedAdmission,
};

/// The handshake header of the Unix-socket link.
const HEADER: [u8; 4] = *b"NXU1";
/// How long a handshake may take, including what a driver adds after it.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const LABEL_ACCEPTING: &[u8] = b"noxerve unix link v1: accepting side";
const LABEL_CONNECTING: &[u8] = b"noxerve unix link v1: connecting side";
const LABEL_EXPORTER: &[u8] = b"noxerve unix link v1: exporter";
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
        let max_frame_size = self.max_frame_size;
        listen_authenticated(
            LinkAddr::unix(path.clone()),
            path,
            HEADER,
            self.key.clone(),
            self.admission.clone(),
            move |stream, shaken| async move {
                let conn: Box<dyn Connection> =
                    Box::new(UnixConnection::new(stream, shaken, max_frame_size));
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
            Ok::<_, LinkError>(UnixConnection::new(stream, shaken, self.max_frame_size))
        };
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
            Ok(result) => Ok(Box::new(result?)),
            Err(_) => Err(LinkError::Handshake("timed out".into())),
        }
    }
}

/// Binds a Unix socket at `path` and accepts connections on it: each runs
/// the signed-challenge handshake with `header`, then `upgrade` turns the
/// authenticated, admitted stream into a connection. Both steps together
/// must finish within [`HANDSHAKE_TIMEOUT`]. The listener reports `addr` as
/// its address and removes the socket file when dropped.
pub(crate) fn listen_authenticated<F, Fut>(
    addr: LinkAddr,
    path: PathBuf,
    header: [u8; 4],
    key: Arc<PeerKey>,
    admission: SharedAdmission,
    upgrade: F,
) -> Result<Box<dyn Listener>, LinkError>
where
    F: Fn(UnixStream, Shaken) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Box<dyn Connection>, LinkError>> + Send + 'static,
{
    let listener = bind_private(&path)?;
    let (tx, rx) = mpsc::channel(16);
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(accept_loop(
        (listener, stopped),
        tx,
        header,
        key,
        admission,
        Arc::new(upgrade),
    ));
    Ok(Box::new(UnixLinkListener {
        addr,
        path,
        incoming: tokio::sync::Mutex::new(rx),
        stop: Some(stop),
        task,
    }))
}

/// Binds a listening Unix socket at `path` that only this account can
/// connect to. The socket file gets mode `0600` between `bind` and
/// `listen`, so no connection is taken while another account could make
/// one, whatever the umask.
fn bind_private(path: &Path) -> std::io::Result<UnixListener> {
    use socket2::{Domain, SockAddr, Socket, Type};
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.bind(&SockAddr::unix(path)?)?;
    let private = (|| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.file_type().is_socket() || meta.permissions().mode() & 0o777 != 0o600 {
            let message = format!("{} is not this socket, private", path.display());
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                message,
            ));
        }
        socket.listen(1024)?;
        socket.set_nonblocking(true)
    })();
    if let Err(e) = private {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    UnixListener::from_std(std::os::unix::net::UnixListener::from(OwnedFd::from(
        socket,
    )))
}

/// Accepts on `listener` until `stopped`, and then ends the handshakes
/// under way before it returns.
async fn accept_loop<F, Fut>(
    (listener, mut stopped): (UnixListener, oneshot::Receiver<()>),
    tx: mpsc::Sender<Box<dyn Connection>>,
    header: [u8; 4],
    key: Arc<PeerKey>,
    admission: SharedAdmission,
    upgrade: Arc<F>,
) where
    F: Fn(UnixStream, Shaken) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Box<dyn Connection>, LinkError>> + Send + 'static,
{
    let mut handshakes = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            biased;
            _ = &mut stopped => break,
            Some(_) = handshakes.join_next() => continue,
            accepted = listener.accept() => accepted,
        };
        let mut stream = match accepted {
            Ok((stream, _)) => stream,
            // Out of file descriptors and the like: back off and retry,
            // unless the listener is stopped meanwhile.
            Err(_) => {
                tokio::select! {
                    _ = &mut stopped => break,
                    () = tokio::time::sleep(Duration::from_millis(50)) => continue,
                }
            }
        };
        let (tx, key, admission, upgrade) =
            (tx.clone(), key.clone(), admission.clone(), upgrade.clone());
        handshakes.spawn(async move {
            let attempt = async {
                let shaken = handshake_accepting(&mut stream, header, &key, &*admission).await?;
                upgrade(stream, shaken).await
            };
            // A failed or slow handshake only drops that one connection.
            if let Ok(Ok(conn)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
                let _ = tx.send(conn).await;
            }
        });
    }
    handshakes.shutdown().await;
}

fn challenge() -> Result<[u8; 32], LinkError> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| LinkError::Handshake("random source failed".into()))?;
    Ok(bytes)
}

/// An authenticated, admitted peer, and what the two sides' first
/// messages held: what the connection exports from.
pub(crate) struct Shaken {
    pub(crate) peer: PeerId,
    /// `c || a || C_pub || A_pub`: the connecting side's challenge and key
    /// first.
    material: [u8; 128],
}

impl Shaken {
    fn new(
        peer: PeerId,
        connecting: (&[u8; 32], &[u8; 32]),
        accepting: (&[u8; 32], &[u8; 32]),
    ) -> Self {
        let mut material = [0; 128];
        for (i, part) in [connecting.1, accepting.1, connecting.0, accepting.0]
            .iter()
            .enumerate()
        {
            material[i * 32..][..32].copy_from_slice(&part[..]);
        }
        Shaken { peer, material }
    }

    /// SHA-256 over the exporter label, the challenges and keys, and
    /// `label` (docs/protocol.md, section 4.3.6).
    pub(crate) fn export(&self, label: &[u8]) -> [u8; 32] {
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        for part in [LABEL_EXPORTER, &self.material, label] {
            hash.update(part);
        }
        hash.finish().as_ref().try_into().expect("32 bytes")
    }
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
async fn read_hello<S: AsyncRead + Unpin>(
    stream: &mut S,
    header: [u8; 4],
) -> Result<([u8; 32], [u8; 32]), LinkError> {
    let mut hello = [0u8; 4 + 32 + 32];
    stream.read_exact(&mut hello).await?;
    if hello[..4] != header {
        return Err(LinkError::Handshake("bad header".into()));
    }
    let key = hello[4..36].try_into().expect("32 bytes");
    let challenge = hello[36..].try_into().expect("32 bytes");
    Ok((key, challenge))
}

fn hello(header: [u8; 4], key: &[u8; 32], challenge: &[u8; 32]) -> Vec<u8> {
    [&header[..], key, challenge].concat()
}

/// The connecting side of the handshake. Returns the authenticated,
/// admitted peer; the stream then carries whatever the driver sends next.
pub(crate) async fn handshake_connecting<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    header: [u8; 4],
    key: &PeerKey,
    expected: Option<PeerId>,
    admission: &dyn Admission,
) -> Result<Shaken, LinkError> {
    let own_key = key.public_key();
    let own_challenge = challenge()?;
    stream
        .write_all(&hello(header, &own_key, &own_challenge))
        .await?;

    let (their_key, their_challenge) = read_hello(stream, header).await?;
    let mut their_signature = [0u8; 64];
    stream.read_exact(&mut their_signature).await?;
    let signed = transcript(
        LABEL_ACCEPTING,
        &their_challenge,
        &own_challenge,
        &their_key,
        &own_key,
    );
    if !verify_signature(&their_key, &signed, &their_signature) {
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
        ADMITTED => Ok(Shaken::new(
            peer,
            (&own_key, &own_challenge),
            (&their_key, &their_challenge),
        )),
        NOT_ADMITTED => Err(LinkError::NotAdmitted(key.peer_id())),
        _ => Err(LinkError::Handshake("bad status byte".into())),
    }
}

/// The accepting side of the handshake. Returns the authenticated,
/// admitted peer; the stream then carries whatever the driver sends next.
pub(crate) async fn handshake_accepting<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    header: [u8; 4],
    key: &PeerKey,
    admission: &dyn Admission,
) -> Result<Shaken, LinkError> {
    let own_key = key.public_key();
    let own_challenge = challenge()?;
    let (their_key, their_challenge) = read_hello(stream, header).await?;

    let signature = key.sign(&transcript(
        LABEL_ACCEPTING,
        &own_challenge,
        &their_challenge,
        &own_key,
        &their_key,
    ));
    let mut reply = hello(header, &own_key, &own_challenge);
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
    if !verify_signature(&their_key, &signed, &their_signature) {
        return Err(LinkError::Handshake("bad signature from the peer".into()));
    }
    let peer = PeerId::from_public_key(&their_key);
    if !admission.admit(&peer) {
        stream.write_u8(NOT_ADMITTED).await?;
        return Err(LinkError::NotAdmitted(peer));
    }
    stream.write_u8(ADMITTED).await?;
    Ok(Shaken::new(
        peer,
        (&their_key, &their_challenge),
        (&own_key, &own_challenge),
    ))
}

/// A listening Unix socket. Dropping it removes the socket file.
struct UnixLinkListener {
    addr: LinkAddr,
    path: PathBuf,
    incoming: tokio::sync::Mutex<mpsc::Receiver<Box<dyn Connection>>>,
    /// Stops the accepting task, which ends its handshakes then.
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

#[async_trait]
impl Listener for UnixLinkListener {
    fn local_addr(&self) -> LinkAddr {
        self.addr.clone()
    }

    async fn accept(&self) -> Result<Box<dyn Connection>, LinkError> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .ok_or(LinkError::Closed)
    }

    /// The socket closes with the task that accepts on it, which ends,
    /// with every handshake it began, before this returns. The drop
    /// removes the socket file.
    async fn release(mut self: Box<Self>) {
        drop(self.stop.take());
        let _ = (&mut self.task).await;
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
    shaken: Shaken,
    local: Option<LocalPeer>,
    framed: Framed<OwnedReadHalf, OwnedWriteHalf>,
    /// The socket once more, to shut down while a send waits with the
    /// writer: [`Connection::abort`].
    socket: Option<OwnedFd>,
}

impl UnixConnection {
    fn new(stream: UnixStream, shaken: Shaken, max_frame_size: usize) -> Self {
        let local = local_peer(&stream);
        let socket = stream.as_fd().try_clone_to_owned().ok();
        let (read, write) = stream.into_split();
        UnixConnection {
            shaken,
            local,
            framed: Framed::new(read, write, max_frame_size),
            socket,
        }
    }
}

/// What the kernel says about the process at the other end of `stream`.
pub(crate) fn local_peer(stream: &UnixStream) -> Option<LocalPeer> {
    let cred = stream.peer_cred().ok()?;
    Some(LocalPeer {
        uid: cred.uid(),
        gid: cred.gid(),
        pid: cred.pid(),
    })
}

#[async_trait]
impl Connection for UnixConnection {
    fn peer_id(&self) -> PeerId {
        self.shaken.peer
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

    fn abort(&self) {
        if let Some(socket) = &self.socket {
            let _ = rustix::net::shutdown(socket, rustix::net::Shutdown::Both);
        }
    }

    fn local_peer(&self) -> Option<LocalPeer> {
        self.local
    }

    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok(self.shaken.export(label))
    }
}
