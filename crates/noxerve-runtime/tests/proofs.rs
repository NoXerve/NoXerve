//! Admission by a shared secret over real QUIC links: the side that
//! accepts a link says nothing about itself before it has admitted the
//! peer, the secret never crosses a link, and a proof of it is good on its
//! own connection only.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use noxerve_runtime::client::{Client, ClientError, Connect};
use noxerve_runtime::net::{Connection, Link, LinkError, QuicLink};
use noxerve_runtime::wire::{self, Frame, Hello};
use noxerve_runtime::{
    Functions, PROOF_LABEL, PeerId, PeerKey, RefusedReason, Reply, SharedSecret, Side, Value,
    Worker,
};

const SERVICE: &str = "org.example.proofs";
const SECRET: &[u8] = b"the secret this group shares";
/// A detail of the worker, which a peer it has not admitted must not see.
const NAME: &str = "a name only the group sees";

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("timed out")
}

async fn worker() -> Worker {
    Worker::builder(SERVICE)
        .listen("quic://127.0.0.1:0")
        .admit_shared_secret(SharedSecret::new(SECRET).unwrap())
        .detail("name", NAME)
        .functions(Functions::new().add("p.ping", |_| async { Ok(Reply::new(Value::Null)) }))
        .start()
        .await
        .unwrap()
}

/// A QUIC connection to `worker` as the peer of `key`.
async fn dial(worker: &Worker, key: &PeerKey) -> Box<dyn Connection> {
    let addr = worker.addrs()[0].parse().unwrap();
    let link = QuicLink::new(key).unwrap();
    within(link.connect(&addr, None)).await.unwrap()
}

/// A client's hello, with `proof`.
fn hello(proof: Vec<u8>) -> Frame {
    Frame::Hello(Hello {
        proof,
        ..Hello::client()
    })
}

/// Sends `frame` on `conn`.
async fn send(conn: &dyn Connection, frame: &Frame) {
    conn.send(wire::encode(frame).unwrap()).await.unwrap();
}

/// Every frame `conn` receives until it closes, as sent.
async fn rest(conn: &dyn Connection) -> Vec<Bytes> {
    let mut frames = Vec::new();
    while let Ok(Some(bytes)) = within(conn.recv()).await {
        frames.push(bytes);
    }
    frames
}

fn contains(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|w| w == part)
}

/// A connection that keeps a copy of every frame it sends.
struct Tapped {
    conn: Box<dyn Connection>,
    sent: Arc<Mutex<Vec<Bytes>>>,
}

#[async_trait]
impl Connection for Tapped {
    fn peer_id(&self) -> PeerId {
        self.conn.peer_id()
    }
    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        self.sent.lock().unwrap().push(frame.clone());
        self.conn.send(frame).await
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        self.conn.recv().await
    }
    async fn close(&self) {
        self.conn.close().await
    }
    fn abort(&self) {
        self.conn.abort()
    }
    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
        self.conn.export(label)
    }
}

/// A client that holds the secret, over a connection whose frames are
/// kept: its hello, as sent.
async fn honest_client(worker: &Worker, key: &Arc<PeerKey>) -> (Client, Bytes) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let conn = Tapped {
        conn: dial(worker, key).await,
        sent: sent.clone(),
    };
    let options = Connect {
        key: Some(key.clone()),
        secret: Some(SharedSecret::new(SECRET).unwrap()),
        ..Connect::default()
    };
    let client = within(Client::with(Box::new(conn), &options))
        .await
        .unwrap();
    let first = sent.lock().unwrap()[0].clone();
    (client, first)
}

/// A peer the worker does not admit, as a client or as a worker of its own
/// service, gets the refusal and nothing else: no hello, so neither the
/// worker's service, package, addresses, start nor detail.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_is_not_admitted_learns_nothing_of_the_worker() {
    let w = worker().await;
    let Frame::Hello(mut as_worker) = hello(vec![7; 32]) else {
        unreachable!()
    };
    as_worker.service = Some(SERVICE.into());
    as_worker.listen = Some("quic://127.0.0.1:9".into());
    as_worker.incarnation = Some(1);
    for first in [hello(Vec::new()), Frame::Hello(as_worker)] {
        let conn = dial(&w, &PeerKey::generate().unwrap()).await;
        send(&*conn, &first).await;
        let frames = rest(&*conn).await;
        let decoded: Vec<Frame> = frames.iter().map(|b| wire::decode(b).unwrap()).collect();
        assert!(
            matches!(&decoded[..], [Frame::Refused(r)] if r.reason == RefusedReason::Denied),
            "a peer that is not admitted received {decoded:?}"
        );
        for bytes in &frames {
            for told in [SECRET, SERVICE.as_bytes(), NAME.as_bytes()] {
                assert!(!contains(bytes, told), "the refusal tells {told:?}");
            }
        }
    }
    w.shutdown().await;
}

/// Neither the client's hello nor the worker's carries the secret, and
/// each proves it holds it.
#[tokio::test(flavor = "multi_thread")]
async fn the_secret_never_crosses_the_link() {
    let w = worker().await;
    let key = Arc::new(PeerKey::generate().unwrap());
    let (mut client, mine) = honest_client(&w, &key).await;
    assert!(
        !contains(&mine, SECRET),
        "the client's hello carries the secret"
    );
    let Frame::Hello(sent) = wire::decode(&mine).unwrap() else {
        panic!("the client's first frame is no hello");
    };
    assert_eq!(sent.proof.len(), 32);

    // The worker's hello, which it sends once it admitted the client's.
    let conn = dial(&w, &key).await;
    let exported = conn.export(PROOF_LABEL).unwrap();
    let secret = SharedSecret::new(SECRET).unwrap();
    let mine = secret.proof(&exported, Side::Opened, &key.peer_id());
    send(&*conn, &hello(mine.to_vec())).await;
    let theirs = within(conn.recv()).await.unwrap().unwrap();
    assert!(
        !contains(&theirs, SECRET),
        "the worker's hello carries the secret"
    );
    let Frame::Hello(told) = wire::decode(&theirs).unwrap() else {
        panic!("the worker answered an admitted hello with no hello");
    };
    assert_eq!(told.service.as_deref(), Some(SERVICE));
    assert_eq!(
        told.proof,
        secret.proof(&exported, Side::Accepted, &conn.peer_id())
    );

    client.call("p.ping", vec![]).await.unwrap();
    w.shutdown().await;
}

/// A proof that an honest client sent on one connection is refused on
/// another one of the same peer key: it is bound to its connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_replayed_on_another_connection_is_refused() {
    let w = worker().await;
    let key = Arc::new(PeerKey::generate().unwrap());
    let (_client, first) = honest_client(&w, &key).await;
    let Frame::Hello(taken) = wire::decode(&first).unwrap() else {
        panic!("the client's first frame is no hello");
    };

    let conn = dial(&w, &key).await;
    send(&*conn, &hello(taken.proof)).await;
    let decoded: Vec<Frame> = (rest(&*conn).await.iter())
        .map(|b| wire::decode(b).unwrap())
        .collect();
    assert!(
        matches!(&decoded[..], [Frame::Refused(r)] if r.reason == RefusedReason::Denied),
        "a replayed proof got {decoded:?}"
    );
    w.shutdown().await;
}

/// A client with another secret is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_secret_is_refused() {
    let w = worker().await;
    let options = Connect {
        secret: Some(SharedSecret::new(b"a wrong guess of the secret".to_vec()).unwrap()),
        ..Connect::default()
    };
    let refused = within(Client::connect(&w.addrs()[0], &options))
        .await
        .err()
        .expect("a wrong secret is admitted");
    assert!(
        matches!(
            refused,
            ClientError::Refused {
                reason: RefusedReason::Denied,
                ..
            }
        ),
        "{refused}"
    );
    w.shutdown().await;
}
