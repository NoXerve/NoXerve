//! Tests of the QUIC link: the peer ID that a certificate proves,
//! admission of proven peers only, and one stream per connection.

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

/// The socket that dials IPv6 addresses is IPv6 alone, so the port it
/// got stays free on IPv4, where a listener may want it.
#[tokio::test]
async fn the_ipv6_dialing_socket_leaves_ipv4_alone() {
    let link = QuicLink::new(&PeerKey::generate().unwrap()).unwrap();
    let port = link
        .client_endpoint(true)
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the port is free on IPv4");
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
    let (c, accepted) = tokio::join!(connecting, async { server.accept().await.unwrap().await });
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
