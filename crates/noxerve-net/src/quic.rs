//! The QUIC link driver: quinn + rustls, mutual TLS 1.3, pinned peer IDs.
//!
//! # Authentication
//!
//! Each side presents a self-signed X.509 certificate made from its peer key
//! (Ed25519). There is no certificate authority: the custom verifiers on both
//! sides accept any well-formed, self-signed Ed25519 certificate, check its
//! signature, and derive the peer ID from its public key. TLS 1.3 itself then
//! proves that the peer holds the private key (`CertificateVerify`).
//!
//! Only once the handshake has completed, and so the proof has been checked,
//! does a side look at who the peer is: the connecting side compares the
//! peer ID with the one it expects, if it names one, and each side asks the
//! [`Admission`] hook. A side that refuses the peer closes the connection
//! with application error code 2 before any frame. A hook never sees a peer
//! ID that was not proven.
//!
//! The certificate's names and validity dates are ignored: the public key
//! is what names the peer, and the certificate is only how TLS carries it.
//!
//! # Frames
//!
//! A connection carries one bidirectional QUIC stream, opened by the
//! connecting side. Each side first writes the 4-byte stream header `NXL1`
//! (the connecting side waits for the accepting side's header before
//! `connect` returns, so it also learns whether it was admitted). After that,
//! each frame is a 4-byte big-endian length and the frame's bytes. One
//! stream keeps frames reliable and ordered.
//!
//! The transport parameters allow nothing else: the accepting side lets the
//! connecting side open one bidirectional stream, the connecting side lets
//! the accepting side open none, and neither allows unidirectional streams.
//! A relayed link needs no stream of its own: its bytes travel as frames on
//! this stream.
//!
//! [`Admission`]: crate::Admission

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{
    AsyncUdpSocket, ConnectionError, Endpoint, EndpointConfig, RecvStream, SendStream,
    TransportConfig, UdpPoller, VarInt,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use x509_parser::oid_registry::OID_SIG_ED25519;

use crate::frame::Framed;
use crate::{
    Admission, AdmitAll, Connection, DEFAULT_MAX_FRAME_SIZE, Link, LinkAddr, LinkError,
    LinkProperties, Listener, PeerId, PeerKey, SharedAdmission,
};

/// The ALPN protocol name for NoXerve links.
const ALPN: &[u8] = b"noxerve-link/1";
/// The header each side writes first on the frame stream.
const STREAM_HEADER: [u8; 4] = *b"NXL1";
/// The TLS server name. Verifiers ignore it; QUIC needs one.
pub(crate) const SERVER_NAME: &str = "noxerve.invalid";
/// How long a handshake, including the stream headers, may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `close` waits for the peer to acknowledge the last frames.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// How long a connection lives without a packet from its peer: the end of
/// every wait for a peer that stopped answering (protocol.md, section
/// 4.2.1). Set here, not left to quinn's default.
const IDLE_TIMEOUT_MS: u32 = 30_000;
/// QUIC application error codes.
const CLOSE_NORMAL: u32 = 0;
const CLOSE_PROTOCOL: u32 = 1;
const CLOSE_REFUSED: u32 = 2;

/// The QUIC link driver.
///
/// One `QuicLink` per worker: it holds the worker's certificate, the
/// admission hook and the frame limit. `listen` opens a server endpoint per
/// address; outgoing connections share one client endpoint per IP family.
pub struct QuicLink {
    peer: PeerId,
    cert: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
    admission: SharedAdmission,
    max_frame_size: usize,
    /// The accepting side's transport: one bidirectional stream, opened by
    /// the peer.
    server_transport: Arc<TransportConfig>,
    /// The connecting side's transport: no stream opened by the peer.
    client_transport: Arc<TransportConfig>,
    /// Client endpoints, IPv4 then IPv6, created on first use.
    clients: Mutex<[Option<Endpoint>; 2]>,
}

impl std::fmt::Debug for QuicLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicLink")
            .field("peer", &self.peer)
            .field("max_frame_size", &self.max_frame_size)
            .finish_non_exhaustive()
    }
}

impl QuicLink {
    /// A QUIC driver that authenticates as `key`, admits every
    /// authenticated peer and carries frames up to
    /// [`DEFAULT_MAX_FRAME_SIZE`].
    pub fn new(key: &PeerKey) -> Result<Self, LinkError> {
        let (cert, key_der) = certificate(key)?;
        let transport = |bidi: u32| {
            let mut transport = TransportConfig::default();
            transport
                .keep_alive_interval(Some(Duration::from_secs(10)))
                .max_idle_timeout(Some(VarInt::from_u32(IDLE_TIMEOUT_MS).into()))
                .max_concurrent_bidi_streams(VarInt::from_u32(bidi))
                .max_concurrent_uni_streams(VarInt::from_u32(0));
            Arc::new(transport)
        };

        Ok(QuicLink {
            peer: key.peer_id(),
            cert,
            key: key_der,
            admission: Arc::new(AdmitAll),
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            server_transport: transport(1),
            client_transport: transport(0),
            clients: Mutex::new([None, None]),
        })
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

    /// This worker's peer ID, as peers will see it.
    pub fn peer_id(&self) -> PeerId {
        self.peer
    }

    fn server_config(&self) -> Result<quinn::ServerConfig, LinkError> {
        let provider = provider();
        let verifier = Arc::new(ClientVerifier {
            algorithms: provider.signature_verification_algorithms,
        });
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .and_then(|b| {
                b.with_client_cert_verifier(verifier).with_single_cert(
                    vec![self.cert.clone()],
                    PrivateKeyDer::Pkcs8(self.key.clone_key()),
                )
            })
            .map_err(tls_error)?;
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let crypto =
            QuicServerConfig::try_from(tls).map_err(|e| LinkError::Handshake(e.to_string()))?;
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        config.transport_config(self.server_transport.clone());
        Ok(config)
    }

    fn client_config(&self) -> Result<quinn::ClientConfig, LinkError> {
        let provider = provider();
        let verifier = Arc::new(ServerVerifier {
            algorithms: provider.signature_verification_algorithms,
        });
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .and_then(|b| {
                b.dangerous()
                    .with_custom_certificate_verifier(verifier)
                    .with_client_auth_cert(
                        vec![self.cert.clone()],
                        PrivateKeyDer::Pkcs8(self.key.clone_key()),
                    )
            })
            .map_err(tls_error)?;
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let crypto =
            QuicClientConfig::try_from(tls).map_err(|e| LinkError::Handshake(e.to_string()))?;
        let mut config = quinn::ClientConfig::new(Arc::new(crypto));
        config.transport_config(self.client_transport.clone());
        Ok(config)
    }

    /// Listens on `socket`, a UDP socket the caller has bound: one bound
    /// to port 0 whose address the caller passed on before listening, or
    /// one it was handed. Must be called within a Tokio runtime.
    pub fn listen_on(&self, socket: std::net::UdpSocket) -> Result<Box<dyn Listener>, LinkError> {
        let runtime = quinn::default_runtime()
            .ok_or_else(|| LinkError::Handshake("no async runtime found".into()))?;
        socket.set_nonblocking(true)?;
        let (held, freed) = oneshot::channel();
        let socket = Socket {
            inner: runtime.wrap_udp_socket(socket)?,
            _held: held,
        };

        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(self.server_config()?),
            Arc::new(socket),
            runtime,
        )?;
        let local = endpoint.local_addr()?;
        let (tx, rx) = mpsc::channel(16);
        let task = tokio::spawn(accept_loop(
            endpoint.clone(),
            tx,
            self.admission.clone(),
            self.max_frame_size,
        ));
        Ok(Box::new(QuicListener {
            endpoint,
            local,
            incoming: tokio::sync::Mutex::new(rx),
            task,
            freed: Some(freed),
        }))
    }

    fn client_endpoint(&self, ipv6: bool) -> Result<Endpoint, LinkError> {
        let mut clients = self.clients.lock().expect("client endpoints lock");
        let slot = &mut clients[usize::from(ipv6)];
        if let Some(endpoint) = slot {
            return Ok(endpoint.clone());
        }
        let bind = if ipv6 {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        };
        let endpoint = Endpoint::client(bind)?;
        *slot = Some(endpoint.clone());
        Ok(endpoint)
    }

    fn socket_addr_of<'a>(&self, addr: &'a LinkAddr) -> Result<(&'a str, u16), LinkError> {
        match addr {
            LinkAddr::Quic { host, port } => Ok((host, *port)),
            other => Err(LinkError::WrongScheme {
                driver: "quic",
                addr: other.clone(),
            }),
        }
    }

    async fn resolve(&self, addr: &LinkAddr) -> Result<SocketAddr, LinkError> {
        let (host, port) = self.socket_addr_of(addr)?;
        if let Ok(ip) = host.parse() {
            return Ok(SocketAddr::new(ip, port));
        }
        tokio::net::lookup_host((host, port))
            .await?
            .next()
            .ok_or_else(|| {
                LinkError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("{host} has no address"),
                ))
            })
    }
}

#[async_trait]
impl Link for QuicLink {
    fn scheme(&self) -> &'static str {
        "quic"
    }

    fn properties(&self) -> LinkProperties {
        LinkProperties {
            reliable: true,
            ordered: true,
            encrypted: true,
            authenticated: true,
            max_frame_size: self.max_frame_size,
            same_node_only: false,
        }
    }

    async fn listen(&self, addr: &LinkAddr) -> Result<Box<dyn Listener>, LinkError> {
        let bind = self.resolve(addr).await?;
        self.listen_on(std::net::UdpSocket::bind(bind)?)
    }

    async fn connect(
        &self,
        addr: &LinkAddr,
        expected_peer: Option<PeerId>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        let target = self.resolve(addr).await?;
        let endpoint = self.client_endpoint(target.is_ipv6())?;
        let config = self.client_config()?;
        let max = self.max_frame_size;
        let me = self.peer;
        let attempt = async {
            let conn = endpoint
                .connect_with(config, target, SERVER_NAME)
                .map_err(|e| LinkError::Handshake(e.to_string()))?
                .await
                .map_err(handshake_error)?;
            // The handshake is complete: the peer proved its key. Only now
            // is its peer ID compared and admitted.
            let peer = peer_of_connection(&conn)?;
            if let Err(refusal) = check_peer(peer, expected_peer, &*self.admission) {
                conn.close(VarInt::from_u32(CLOSE_REFUSED), b"not admitted");
                return Err(refusal);
            }
            let header = async {
                let (mut send, mut recv) = conn.open_bi().await.map_err(handshake_error)?;
                send.write_all(&STREAM_HEADER)
                    .await
                    .map_err(|e| LinkError::Handshake(e.to_string()))?;
                read_header(&mut recv).await?;
                Ok::<_, LinkError>((send, recv))
            };
            match header.await {
                Ok((send, recv)) => Ok(QuicConnection::new(conn, peer, send, recv, max)),
                Err(e) => Err(match conn.close_reason() {
                    Some(ConnectionError::ApplicationClosed(close))
                        if close.error_code == VarInt::from_u32(CLOSE_REFUSED) =>
                    {
                        LinkError::NotAdmitted(me)
                    }
                    _ => e,
                }),
            }
        };
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
            Ok(Ok(conn)) => Ok(Box::new(conn)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(LinkError::Handshake("timed out".into())),
        }
    }
}

async fn accept_loop(
    endpoint: Endpoint,
    tx: mpsc::Sender<Box<dyn Connection>>,
    admission: SharedAdmission,
    max_frame_size: usize,
) {
    while let Some(incoming) = endpoint.accept().await {
        let tx = tx.clone();
        let admission = admission.clone();
        tokio::spawn(async move {
            let attempt = async {
                let conn = incoming.await.map_err(handshake_error)?;
                // The handshake is complete: the peer proved its key.
                let peer = peer_of_connection(&conn)?;
                if let Err(refusal) = check_peer(peer, None, &*admission) {
                    conn.close(VarInt::from_u32(CLOSE_REFUSED), b"not admitted");
                    return Err(refusal);
                }
                let (mut send, mut recv) = conn.accept_bi().await.map_err(handshake_error)?;
                read_header(&mut recv).await?;
                send.write_all(&STREAM_HEADER)
                    .await
                    .map_err(|e| LinkError::Handshake(e.to_string()))?;
                Ok::<_, LinkError>(QuicConnection::new(conn, peer, send, recv, max_frame_size))
            };
            // A failed or slow handshake only drops that one connection.
            if let Ok(Ok(conn)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt).await {
                let _ = tx.send(Box::new(conn)).await;
            }
        });
    }
}

async fn read_header(recv: &mut RecvStream) -> Result<(), LinkError> {
    let mut header = [0u8; 4];
    recv.read_exact(&mut header)
        .await
        .map_err(|e| LinkError::Handshake(e.to_string()))?;
    if header != STREAM_HEADER {
        return Err(LinkError::Handshake("bad stream header".into()));
    }
    Ok(())
}

/// A QUIC listener: one server endpoint.
struct QuicListener {
    endpoint: Endpoint,
    local: SocketAddr,
    incoming: tokio::sync::Mutex<mpsc::Receiver<Box<dyn Connection>>>,
    task: JoinHandle<()>,
    /// Ends once the socket is closed.
    freed: Option<oneshot::Receiver<()>>,
}

/// The UDP socket of a listener, which tells when it is closed: once the
/// endpoint and every connection on it are gone.
#[derive(Debug)]
struct Socket {
    /// Dropped before `_held`, so that the socket is closed by then.
    inner: Arc<dyn AsyncUdpSocket>,
    _held: oneshot::Sender<()>,
}

/// A poller of a [`Socket`], which keeps it open.
#[derive(Debug)]
struct Poller {
    inner: Pin<Box<dyn UdpPoller>>,
    _socket: Arc<Socket>,
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Poller {
            inner: self.inner.clone().create_io_poller(),
            _socket: self,
        })
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit) -> std::io::Result<()> {
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [std::io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<std::io::Result<usize>> {
        self.inner.poll_recv(cx, bufs, meta)
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

impl UdpPoller for Poller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_writable(cx)
    }
}

#[async_trait]
impl Listener for QuicListener {
    fn local_addr(&self) -> LinkAddr {
        LinkAddr::quic(self.local)
    }

    async fn accept(&self) -> Result<Box<dyn Connection>, LinkError> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .ok_or(LinkError::Closed)
    }

    /// Each connection ends as RFC 9000, section 10.2, has it: this side
    /// sends its close, and keeps the connection for three probe timeouts
    /// to answer late packets with it. The transport takes them from the
    /// round trip it measured, so a peer that is silent ends them too.
    async fn release(mut self: Box<Self>) {
        let freed = self.freed.take();
        self.endpoint.close(VarInt::from_u32(CLOSE_NORMAL), b"");
        drop(self);
        if let Some(freed) = freed {
            let _ = freed.await;
        }
    }
}

impl Drop for QuicListener {
    fn drop(&mut self) {
        // Refuse new connections; the accepted ones keep the endpoint alive.
        self.endpoint.set_server_config(None);
        self.task.abort();
    }
}

/// A QUIC connection carrying frames on one bidirectional stream.
struct QuicConnection {
    conn: quinn::Connection,
    peer: PeerId,
    framed: Framed<RecvStream, SendStream>,
}

impl QuicConnection {
    fn new(
        conn: quinn::Connection,
        peer: PeerId,
        send: SendStream,
        recv: RecvStream,
        max_frame_size: usize,
    ) -> Self {
        QuicConnection {
            conn,
            peer,
            framed: Framed::new(recv, send, max_frame_size),
        }
    }

    /// Turns an I/O error into a clearer one when the connection is closed.
    fn closed_error(&self, error: LinkError) -> LinkError {
        match self.conn.close_reason() {
            Some(ConnectionError::LocallyClosed) => LinkError::Closed,
            Some(reason) => LinkError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                reason,
            )),
            None => error,
        }
    }
}

#[async_trait]
impl Connection for QuicConnection {
    fn peer_id(&self) -> PeerId {
        self.peer
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        self.framed.send(frame).await.map_err(|e| match e {
            LinkError::FrameTooLarge { .. } => e,
            other => self.closed_error(other),
        })
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        match self.framed.recv().await {
            Ok(frame) => Ok(frame),
            Err(e @ LinkError::OversizedFrameReceived { .. }) => {
                self.conn
                    .close(VarInt::from_u32(CLOSE_PROTOCOL), b"frame too large");
                Err(e)
            }
            Err(e) => match self.conn.close_reason() {
                // The peer closed normally: no more frames.
                Some(ConnectionError::ApplicationClosed(close))
                    if close.error_code == VarInt::from_u32(CLOSE_NORMAL) =>
                {
                    Ok(None)
                }
                _ => Err(self.closed_error(e)),
            },
        }
    }

    async fn close(&self) {
        if self.framed.shutdown().await.is_ok() {
            let stopped = self.framed.with_writer(|send| send.stopped()).await;
            let _ = tokio::time::timeout(CLOSE_GRACE, stopped).await;
        }
        self.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"");
    }
}

/// The self-signed certificate made from a peer key, and the key in the
/// form TLS takes it.
pub(crate) fn certificate(
    key: &PeerKey,
) -> Result<(CertificateDer<'static>, PrivatePkcs8KeyDer<'static>), LinkError> {
    let key_der = PrivatePkcs8KeyDer::from(key.to_pkcs8_der().to_vec());
    let signer = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&key_der, &rcgen::PKCS_ED25519)
        .map_err(|e| LinkError::Handshake(format!("peer key unusable for TLS: {e}")))?;
    let cert = rcgen::CertificateParams::new(vec![SERVER_NAME.to_owned()])
        .and_then(|params| params.self_signed(&signer))
        .map_err(|e| LinkError::Handshake(format!("cannot make certificate: {e}")))?;
    Ok((cert.der().clone(), key_der))
}

// ring has no post-quantum key exchange, hence the deprecation. It is used
// because it builds everywhere CI runs (Windows included) without extra
// tools; moving to aws-lc-rs for hybrid post-quantum key exchange only
// changes this function.
#[allow(deprecated)]
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub(crate) fn tls_error(e: rustls::Error) -> LinkError {
    LinkError::Handshake(format!("TLS setup: {e}"))
}

fn handshake_error(e: ConnectionError) -> LinkError {
    LinkError::Handshake(e.to_string())
}

/// The peer ID of an established connection, from its TLS certificate.
fn peer_of_connection(conn: &quinn::Connection) -> Result<PeerId, LinkError> {
    let certs = conn
        .peer_identity()
        .and_then(|any| any.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or_else(|| LinkError::Handshake("peer sent no certificate".into()))?;
    let cert = certs
        .first()
        .ok_or_else(|| LinkError::Handshake("peer sent no certificate".into()))?;
    peer_of_certificate(cert).map_err(|e| LinkError::Handshake(e.to_string()))
}

/// Checks a self-signed Ed25519 certificate and returns its peer ID.
pub(crate) fn peer_of_certificate(cert: &CertificateDer<'_>) -> Result<PeerId, rustls::Error> {
    let bad = |e| rustls::Error::InvalidCertificate(e);
    let (rest, x509) = x509_parser::parse_x509_certificate(cert.as_ref())
        .map_err(|_| bad(CertificateError::BadEncoding))?;
    if !rest.is_empty() {
        return Err(bad(CertificateError::BadEncoding));
    }
    let spki = x509.public_key();
    if spki.algorithm.algorithm != OID_SIG_ED25519
        || x509.signature_algorithm.algorithm != OID_SIG_ED25519
    {
        return Err(bad(
            CertificateError::UnsupportedSignatureAlgorithmContext {
                signature_algorithm_id: x509.signature_algorithm.algorithm.as_bytes().to_vec(),
                supported_algorithms: Vec::new(),
            },
        ));
    }
    let public_key: [u8; 32] = spki
        .subject_public_key
        .data
        .as_ref()
        .try_into()
        .map_err(|_| bad(CertificateError::BadEncoding))?;
    let tbs: &[u8] = x509.tbs_certificate.as_ref();
    if !crate::peer::verify(&public_key, tbs, &x509.signature_value.data) {
        return Err(bad(CertificateError::BadSignature));
    }
    Ok(PeerId::from_public_key(&public_key))
}

/// Checks an authenticated peer, once the handshake has proved its key:
/// against the peer the caller expects, if it names one, then with the
/// admission hook.
pub(crate) fn check_peer(
    actual: PeerId,
    expected: Option<PeerId>,
    admission: &dyn Admission,
) -> Result<(), LinkError> {
    match expected {
        Some(expected) if expected != actual => Err(LinkError::PeerMismatch { expected, actual }),
        _ if !admission.admit(&actual) => Err(LinkError::NotAdmitted(actual)),
        _ => Ok(()),
    }
}

fn verify_signature(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    if dss.scheme != SignatureScheme::ED25519 {
        return Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::NoSignatureSchemesInCommon,
        ));
    }
    rustls::crypto::verify_tls13_signature(message, cert, dss, algorithms)
}

/// Verifies the accepting side's certificate, on the connecting side: its
/// form and self-signature only. Who the peer is is checked after the
/// handshake ([`check_peer`]).
pub(crate) struct ServerVerifier {
    pub(crate) algorithms: WebPkiSupportedAlgorithms,
}

impl std::fmt::Debug for ServerVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerVerifier").finish_non_exhaustive()
    }
}

impl ServerCertVerifier for ServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        peer_of_certificate(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls13RequiredForQuic,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Verifies the connecting side's certificate, on the accepting side: its
/// form and self-signature only. Who the peer is is checked after the
/// handshake ([`check_peer`]).
pub(crate) struct ClientVerifier {
    pub(crate) algorithms: WebPkiSupportedAlgorithms,
}

impl std::fmt::Debug for ClientVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientVerifier").finish_non_exhaustive()
    }
}

impl ClientCertVerifier for ClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        peer_of_certificate(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls13RequiredForQuic,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::ResolvesClientCert;
    use rustls::server::{ClientHello, ResolvesServerCert};
    use rustls::sign::CertifiedKey;

    /// Whether `future` completes at once.
    fn ready<F: std::future::Future>(future: F) -> bool {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        std::pin::pin!(future).poll(&mut cx).is_ready()
    }

    /// An admission hook that records every peer it is asked about.
    fn recording() -> (Arc<Mutex<Vec<PeerId>>>, impl Admission) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        (asked, move |peer: &PeerId| {
            log.lock().unwrap().push(*peer);
            true
        })
    }

    /// `owner`'s certificate, with `signer`'s key to sign the handshake:
    /// a peer that claims `owner`'s peer ID without holding its key.
    fn forged(owner: &PeerKey, signer: &PeerKey) -> Arc<CertifiedKey> {
        let (cert, _) = certificate(owner).unwrap();
        let (_, key) = certificate(signer).unwrap();
        let key = provider()
            .key_provider
            .load_private_key(PrivateKeyDer::Pkcs8(key))
            .unwrap();
        Arc::new(CertifiedKey::new(vec![cert], key))
    }

    #[derive(Debug)]
    struct Forged(Arc<CertifiedKey>);

    impl ResolvesClientCert for Forged {
        fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
        fn has_certs(&self) -> bool {
            true
        }
    }

    impl ResolvesServerCert for Forged {
        fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    fn loopback() -> LinkAddr {
        "quic://127.0.0.1:0".parse().unwrap()
    }

    fn socket(addr: &LinkAddr) -> SocketAddr {
        let LinkAddr::Quic { port, .. } = addr else {
            panic!("not a QUIC address");
        };
        SocketAddr::from(([127, 0, 0, 1], *port))
    }

    #[tokio::test]
    async fn the_accepting_side_asks_admission_only_about_proven_peers() {
        let (asked, admission) = recording();
        let accepting = QuicLink::new(&PeerKey::generate().unwrap())
            .unwrap()
            .with_admission(admission);
        let listener = accepting.listen(&loopback()).await.unwrap();

        // A client that presents a victim's certificate but cannot sign
        // for it: the handshake fails, and the hook never hears of it.
        let victim = PeerKey::generate().unwrap();
        let impostor = PeerKey::generate().unwrap();
        let provider = provider();
        let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ServerVerifier {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_client_cert_resolver(Arc::new(Forged(forged(&victim, &impostor))));
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
        let endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let conn = endpoint
            .connect_with(config, socket(&listener.local_addr()), SERVER_NAME)
            .unwrap()
            .await;
        if let Ok(conn) = conn {
            // The client finished first; the accepting side refuses the
            // proof and closes the connection.
            let closed = conn.closed().await;
            assert!(
                !matches!(closed, ConnectionError::LocallyClosed),
                "{closed:?}"
            );
        }
        assert!(asked.lock().unwrap().is_empty(), "the hook saw {asked:?}");

        // A peer that proves its key is asked about, once.
        let honest = PeerKey::generate().unwrap();
        let conn = QuicLink::new(&honest)
            .unwrap()
            .connect(&listener.local_addr(), None)
            .await
            .unwrap();
        assert_eq!(listener.accept().await.unwrap().peer_id(), honest.peer_id());
        assert_eq!(*asked.lock().unwrap(), vec![honest.peer_id()]);
        conn.close().await;
    }

    #[tokio::test]
    async fn the_connecting_side_checks_only_proven_peers() {
        // A server that presents a victim's certificate but cannot sign for
        // it.
        let victim = PeerKey::generate().unwrap();
        let impostor = PeerKey::generate().unwrap();
        let provider = provider();
        let mut tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(Arc::new(ClientVerifier {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_cert_resolver(Arc::new(Forged(forged(&victim, &impostor))));
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let config =
            quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
        let server = Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = LinkAddr::quic(server.local_addr().unwrap());
        tokio::spawn(async move {
            while let Some(incoming) = server.accept().await {
                let _ = incoming.await;
            }
        });

        let (asked, admission) = recording();
        let connecting = QuicLink::new(&PeerKey::generate().unwrap())
            .unwrap()
            .with_admission(admission);
        let refused = connecting.connect(&addr, Some(victim.peer_id())).await;
        assert!(refused.is_err(), "a forged proof was accepted");
        let refused = connecting.connect(&addr, None).await;
        assert!(refused.is_err(), "a forged proof was accepted");
        assert!(asked.lock().unwrap().is_empty(), "the hook saw {asked:?}");
    }

    #[tokio::test]
    async fn a_refused_peer_learns_it_was_not_admitted() {
        let accepting = QuicLink::new(&PeerKey::generate().unwrap())
            .unwrap()
            .with_admission(|_: &PeerId| false);
        let listener = accepting.listen(&loopback()).await.unwrap();
        let key = PeerKey::generate().unwrap();
        let refused = QuicLink::new(&key)
            .unwrap()
            .connect(&listener.local_addr(), None)
            .await;
        assert!(
            matches!(refused, Err(LinkError::NotAdmitted(p)) if p == key.peer_id()),
            "{:?}",
            refused.err()
        );
    }

    #[tokio::test]
    async fn neither_side_may_open_another_stream() {
        let a = QuicLink::new(&PeerKey::generate().unwrap()).unwrap();
        let b = QuicLink::new(&PeerKey::generate().unwrap()).unwrap();
        let server =
            Endpoint::server(b.server_config().unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let target = server.local_addr().unwrap();
        let client = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let connecting = client
            .connect_with(a.client_config().unwrap(), target, SERVER_NAME)
            .unwrap();
        let (c, accepted) =
            tokio::join!(connecting, async { server.accept().await.unwrap().await });
        let (c, s) = (c.unwrap(), accepted.unwrap());
        // The connecting side opens the link's stream, and no other.
        let stream = c.open_bi().await.unwrap();
        assert!(!ready(c.open_bi()), "a second stream was allowed");
        assert!(!ready(c.open_uni()), "a unidirectional stream was allowed");
        // The accepting side opens none.
        assert!(!ready(s.open_bi()), "the accepting side opened a stream");
        assert!(!ready(s.open_uni()), "the accepting side opened a stream");
        drop(stream);
    }

    #[test]
    fn certificate_yields_the_peer_id() {
        let key = PeerKey::generate().unwrap();
        let link = QuicLink::new(&key).unwrap();
        assert_eq!(peer_of_certificate(&link.cert).unwrap(), key.peer_id());
    }

    #[test]
    fn tampered_certificate_is_rejected() {
        let key = PeerKey::generate().unwrap();
        let link = QuicLink::new(&key).unwrap();
        let mut der = link.cert.to_vec();
        // Flip a bit in the signature, which is at the end.
        let last = der.len() - 1;
        der[last] ^= 1;
        assert!(peer_of_certificate(&CertificateDer::from(der)).is_err());
    }
}
