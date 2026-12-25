//! The end-to-end session of a relayed link: TLS 1.3 between two workers,
//! over bytes that other workers pass on.
//!
//! When two workers cannot open a link to each other, a member that holds a
//! link to both passes their bytes on (see `docs/protocol.md`, section
//! 4.4). Whatever carries those bytes is a [`Carrier`]; this module only
//! needs it to deliver chunks of bytes in order. Over it, the two ends run
//! TLS 1.3 with the certificates and checks of the QUIC link (self-signed
//! Ed25519 certificates, the peer ID pinned, the admission hook asked, both
//! only once the handshake has proved the peer's key), but
//! their own ALPN protocol ID, `noxerve-relay/1`. The workers in between
//! see ciphertext only: they cannot read a frame, and a byte they change
//! fails the receiving end's record check and ends the connection.
//!
//! # Bytes
//!
//! The side that opened the relayed stream is the TLS client, the other the
//! TLS server. After the handshake each side writes the 4-byte stream
//! header `NXR1` as its first application data, and the connecting side
//! waits for the accepting side's header, so [`RelaySession::connect`]
//! returns only once the accepting side has authenticated and admitted it.
//! Then the application data carries frames as on every other link: a
//! 4-byte big-endian length and the frame's bytes. TLS cuts that stream
//! into records; the session cuts the records into chunks of at most
//! [`MAX_CHUNK`] bytes for the carrier.
//!
//! The session keeps no time: how long a handshake may take is the
//! caller's to decide, who ends it by dropping it, and with it the carrier.
//!
//! There is no session resumption and no early data: every relayed
//! connection runs a full handshake with fresh ephemeral keys.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::{Buf, Bytes, BytesMut};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};

use crate::quic::{
    ClientVerifier, SERVER_NAME, ServerVerifier, certificate, check_peer, peer_of_certificate,
    provider, tls_error,
};
use crate::{
    Admission, AdmitAll, Connection, DEFAULT_MAX_FRAME_SIZE, LinkError, LinkProperties, PeerId,
    PeerKey, SharedAdmission,
};

/// The ALPN protocol ID of the end-to-end session of a relayed link.
pub const RELAY_ALPN: &[u8] = b"noxerve-relay/1";

/// The header each side writes first, inside the session.
pub const RELAY_HEADER: [u8; 4] = *b"NXR1";

/// The largest chunk of session bytes the session hands its carrier.
pub const MAX_CHUNK: usize = 64 * 1024;

/// What carries a session's bytes between its two ends: chunks of bytes,
/// delivered whole and in order, or not at all.
#[async_trait]
pub trait Carrier: Send + Sync {
    /// Sends one chunk, of at most [`MAX_CHUNK`] bytes. It must not wait:
    /// the session calls it while it holds its own lock, so that chunks
    /// leave in the order they were made. A carrier with flow control
    /// keeps what it may not pass on yet, and says so in
    /// [`ready`](Self::ready).
    fn send(&self, chunk: Bytes) -> Result<(), LinkError>;

    /// Completes once the carrier has passed on every chunk it was given,
    /// or the stream has ended. The session waits for it before it sends
    /// a frame, so a carrier holds at most one frame's chunks it may not
    /// pass on yet. By default, at once.
    async fn ready(&self) {}

    /// The next chunk from the other end, or `None` once the stream has
    /// ended. Cancel-safe.
    async fn recv(&self) -> Option<Bytes>;

    /// Ends the stream. Chunks already sent are still delivered.
    fn close(&self);
}

/// Runs the end-to-end session of relayed links for one worker: its
/// certificate, admission hook and frame limit.
pub struct RelaySession {
    cert: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
    admission: SharedAdmission,
    max_frame_size: usize,
}

impl std::fmt::Debug for RelaySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelaySession")
            .field("max_frame_size", &self.max_frame_size)
            .finish_non_exhaustive()
    }
}

impl RelaySession {
    /// Sessions that authenticate as `key`, admit every authenticated peer
    /// and carry frames up to [`DEFAULT_MAX_FRAME_SIZE`].
    pub fn new(key: &PeerKey) -> Result<Self, LinkError> {
        let (cert, key) = certificate(key)?;
        Ok(RelaySession {
            cert,
            key,
            admission: Arc::new(AdmitAll),
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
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

    /// What a relayed connection provides: everything the QUIC link does,
    /// end to end.
    pub fn properties(&self) -> LinkProperties {
        LinkProperties {
            reliable: true,
            ordered: true,
            encrypted: true,
            authenticated: true,
            max_frame_size: self.max_frame_size,
            same_node_only: false,
        }
    }

    /// Opens a session to `expected` over `carrier`, as the TLS client.
    /// Fails with [`LinkError::PeerMismatch`] unless the other end proves
    /// it holds the peer key behind `expected`.
    pub async fn connect(
        &self,
        carrier: Box<dyn Carrier>,
        expected: PeerId,
    ) -> Result<Box<dyn Connection>, LinkError> {
        let provider = provider();
        let verifier = Arc::new(ServerVerifier {
            algorithms: provider.signature_verification_algorithms,
        });
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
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
        config.alpn_protocols = vec![RELAY_ALPN.to_vec()];
        config.resumption = rustls::client::Resumption::disabled();
        let name = ServerName::try_from(SERVER_NAME).expect("a valid server name");
        let tls = rustls::ClientConnection::new(Arc::new(config), name).map_err(tls_error)?;
        self.establish(tls.into(), carrier, Some(expected)).await
    }

    /// Accepts a session over `carrier`, as the TLS server. With
    /// `expected`, any other peer fails the handshake.
    pub async fn accept(
        &self,
        carrier: Box<dyn Carrier>,
        expected: Option<PeerId>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        let provider = provider();
        let verifier = Arc::new(ClientVerifier {
            algorithms: provider.signature_verification_algorithms,
        });
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .and_then(|b| {
                b.with_client_cert_verifier(verifier).with_single_cert(
                    vec![self.cert.clone()],
                    PrivateKeyDer::Pkcs8(self.key.clone_key()),
                )
            })
            .map_err(tls_error)?;
        config.alpn_protocols = vec![RELAY_ALPN.to_vec()];
        config.send_tls13_tickets = 0;
        let tls = rustls::ServerConnection::new(Arc::new(config)).map_err(tls_error)?;
        self.establish(tls.into(), carrier, expected).await
    }

    /// Runs the handshake, checks the peer it proved, and exchanges the
    /// stream headers. A refused peer gets no header: the session ends.
    async fn establish(
        &self,
        mut tls: rustls::Connection,
        carrier: Box<dyn Carrier>,
        expected: Option<PeerId>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        tls.set_buffer_limit(None);
        let mut inbox = Inbox::default();
        let attempt = async {
            flush(&mut tls, &*carrier)?;
            while tls.is_handshaking() {
                let chunk = carrier
                    .recv()
                    .await
                    .ok_or_else(|| LinkError::Handshake("the relayed stream ended".into()))?;
                let fed = feed(&mut tls, &chunk, &mut inbox);
                // Send what TLS has to say, an alert included.
                let flushed = flush(&mut tls, &*carrier);
                fed.map_err(|e| LinkError::Handshake(e.to_string()))?;
                flushed?;
            }
            let peer = tls
                .peer_certificates()
                .and_then(|certs| certs.first())
                .ok_or_else(|| LinkError::Handshake("peer sent no certificate".into()))
                .and_then(|cert| {
                    peer_of_certificate(cert).map_err(|e| LinkError::Handshake(e.to_string()))
                })?;
            // The handshake is complete, `CertificateVerify` included: only
            // now is the peer compared with the one expected, and admitted.
            check_peer(peer, expected, &*self.admission)?;
            tls.writer().write_all(&RELAY_HEADER)?;
            flush(&mut tls, &*carrier)?;
            while inbox.plain.len() < RELAY_HEADER.len() {
                if inbox.eof {
                    return Err(LinkError::Handshake("the peer closed the session".into()));
                }
                let chunk = carrier
                    .recv()
                    .await
                    .ok_or_else(|| LinkError::Handshake("the relayed stream ended".into()))?;
                let fed = feed(&mut tls, &chunk, &mut inbox);
                let flushed = flush(&mut tls, &*carrier);
                fed.map_err(|e| LinkError::Handshake(e.to_string()))?;
                flushed?;
            }
            if inbox.plain[..RELAY_HEADER.len()] != RELAY_HEADER {
                return Err(LinkError::Handshake("bad stream header".into()));
            }
            inbox.plain.advance(RELAY_HEADER.len());
            Ok(peer)
        };
        match attempt.await {
            Ok(peer) => Ok(Box::new(RelayedConnection {
                peer,
                max_frame_size: self.max_frame_size,
                tls: Mutex::new(tls),
                carrier,
                inbox: tokio::sync::Mutex::new(inbox),
            })),
            Err(e) => {
                carrier.close();
                Err(e)
            }
        }
    }
}

/// Plaintext received and not yet taken as frames.
#[derive(Default)]
struct Inbox {
    plain: BytesMut,
    /// The peer sent `close_notify`.
    eof: bool,
}

/// Gives TLS one chunk of received bytes, and moves the plaintext it
/// yields into the inbox.
fn feed(
    tls: &mut rustls::Connection,
    mut chunk: &[u8],
    inbox: &mut Inbox,
) -> Result<(), LinkError> {
    while !chunk.is_empty() {
        let n = tls.read_tls(&mut chunk)?;
        if n == 0 {
            return Err(LinkError::Io(std::io::Error::other(
                "TLS took no bytes from the relayed stream",
            )));
        }
        tls.process_new_packets()
            .map_err(|e| LinkError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        let mut buf = [0u8; 16 * 1024];
        loop {
            match tls.reader().read(&mut buf) {
                Ok(0) => {
                    inbox.eof = true;
                    break;
                }
                Ok(n) => inbox.plain.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

/// Sends everything TLS has to send, in chunks of at most [`MAX_CHUNK`].
fn flush(tls: &mut rustls::Connection, carrier: &dyn Carrier) -> Result<(), LinkError> {
    if !tls.wants_write() {
        return Ok(());
    }
    let mut out = Vec::new();
    while tls.wants_write() {
        tls.write_tls(&mut out)?;
    }
    let out = Bytes::from(out);
    let mut at = 0;
    while at < out.len() {
        let end = (at + MAX_CHUNK).min(out.len());
        carrier.send(out.slice(at..end))?;
        at = end;
    }
    Ok(())
}

/// An established relayed connection: frames inside the TLS session.
struct RelayedConnection {
    peer: PeerId,
    max_frame_size: usize,
    /// The TLS state. Sending and receiving each hold it only briefly,
    /// never across an `await`.
    tls: Mutex<rustls::Connection>,
    carrier: Box<dyn Carrier>,
    inbox: tokio::sync::Mutex<Inbox>,
}

impl RelayedConnection {
    /// Takes the next whole frame from the inbox, if there is one.
    fn take_frame(&self, inbox: &mut Inbox) -> Result<Option<Bytes>, LinkError> {
        let Some(header) = inbox.plain.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_be_bytes(*header) as usize;
        if len > self.max_frame_size {
            return Err(LinkError::OversizedFrameReceived {
                max: self.max_frame_size,
            });
        }
        if inbox.plain.len() < 4 + len {
            return Ok(None);
        }
        inbox.plain.advance(4);
        Ok(Some(inbox.plain.split_to(len).freeze()))
    }
}

#[async_trait]
impl Connection for RelayedConnection {
    fn peer_id(&self) -> PeerId {
        self.peer
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        if frame.len() > self.max_frame_size {
            return Err(LinkError::FrameTooLarge {
                size: frame.len(),
                max: self.max_frame_size,
            });
        }
        // The carrier's flow control holds the sender back.
        self.carrier.ready().await;
        let mut tls = self.tls.lock().expect("tls lock");
        {
            let mut writer = tls.writer();
            writer.write_all(&(frame.len() as u32).to_be_bytes())?;
            writer.write_all(&frame)?;
        }
        flush(&mut tls, &*self.carrier)
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let mut inbox = self.inbox.lock().await;
        loop {
            if let Some(frame) = self.take_frame(&mut inbox)? {
                return Ok(Some(frame));
            }
            if inbox.eof {
                if inbox.plain.is_empty() {
                    return Ok(None);
                }
                return Err(LinkError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "the session ended inside a frame",
                )));
            }
            let Some(chunk) = self.carrier.recv().await else {
                return Err(LinkError::Io(std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    "the relayed stream ended",
                )));
            };
            let mut tls = self.tls.lock().expect("tls lock");
            let fed = feed(&mut tls, &chunk, &mut inbox);
            let flushed = flush(&mut tls, &*self.carrier);
            fed?;
            flushed?;
        }
    }

    async fn close(&self) {
        {
            let mut tls = self.tls.lock().expect("tls lock");
            tls.send_close_notify();
            let _ = flush(&mut tls, &*self.carrier);
        }
        self.carrier.close();
    }

    /// The carrier never waits for the peer but for its flow control, which
    /// ending the stream releases.
    fn abort(&self) {
        self.carrier.close();
    }

    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
        let tls = self.tls.lock().expect("tls lock");
        tls.export_keying_material([0; 32], label, Some(b""))
            .map_err(|e| LinkError::Handshake(format!("no keying material to export: {e}")))
    }
}
