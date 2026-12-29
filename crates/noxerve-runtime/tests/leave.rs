//! A worker that leaves: what a program can still do through a handle it
//! kept, and who holds the state the worker had. Once it left, nothing of
//! it listens on its addresses.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::net::UdpSocket;
use std::time::Duration;

use noxerve_runtime::net::{Link, LinkAddr, QuicLink};
use noxerve_runtime::{
    FailureKind, Functions, Handover, PeerKey, Reply, Value, Worker, WorkerBuilder,
};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;

const SERVICE: &str = "org.example.leave";

/// Far longer than anything here takes, for a wait that must end.
const LONG: Duration = Duration::from_secs(60);

fn builder() -> WorkerBuilder {
    Worker::builder(SERVICE)
        .admit_any()
        .map("notes")
        .register("sum")
        .blob("files")
        .hold("lead")
        .functions(
            Functions::new()
                .add("w.echo", |req| async move {
                    Ok(Reply::new(req.arg(0)?.clone()))
                })
                .add_keyed("w.once", 0, |_| async { Ok(Reply::new(Value::Int(1))) }),
        )
}

/// Every write through a handle that outlived its worker fails, and says
/// why: nobody would hold what it wrote.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_left_takes_no_write() {
    let a = builder().start().await.unwrap();
    let b = builder().join(a.addrs()[0].clone()).start().await.unwrap();
    b.view_complete().await;
    let old = b.clone();
    let (notes, sum) = (old.map("notes").unwrap(), old.register("sum").unwrap());
    let (files, lead) = (old.blob("files").unwrap(), old.hold("lead").unwrap());
    let one = Value::Int(1);
    let kept = files.put(b"before").await.unwrap().id();
    notes.put(b"before", &one, vec![]).await.unwrap();
    b.shutdown().await;

    let args = || vec![Value::Text("k".into())];
    let wait = Duration::from_secs(60);
    let mut told = Vec::new();
    macro_rules! ended {
        ($what:expr, $write:expr) => {
            let ended = match tokio::time::timeout(wait, async { $write }).await {
                Ok(Ok(_)) => "Ok".to_string(),
                Ok(Err(e)) => format!("{e:?}"),
                Err(_) => "no answer".to_string(),
            };
            told.push(($what, ended));
        };
    }
    ended!("map put", notes.put(b"k", &one, vec![]).await);
    ended!("map remove", notes.remove(b"before").await);
    ended!("register put", sum.put(b"k", &one, vec![]).await);
    ended!("register remove", sum.remove(b"k").await);
    ended!(
        "register compare-and-set",
        sum.compare_and_set(b"k", None, Some(&one), vec![]).await
    );
    ended!("blob put", files.put(b"after").await);
    ended!("blob pin", files.pin(kept));
    ended!("blob pin_as", files.pin_as(kept, b"h"));
    ended!("blob unpin", files.unpin(kept));
    ended!("hold acquire", lead.acquire().await);
    ended!("hold try_acquire", lead.try_acquire().await);
    ended!("hold release", lead.release().await);
    ended!(
        "keyed call",
        old.call_key(b"k", "w.once", args(), vec![]).await
    );
    ended!("call", old.call(old.id(), "w.echo", args(), vec![]).await);
    ended!("call to any", old.call_any("w.echo", args(), vec![]).await);
    for (what, ended) in &told {
        let refused = match what.strip_prefix("hold ") {
            Some("release") => ended == "NotHeld",
            Some(_) => ended == "Stopped",
            None => ended.contains("kind: Unavailable") && ended.contains("the worker stopped"),
        };
        assert!(refused, "{what}: {ended}");
    }
    // What it holds itself can still be read.
    let before = notes.get(b"before").await.unwrap();
    assert_eq!(before.map(|r| r.value), Some(one));
    assert_eq!(notes.keys(b"", None, 10).await.unwrap().keys, [b"before"]);
    assert!(files.has(kept) && files.ids().contains(&kept));
    let mut bytes = Vec::new();
    let mut reader = files.get(kept).await.unwrap();
    reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, b"before");
    assert!(old.peers().contains(&old.id()));
    // A register is read from a majority, which a worker that left no
    // longer asks.
    let read = tokio::time::timeout(wait, sum.get(b"k")).await;
    let refused = read.expect("no answer").unwrap_err();
    assert_eq!(refused.kind, FailureKind::Unavailable, "{refused:?}");
    a.shutdown().await;
}

/// Every map write told done is on the worker that stays when the other
/// has left, however soon it leaves after the write, and a worker that
/// leaves last says that nobody holds its maps.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_leaves_hands_its_maps_over() {
    let a = builder().start().await.unwrap();
    let b = builder().join(a.addrs()[0].clone()).start().await.unwrap();
    let notes = b.map("notes").unwrap();
    // More than one frame holds.
    let large = Value::Text("x".repeat(10_000));
    let keys: Vec<String> = (0..300).map(|n| format!("note {n}")).collect();
    for key in &keys {
        notes.put(key.as_bytes(), &large, vec![]).await.unwrap();
    }
    assert_eq!(b.shutdown().await, Handover::Complete);
    let notes = a.map("notes").unwrap();
    let held = notes.keys(b"note ", None, 1_000).await.unwrap().keys;
    assert_eq!(held.len(), keys.len());

    let mut events = a.events();
    assert_eq!(a.shutdown().await, Handover::Incomplete);
    let told = std::iter::from_fn(|| events.try_recv().ok()).any(
        |e| matches!(e, noxerve_runtime::Event::Fault(f) if f.contains("no worker that stays")),
    );
    assert!(told, "no event says so");
}

/// A worker that runs another version of the program, which does not
/// declare the map, says that it does not take it: the leave ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_without_the_map_holds_no_leave_up() {
    let a = Worker::builder(SERVICE).admit_any().register("sum");
    let a = a.start().await.unwrap();
    let b = builder().join(a.addrs()[0].clone()).start().await.unwrap();
    b.view_complete().await;
    let notes = b.map("notes").unwrap();
    notes.put(b"k", &Value::Int(1), vec![]).await.unwrap();
    let left = tokio::time::timeout(Duration::from_secs(60), b.shutdown()).await;
    assert_eq!(left.expect("the leave ends"), Handover::Incomplete);
    a.shutdown().await;
}

/// Register keys that a worker wrote by compare-and-set, and that another
/// worker read, are read by every worker that stays, as soon as it hears
/// that the writer left and again once the leave is over, and once another
/// worker has joined, since at least two of each key's three replicas
/// stay. Each worker has a data directory, in groups of three and of four.
#[tokio::test(flavor = "multi_thread")]
async fn a_register_that_a_worker_that_left_wrote_is_read_by_those_that_stay() {
    for n in [3, 4] {
        reads_after_a_leave(n, false).await;
    }
}

/// The same, with keys that the writer first read as soon as it joined,
/// while the group held only the first worker and itself. Once the others
/// have joined, each key still has three replicas to keep, and two of them
/// stay when the writer leaves.
#[tokio::test(flavor = "multi_thread")]
async fn a_register_first_used_by_two_workers_is_read_once_one_of_them_left() {
    for n in [3, 4] {
        reads_after_a_leave(n, true).await;
    }
}

/// Workers 1 to `n` start; if `early`, worker 2 first reads the keys once
/// it sees worker 1, before the others start. Worker 2 writes the keys by
/// compare-and-set and worker 1 reads them. Worker 2 leaves; each worker
/// that stays reads them as soon as it hears it, and again once the leave
/// is over. A worker joins, and once each has heard that, each reads them
/// again.
async fn reads_after_a_leave(n: usize, early: bool) {
    let dir = tempfile::tempdir().unwrap();
    let start = |i: usize, join: Option<String>| {
        let mut b = builder().data_dir(dir.path().join(format!("w{i}")));
        if let Some(addr) = join {
            b = b.join(addr);
        }
        b.start()
    };
    let keys: Vec<String> = (0..8).map(|i| format!("key {i}")).collect();
    let first = start(1, None).await.unwrap();
    let at = first.addrs()[0].clone();
    let mut workers = vec![first];
    workers.push(start(2, Some(at.clone())).await.unwrap());
    if early {
        see_each_other(&workers).await;
        let marks = workers[1].register("sum").unwrap();
        for key in &keys {
            let found = marks.get(key.as_bytes()).await;
            assert!(matches!(found, Ok(None)), "{n} workers: {found:?}");
        }
    }
    for i in 3..=n {
        workers.push(start(i, Some(at.clone())).await.unwrap());
    }
    see_each_other(&workers).await;
    let marks = workers[1].register("sum").unwrap();
    for key in &keys {
        let value = Value::Text(key.clone());
        let swap = marks.compare_and_set(key.as_bytes(), None, Some(&value), vec![]);
        let swap = swap.await;
        assert!(
            matches!(swap, Ok(noxerve_runtime::Swap::Done)),
            "{n} workers: {swap:?}"
        );
    }
    let failed = read_on(&workers[..1], &keys).await;
    assert!(
        failed.is_empty(),
        "{n} workers, before the leave: {failed:#?}"
    );

    // Each worker that stays reads as soon as it hears of the leave, while
    // the leave goes on.
    let gone = workers.remove(1);
    let gone_id = gone.id();
    let mut on_leave = Vec::new();
    for w in &workers {
        let (mut events, w, keys) = (w.events(), w.clone(), keys.clone());
        on_leave.push(tokio::spawn(async move {
            wait_for(&mut events, || !w.peers().contains(&gone_id)).await;
            read_on(std::slice::from_ref(&w), &keys).await
        }));
    }
    gone.shutdown().await;
    let mut failed = Vec::new();
    for reads in on_leave {
        let reads = reads.await.unwrap();
        failed.extend(reads.into_iter().map(|f| format!("on the leave: {f}")));
    }
    let reads = read_on(&workers, &keys).await;
    failed.extend(reads.into_iter().map(|f| format!("after the leave: {f}")));

    let mut heard: Vec<_> = workers.iter().map(Worker::events).collect();
    let joiner = start(n + 1, Some(at.clone())).await.unwrap();
    for (events, w) in heard.iter_mut().zip(&workers) {
        wait_for(events, || w.peers().contains(&joiner.id())).await;
    }
    workers.push(joiner);
    see_each_other(&workers).await;
    let reads = read_on(&workers, &keys).await;
    failed.extend(reads.into_iter().map(|f| format!("after the join: {f}")));
    assert!(failed.is_empty(), "{n} workers: reads failed: {failed:#?}");
    for w in workers {
        w.shutdown().await;
    }
}

/// Waits, by their events, until each of `workers` sees all of them.
async fn see_each_other(workers: &[Worker]) {
    let ids: Vec<_> = workers.iter().map(Worker::id).collect();
    for w in workers {
        let mut events = w.events();
        wait_for(&mut events, || ids.iter().all(|id| w.peers().contains(id))).await;
    }
}

/// Each of `workers` reads every key of `keys` at once, and finds the key
/// written there as text. Gives the reads that failed.
async fn read_on(workers: &[Worker], keys: &[String]) -> Vec<String> {
    let mut reads = Vec::new();
    for w in workers {
        for key in keys {
            let (w, key) = (w.clone(), key.clone());
            reads.push(tokio::spawn(async move {
                let got = w.register("sum").unwrap().get(key.as_bytes()).await;
                (w.id(), key, got)
            }));
        }
    }
    let mut failed = Vec::new();
    for read in reads {
        let (id, key, got) = read.await.unwrap();
        match got {
            Ok(found) => assert_eq!(found.map(|r| r.value), Some(Value::Text(key))),
            Err(f) => failed.push(format!("{id}, {key}: {f:?}")),
        }
    }
    failed
}

/// Waits on `events` until `ready` holds. It is checked first, and again
/// after each event, so a change that came before the wait is not missed.
async fn wait_for(
    events: &mut tokio::sync::broadcast::Receiver<noxerve_runtime::Event>,
    ready: impl Fn() -> bool,
) {
    use tokio::sync::broadcast::error::RecvError;
    while !ready() {
        match events.recv().await {
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => panic!("the worker stopped while the test waited"),
        }
    }
}

/// The port of the member address of `worker`, which listens on QUIC.
fn port_of(worker: &Worker) -> u16 {
    let at = worker.addrs()[0].parse::<LinkAddr>();
    let Ok(LinkAddr::Quic { port, .. }) = at else {
        panic!("not a QUIC address");
    };
    port
}

/// Once its shutdown returns, a worker's address is free, also when
/// another worker linked to it there and the program kept a handle of it,
/// and the worker starts again on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_left_frees_its_address() {
    let a = builder().start().await.unwrap();
    let b = builder().join(a.addrs()[0].clone()).start().await.unwrap();
    b.view_complete().await;
    let (port, kept) = (port_of(&a), a.clone());
    timeout(LONG, a.shutdown())
        .await
        .expect("the shutdown ends");
    // Bound here, the port stays this test's until the worker takes it.
    let socket = UdpSocket::bind(("127.0.0.1", port)).expect("the address is free");
    let again = builder().listen_socket(socket).join(b.addrs()[0].clone());
    let again = timeout(LONG, again.start()).await.expect("the start ends");
    let again = again.unwrap();
    again.view_complete().await;
    assert_eq!(port_of(&again), port);
    for w in [again, b] {
        w.shutdown().await;
    }
    drop(kept);
}

/// A dial to a worker that left fails, since nothing of the worker takes
/// it. On QUIC nobody answers it, so it ends at the dialer's handshake
/// deadline. A guard, since a worker that dropped its listeners passed it
/// too, once the dial's deadline came.
#[tokio::test(flavor = "multi_thread")]
async fn a_dial_to_a_worker_that_left_fails() {
    let a = builder().start().await.unwrap();
    let b = builder().join(a.addrs()[0].clone()).start().await.unwrap();
    b.view_complete().await;
    let at: LinkAddr = a.addrs()[0].parse().unwrap();
    a.shutdown().await;
    let dialer = QuicLink::new(&PeerKey::generate().unwrap()).unwrap();
    let dialed = timeout(LONG, dialer.connect(&at, None)).await;
    let dialed = dialed.expect("the dial ends");
    assert!(dialed.is_err(), "the worker that left took a link");
    b.shutdown().await;
}

/// The same on a Unix socket, where the dial fails at once. The socket
/// file is gone, and a listener takes the path again. A guard, since a
/// dropped listener removed its file too.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_left_frees_its_unix_socket() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("w.sock");
    let w = builder().listen(format!("unix://{}", path.display()));
    let w = w.start().await.unwrap();
    w.shutdown().await;
    let key = std::sync::Arc::new(PeerKey::generate().unwrap());
    let dialer = noxerve_runtime::net::UnixLink::new(key);
    let dialed = timeout(LONG, dialer.connect(&LinkAddr::unix(path.clone()), None)).await;
    assert!(
        dialed.expect("the dial ends").is_err(),
        "the worker took a link"
    );
    std::os::unix::net::UnixListener::bind(&path).expect("the path is free");
}
