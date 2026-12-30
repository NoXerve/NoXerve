//! Admission by a shared secret over real QUIC links: the side that
//! accepts a link says nothing about itself before it has admitted the
//! peer, also while it joins, the secret never crosses a link, and a proof
//! of it is good on its own connection, and for its own side, only. A
//! hello carries an admission credential or none, and only a worker that
//! was admitted can say that a later start passed this one. A secret lets
//! a peer in only for what it grants, so a hello of the worker's service
//! needs one that grants `admit`, and every other hello one that grants
//! `connect`.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use noxerve_runtime::client::{Client, ClientError, Connect};
use noxerve_runtime::net::{Connection, Link, LinkError, Listener, QuicLink};
use noxerve_runtime::wire::{self, Frame, Hello, Refused};
use noxerve_runtime::{
    Decision, Founding, Functions, Grants, JoinError, PROOF_LABEL, PeerId, PeerKey, Presented,
    RefusedReason, Reply, SharedSecret, Side, Value, Worker, WorkerBuilder, WorkerError,
};

const SERVICE: &str = "org.example.proofs";
const SECRET: &[u8] = b"the secret this group shares";
/// The secret the group gives its clients, which grants `connect` alone.
const CLIENTS: &[u8] = b"the secret this group gives its clients";
/// A detail of the worker, which a peer it has not admitted must not see.
const NAME: &str = "a name only the group sees";

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("timed out")
}

fn builder() -> WorkerBuilder {
    Worker::builder(SERVICE)
        .shared_secret(
            SharedSecret::new(SECRET).unwrap(),
            Grants::ADMIT_AND_CONNECT,
        )
        .shared_secret(SharedSecret::new(CLIENTS).unwrap(), Grants::CONNECT)
        .admit_shared_secret()
        .detail("name", NAME)
        .functions(Functions::new().add("p.ping", |_| async { Ok(Reply::new(Value::Null)) }))
}

async fn worker() -> Worker {
    builder()
        .listen("quic://127.0.0.1:0")
        .start()
        .await
        .unwrap()
}

/// A QUIC listener with `key`, and its address.
async fn listener(key: &PeerKey) -> (Box<dyn Listener>, String) {
    let link = QuicLink::new(key).unwrap();
    let listener = link.listen(&"quic://127.0.0.1:0".parse().unwrap()).await;
    let listener = listener.unwrap();
    let at = listener.local_addr().to_string();
    (listener, at)
}

/// The next frame on `conn`.
async fn next(conn: &dyn Connection) -> Frame {
    wire::decode(&within(conn.recv()).await.unwrap().unwrap()).unwrap()
}

/// Asserts that a peer that sent `first` on `conn` gets a refusal for
/// `denied` and nothing else, and nothing of the worker.
async fn refused_alone(conn: &dyn Connection, first: &Frame) {
    send(conn, first).await;
    let frames = rest(conn).await;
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
async fn honest_client(
    worker: &Worker,
    key: &Arc<PeerKey>,
) -> (Result<Client, ClientError>, Bytes) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let conn = Tapped {
        conn: dial(worker, key).await,
        sent: sent.clone(),
    };
    let options = Connect::new()
        .with_key(key.clone())
        .with_secret(SharedSecret::new(SECRET).unwrap());
    let client = within(Client::with(Box::new(conn), &options)).await;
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
        refused_alone(&*conn, &first).await;
    }
    w.shutdown().await;
}

/// While a worker joins, the door it listens at tells a peer it does not
/// admit nothing either.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_is_not_admitted_learns_nothing_of_a_joining_worker() {
    // It asks a worker that never answers, and so waits at its door.
    let (_silent, at) = listener(&PeerKey::generate().unwrap()).await;
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let door = format!("quic://{}", socket.local_addr().unwrap());
    let joining = builder().listen_socket(socket).join(at);
    let joining = tokio::spawn(joining.founding(Founding::Wait).start());
    let key = PeerKey::generate().unwrap();
    let conn = within(
        QuicLink::new(&key)
            .unwrap()
            .connect(&door.parse().unwrap(), None),
    )
    .await;
    refused_alone(&*conn.unwrap(), &hello(vec![7; 32])).await;
    joining.abort();
}

/// A hello whose credential is no admission credential, such as a secret
/// sent by mistake, is refused, also with a good proof; and a client does
/// not send one.
#[tokio::test(flavor = "multi_thread")]
async fn a_credential_that_is_no_admission_credential_is_refused() {
    let w = worker().await;
    let key = PeerKey::generate().unwrap();
    let conn = dial(&w, &key).await;
    let exported = conn.export(PROOF_LABEL).unwrap();
    let secret = SharedSecret::new(SECRET).unwrap();
    let proof = secret.proof(&exported, Side::Opened, &key.peer_id());
    let Frame::Hello(mut raw) = hello(proof.to_vec()) else {
        unreachable!()
    };
    raw.credential = b"a raw secret where a credential goes".to_vec();
    refused_alone(&*conn, &Frame::Hello(raw)).await;

    let options = Connect::new().with_credential(b"a raw secret where a credential goes".to_vec());
    let refused = Client::connect(&w.addrs()[0], &options).await.err();
    assert!(
        matches!(refused, Some(ClientError::Invalid(_))),
        "{refused:?}"
    );
    w.shutdown().await;
}

/// Whoever answers at an address a worker joins through, without being a
/// worker it admits, cannot make it take a later start and set its state
/// aside by saying that a later one passed it.
#[tokio::test(flavor = "multi_thread")]
async fn only_an_admitted_worker_can_say_that_a_later_start_passed_this_one() {
    let dir = tempfile::tempdir().unwrap();
    let (key, data) = (dir.path().join("key"), dir.path().join("data"));
    let start = || builder().key_file(&key).data_dir(&data);
    start().start().await.unwrap().shutdown().await;

    let (listener, at) = listener(&PeerKey::generate().unwrap()).await;
    let joining = tokio::spawn(start().join(at).founding(Founding::Wait).start());
    let conn = within(listener.accept()).await.unwrap();
    let Frame::Hello(first) = next(&*conn).await else {
        panic!("the worker's first frame is no hello");
    };
    let started = first.incarnation.expect("a worker's hello names its start");
    let later = Frame::Refused(Refused {
        id: 0,
        reason: RefusedReason::Superseded,
        message: "a later start is known".into(),
        incarnation: Some(started + (1 << 32)),
    });
    send(&*conn, &later).await;
    // It asks again, as the same start, and kept its state.
    let again = within(listener.accept()).await.unwrap();
    let Frame::Hello(second) = next(&*again).await else {
        panic!("the worker's first frame is no hello");
    };
    assert_eq!(second.incarnation, Some(started), "it took a later start");
    assert!(!data.join("passed").exists(), "it set its state aside");
    joining.abort();
}

/// Neither the client's hello nor the worker's carries the secret, and
/// each proves it holds it.
#[tokio::test(flavor = "multi_thread")]
async fn the_secret_never_crosses_the_link() {
    let w = worker().await;
    let key = Arc::new(PeerKey::generate().unwrap());
    let (client, mine) = honest_client(&w, &key).await;
    assert!(
        !contains(&mine, SECRET),
        "the client's hello carries the secret"
    );
    let mut client = client.unwrap();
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
    let answer = next(&*conn).await;
    assert!(
        matches!(&answer, Frame::Refused(r) if r.reason == RefusedReason::Denied),
        "a replayed proof got {answer:?}"
    );
    w.shutdown().await;
}

/// A proof sent back to its sender as the other side's proves nothing, even
/// from the same peer key: a listener that answers a client with the
/// client's own proof is not taken for a worker that holds the secret.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_sent_back_as_the_other_side_is_refused() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let (listener, at) = listener(&key).await;
    let mirror = tokio::spawn(async move {
        let conn = within(listener.accept()).await.unwrap();
        let Frame::Hello(theirs) = next(&*conn).await else {
            panic!("the client's first frame is no hello");
        };
        let back = Hello {
            service: Some(SERVICE.into()),
            proof: theirs.proof,
            ..Hello::client()
        };
        send(&*conn, &Frame::Hello(back)).await;
        rest(&*conn).await;
    });
    let conn = QuicLink::new(&key).unwrap();
    let conn = within(conn.connect(&at.parse().unwrap(), None))
        .await
        .unwrap();
    let options = Connect::new()
        .with_key(key.clone())
        .with_secret(SharedSecret::new(SECRET).unwrap());
    let taken = within(Client::with(conn, &options)).await;
    assert!(
        matches!(taken, Err(ClientError::Protocol(_))),
        "a reflected proof is taken: {:?}",
        taken.err()
    );
    mirror.abort();
}

/// A client with another secret is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_secret_is_refused() {
    let w = worker().await;
    let wrong = SharedSecret::new(b"a wrong guess of the secret".to_vec()).unwrap();
    let options = Connect::new().with_secret(wrong);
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

/// A secret lets a hello in only for what it grants. A client that holds
/// the secret that grants `connect` alone connects, and the worker proves
/// that secret back; a hello of the worker's own service, as a member's,
/// that proves it is refused and learns nothing. And a client that proves
/// a secret that grants `admit` alone is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_secret_lets_a_hello_in_only_for_what_it_grants() {
    let w = worker().await;
    let options = Connect::new().with_secret(SharedSecret::new(CLIENTS).unwrap());
    let mut client = Client::connect(&w.addrs()[0], &options).await.unwrap();
    client.call("p.ping", vec![]).await.unwrap();

    let key = PeerKey::generate().unwrap();
    let conn = dial(&w, &key).await;
    let exported = conn.export(PROOF_LABEL).unwrap();
    let proof = SharedSecret::new(CLIENTS).unwrap();
    let proof = proof.proof(&exported, Side::Opened, &key.peer_id());
    let member = Hello {
        service: Some(SERVICE.into()),
        digest: Some(String::new()),
        listen: Some("quic://127.0.0.1:9".into()),
        incarnation: Some(1),
        proof: proof.to_vec(),
        ..Hello::client()
    };
    refused_alone(&*conn, &Frame::Hello(member)).await;
    w.shutdown().await;

    let members = Worker::builder(SERVICE)
        .shared_secret(SharedSecret::new(SECRET).unwrap(), Grants::ADMIT)
        .admit_shared_secret()
        .listen("quic://127.0.0.1:0")
        .start()
        .await
        .unwrap();
    let options = Connect::new().with_secret(SharedSecret::new(SECRET).unwrap());
    let refused = Client::connect(&members.addrs()[0], &options).await.err();
    assert!(
        matches!(
            refused,
            Some(ClientError::Refused {
                reason: RefusedReason::Denied,
                ..
            })
        ),
        "a client with a secret that grants admit alone: {refused:?}"
    );
    members.shutdown().await;
}

/// A worker that holds the group's secret, which grants `admit`, joins.
/// One that holds only the clients' secret proves nothing toward its own
/// service and is refused. A worker given two secrets that grant `admit`
/// does not start, since it proves one, nor one given a connect secret
/// toward its own service, toward which it proves the group's.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_with_the_groups_secret_joins() {
    let w = worker().await;
    let joined = builder()
        .listen("quic://127.0.0.1:0")
        .join(w.addrs()[0].clone());
    let joined = joined.start().await.unwrap();
    assert!(joined.admitted().is_some(), "it started a group of its own");

    let clients = SharedSecret::new(CLIENTS).unwrap();
    let outside = Worker::builder(SERVICE)
        .shared_secret(clients.clone(), Grants::CONNECT)
        .admit_shared_secret()
        .listen("quic://127.0.0.1:0")
        .join(w.addrs()[0].clone());
    let outside = outside.start().await.err();
    assert!(
        matches!(
            outside,
            Some(WorkerError::Join(JoinError::Refused {
                reason: RefusedReason::Denied,
                ..
            }))
        ),
        "a connect secret joined: {outside:?}"
    );
    let own = Worker::builder(SERVICE)
        .shared_secret(SharedSecret::new(SECRET).unwrap(), Grants::ADMIT)
        .connect_secret(SERVICE, clients.clone())
        .admit_shared_secret()
        .start()
        .await;
    assert!(
        matches!(own, Err(WorkerError::Invalid(_))),
        "a connect secret toward its own service started"
    );

    let two = Worker::builder(SERVICE)
        .shared_secret(SharedSecret::new(SECRET).unwrap(), Grants::ADMIT)
        .shared_secret(clients, Grants::ADMIT_AND_CONNECT)
        .admit_shared_secret()
        .start()
        .await;
    assert!(
        matches!(two, Err(WorkerError::Invalid(_))),
        "two group secrets started"
    );
    joined.shutdown().await;
    w.shutdown().await;
}

/// Adding a secret never chooses the admission decision, so a decision
/// the program gives holds whatever the order of the calls.
#[tokio::test(flavor = "multi_thread")]
async fn a_custom_decision_holds_in_any_order() {
    let custom = |_: &Presented<'_>| Decision::Deny("custom".into());
    let secret = || SharedSecret::new(SECRET).unwrap();
    let b = || Worker::builder(SERVICE).listen("quic://127.0.0.1:0");
    let orders = [
        b().admit(custom)
            .shared_secret(secret(), Grants::ADMIT_AND_CONNECT)
            .connect_secret("org.example.other", secret()),
        b().shared_secret(secret(), Grants::ADMIT_AND_CONNECT)
            .connect_secret("org.example.other", secret())
            .admit(custom),
    ];
    for builder in orders {
        let w = builder.start().await.unwrap();
        let options = Connect::new().with_secret(secret());
        let refused = Client::connect(&w.addrs()[0], &options).await.err();
        assert!(
            matches!(&refused, Some(ClientError::Refused { message, .. }) if message == "custom"),
            "{refused:?}"
        );
        w.shutdown().await;
    }
}

/// A client that holds the group's secret, which grants `admit` and
/// `connect`, connects as a client. One that names the service it expects
/// goes on only if the worker names it too.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_with_the_groups_secret_connects_as_a_client() {
    let w = worker().await;
    let options = Connect::new()
        .with_secret(SharedSecret::new(SECRET).unwrap())
        .with_service(SERVICE);
    let mut client = Client::connect(&w.addrs()[0], &options).await.unwrap();
    let got = client.call("p.ping", vec![]).await.unwrap();
    assert_eq!(got.value, Value::Null);
    let elsewhere = options.with_service("org.example.elsewhere");
    let refused = Client::connect(&w.addrs()[0], &elsewhere).await.err();
    assert!(
        matches!(refused, Some(ClientError::Protocol(_))),
        "a worker of another service was taken: {refused:?}"
    );
    w.shutdown().await;
}

/// A proof answers a proof. A client that another route admits, here the
/// kernel over a Unix socket, and that proved no secret, gets the worker's
/// hello with no proof, and so nothing to test guesses of a secret
/// against.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_proved_no_secret_gets_no_proof() {
    use noxerve_runtime::net::UnixLink;

    let dir = tempfile::tempdir().unwrap();
    let at = format!("unix://{}", dir.path().join("w.sock").display());
    let w = builder()
        .listen(at.clone())
        .admit(|p| {
            if p.shared_secret == Some(true) || p.local.is_some() {
                Decision::Allow
            } else {
                Decision::Deny("not admitted".into())
            }
        })
        .start()
        .await
        .unwrap();
    let key = Arc::new(PeerKey::generate().unwrap());
    let conn = UnixLink::new(key).connect(&at.parse().unwrap(), None).await;
    let conn = conn.unwrap();
    send(&*conn, &hello(Vec::new())).await;
    let first = wire::decode(&conn.recv().await.unwrap().unwrap()).unwrap();
    let Frame::Hello(told) = &first else {
        panic!("a client admitted by the kernel received {first:?}");
    };
    assert_eq!(told.service.as_deref(), Some(SERVICE));
    assert!(
        told.proof.is_empty(),
        "the worker proved a secret to a peer that proved none"
    );
    w.shutdown().await;
}
