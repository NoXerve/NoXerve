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
