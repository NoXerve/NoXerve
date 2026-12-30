use super::*;
use crate::client::{Client, Options};
use crate::host::Host;
use crate::{Wasm, Worker};
use noxerve_pkg::Manifest;

/// A connection that takes a millisecond per frame and records them.
struct Slow {
    peer: PeerId,
    sent: Mutex<Vec<Bytes>>,
}

#[async_trait::async_trait]
impl Connection for Slow {
    fn peer_id(&self) -> PeerId {
        self.peer
    }
    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        tokio::time::sleep(Duration::from_millis(1)).await;
        self.sent.lock().unwrap().push(frame);
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        std::future::pending().await
    }
    async fn close(&self) {}
    fn abort(&self) {}
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

#[tokio::test]
async fn bulk_frames_give_way_to_other_frames() {
    let conn = Arc::new(Slow {
        peer: PeerKey::generate().unwrap().peer_id(),
        sent: Mutex::new(Vec::new()),
    });
    let (out, main) = mpsc::unbounded_channel();
    let (bulk, bulk_box) = mpsc::unbounded_channel();
    let queues = Arc::new(Queues::default());
    let piece = Bytes::from_static(b"piece");
    let driver = Driver::os(Arc::new(PeerKey::generate().unwrap()));
    let item = |n: usize| Bulk {
        pieces: std::iter::repeat_n(piece.clone(), n).collect(),
    };
    bulk.send(item(40)).unwrap();
    queues.bulk.store(40 * piece.len(), Ordering::Relaxed);
    let writer = tokio::spawn(write_loop(
        driver.clone(),
        conn.clone(),
        main,
        bulk_box,
        queues.clone(),
        None,
    ));
    tokio::time::sleep(Duration::from_millis(8)).await;
    queues.main.fetch_add(4, Ordering::Relaxed);
    out.send(Bytes::from_static(b"call").into()).unwrap();
    for _ in 0..500 {
        if conn.sent.lock().unwrap().len() == 41 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let sent = conn.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 41, "a frame is missing");
    let at = sent.iter().position(|f| f.as_ref() == b"call").unwrap();
    assert!(at < 30, "the call waited behind {at} pieces");
    assert_eq!(queues.main.load(Ordering::Relaxed), 0);
    assert_eq!(queues.bulk.load(Ordering::Relaxed), 0);
    drop((out, bulk));
    writer.await.unwrap();
}
const HELLO_MANIFEST: &str = include_str!("../../testdata/hello.toml");

/// Starts a worker that hosts the hello component on QUIC, joining
/// through `join`; returns its mesh, the worker and its address.
async fn worker(
    host: &Arc<Host>,
    root: &std::path::Path,
    join: Option<&str>,
) -> (Arc<Mesh>, Worker, String) {
    let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
    let wasm = Wasm::new(
        host.clone(),
        crate::testdata::hello(),
        manifest,
        "test",
        root,
    )
    .unwrap();
    let mut builder = Worker::builder("").admit_any().wasm(wasm);
    if let Some(addr) = join {
        builder = builder.join(addr);
    }
    let worker = builder.start().await.unwrap();
    let at = worker.addrs()[0].clone();
    (worker.mesh().clone(), worker, at)
}

pub(super) async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

async fn client(addr: &str) -> Client {
    let key = Arc::new(PeerKey::generate().unwrap());
    let conn = crate::serve::connect(key, &addr.parse().unwrap(), None)
        .await
        .unwrap();
    Client::new(conn).await.unwrap()
}

/// A connection fed by the test, which records what the mesh sends
/// and whether it closed.
pub(super) struct Fed {
    peer: PeerId,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Bytes>>,
    pub(super) sent: Mutex<Vec<Frame>>,
    pub(super) closed: AtomicBool,
    /// How many frames were sent when the link closed.
    pub(super) closed_at: std::sync::OnceLock<usize>,
    /// Wakes whoever waits on a frame sent or the close.
    pub(super) news: Notify,
    closing: Notify,
}

#[async_trait::async_trait]
impl Connection for Fed {
    fn peer_id(&self) -> PeerId {
        self.peer
    }
    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        self.sent
            .lock()
            .unwrap()
            .push(wire::decode(&frame).unwrap());
        self.news.notify_waiters();
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let mut incoming = self.incoming.lock().await;
        tokio::select! {
            frame = incoming.recv() => Ok(frame),
            () = self.closing.notified() => Ok(None),
        }
    }
    async fn close(&self) {
        self.abort();
    }
    fn abort(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.closed_at.set(self.sent.lock().unwrap().len());
        self.closing.notify_one();
        self.news.notify_waiters();
    }
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

/// A mesh of the service `org.example.starts` that runs alone.
/// A program may dial from its start, before the worker starts: the
/// driver bounds the dial by its ticks, which count from the first
/// wait, so an address that never answers fails in time.
#[tokio::test]
async fn a_dial_before_the_start_fails_in_time() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    // A documentation address (RFC 5737): nothing answers there.
    let dialed = mesh.dial("quic://192.0.2.1:9").await;
    let failure = dialed.expect_err("nothing answers there");
    assert!(
        matches!(
            failure.kind,
            FailureKind::Timeout | FailureKind::Unavailable
        ),
        "{failure:?}"
    );
    assert!(mesh.driver.now() <= crate::driver::DIAL_TICKS + crate::machines::pacer::CATCH_UP);
}

pub(super) fn alone(key: Arc<PeerKey>) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    alone_with(key, BTreeMap::new())
}

/// The same, with these state objects.
pub(super) fn alone_with(
    key: Arc<PeerKey>,
    state: BTreeMap<String, noxerve_pkg::StateKind>,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let driver = crate::driver::Driver::os(key.clone());
    alone_on(key, state, driver)
}

/// The same, on `driver`.
pub(super) fn alone_on(
    key: Arc<PeerKey>,
    state: BTreeMap<String, noxerve_pkg::StateKind>,
    driver: Arc<Driver>,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    alone_full(key, state, Arc::default(), (driver, allow(), None))
}

/// The same, with these starts of other workers.
pub(super) fn alone_storing(
    key: Arc<PeerKey>,
    state: BTreeMap<String, noxerve_pkg::StateKind>,
    starts: Arc<KnownStarts>,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let driver = crate::driver::Driver::os(key.clone());
    alone_full(key, state, starts, (driver, allow(), None))
}

fn allow() -> Admit {
    Arc::new(|_| crate::Decision::Allow)
}

/// The same, with this admission decision.
pub(super) fn alone_admitting(
    key: Arc<PeerKey>,
    admit: Admit,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let driver = crate::driver::Driver::os(key.clone());
    alone_full(key, BTreeMap::new(), Arc::default(), (driver, admit, None))
}

/// The same, admitting by admission credential checked against
/// `credentials`.
pub(super) fn alone_checking(
    key: Arc<PeerKey>,
    credentials: Credentials,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    alone_checking_by(key, credentials, Arc::new(crate::admit_by_credential))
}

/// The same, with the admission decision `admit`.
pub(super) fn alone_checking_by(
    key: Arc<PeerKey>,
    credentials: Credentials,
    admit: Admit,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let driver = crate::driver::Driver::os(key.clone());
    let checking = (driver, admit, Some(credentials));
    alone_full(key, BTreeMap::new(), Arc::default(), checking)
}

fn alone_full(
    key: Arc<PeerKey>,
    state: BTreeMap<String, noxerve_pkg::StateKind>,
    starts: Arc<KnownStarts>,
    (driver, admit, credentials): (Arc<Driver>, Admit, Option<Credentials>),
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    Mesh::new(MeshConfig {
        key: key.clone(),
        service: "org.example.starts".into(),
        digest: String::new(),
        seed: b"test".to_vec(),
        replicas: 1,
        loads: Default::default(),
        state,
        holds: Default::default(),
        blobs: Default::default(),
        lending: Default::default(),
        credential: Vec::new(),
        secret: None,
        detail: Default::default(),
        announced: Default::default(),
        admit,
        credentials,
        relay_limits: Default::default(),
        events: Events {
            channel: tokio::sync::broadcast::channel(16).0,
            callback: None,
        },
        incarnation: 1,
        starts,
        driver,
    })
}

/// Opens a link to `mesh` from the worker with peer ID `peer`, at
/// `incarnation`, and sends its hello.
pub(super) fn link_from(
    mesh: &Arc<Mesh>,
    peer: PeerId,
    incarnation: u64,
) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
    link_of_version(mesh, peer, incarnation, wire::VERSION)
}

/// The same, opened to ask `asks`.
pub(super) fn link_asking(
    mesh: &Arc<Mesh>,
    peer: PeerId,
    incarnation: u64,
    asks: Option<wire::Asks>,
) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
    let mut hello = hello_of(incarnation);
    hello.asks = asks;
    link_with(mesh, peer, hello)
}

/// Opens a link to `mesh` from a client, and sends its hello.
pub(super) fn link_of_client(mesh: &Arc<Mesh>) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
    let peer = PeerKey::generate().unwrap().peer_id();
    link_with(mesh, peer, Hello::client())
}

/// The same, with a hello of envelope version `version`.
fn link_of_version(
    mesh: &Arc<Mesh>,
    peer: PeerId,
    incarnation: u64,
    version: u32,
) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
    let mut hello = hello_of(incarnation);
    hello.version = version;
    link_with(mesh, peer, hello)
}

/// The hello of a member's start `incarnation`.
pub(super) fn hello_of(incarnation: u64) -> Hello {
    let detail = Detail::default();
    let listen = "quic://127.0.0.1:9";
    Mesh::hello_from("org.example.starts", "", listen, incarnation, &[], &detail)
}

pub(super) fn link_with(
    mesh: &Arc<Mesh>,
    peer: PeerId,
    hello: Hello,
) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
    link_via(mesh, peer, hello, (true, None))
}

/// The same, opened by this worker or the peer, and relayed through
/// `hop` if any.
pub(super) fn link_via(
    mesh: &Arc<Mesh>,
    peer: PeerId,
    hello: Hello,
    opening: (bool, Option<relay::Hop>),
) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
    let (fed, tx, _) = link_adopted(mesh, peer, hello, opening);
    (fed, tx)
}

/// [`link_via`], and the link `mesh` adopted, which a refusal of the hello
/// may take out of its links before the caller looks there.
pub(super) fn link_adopted(
    mesh: &Arc<Mesh>,
    peer: PeerId,
    hello: Hello,
    (opened, hop): (bool, Option<relay::Hop>),
) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>, Arc<Link>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let fed = Arc::new(Fed {
        peer,
        incoming: tokio::sync::Mutex::new(rx),
        sent: Mutex::new(Vec::new()),
        closed: AtomicBool::new(false),
        closed_at: std::sync::OnceLock::new(),
        news: Notify::new(),
        closing: Notify::new(),
    });
    struct Shared(Arc<Fed>);
    #[async_trait::async_trait]
    impl Connection for Shared {
        fn peer_id(&self) -> PeerId {
            self.0.peer
        }
        async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
            self.0.send(frame).await
        }
        async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
            self.0.recv().await
        }
        async fn close(&self) {
            self.0.close().await
        }
        fn abort(&self) {
            self.0.abort();
        }
        fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
            self.0.export(label)
        }
    }
    let link = mesh.adopt_with(Box::new(Shared(fed.clone())), opened, hop);
    tx.send(wire::encode(&Frame::Hello(hello)).unwrap())
        .unwrap();
    (fed, tx, link)
}

/// A worker that restarts under its key is admitted at once, and the
/// links of its earlier start close, whether or not they still seem to
/// answer: a start joins once, when it starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_start_of_a_worker_replaces_the_earlier_one_at_once() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let listener = crate::serve::listen(
        Arc::new(PeerKey::generate().unwrap()),
        &"quic://127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let at = listener.local_addr().to_string();
    mesh.start(vec![listener], at, (vec![], None), None, Default::default());
    let peer = PeerKey::generate().unwrap().peer_id();
    let (first, _a) = link_from(&mesh, peer, 7 << 32);
    // A second link of the same start does not replace the first.
    let (second, _b) = link_from(&mesh, peer, 7 << 32);
    until("both links are pooled in turn", || {
        mesh.pool
            .lock()
            .unwrap()
            .get(&worker_id(&peer))
            .is_some_and(|l| l.incarnation() == Some(7 << 32))
            && mesh.links.lock().unwrap().len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!first.closed.load(Ordering::Relaxed));
    assert!(!second.closed.load(Ordering::Relaxed));
    // A new start joins: admitted, and both links of the old one close.
    let (third, c) = link_asking(&mesh, peer, 8 << 32, Some(wire::Asks::Join));
    c.send(wire::encode(&Frame::Join(wire::Join { id: 5 })).unwrap())
        .unwrap();
    until("the join is answered", || {
        third
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|f| matches!(f, Frame::Admitted(a) if a.id == 5))
    })
    .await;
    until("the earlier start's links close", || {
        first.closed.load(Ordering::Relaxed) && second.closed.load(Ordering::Relaxed)
    })
    .await;
    assert!(!third.closed.load(Ordering::Relaxed));
    mesh.leave().await;
}

/// A worker of another envelope version, older or newer, is denied at
/// its hello: its join ends, it founds no group of its own, and it never
/// becomes a member, so no answer of its replicas is ever read.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_of_another_version_is_refused() {
    let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let listener = crate::serve::listen(
        Arc::new(PeerKey::generate().unwrap()),
        &"quic://127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let at = listener.local_addr().to_string();
    mesh.start(vec![listener], at, (vec![], None), None, Default::default());
    for version in [wire::VERSION - 1, wire::VERSION + 1] {
        let peer = PeerKey::generate().unwrap().peer_id();
        let (link, tx) = link_of_version(&mesh, peer, 7, version);
        tx.send(wire::encode(&Frame::Join(wire::Join { id: 5 })).unwrap())
            .unwrap();
        until("the link closes", || link.closed.load(Ordering::Relaxed)).await;
        let sent = link.sent.lock().unwrap();
        assert!(
            sent.iter()
                .any(|f| matches!(f, Frame::Refused(r) if r.reason == RefusedReason::Denied)),
            "{sent:?}"
        );
        assert!(
            !sent.iter().any(|f| matches!(f, Frame::Admitted(_))),
            "{sent:?}"
        );
        assert!(!mesh.pool.lock().unwrap().contains_key(&worker_id(&peer)));
    }
    mesh.leave().await;
}

/// Whether a peer is a worker of the group is the same at both ends, so
/// a call says it once: a worker's call without its root, and a
/// client's with one, is refused before it runs, and opens no root of
/// this worker. The one that says all goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_whose_root_does_not_fit_its_sender_is_refused() {
    let (mesh, mut jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.set_functions(vec!["n.f".into()], vec![], vec![]);
    mesh.set_access(Access::new([], vec![noxerve_pkg::Who::Anyone]));
    let listener = crate::serve::listen(
        Arc::new(PeerKey::generate().unwrap()),
        &"quic://127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let at = listener.local_addr().to_string();
    mesh.start(vec![listener], at, (vec![], None), None, Default::default());
    let peer = PeerKey::generate().unwrap().peer_id();
    let root = wire::Root {
        worker: worker_id(&peer),
        incarnation: 7,
        number: 0,
    };
    let call = |id, request: bool, root: Option<wire::Root>, mark| {
        Frame::Call(Call {
            id,
            function: "n.f".into(),
            args: vec![],
            callables: vec![],
            key: None,
            deadline_ms: 10_000,
            idempotent: false,
            any: false,
            credential: None,
            credential_ref: None,
            caller_peer: None,
            request: request.then(|| vec![1; 16]),
            root,
            mark,
        })
    };
    let invoke = |id, request: bool, root: Option<wire::Root>, mark| {
        Frame::Invoke(Invoke {
            id,
            target: Target::Named(1),
            args: Value::Null,
            callables: vec![],
            deadline_ms: 10_000,
            request: request.then(|| vec![1; 16]),
            root,
            mark,
            reads: false,
        })
    };
    let refused = |fed: &Arc<Fed>, id| {
        let sent = fed.sent.lock().unwrap();
        sent.iter().any(|f| {
            matches!(f, Frame::Reply(r) if r.id == id
                    && matches!(&r.result, Err(f) if f.kind == FailureKind::Unavailable
                        && f.message.starts_with("not run")))
        })
    };
    let (member, tx) = link_from(&mesh, peer, 7 << 32);
    let lacking = [
        call(1, true, None, None),
        call(2, true, Some(root), None),
        call(3, true, None, Some(0)),
        call(4, false, Some(root), Some(0)),
        invoke(5, true, None, None),
        invoke(6, true, Some(root), None),
        invoke(7, true, None, Some(0)),
        invoke(8, false, Some(root), Some(0)),
    ];
    for frame in &lacking {
        tx.send(wire::encode(frame).unwrap()).unwrap();
    }
    until("each is refused", || (1..=8).all(|id| refused(&member, id))).await;

    let (client, tx) = link_of_client(&mesh);
    for frame in [
        call(9, true, Some(root), Some(0)),
        invoke(10, true, Some(root), Some(0)),
    ] {
        tx.send(wire::encode(&frame).unwrap()).unwrap();
    }
    until("the client's are refused", || {
        (9..=10).all(|id| refused(&client, id))
    })
    .await;
    assert_eq!(mesh.roots.mark(), 0, "a root of this worker was opened");
    while let Ok(job) = jobs.try_recv() {
        let ran = matches!(job, Job::Call { .. } | Job::Invoke { .. });
        assert!(!ran, "a refused call ran");
    }

    let (_member, tx) = link_from(&mesh, peer, 7 << 32);
    tx.send(wire::encode(&call(11, true, Some(root), Some(0))).unwrap())
        .unwrap();
    let ran = async {
        loop {
            if let Some(Job::Call { pedigree, .. }) = jobs.recv().await {
                return pedigree.unwrap().root.worker;
            }
        }
    };
    let ran = tokio::time::timeout(Duration::from_secs(10), ran).await;
    assert_eq!(ran.unwrap(), worker_id(&peer));
    mesh.leave().await;
}

/// A callable's id carries the law it was minted with, and only workers
/// of the group, which run the same program, name a callable by its id. A
/// peer outside the group that names one, its law bit cleared or not, is
/// refused before anything runs, and is lent what it may hold instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_outside_the_group_names_no_callable() {
    let (mesh, mut jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    mesh.set_functions(vec!["n.f".into()], vec![], vec![]);
    mesh.set_access(Access::new([], vec![noxerve_pkg::Who::Anyone]));
    let listener = crate::serve::listen(
        Arc::new(PeerKey::generate().unwrap()),
        &"quic://127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let at = listener.local_addr().to_string();
    mesh.start(vec![listener], at, (vec![], None), None, Default::default());
    let minted_reading = (1 << 63) | 1;
    let cleared = 1;
    let named = |local_id| Desc::Named {
        owner: mesh.me(),
        local_id,
    };
    let call = |id, local_id| {
        Frame::Call(Call {
            id,
            function: "n.f".into(),
            args: vec![],
            callables: vec![named(local_id)],
            key: None,
            deadline_ms: 10_000,
            idempotent: false,
            any: false,
            credential: None,
            credential_ref: None,
            caller_peer: None,
            request: None,
            root: None,
            mark: None,
        })
    };
    let invoke = |id, local_id| {
        Frame::Invoke(Invoke {
            id,
            target: Target::Named(local_id),
            args: Value::Null,
            callables: vec![],
            deadline_ms: 10_000,
            request: None,
            root: None,
            mark: None,
            reads: true,
        })
    };
    let (client, tx) = link_of_client(&mesh);
    let frames = [
        call(1, minted_reading),
        call(2, cleared),
        invoke(3, minted_reading),
        invoke(4, cleared),
    ];
    for frame in &frames {
        tx.send(wire::encode(frame).unwrap()).unwrap();
    }
    let denied = |id| {
        let sent = client.sent.lock().unwrap();
        sent.iter().any(|f| {
            matches!(f, Frame::Reply(r) if r.id == id
                && matches!(&r.result, Err(f) if f.kind == FailureKind::Denied))
        })
    };
    until("each is denied", || (1..=4).all(&denied)).await;
    while let Ok(job) = jobs.try_recv() {
        let ran = matches!(job, Job::Call { .. } | Job::Invoke { .. });
        assert!(!ran, "a refused call ran");
    }

    // A handle by name goes to that peer lent, not named.
    let link = (mesh.links.lock().unwrap().values())
        .find(|l| !l.is_member())
        .cloned()
        .unwrap();
    let name = crate::callables::CallableRef {
        owner: mesh.me(),
        local_id: minted_reading,
    };
    let descs = link.export_all(vec![Handle::named(name)]);
    assert!(matches!(descs[..], [Desc::Lent { local_id, .. }] if local_id == minted_reading));
    mesh.leave().await;
}

/// A link opened before the worker listens said hello without an
/// address, so neither end takes it for one between members, and no call
/// to a member goes over it once the worker listens.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_opened_before_the_worker_listens_is_a_clients() {
    let start = async |mesh: &Arc<Mesh>| {
        let any = "quic://127.0.0.1:0".parse().unwrap();
        let listener = crate::serve::listen(mesh.key.clone(), &any).await.unwrap();
        let at = listener.local_addr().to_string();
        mesh.start(
            vec![listener],
            at.clone(),
            (vec![], None),
            None,
            Default::default(),
        );
        at
    };
    let (a, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
    let (b, _other) = alone(Arc::new(PeerKey::generate().unwrap()));
    let at = start(&b).await;
    let early = a.dial(&at).await.unwrap();
    assert!(!early.is_member());
    let there = || {
        let links = b.links.lock().unwrap();
        let l = links
            .values()
            .find(|l| l.worker == a.me && l.hello.get().is_some());
        l.map(|l| l.is_member())
    };
    until("the other end has the hello", || there().is_some()).await;
    assert_eq!(there(), Some(false));
    start(&a).await;
    let late = a.dial(&at).await.unwrap();
    assert!(!Arc::ptr_eq(&early, &late));
    assert!(late.is_member());
    until("the other end pools it", || {
        let pool = b.pool.lock().unwrap();
        pool.get(&a.me).is_some_and(|l| l.is_member())
    })
    .await;
    a.leave().await;
    b.leave().await;
}

/// A mesh that runs, but was never told who may call its functions,
/// takes no call from outside its group: access fails closed.
#[tokio::test(flavor = "multi_thread")]
async fn calls_are_refused_until_access_is_set() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let (mesh, mut jobs) = Mesh::new(MeshConfig {
        key: key.clone(),
        service: "org.example.closed".into(),
        digest: String::new(),
        seed: b"test".to_vec(),
        replicas: 1,
        loads: Default::default(),
        state: Default::default(),
        holds: Default::default(),
        blobs: Default::default(),
        lending: Default::default(),
        credential: Vec::new(),
        secret: None,
        detail: Default::default(),
        announced: Default::default(),
        admit: Arc::new(|_| crate::Decision::Allow),
        credentials: None,
        relay_limits: Default::default(),
        events: Events {
            channel: tokio::sync::broadcast::channel(16).0,
            callback: None,
        },
        incarnation: 1,
        starts: Arc::default(),
        driver: crate::driver::Driver::os(key.clone()),
    });
    mesh.set_functions(vec!["notes.get".into()], vec![], vec![]);
    let listener = crate::serve::listen(key, &"quic://127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let at = listener.local_addr().to_string();
    mesh.start(
        vec![listener],
        at.clone(),
        (vec![], None),
        None,
        Default::default(),
    );
    let mut c = client(&at).await;
    let refused = c.call("notes.get", vec![]).await.unwrap_err();
    assert!(
        matches!(&refused, crate::client::ClientError::Failed(f) if f.kind == FailureKind::Unavailable),
        "{refused}"
    );
    assert!(jobs.try_recv().is_err(), "the function ran");
    // Once set, the access lists decide.
    mesh.set_access(Access::new([], vec![noxerve_pkg::Who::Authenticated]));
    let denied = c.call("notes.get", vec![]).await.unwrap_err();
    assert!(
        matches!(&denied, crate::client::ClientError::Failed(f) if f.kind == FailureKind::Denied),
        "{denied}"
    );
    assert!(jobs.try_recv().is_err(), "the function ran");
    mesh.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_workers_route_calls_lend_callables_and_replicate_state() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(crate::host::tests::test_host());
    let (a, worker_a, at_a) = worker(&host, &dir.path().join("a"), None).await;
    let (b, worker_b, at_b) = worker(&host, &dir.path().join("b"), Some(&at_a)).await;
    until("both see both", || {
        a.view().members().len() == 2 && b.view().members().len() == 2
    })
    .await;

    // A key that placement gives to A, called through B.
    let key = (0..)
        .map(|i| format!("k{i}").into_bytes())
        .find(|k| b.place(k, 1) == [a.me()])
        .unwrap();
    let mut c = client(&at_b).await;
    let options = Options {
        key: Some(key),
        ..Options::default()
    };
    let whoami = c
        .call_with("greet.whoami", vec![], &[], &options)
        .await
        .unwrap();
    let Value::Map(info) = whoami.value else {
        panic!("{whoami:?}")
    };
    assert_eq!(info["worker"], Value::Int(a.me() as i64));

    // A's greeter, lent to the client through B, invoked through B.
    let greeter = c
        .call_with("greet.greeter", vec![], &[], &options)
        .await
        .unwrap();
    let [lent] = greeter.callables[..] else {
        panic!("{greeter:?}")
    };
    assert_eq!(lent.name.owner, a.me());
    let greeting = c
        .invoke(&lent, Value::Null, &[], CALL_DEADLINE)
        .await
        .unwrap();
    assert_eq!(
        greeting.value,
        Value::Text(format!("hello from worker {}", a.me()))
    );
    let (_, b_exports, b_imports) = b.table_sizes();
    let (_, a_exports, _) = a.table_sizes();
    assert_eq!((b_exports, b_imports, a_exports), (1, 1, 1));

    // B's worker gets A's greeter with a call by the key that placement
    // gives to A, and invokes it.
    let text = String::from_utf8(options.key.clone().unwrap()).unwrap();
    let relayed = c
        .call("greet.relay", vec![Value::Text(text)])
        .await
        .unwrap();
    assert_eq!(
        relayed.value,
        Value::Map([("ok".to_string(), greeting.value.clone())].into())
    );

    // Closing the client gives everything back, down to the owner,
    // whose worker frees the callables.
    c.close().await;
    until("the tables are empty", || {
        a.table_sizes().1 == 0 && b.table_sizes().1 == 0 && b.table_sizes().2 == 0
    })
    .await;
    let deadline = a.driver.deadline(CALL_DEADLINE);
    let (pedigree, _root) = a.begin(None, "", &[]);
    let freed = a
        .invoke_local(
            lent.name.local_id,
            Value::Null,
            vec![],
            None,
            deadline,
            pedigree,
            false,
        )
        .await;
    assert!(
        matches!(&freed, Err(f) if f.kind == FailureKind::NotFound),
        "{freed:?}"
    );

    // A session on A records a visitor, which B reads.
    let mut c = client(&at_a).await;
    let session = c
        .call(
            "greet.[constructor]session",
            vec![Value::Text("ada".into())],
        )
        .await
        .unwrap();
    assert_eq!(
        session.value,
        Value::Map([("ok".to_string(), Value::Text("session:1".into()))].into())
    );
    let greeted = c
        .call(
            "greet.[method]session.greet",
            vec![Value::Text("session:1".into())],
        )
        .await
        .unwrap();
    assert_eq!(
        greeted.value,
        Value::Text(format!("hello, ada, from worker {}", a.me()))
    );
    // The client closes the session; then it is gone, and closing it
    // again finds nothing.
    c.close_session("session:1").await.unwrap();
    let gone = c
        .call(
            "greet.[method]session.greet",
            vec![Value::Text("session:1".into())],
        )
        .await;
    assert!(gone.is_err(), "{gone:?}");
    assert!(c.close_session("session:1").await.is_err());
    // The worker describes its service.
    let described = c.describe().await.unwrap();
    assert_eq!(described.service, "org.noxerve.example.hello");
    assert_eq!(
        described.function("greet.echo").unwrap().1.law,
        Some(Law::ReadOnly)
    );
    c.close().await;
    // The write reached B with A's delta, or reaches it by
    // anti-entropy.
    let mut c = client(&at_b).await;
    let mut seen = Value::Null;
    for _ in 0..50 {
        seen = c
            .call("greet.seen", vec![Value::Text("ada".into())])
            .await
            .unwrap()
            .value;
        if seen != Value::Null {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(seen, Value::Int(a.me() as i64));

    c.close().await;
    worker_b.shutdown().await;
    worker_a.shutdown().await;
}

/// A connection that takes no frame, as one whose peer closed it. Each
/// send finds it closed, and its reader never ends.
struct Refusing(PeerId);

#[async_trait::async_trait]
impl Connection for Refusing {
    fn peer_id(&self) -> PeerId {
        self.0
    }
    async fn send(&self, _: Bytes) -> Result<(), LinkError> {
        Err(LinkError::Closed)
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        std::future::pending().await
    }
    async fn close(&self) {}
    fn abort(&self) {}
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

/// A frame that finds the link's writer ended closes the link for good,
/// though its reader goes on. No caller takes it to post again, and
/// whoever waits for it to close hears so.
#[tokio::test(flavor = "current_thread")]
async fn a_link_whose_writer_ended_closes_at_the_next_frame() {
    let worker = Worker::builder("org.example.ended")
        .admit_any()
        .start()
        .await
        .unwrap();
    let mesh = worker.mesh().clone();
    let peer = PeerKey::generate().unwrap().peer_id();
    let link = mesh.adopt(Box::new(Refusing(peer)));
    let frame = Frame::Join(wire::Join { id: 5 });
    // The writer ends on the first frame it cannot send, the hello or
    // this one, and then the wait for what was queued ends too.
    let _ = link.post(&frame);
    link.written().await;
    assert!(
        link.post(&frame).is_err(),
        "a frame went on an ended writer"
    );
    assert!(
        link.is_closed(),
        "the link stays open once its writer ended"
    );
    link.gone().await;
    worker.shutdown().await;
}
