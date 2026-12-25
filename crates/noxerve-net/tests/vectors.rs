//! Checks peer IDs, frames and both link handshakes against
//! `spec/vectors/net.json` (see `docs/protocol.md`, sections 2 to 4).
//!
//! The link tests play one side of a connection by hand, from the bytes the
//! specification gives, against the crate's driver on the other side.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-net --test vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use noxerve_net::{LinkAddr, PeerId, PeerKey};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/net.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

fn bytes32(s: &str) -> [u8; 32] {
    unhex(s).try_into().expect("32 bytes")
}

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/net.json");
    serde_json::from_str(&text).expect("valid JSON")
}

/// The PKCS#8 v1 prefix of an Ed25519 private key (RFC 8410); the 32-byte
/// seed follows it.
const PKCS8_V1_PREFIX: &str = "302e020100300506032b657004220420";

fn key_from_seed(seed: &str) -> PeerKey {
    PeerKey::from_pkcs8_der(&unhex(&format!("{PKCS8_V1_PREFIX}{seed}"))).unwrap()
}

fn frame_encoding(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

/// Fails a test instead of hanging it.
async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

/// The frame cases: (payload, encoding).
fn frames(vectors: &Json) -> Vec<(Vec<u8>, Vec<u8>)> {
    vectors["frames"]["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                unhex(c["payload"].as_str().unwrap()),
                unhex(c["encoding"].as_str().unwrap()),
            )
        })
        .collect()
}

#[test]
fn peer_ids_match() {
    let vectors = load();
    assert_eq!(vectors["pkcs8_v1_prefix"], PKCS8_V1_PREFIX);
    for case in vectors["peer_keys"].as_array().unwrap() {
        let key = key_from_seed(case["seed"].as_str().unwrap());
        let public = bytes32(case["public_key"].as_str().unwrap());
        assert_eq!(key.public_key(), public);
        let id = PeerId::from_public_key(&public);
        assert_eq!(key.peer_id(), id);
        let text = case["peer_id"].as_str().unwrap();
        assert_eq!(id.to_string(), text);
        assert_eq!(text.parse::<PeerId>().unwrap(), id);
        assert_eq!(hex(id.as_bytes()), text);
    }
    for bad in vectors["peer_id_text_invalid"].as_array().unwrap() {
        let bad = bad["text"].as_str().unwrap();
        assert!(bad.parse::<PeerId>().is_err(), "{bad} parsed");
    }
}

#[test]
fn frame_encodings_are_consistent() {
    for (payload, encoding) in frames(&load()) {
        assert_eq!(frame_encoding(&payload), encoding);
    }
}

#[test]
fn link_addresses_match() {
    let vectors = load();
    for case in vectors["link_addrs"]["valid"].as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        let addr: LinkAddr = text.parse().unwrap();
        assert_eq!(addr.scheme(), case["scheme"].as_str().unwrap(), "{text}");
        assert_eq!(
            addr.to_string(),
            case["canonical"].as_str().unwrap(),
            "{text}"
        );
    }
    for bad in vectors["link_addrs"]["invalid"].as_array().unwrap() {
        let bad = bad.as_str().unwrap();
        assert!(bad.parse::<LinkAddr>().is_err(), "{bad} parsed");
    }
}

/// The plain check of RFC 8032, as ring makes it: it refuses neither keys
/// nor `R` of small order, which the protocol's strict rules do.
fn plain_verify(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(message, signature)
        .is_ok()
}

/// A forged message 2 under a public key of small order (the point of
/// order 4 encoded as 32 zero bytes), with the signature `R` = that point
/// and `S = 0`, for a connecting side's key and challenge: the first
/// accepting challenge `[i; 32]` for which the plain check accepts it.
fn small_order_hello(header: &[u8], label_a: &[u8], c_challenge: &[u8], c_pub: &[u8]) -> Vec<u8> {
    let (weak, signature) = ([0u8; 32], [0u8; 64]);
    (0..=255u8)
        .map(|i| [i; 32])
        .find(|a| {
            let t_a = [label_a, a, c_challenge, &weak, c_pub].concat();
            plain_verify(&weak, &t_a, &signature)
        })
        .map(|a| [header, &weak, &a, &signature].concat())
        .expect("the plain check accepts about one challenge in four")
}

/// The label of what a Unix link exports, and the label the vectors
/// export under: the one of a hello's proof.
const LABEL_EXPORTER: &[u8] = b"noxerve unix link v1: exporter";
const EXPORTED: &[u8] = b"EXPORTER-noxerve hello proof";

/// What a Unix link exports under `label` (protocol.md, section 4.3.6).
fn unix_export(c: &[u8], a: &[u8], c_pub: &[u8], a_pub: &[u8], label: &[u8]) -> Vec<u8> {
    let parts = [LABEL_EXPORTER, c, a, c_pub, a_pub, label].concat();
    ring::digest::digest(&ring::digest::SHA256, &parts)
        .as_ref()
        .to_vec()
}

/// The Unix handshake messages, rebuilt from the keys and challenges.
#[test]
fn unix_handshake_messages_match() {
    let unix = &load()["unix"];
    let header = unhex(unix["header"].as_str().unwrap());
    let label_a = unhex(unix["label_accepting"].as_str().unwrap());
    let label_c = unhex(unix["label_connecting"].as_str().unwrap());
    let c_key = key_from_seed(unix["connecting"]["seed"].as_str().unwrap());
    let a_key = key_from_seed(unix["accepting"]["seed"].as_str().unwrap());
    let c_challenge = unhex(unix["connecting"]["challenge"].as_str().unwrap());
    let a_challenge = unhex(unix["accepting"]["challenge"].as_str().unwrap());
    let (c_pub, a_pub) = (c_key.public_key(), a_key.public_key());

    let t_a = [&label_a[..], &a_challenge, &c_challenge, &a_pub, &c_pub].concat();
    let t_c = [&label_c[..], &c_challenge, &a_challenge, &c_pub, &a_pub].concat();
    let m = &unix["messages"];
    assert_eq!(hex(&t_a), unix["transcript_accepting"].as_str().unwrap());
    assert_eq!(hex(&t_c), unix["transcript_connecting"].as_str().unwrap());
    assert_eq!(
        hex(&[&header[..], &c_pub, &c_challenge].concat()),
        m["1_connecting_hello"].as_str().unwrap()
    );
    assert_eq!(
        hex(&[&header[..], &a_pub, &a_challenge, &a_key.sign(&t_a)].concat()),
        m["2_accepting_hello"].as_str().unwrap()
    );
    assert_eq!(
        hex(&c_key.sign(&t_c)),
        m["3_connecting_signature"].as_str().unwrap()
    );
    assert_eq!(unhex(m["4_status"].as_str().unwrap()), [0]);
    assert_eq!(
        unhex(unix["label_exporter"].as_str().unwrap()),
        LABEL_EXPORTER
    );
    let exported = &unix["exported"];
    let label = unhex(exported["label"].as_str().unwrap());
    assert_eq!(
        hex(&unix_export(
            &c_challenge,
            &a_challenge,
            &c_pub,
            &a_pub,
            &label
        )),
        exported["value"].as_str().unwrap()
    );

    // The forged message 2 under a key of small order: the plain check of
    // RFC 8032 accepts its signature, the strict rules of section 2.1 do not.
    let weak = &unix["small_order_key"];
    let hello = unhex(weak["2_accepting_hello"].as_str().unwrap());
    assert_eq!(
        hello,
        small_order_hello(&header, &label_a, &c_challenge, &c_pub)
    );
    assert_eq!(hex(&hello[4..36]), weak["public_key"].as_str().unwrap());
    let t_a = [
        &label_a[..],
        &hello[36..68],
        &c_challenge,
        &hello[4..36],
        &c_pub,
    ]
    .concat();
    assert!(plain_verify(&hello[4..36], &t_a, &hello[68..]));
}

#[cfg(unix)]
mod unix {
    use super::*;
    use noxerve_net::{Connection, Link, LinkError, UnixLink};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{UnixListener, UnixStream};

    fn verify(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
        plain_verify(public, message, signature)
    }

    async fn read_n(stream: &mut UnixStream, n: usize) -> Vec<u8> {
        let mut buf = vec![0u8; n];
        stream.read_exact(&mut buf).await.unwrap();
        buf
    }

    /// Exchanges the vectors' frames over an established connection: the
    /// raw side writes encodings, the driver's side receives payloads, and
    /// the other way round.
    async fn exchange_frames(raw: &mut UnixStream, conn: &dyn Connection, vectors: &Json) {
        for (payload, encoding) in frames(vectors) {
            raw.write_all(&encoding).await.unwrap();
            assert_eq!(conn.recv().await.unwrap().unwrap(), payload);
            conn.send(Bytes::from(payload)).await.unwrap();
            assert_eq!(read_n(raw, encoding.len()).await, encoding);
        }
        // The largest frame passes; one byte more breaks the connection.
        let max = vectors["frames"]["default_max_frame_size"]
            .as_u64()
            .unwrap() as usize;
        let largest = vec![0x5a; max];
        // Written while the other side reads: a socket buffer is smaller.
        let encoded = frame_encoding(&largest);
        let (written, received) = tokio::join!(raw.write_all(&encoded), conn.recv());
        written.unwrap();
        assert_eq!(received.unwrap().unwrap().len(), max);
        let too_large = unhex(vectors["frames"]["too_large_header"].as_str().unwrap());
        raw.write_all(&too_large).await.unwrap();
        assert!(matches!(
            conn.recv().await,
            Err(LinkError::OversizedFrameReceived { .. })
        ));
    }

    /// A hand-written connecting side against the driver's accepting side.
    #[tokio::test]
    async fn connecting_by_hand() {
        let vectors = load();
        let unix = &vectors["unix"];
        let m = &unix["messages"];
        let a_key = Arc::new(key_from_seed(unix["accepting"]["seed"].as_str().unwrap()));
        let c_key = key_from_seed(unix["connecting"]["seed"].as_str().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let addr = LinkAddr::unix(dir.path().join("a.sock"));
        let listener = UnixLink::new(a_key.clone()).listen(&addr).await.unwrap();

        within(async {
            let mut raw = UnixStream::connect(dir.path().join("a.sock"))
                .await
                .unwrap();
            // 1. Our hello, exactly as in the vectors.
            raw.write_all(&unhex(m["1_connecting_hello"].as_str().unwrap()))
                .await
                .unwrap();
            // 2. Its hello: header, its key, a fresh challenge, its signature.
            let reply = read_n(&mut raw, 4 + 32 + 32 + 64).await;
            assert_eq!(hex(&reply[..4]), unix["header"].as_str().unwrap());
            assert_eq!(reply[4..36], a_key.public_key());
            let a_challenge = &reply[36..68];
            let c_challenge = unhex(unix["connecting"]["challenge"].as_str().unwrap());
            let label_a = unhex(unix["label_accepting"].as_str().unwrap());
            let label_c = unhex(unix["label_connecting"].as_str().unwrap());
            let (a_pub, c_pub) = (a_key.public_key(), c_key.public_key());
            let t_a = [&label_a[..], a_challenge, &c_challenge, &a_pub, &c_pub].concat();
            assert!(verify(&a_pub, &t_a, &reply[68..]));
            // 3. Our signature.
            let t_c = [&label_c[..], &c_challenge, a_challenge, &c_pub, &a_pub].concat();
            raw.write_all(&c_key.sign(&t_c)).await.unwrap();
            // 4. The status byte.
            assert_eq!(
                read_n(&mut raw, 1).await,
                unhex(m["4_status"].as_str().unwrap())
            );

            let conn = listener.accept().await.unwrap();
            assert_eq!(conn.peer_id(), c_key.peer_id());
            assert_eq!(
                conn.export(EXPORTED).unwrap().to_vec(),
                unix_export(&c_challenge, a_challenge, &c_pub, &a_pub, EXPORTED)
            );
            exchange_frames(&mut raw, &*conn, &vectors).await;
        })
        .await;
    }

    /// A hand-written accepting side against the driver's connecting side.
    #[tokio::test]
    async fn accepting_by_hand() {
        let vectors = load();
        let unix = &vectors["unix"];
        let a_key = key_from_seed(unix["accepting"]["seed"].as_str().unwrap());
        let c_key = Arc::new(key_from_seed(unix["connecting"]["seed"].as_str().unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        let raw_listener = UnixListener::bind(&path).unwrap();
        let link = UnixLink::new(c_key.clone());
        let addr = LinkAddr::unix(&path);

        within(async {
            let connecting = link.connect(&addr, Some(a_key.peer_id()));
            let accepting = async {
                let (mut raw, _) = raw_listener.accept().await.unwrap();
                // 1. Its hello: header, its key, a fresh challenge.
                let hello = read_n(&mut raw, 4 + 32 + 32).await;
                assert_eq!(hex(&hello[..4]), unix["header"].as_str().unwrap());
                assert_eq!(hello[4..36], c_key.public_key());
                let c_challenge = hello[36..].to_vec();
                // 2. Our hello and signature, with the vectors' challenge.
                let a_challenge = unhex(unix["accepting"]["challenge"].as_str().unwrap());
                let label_a = unhex(unix["label_accepting"].as_str().unwrap());
                let label_c = unhex(unix["label_connecting"].as_str().unwrap());
                let (a_pub, c_pub) = (a_key.public_key(), c_key.public_key());
                let t_a = [&label_a[..], &a_challenge, &c_challenge, &a_pub, &c_pub].concat();
                let header = unhex(unix["header"].as_str().unwrap());
                raw.write_all(&[&header[..], &a_pub, &a_challenge, &a_key.sign(&t_a)].concat())
                    .await
                    .unwrap();
                // 3. Its signature.
                let signature = read_n(&mut raw, 64).await;
                let t_c = [&label_c[..], &c_challenge, &a_challenge, &c_pub, &a_pub].concat();
                assert!(verify(&c_pub, &t_c, &signature));
                // 4. Admitted.
                raw.write_all(&[0]).await.unwrap();
                let exported = unix_export(&c_challenge, &a_challenge, &c_pub, &a_pub, EXPORTED);
                (raw, exported)
            };
            let (conn, (mut raw, exported)) = tokio::join!(connecting, accepting);
            let conn = conn.unwrap();
            assert_eq!(conn.peer_id(), a_key.peer_id());
            assert_eq!(conn.export(EXPORTED).unwrap().to_vec(), exported);
            exchange_frames(&mut raw, &*conn, &vectors).await;
        })
        .await;
    }

    /// A hand-written accepting side under a public key of small order,
    /// whose forged signature the plain check of RFC 8032 accepts for the
    /// driver's challenge: the driver refuses it, with no expected peer and
    /// an admission hook that admits everyone (regression: the fuzz target
    /// unix_handshake completed such a handshake).
    #[tokio::test]
    async fn small_order_key_is_refused() {
        let vectors = load();
        let unix = &vectors["unix"];
        let c_key = Arc::new(key_from_seed(unix["connecting"]["seed"].as_str().unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        let raw_listener = UnixListener::bind(&path).unwrap();
        let link = UnixLink::new(c_key.clone());
        let addr = LinkAddr::unix(&path);
        within(async {
            let connecting = link.connect(&addr, None);
            let accepting = async {
                let (mut raw, _) = raw_listener.accept().await.unwrap();
                let hello = read_n(&mut raw, 68).await;
                let label_a = unhex(unix["label_accepting"].as_str().unwrap());
                let forged = small_order_hello(&hello[..4], &label_a, &hello[36..], &hello[4..36]);
                raw.write_all(&forged).await.unwrap();
                // The driver closes without sending message 3.
                let mut message_3 = [0u8; 64];
                let read = raw.read(&mut message_3).await.unwrap();
                assert_eq!(read, 0, "the driver sent message 3");
            };
            let (conn, ()) = tokio::join!(connecting, accepting);
            assert!(
                matches!(conn, Err(LinkError::Handshake(_))),
                "{:?}",
                conn.map(|c| c.peer_id())
            );
        })
        .await;
    }

    /// Status byte 1 means the connecting side was not admitted.
    #[tokio::test]
    async fn refusal_by_status_byte() {
        let vectors = load();
        let unix = &vectors["unix"];
        let a_key = key_from_seed(unix["accepting"]["seed"].as_str().unwrap());
        let c_key = Arc::new(key_from_seed(unix["connecting"]["seed"].as_str().unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        let raw_listener = UnixListener::bind(&path).unwrap();
        let link = UnixLink::new(c_key.clone());
        let addr = LinkAddr::unix(&path);
        within(async {
            let connecting = link.connect(&addr, None);
            let accepting = async {
                let (mut raw, _) = raw_listener.accept().await.unwrap();
                let hello = read_n(&mut raw, 68).await;
                let c_challenge = &hello[36..];
                let a_challenge = [7u8; 32];
                let label_a = unhex(unix["label_accepting"].as_str().unwrap());
                let (a_pub, c_pub) = (a_key.public_key(), c_key.public_key());
                let t_a = [&label_a[..], &a_challenge, c_challenge, &a_pub, &c_pub].concat();
                raw.write_all(&[&hello[..4], &a_pub, &a_challenge, &a_key.sign(&t_a)].concat())
                    .await
                    .unwrap();
                read_n(&mut raw, 64).await;
                raw.write_all(&unhex(unix["status_not_admitted"].as_str().unwrap()))
                    .await
                    .unwrap();
                raw
            };
            let (conn, _raw) = tokio::join!(connecting, accepting);
            assert!(matches!(conn, Err(LinkError::NotAdmitted(_))));
        })
        .await;
    }
}

mod quic {
    use super::*;
    use noxerve_net::{Link, QuicLink};
    use quinn::crypto::rustls::QuicClientConfig;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{
        CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime,
    };
    use rustls::{DigitallySignedStruct, SignatureScheme};

    /// Accepts any certificate: the test checks the peer ID itself.
    #[derive(Debug)]
    pub(super) struct AnyServer(pub(super) Arc<rustls::crypto::CryptoProvider>);

    impl ServerCertVerifier for AnyServer {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("TLS 1.2".into()))
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
    }

    /// A TLS client configuration written from the specification: a
    /// self-signed Ed25519 certificate, TLS 1.3, the given ALPN.
    pub(super) fn tls_client(key: &PeerKey, alpn: &[u8]) -> rustls::ClientConfig {
        let der = PrivatePkcs8KeyDer::from(key.to_pkcs8_der().to_vec());
        let signer =
            rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&der, &rcgen::PKCS_ED25519).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["any.name".to_owned()])
            .unwrap()
            .self_signed(&signer)
            .unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyServer(provider)))
            .with_client_auth_cert(vec![cert.der().clone()], PrivateKeyDer::Pkcs8(der))
            .unwrap();
        tls.alpn_protocols = vec![alpn.to_vec()];
        tls
    }

    /// A QUIC client written from the specification.
    fn client_config(key: &PeerKey, alpn: &[u8]) -> quinn::ClientConfig {
        let tls = tls_client(key, alpn);
        quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()))
    }

    /// Whether `future` completes at once.
    fn ready<F: std::future::Future>(future: F) -> bool {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        std::pin::pin!(future).poll(&mut cx).is_ready()
    }

    fn peer_of(conn: &quinn::Connection) -> PeerId {
        let certs = conn
            .peer_identity()
            .unwrap()
            .downcast::<Vec<CertificateDer<'static>>>()
            .unwrap();
        let (_, x509) = x509_parser::parse_x509_certificate(certs[0].as_ref()).unwrap();
        let public: [u8; 32] = x509
            .public_key()
            .subject_public_key
            .data
            .as_ref()
            .try_into()
            .unwrap();
        PeerId::from_public_key(&public)
    }

    #[tokio::test]
    async fn connecting_by_hand() {
        let vectors = load();
        let q = &vectors["quic"];
        let unix = &vectors["unix"];
        let a_key = key_from_seed(unix["accepting"]["seed"].as_str().unwrap());
        let c_key = key_from_seed(unix["connecting"]["seed"].as_str().unwrap());
        let listener = QuicLink::new(&a_key)
            .unwrap()
            .listen(&"quic://127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let LinkAddr::Quic { port, .. } = listener.local_addr() else {
            panic!("not a QUIC address");
        };
        let target = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let alpn = unhex(q["alpn"].as_str().unwrap());
        let server_name = q["server_name"].as_str().unwrap();

        within(async {
            // Another ALPN fails the handshake.
            let wrong = endpoint
                .connect_with(client_config(&c_key, b"h3"), target, server_name)
                .unwrap()
                .await;
            assert!(wrong.is_err(), "a foreign ALPN was accepted");

            let conn = endpoint
                .connect_with(client_config(&c_key, &alpn), target, server_name)
                .unwrap()
                .await
                .unwrap();
            assert_eq!(peer_of(&conn), a_key.peer_id());
            let (mut send, mut recv) = conn.open_bi().await.unwrap();
            // The accepting side allows this one bidirectional stream and
            // no other, and no unidirectional stream.
            let bidi = q["initial_max_streams_bidi_accepting"].as_u64().unwrap();
            assert_eq!(bidi, 1);
            assert_eq!(q["initial_max_streams_uni"].as_u64().unwrap(), 0);
            assert!(!ready(conn.open_bi()), "a second stream was allowed");
            assert!(
                !ready(conn.open_uni()),
                "a unidirectional stream was allowed"
            );
            let header = unhex(q["stream_header"].as_str().unwrap());
            send.write_all(&header).await.unwrap();
            let mut theirs = [0u8; 4];
            recv.read_exact(&mut theirs).await.unwrap();
            assert_eq!(theirs[..], header[..]);

            let accepted = listener.accept().await.unwrap();
            assert_eq!(accepted.peer_id(), c_key.peer_id());
            for (payload, encoding) in frames(&vectors) {
                send.write_all(&encoding).await.unwrap();
                assert_eq!(accepted.recv().await.unwrap().unwrap(), payload);
                accepted.send(Bytes::from(payload)).await.unwrap();
                let mut raw = vec![0u8; encoding.len()];
                recv.read_exact(&mut raw).await.unwrap();
                assert_eq!(raw, encoding);
            }
            // A normal close (application error code 0) ends the frames.
            let normal = q["close_normal"].as_u64().unwrap() as u32;
            send.finish().unwrap();
            conn.close(quinn::VarInt::from_u32(normal), b"");
            assert!(accepted.recv().await.unwrap().is_none());
        })
        .await;
    }
}

mod relay {
    use super::*;
    use noxerve_net::{Carrier, LinkError, RelaySession};
    use std::io::{Read, Write};
    use tokio::sync::mpsc;

    /// The accepting end's side of an in-memory stream.
    struct End {
        tx: mpsc::UnboundedSender<Bytes>,
        rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Bytes>>,
    }

    #[async_trait::async_trait]
    impl Carrier for End {
        fn send(&self, chunk: Bytes) -> Result<(), LinkError> {
            self.tx.send(chunk).map_err(|_| LinkError::Closed)
        }
        async fn recv(&self) -> Option<Bytes> {
            self.rx.lock().await.recv().await
        }
        fn close(&self) {}
    }

    /// Plays the opening end of a relayed stream by hand: a TLS client
    /// written from the specification, the vectors' ALPN and header.
    #[tokio::test]
    async fn opening_by_hand() {
        let vectors = load();
        let r = &vectors["relay"];
        let unix = &vectors["unix"];
        let a_key = key_from_seed(unix["accepting"]["seed"].as_str().unwrap());
        let c_key = key_from_seed(unix["connecting"]["seed"].as_str().unwrap());
        let alpn = unhex(r["alpn"].as_str().unwrap());
        let header = unhex(r["stream_header"].as_str().unwrap());
        let max_chunk = r["max_chunk"].as_u64().unwrap() as usize;

        let (to_end, end_rx) = mpsc::unbounded_channel();
        let (end_tx, mut from_end) = mpsc::unbounded_channel::<Bytes>();
        let end = End {
            tx: end_tx,
            rx: tokio::sync::Mutex::new(end_rx),
        };
        let session = RelaySession::new(&a_key).unwrap();
        let expected = c_key.peer_id();
        let accepting =
            tokio::spawn(async move { session.accept(Box::new(end), Some(expected)).await });

        let config = super::quic::tls_client(&c_key, &alpn);
        let name = rustls::pki_types::ServerName::try_from(r["server_name"].as_str().unwrap())
            .unwrap()
            .to_owned();
        let mut tls = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut plain = Vec::new();
        within(async {
            // Runs TLS until `done` holds, passing chunks both ways.
            let mut pump =
                async |tls: &mut rustls::ClientConnection,
                       plain: &mut Vec<u8>,
                       done: &dyn Fn(&rustls::ClientConnection, &[u8]) -> bool| {
                    loop {
                        while tls.wants_write() {
                            let mut out = Vec::new();
                            tls.write_tls(&mut out).unwrap();
                            for chunk in out.chunks(max_chunk) {
                                to_end.send(Bytes::copy_from_slice(chunk)).unwrap();
                            }
                        }
                        if done(tls, plain) {
                            return;
                        }
                        let chunk = from_end.recv().await.expect("the end closed the stream");
                        assert!(chunk.len() <= max_chunk);
                        let mut rd = &chunk[..];
                        while !rd.is_empty() {
                            tls.read_tls(&mut rd).unwrap();
                            tls.process_new_packets().unwrap();
                        }
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = tls.reader().read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            plain.extend_from_slice(&buf[..n]);
                        }
                    }
                };
            pump(&mut tls, &mut plain, &|tls, _| !tls.is_handshaking()).await;
            assert_eq!(tls.alpn_protocol(), Some(&alpn[..]));
            let certs = tls.peer_certificates().unwrap();
            let (_, x509) = x509_parser::parse_x509_certificate(certs[0].as_ref()).unwrap();
            let public: [u8; 32] = x509
                .public_key()
                .subject_public_key
                .data
                .as_ref()
                .try_into()
                .unwrap();
            assert_eq!(PeerId::from_public_key(&public), a_key.peer_id());

            // Both headers, then frames as on every link.
            tls.writer().write_all(&header).unwrap();
            pump(&mut tls, &mut plain, &|_, plain| plain.len() >= 4).await;
            assert_eq!(plain[..4], header[..]);
            plain.drain(..4);
            let accepted = accepting.await.unwrap().unwrap();
            assert_eq!(accepted.peer_id(), c_key.peer_id());
            // Both ends export the same: the TLS exporter of RFC 8446.
            let exported = tls
                .export_keying_material([0; 32], b"label", Some(b""))
                .unwrap();
            assert_eq!(accepted.export(b"label").unwrap(), exported);
            for (payload, encoding) in frames(&vectors) {
                tls.writer().write_all(&encoding).unwrap();
                pump(&mut tls, &mut plain, &|_, _| true).await;
                assert_eq!(accepted.recv().await.unwrap().unwrap(), payload);
                accepted.send(Bytes::from(payload)).await.unwrap();
                let n = encoding.len();
                pump(&mut tls, &mut plain, &|_, plain| plain.len() >= n).await;
                assert_eq!(plain.drain(..n).collect::<Vec<_>>(), encoding);
            }
            // close_notify ends the frames.
            tls.send_close_notify();
            pump(&mut tls, &mut plain, &|_, _| true).await;
            assert!(accepted.recv().await.unwrap().is_none());
        })
        .await;
    }
}

/// Writes `spec/vectors/net.json`.
#[test]
#[ignore = "generates spec/vectors/net.json"]
fn generate_vectors() {
    // The secret keys of RFC 8032, section 7.1, tests 1 to 3.
    let seeds = [
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
    ];
    let peer_keys: Vec<Json> = seeds
        .iter()
        .enumerate()
        .map(|(i, seed)| {
            let key = key_from_seed(seed);
            json!({
                "name": format!("RFC 8032 test {}", i + 1),
                "seed": seed,
                "public_key": hex(&key.public_key()),
                "peer_id": key.peer_id().to_string(),
            })
        })
        .collect();
    let first_id = key_from_seed(seeds[0]).peer_id().to_string();
    let invalid_ids = vec![
        json!({ "why": "uppercase", "text": first_id.to_uppercase() }),
        json!({ "why": "63 digits", "text": &first_id[..63] }),
        json!({ "why": "65 digits", "text": format!("{first_id}0") }),
        json!({ "why": "a 0x prefix", "text": format!("0x{}", &first_id[..62]) }),
        json!({ "why": "not hexadecimal", "text": format!("g{}", &first_id[1..]) }),
        json!({ "why": "empty", "text": "" }),
    ];

    let max = noxerve_net::DEFAULT_MAX_FRAME_SIZE;
    let payloads: Vec<Vec<u8>> = vec![
        vec![],
        b"ping".to_vec(),
        vec![0],
        (0..=255u8).collect(),
        (0..300u32).map(|i| (i * 7 % 251) as u8).collect(),
    ];
    let frame_cases: Vec<Json> = payloads
        .iter()
        .map(|p| json!({ "payload": hex(p), "encoding": hex(&frame_encoding(p)) }))
        .collect();

    let header = b"NXU1";
    let label_a = b"noxerve unix link v1: accepting side";
    let label_c = b"noxerve unix link v1: connecting side";
    let c_key = key_from_seed(seeds[1]);
    let a_key = key_from_seed(seeds[2]);
    let c_challenge: Vec<u8> = (0..32u8).collect();
    let a_challenge: Vec<u8> = (0..32u8).map(|i| 0xff - i).collect();
    let (c_pub, a_pub) = (c_key.public_key(), a_key.public_key());
    let t_a = [&label_a[..], &a_challenge, &c_challenge, &a_pub, &c_pub].concat();
    let t_c = [&label_c[..], &c_challenge, &a_challenge, &c_pub, &a_pub].concat();

    let valid_addrs = [
        "quic://192.168.1.10:43100",
        "quic://[::1]:43100",
        "quic://[::]:0",
        "quic://node-3.example:43100",
        "unix:///run/noxerve/w1.sock",
    ];
    let invalid_addrs = [
        "192.168.1.10:43100",
        "tcp://1.2.3.4:5",
        "quic://1.2.3.4",
        "quic://:5",
        "quic://1.2.3.4:99999",
        "quic://::1:5",
        "quic://[::1:5",
        "quic://[nothost]:5",
        "quic://host/path:5",
        "unix://relative.sock",
    ];

    let out = json!({
        "about": "Peer keys, frames and links (docs/protocol.md, sections 2 to 4). Bytes are hex. A peer key's `seed` is the 32-byte Ed25519 secret key of RFC 8032; `pkcs8_v1_prefix` followed by the seed is its PKCS#8 v1 DER form. The Unix handshake uses `connecting` and `accepting` keys and fixed challenges; Ed25519 signatures are deterministic, so every message is fixed. `relay` is the end-to-end session of a relayed link (section 4.4).",
        "pkcs8_v1_prefix": PKCS8_V1_PREFIX,
        "peer_keys": peer_keys,
        "peer_id_text_invalid": invalid_ids,
        "frames": {
            "length_prefix": "4-byte unsigned big-endian length, then the payload",
            "default_max_frame_size": max,
            "too_large_header": hex(&((max + 1) as u32).to_be_bytes()),
            "cases": frame_cases,
        },
        "quic": {
            "alpn": hex(b"noxerve-link/1"),
            "alpn_text": "noxerve-link/1",
            "stream_header": hex(b"NXL1"),
            "server_name": "noxerve.invalid",
            "tls_version": "TLS 1.3",
            "signature_scheme": "ed25519 (0x0807)",
            "close_normal": 0,
            "close_protocol": 1,
            "close_protocol_reason": hex(b"frame too large"),
            "close_refused": 2,
            "close_refused_reason": hex(b"not admitted"),
            "initial_max_streams_bidi_accepting": 1,
            "initial_max_streams_bidi_connecting": 0,
            "initial_max_streams_uni": 0,
        },
        "relay": {
            "alpn": hex(noxerve_net::RELAY_ALPN),
            "alpn_text": "noxerve-relay/1",
            "stream_header": hex(&noxerve_net::RELAY_HEADER),
            "server_name": "noxerve.invalid",
            "tls_version": "TLS 1.3",
            "signature_scheme": "ed25519 (0x0807)",
            "client": "the end that opened the relayed stream",
            "session_tickets": 0,
            "max_chunk": noxerve_net::MAX_CHUNK,
        },
        "unix": {
            "header": hex(header),
            "label_accepting": hex(label_a),
            "label_connecting": hex(label_c),
            "label_exporter": hex(LABEL_EXPORTER),
            "exported": {
                "about": "What a link with this handshake exports under `label`: SHA-256(label_exporter || c || a || C_pub || A_pub || label) (section 4.3.6).",
                "label": hex(EXPORTED),
                "value": hex(&unix_export(&c_challenge, &a_challenge, &c_pub, &a_pub, EXPORTED)),
            },
            "status_admitted": "00",
            "status_not_admitted": "01",
            "connecting": { "seed": seeds[1], "public_key": hex(&c_pub), "challenge": hex(&c_challenge) },
            "accepting": { "seed": seeds[2], "public_key": hex(&a_pub), "challenge": hex(&a_challenge) },
            "transcript_accepting": hex(&t_a),
            "transcript_connecting": hex(&t_c),
            "messages": {
                "1_connecting_hello": hex(&[&header[..], &c_pub, &c_challenge].concat()),
                "2_accepting_hello": hex(&[&header[..], &a_pub, &a_challenge, &a_key.sign(&t_a)].concat()),
                "3_connecting_signature": hex(&c_key.sign(&t_c)),
                "4_status": "00",
            },
            "small_order_key": {
                "about": "A message 2 that a connecting side with the `connecting` key and challenge MUST refuse: `A_pub` is a point of small order (order 4, encoded as 32 zero bytes) and `sig_A` is `R` = that point with `S = 0`. The plain check of RFC 8032 accepts this signature over `T_A`; the strict rules of section 2.1 refuse the key.",
                "public_key": hex(&[0u8; 32]),
                "2_accepting_hello": hex(&small_order_hello(header, label_a, &c_challenge, &c_pub)),
            },
        },
        "link_addrs": {
            "valid": valid_addrs.iter().map(|t| {
                let addr: LinkAddr = t.parse().unwrap();
                json!({ "text": t, "scheme": addr.scheme(), "canonical": addr.to_string() })
            }).collect::<Vec<_>>(),
            "invalid": invalid_addrs,
        },
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}
