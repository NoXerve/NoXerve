//! The callee's law decides retries: three native workers, a client that
//! marks every call idempotent, and functions whose first run fails as if
//! their worker were unreachable. A `once` function runs once and its
//! failure goes back to the caller; an `idempotent` or `read-only` one is
//! tried on the next worker, whatever the caller's flag says.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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
}

/// Counts the run; the first run of all fails with `unavailable`.
fn run(count: &AtomicUsize) -> Result<Reply, Failure> {
    if count.fetch_add(1, Ordering::SeqCst) == 0 {
        Err(Failure::new(
            FailureKind::Unavailable,
            "the first run fails",
        ))
    } else {
        Ok(Reply::new(Value::Text("done".into())))
    }
}

fn functions(runs: &Arc<Runs>) -> Functions {
    let (a, b, c) = (runs.clone(), runs.clone(), runs.clone());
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
