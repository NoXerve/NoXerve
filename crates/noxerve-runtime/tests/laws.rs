//! The callee's law decides retries: three native workers, a client that
//! marks every call idempotent, and functions whose first run fails as if
//! their worker were unreachable. A `once` function runs once and its
//! failure goes back to the caller; an `idempotent` or `read-only` one is
//! tried on the next worker, whatever the caller's flag says.
//!
//! Balancing chooses the worker, never the number of runs: a call that
//! lets the worker choose (`any`) runs where it arrives until load says
//! otherwise, a `once` call still runs once, and a hot key spreads over
//! the next workers in rank while its first is busy.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::client::{Client, ClientError, Connect, Options};
use noxerve_runtime::{
    Decision, Failure, FailureKind, Functions, Law, Reply, Value, Worker, WorkerError,
};

/// How many times each function ran, across all workers.
#[derive(Default)]
struct Runs {
    once: AtomicUsize,
    idempotent: AtomicUsize,
    read_only: AtomicUsize,
    early: AtomicUsize,
}

/// Counts the run; the first run of all fails with `unavailable`.
fn run(count: &AtomicUsize) -> Result<Reply, Failure> {
    run_failing(count, FailureKind::Unavailable)
}

/// Counts the run; the first run of all fails with `kind`.
fn run_failing(count: &AtomicUsize, kind: FailureKind) -> Result<Reply, Failure> {
    if count.fetch_add(1, Ordering::SeqCst) == 0 {
        Err(Failure::new(kind, "the first run fails"))
    } else {
        Ok(Reply::new(Value::Text("done".into())))
    }
}

fn functions(runs: &Arc<Runs>) -> Functions {
    let (a, b, c, d) = (runs.clone(), runs.clone(), runs.clone(), runs.clone());
    Functions::new()
        // No law: `once`.
        .add("laws.charge", move |_| {
            let runs = a.clone();
            async move { run(&runs.once) }
        })
        .add_with("laws.put", Law::Idempotent, move |_| {
            let runs = b.clone();
            async move { run(&runs.idempotent) }
        })
        .add_with("laws.get", Law::ReadOnly, move |_| {
            let runs = c.clone();
            async move { run(&runs.read_only) }
        })
        // Its first run answers `timeout` for a reason of its own, long
        // before the call's deadline.
        .add_with("laws.early", Law::ReadOnly, move |_| {
            let runs = d.clone();
            async move { run_failing(&runs.early, FailureKind::Timeout) }
        })
}

async fn worker(runs: &Arc<Runs>, join: Option<&str>) -> Result<Worker, WorkerError> {
    let mut b = Worker::builder("org.example.laws")
        .admit(|_| Decision::Allow)
        .functions(functions(runs));
    if let Some(addr) = join {
        b = b.join(addr);
    }
    b.start().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_callee_law_decides_retries() {
    let runs = Arc::new(Runs::default());
    let a = worker(&runs, None).await.unwrap();
    let at = a.addrs()[0].clone();
    let b = worker(&runs, Some(&at)).await.unwrap();
    let c = worker(&runs, Some(&at)).await.unwrap();
    for _ in 0..200 {
        if [&a, &b, &c].iter().all(|w| w.peers().len() == 3) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!([&a, &b, &c].iter().all(|w| w.peers().len() == 3));

    let mut client = Client::connect(&at, &Connect::default()).await.unwrap();
    let flagged = Options {
        key: Some(b"order-42".to_vec()),
        idempotent: true,
        deadline: Duration::from_secs(5),
        ..Options::default()
    };

    // `once`: the caller's flag does not make it repeatable. Its first
    // worker fails, and the failure comes back without a second send.
    let err = client
        .call_with("laws.charge", vec![], &[], &flagged)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Failed(f) if f.kind == FailureKind::Unavailable),
        "{err}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(runs.once.load(Ordering::SeqCst), 1, "a once call ran twice");

    // `idempotent`: tried again on the next worker placement ranks.
    let got = client
        .call_with("laws.put", vec![], &[], &flagged)
        .await
        .unwrap();
    assert_eq!(got.value, Value::Text("done".into()));
    assert_eq!(runs.idempotent.load(Ordering::SeqCst), 2);

    // `read-only` is retried too, even when the caller does not flag it.
    let unflagged = Options {
        idempotent: false,
        ..flagged.clone()
    };
    let got = client
        .call_with("laws.get", vec![], &[], &unflagged)
        .await
        .unwrap();
    assert_eq!(got.value, Value::Text("done".into()));
    assert_eq!(runs.read_only.load(Ordering::SeqCst), 2);

    for w in [a, b, c] {
        w.shutdown().await;
    }
}

/// Two workers whose `laws.early` answers `timeout` on its first run, long
/// before the call's deadline, and a client connected to the first.
async fn early_pair(runs: &Arc<Runs>) -> (Worker, Worker, Client) {
    let a = worker(runs, None).await.unwrap();
    let at = a.addrs()[0].clone();
    let b = worker(runs, Some(&at)).await.unwrap();
    for w in [&a, &b] {
        let mut events = w.events();
        while w.peers().len() < 2 {
            let _ = events.recv().await;
        }
    }
    let client = Client::connect(&at, &Connect::default()).await.unwrap();
    (a, b, client)
}

/// The routed path: a call with `any`, which the connected worker places
/// by load. A worker that answers `timeout` long before the call's
/// deadline did not see that deadline pass: the call is tried again, as
/// its law allows, and succeeds. Only a `timeout` that comes when the
/// caller's own deadline is near ends the call.
#[tokio::test(flavor = "multi_thread")]
async fn an_early_timeout_is_tried_again() {
    let runs = Arc::new(Runs::default());
    let (a, b, mut client) = early_pair(&runs).await;
    let options = Options {
        any: true,
        deadline: Duration::from_secs(5),
        ..Options::default()
    };
    let got = client
        .call_with("laws.early", vec![], &[], &options)
        .await
        .unwrap();
    assert_eq!(got.value, Value::Text("done".into()));
    assert_eq!(runs.early.load(Ordering::SeqCst), 2);

    for w in [a, b] {
        w.shutdown().await;
    }
}

/// A call without a key or `any` runs on the worker the client connected
/// to, and only there, whatever the function's law: a read-only function
/// may read that worker's own state. Its early `timeout` reaches the
/// client, and the function ran once.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_without_any_stays_on_its_worker() {
    let runs = Arc::new(Runs::default());
    let (a, b, mut client) = early_pair(&runs).await;
    let options = Options {
        deadline: Duration::from_secs(5),
        ..Options::default()
    };
    let err = client
        .call_with("laws.early", vec![], &[], &options)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Failed(f) if f.kind == FailureKind::Timeout),
        "{err}"
    );
    assert_eq!(runs.early.load(Ordering::SeqCst), 1, "it ran again");

    for w in [a, b] {
        w.shutdown().await;
    }
}

/// Three workers whose `laws.slow` takes 100 ms and records which worker
/// ran it, and whose `laws.charge` and `laws.put` fail on their first run.
async fn group(runs: &Arc<Runs>, ran: &Arc<Mutex<Vec<u64>>>) -> Vec<Worker> {
    let mut workers: Vec<Worker> = Vec::new();
    for i in 0..3 {
        let ran = ran.clone();
        let functions = functions(runs).add_with("laws.slow", Law::ReadOnly, move |req| {
            let ran = ran.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                ran.lock().unwrap().push(req.worker.id());
                Ok(Reply::new(Value::Int(req.worker.id() as i64)))
            }
        });
        let mut b = Worker::builder("org.example.balance")
            .admit(|_| Decision::Allow)
            .functions(functions);
        if i > 0 {
            b = b.join(workers[0].addrs()[0].clone());
        }
        workers.push(b.start().await.unwrap());
    }
    for _ in 0..200 {
        if workers.iter().all(|w| w.peers().len() == 3) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(workers.iter().all(|w| w.peers().len() == 3));
    workers
}

/// Sends `count` calls at once, each from its own client connected to
/// `addr`, and returns the workers that ran them.
async fn burst(
    addr: &str,
    options: &Options,
    count: usize,
    ran: &Arc<Mutex<Vec<u64>>>,
) -> BTreeSet<u64> {
    ran.lock().unwrap().clear();
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..count {
        let addr = addr.to_string();
        let options = options.clone();
        calls.spawn(async move {
            let mut c = Client::connect(&addr, &Connect::default()).await.unwrap();
            c.call_with("laws.slow", vec![], &[], &options)
                .await
                .unwrap();
            c.close().await;
        });
    }
    while let Some(done) = calls.join_next().await {
        done.unwrap();
    }
    ran.lock().unwrap().iter().copied().collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn balancing_chooses_the_worker_never_the_number_of_runs() {
    let runs = Arc::new(Runs::default());
    let ran = Arc::new(Mutex::new(Vec::new()));
    let workers = group(&runs, &ran).await;
    let at = workers[0].addrs()[0].clone();
    let me = workers[0].id();
    let deadline = Duration::from_secs(10);

    // Without a key and without `any`, a call runs where it arrives.
    let here = Options {
        deadline,
        ..Options::default()
    };
    assert_eq!(burst(&at, &here, 12, &ran).await, BTreeSet::from([me]));

    // With `any`, a busy worker sends calls to the others.
    let any = Options {
        any: true,
        ..here.clone()
    };
    let spread = burst(&at, &any, 12, &ran).await;
    assert!(spread.len() > 1, "all on {spread:?}");

    // A hot key spreads over the next workers in rank while its first is
    // busy, and stays on the first when it is not.
    let key = Options {
        key: Some(b"hot".to_vec()),
        ..here.clone()
    };
    let first = workers[0].place(b"hot", 1)[0];
    assert_eq!(burst(&at, &key, 1, &ran).await, BTreeSet::from([first]));
    let hot = burst(&at, &key, 12, &ran).await;
    assert!(hot.len() > 1 && hot.contains(&first), "{hot:?}");

    // `once` with `any`: sent to one worker; its failure comes back.
    let mut client = Client::connect(&at, &Connect::default()).await.unwrap();
    let err = client
        .call_with("laws.charge", vec![], &[], &any)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Failed(f) if f.kind == FailureKind::Unavailable),
        "{err}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(runs.once.load(Ordering::SeqCst), 1, "a once call ran twice");

    // `idempotent` with `any`: tried again on another worker.
    let got = client
        .call_with("laws.put", vec![], &[], &any)
        .await
        .unwrap();
    assert_eq!(got.value, Value::Text("done".into()));
    assert_eq!(runs.idempotent.load(Ordering::SeqCst), 2);
    client.close().await;

    for w in workers {
        w.shutdown().await;
    }
}
