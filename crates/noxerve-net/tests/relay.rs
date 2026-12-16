//! The end-to-end session of a relayed link, over an in-memory relay that
//! passes chunks between two ends and can read or change them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use noxerve_net::{Carrier, Connection, LinkError, PeerId, PeerKey, RelaySession};
use tokio::sync::mpsc;

/// One end of an in-memory stream.
struct End {
    tx: Mutex<Option<mpsc::UnboundedSender<Bytes>>>,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Bytes>>,
}

#[async_trait]
impl Carrier for End {
    fn send(&self, chunk: Bytes) -> Result<(), LinkError> {
        match &*self.tx.lock().unwrap() {
            Some(tx) => tx.send(chunk).map_err(|_| LinkError::Closed),
            None => Err(LinkError::Closed),
        }
    }

    async fn recv(&self) -> Option<Bytes> {
        self.rx.lock().await.recv().await
    }

    fn close(&self) {
        self.tx.lock().unwrap().take();
    }
}

/// What the relay does to the chunks it passes: sees every chunk, by
/// direction (`true`: from the connecting end) and index, and returns what
/// it passes on.
type Middle = Arc<dyn Fn(bool, usize, Bytes) -> Bytes + Send + Sync>;

/// Two carriers joined by a relay task that applies `middle`.
fn relayed(middle: Middle) -> (Box<dyn Carrier>, Box<dyn Carrier>) {
    let (a_tx, mut a_out) = mpsc::unbounded_channel::<Bytes>();
    let (c_tx, mut c_out) = mpsc::unbounded_channel::<Bytes>();
    let (to_a, a_rx) = mpsc::unbounded_channel::<Bytes>();
    let (to_c, c_rx) = mpsc::unbounded_channel::<Bytes>();
    let m = middle.clone();
    tokio::spawn(async move {
        let mut i = 0;
        while let Some(chunk) = a_out.recv().await {
            if to_c.send(m(true, i, chunk)).is_err() {
                break;
            }
            i += 1;
        }
    });
    tokio::spawn(async move {
        let mut i = 0;
        while let Some(chunk) = c_out.recv().await {
            if to_a.send(middle(false, i, chunk)).is_err() {
                break;
            }
            i += 1;
        }
    });
    let end = |tx, rx| -> Box<dyn Carrier> {
        Box::new(End {
            tx: Mutex::new(Some(tx)),
            rx: tokio::sync::Mutex::new(rx),
        })
    };
    (end(a_tx, a_rx), end(c_tx, c_rx))
}

fn pass() -> Middle {
    Arc::new(|_, _, chunk| chunk)
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

/// Opens a session from `a` to `c` through `middle`.
async fn open(
    a: &PeerKey,
    c: &PeerKey,
    middle: Middle,
) -> (
    Result<Box<dyn Connection>, LinkError>,
    Result<Box<dyn Connection>, LinkError>,
) {
    let (a_end, c_end) = relayed(middle);
    let a_session = RelaySession::new(a).unwrap();
    let c_session = RelaySession::new(c).unwrap();
    let expected = c.peer_id();
    let from = a.peer_id();
    within(async {
        tokio::join!(
            a_session.connect(a_end, expected),
            c_session.accept(c_end, Some(from))
        )
    })
    .await
}

#[tokio::test]
async fn frames_cross_end_to_end() {
    let a = PeerKey::generate().unwrap();
    let c = PeerKey::generate().unwrap();
    let (a_conn, c_conn) = open(&a, &c, pass()).await;
    let (a_conn, c_conn) = (a_conn.unwrap(), c_conn.unwrap());
    assert_eq!(a_conn.peer_id(), c.peer_id());
    assert_eq!(c_conn.peer_id(), a.peer_id());

    within(async {
        let big = Bytes::from(vec![7u8; noxerve_net::DEFAULT_MAX_FRAME_SIZE]);
        for frame in [Bytes::new(), Bytes::from_static(b"ping"), big.clone()] {
            a_conn.send(frame.clone()).await.unwrap();
            assert_eq!(c_conn.recv().await.unwrap().unwrap(), frame);
            c_conn.send(frame.clone()).await.unwrap();
            assert_eq!(a_conn.recv().await.unwrap().unwrap(), frame);
        }
        let too_big = Bytes::from(vec![0u8; noxerve_net::DEFAULT_MAX_FRAME_SIZE + 1]);
        assert!(matches!(
            a_conn.send(too_big).await,
            Err(LinkError::FrameTooLarge { .. })
        ));
        // A normal close ends the frames on the other side.
        a_conn.close().await;
        assert!(c_conn.recv().await.unwrap().is_none());
    })
    .await;
}

#[tokio::test]
async fn the_relay_sees_no_plaintext() {
    let a = PeerKey::generate().unwrap();
    let c = PeerKey::generate().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
    let record = seen.clone();
    let middle: Middle = Arc::new(move |_, _, chunk: Bytes| {
        record.lock().unwrap().extend_from_slice(&chunk);
        chunk
    });
    let (a_conn, c_conn) = open(&a, &c, middle).await;
    let (a_conn, c_conn) = (a_conn.unwrap(), c_conn.unwrap());
    let secret = b"a secret that only the two ends may read";
    within(async {
        a_conn.send(Bytes::from_static(secret)).await.unwrap();
        assert_eq!(&c_conn.recv().await.unwrap().unwrap()[..], secret);
    })
    .await;
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    assert!(
        !seen.windows(secret.len()).any(|w| w == secret),
        "the relay saw the frame in the clear"
    );
}

#[tokio::test]
async fn a_changed_byte_ends_the_session() {
    let a = PeerKey::generate().unwrap();
    let c = PeerKey::generate().unwrap();
    // Pass the handshake, then flip one bit in the first chunk of
    // application data from the connecting end after it.
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let trigger = armed.clone();
    let middle: Middle = Arc::new(move |from_a, _, chunk: Bytes| {
        if from_a && trigger.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let mut bytes = chunk.to_vec();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            return Bytes::from(bytes);
        }
        chunk
    });
    let (a_conn, c_conn) = open(&a, &c, middle).await;
    let (a_conn, c_conn) = (a_conn.unwrap(), c_conn.unwrap());
    within(async {
        armed.store(true, std::sync::atomic::Ordering::SeqCst);
        a_conn
            .send(Bytes::from_static(b"transfer 10 to bob"))
            .await
            .unwrap();
        let got = c_conn.recv().await;
        assert!(got.is_err(), "a changed record was accepted: {got:?}");
    })
    .await;
}

#[tokio::test]
async fn the_wrong_peer_fails_the_handshake() {
    let a = PeerKey::generate().unwrap();
    let c = PeerKey::generate().unwrap();
    let other = PeerKey::generate().unwrap();
    // The connecting end expects another peer than the one that answers.
    let (a_end, c_end) = relayed(pass());
    let a_session = RelaySession::new(&a).unwrap();
    let c_session = RelaySession::new(&c).unwrap();
    let (a_conn, c_conn) = within(async {
        tokio::join!(
            a_session.connect(a_end, other.peer_id()),
            c_session.accept(c_end, Some(a.peer_id()))
        )
    })
    .await;
    assert!(
        matches!(a_conn, Err(LinkError::PeerMismatch { expected, actual }) if expected == other.peer_id() && actual == c.peer_id()),
        "{:?}",
        a_conn.err()
    );
    assert!(c_conn.is_err());

    // The accepting end expects another peer than the one that connects.
    let (a_end, c_end) = relayed(pass());
    let (a_conn, c_conn) = within(async {
        tokio::join!(
            a_session.connect(a_end, c.peer_id()),
            c_session.accept(c_end, Some(other.peer_id()))
        )
    })
    .await;
    assert!(matches!(c_conn, Err(LinkError::PeerMismatch { .. })));
    assert!(a_conn.is_err());
}

#[tokio::test]
async fn admission_refuses_at_either_end() {
    let a = PeerKey::generate().unwrap();
    let c = PeerKey::generate().unwrap();
    let a_id = a.peer_id();
    let (a_end, c_end) = relayed(pass());
    let a_session = RelaySession::new(&a).unwrap();
    let c_session = RelaySession::new(&c)
        .unwrap()
        .with_admission(move |peer: &PeerId| *peer != a_id);
    let (a_conn, c_conn) = within(async {
        tokio::join!(
            a_session.connect(a_end, c.peer_id()),
            c_session.accept(c_end, None)
        )
    })
    .await;
    assert!(matches!(c_conn, Err(LinkError::NotAdmitted(p)) if p == a_id));
    assert!(a_conn.is_err());
}

#[tokio::test]
async fn a_stream_that_ends_without_close_is_an_error() {
    let a = PeerKey::generate().unwrap();
    let c = PeerKey::generate().unwrap();
    let (a_end, c_end) = relayed(pass());
    let a_session = RelaySession::new(&a).unwrap();
    let c_session = RelaySession::new(&c).unwrap();
    let (a_conn, c_conn) = within(async {
        tokio::join!(
            a_session.connect(a_end, c.peer_id()),
            c_session.accept(c_end, None)
        )
    })
    .await;
    let c_conn = c_conn.unwrap();
    // The relay goes away: the connecting end's session drops without a
    // `close_notify`.
    drop(a_conn.unwrap());
    let got = within(c_conn.recv()).await;
    assert!(got.is_err(), "{got:?}");
}
