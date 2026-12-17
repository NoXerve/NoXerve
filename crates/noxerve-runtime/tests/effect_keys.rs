//! Effect keys (protocol.md, section 9.11): a `once` function that names an
//! effect key runs at most once for each key across the workers of its
//! service. Copies of a call reach several workers at once, a call that
//! failed is retried, a caller repeats a call it already made, and a worker
//! stops in the middle of a run and starts again; the function runs once
//! per key all the same, and every copy answers with that run's outcome.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::{FailureKind, Functions, Reply, Value, Worker};
use tokio::sync::Notify;

/// How many times each order was charged, across all workers.
#[derive(Default)]
struct Ledger {
    runs: Mutex<BTreeMap<String, u32>>,
    /// Orders whose run waits until it is woken.
    held: Mutex<Vec<String>>,
    wake: Notify,
}

impl Ledger {
    fn runs(&self, order: &str) -> u32 {
        self.runs.lock().unwrap().get(order).copied().unwrap_or(0)
    }
}

/// `pay.charge(order, amount)`: keyed by the order. An order whose name
/// starts with `fail` fails with `unavailable` on its first run; an order
/// in `held` waits to be woken.
fn functions(ledger: &Arc<Ledger>) -> Functions {
    let ledger = ledger.clone();
    Functions::new().add_keyed("pay.charge", 0, move |req| {
        let ledger = ledger.clone();
        async move {
            let order = req.text(0)?.to_string();
            let amount = req.int(1)?;
            let n = {
                let mut runs = ledger.runs.lock().unwrap();
                let n = runs.entry(order.clone()).or_default();
                *n += 1;
                *n
            };
            while ledger.held.lock().unwrap().contains(&order) {
                ledger.wake.notified().await;
            }
            if order.starts_with("fail") && n == 1 {
                return Err(noxerve_runtime::Failure::new(
                    FailureKind::Unavailable,
                    "the first run fails",
                ));
            }
            Ok(Reply::new(Value::Text(format!(
                "charged {amount} for {order} on run {n}"
            ))))
        }
    })
}

async fn start(ledger: &Arc<Ledger>, join: Option<&str>, dir: Option<&std::path::Path>) -> Worker {
    let mut b = Worker::builder("org.example.pay")
        .admit_any()
        .functions(functions(ledger));
    if let Some(d) = dir {
        b = b.key_file(d.join("key")).data_dir(d.join("data"));
    }
    if let Some(addr) = join {
        b = b.join(addr);
    }
    b.start().await.unwrap()
}

async fn group(ledger: &Arc<Ledger>, dirs: Option<&std::path::Path>) -> Vec<Worker> {
    let dir = |i: usize| dirs.map(|d| d.join(format!("w{i}")));
    let a = start(ledger, None, dir(0).as_deref()).await;
    let at = a.addrs()[0].clone();
    let b = start(ledger, Some(&at), dir(1).as_deref()).await;
    let c = start(ledger, Some(&at), dir(2).as_deref()).await;
    for w in [&a, &b, &c] {
        w.view_complete().await;
    }
    for _ in 0..200 {
        if [&a, &b, &c].iter().all(|w| w.peers().len() == 3) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    vec![a, b, c]
}

fn args(order: &str, amount: i64) -> Vec<Value> {
    vec![Value::Text(order.into()), Value::Int(amount)]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_runs_once_across_workers_and_every_copy_replays() {
    let ledger = Arc::new(Ledger::default());
    let workers = group(&ledger, None).await;
    // Every worker sends the same call to every worker, all at once, and
    // through the router too.
    let mut calls = tokio::task::JoinSet::new();
    for from in &workers {
        for to in &workers {
            let (from, to) = (from.clone(), to.id());
            calls.spawn(async move { from.call(to, "pay.charge", args("o-1", 5), vec![]).await });
        }
        let from = from.clone();
        calls.spawn(async move { from.call_any("pay.charge", args("o-1", 5), vec![]).await });
    }
    let mut answers = Vec::new();
    while let Some(done) = calls.join_next().await {
        answers.push(done.unwrap().unwrap().value);
    }
    assert_eq!(ledger.runs("o-1"), 1);
    assert!(answers.iter().all(|a| *a == answers[0]), "{answers:?}");
    // Later, from another worker: the record still answers.
    let again = workers[2]
        .call(workers[0].id(), "pay.charge", args("o-1", 5), vec![])
        .await
        .unwrap();
    assert_eq!(again.value, answers[0]);
    assert_eq!(ledger.runs("o-1"), 1);
    // Another key runs on its own.
    workers[1]
        .call_any("pay.charge", args("o-2", 5), vec![])
        .await
        .unwrap();
    assert_eq!(ledger.runs("o-2"), 1);
    for w in workers {
        w.shutdown().await;
    }
}

/// A copy of a call on another worker waits for the run without reading
/// its record on a timer: the run's end wakes it, through an
/// `effect-done`, long before the call's deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_on_another_worker_is_woken_by_the_end_of_the_run() {
    let ledger = Arc::new(Ledger::default());
    let workers = group(&ledger, None).await;
    let (a, b) = (workers[0].clone(), workers[1].clone());
    ledger.held.lock().unwrap().push("o-held".into());
    let first = {
        let a = a.clone();
        tokio::spawn(async move {
            a.call(a.id(), "pay.charge", args("o-held", 5), vec![])
                .await
        })
    };
    for _ in 0..200 {
        if ledger.runs("o-held") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(ledger.runs("o-held"), 1);
    let copy = {
        let b = b.clone();
        tokio::spawn(async move {
            b.call(b.id(), "pay.charge", args("o-held", 5), vec![])
                .await
        })
    };
    // The copy reads the record, finds the run on A, and waits.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!copy.is_finished());
    let released = std::time::Instant::now();
    ledger.held.lock().unwrap().clear();
    ledger.wake.notify_waiters();
    let first = first.await.unwrap().unwrap();
    let copy = copy.await.unwrap().unwrap();
    assert_eq!(copy.value, first.value);
    assert_eq!(ledger.runs("o-held"), 1);
    assert!(
        released.elapsed() < Duration::from_secs(3),
        "the copy waited {:?}",
        released.elapsed()
    );
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_is_final_and_other_arguments_conflict() {
    let ledger = Arc::new(Ledger::default());
    let workers = group(&ledger, None).await;
    // The first run fails as if its worker were unreachable: a keyed call
    // may be retried, but the run happened, so every retry and every later
    // copy answers with its failure instead of running again.
    let first = workers[0]
        .call_any("pay.charge", args("fail-1", 5), vec![])
        .await
        .unwrap_err();
    assert_eq!(first.kind, FailureKind::Failed, "{first}");
    for w in &workers {
        let again = w
            .call(workers[1].id(), "pay.charge", args("fail-1", 5), vec![])
            .await
            .unwrap_err();
        assert_eq!(again, first);
    }
    assert_eq!(ledger.runs("fail-1"), 1);
    // The same key with another amount is another call: refused.
    let conflict = workers[2]
        .call_any("pay.charge", args("fail-1", 6), vec![])
        .await
        .unwrap_err();
    assert_eq!(conflict.kind, FailureKind::Invalid, "{conflict}");
    assert_eq!(ledger.runs("fail-1"), 1);
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_cut_short_by_a_restart_never_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Arc::new(Ledger::default());
    let mut workers = group(&ledger, Some(dir.path())).await;
    ledger.held.lock().unwrap().push("o-9".into());
    // Worker 1 claims the key and starts the run, which waits.
    let (caller, runner) = (workers[0].clone(), workers[1].id());
    let pending = tokio::spawn(async move {
        caller
            .call(runner, "pay.charge", args("o-9", 5), vec![])
            .await
    });
    for _ in 0..200 {
        if ledger.runs("o-9") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ledger.runs("o-9"), 1);
    // A copy elsewhere waits for that run.
    let (caller, other) = (workers[2].clone(), workers[2].id());
    let waiting = tokio::spawn(async move {
        caller
            .call(other, "pay.charge", args("o-9", 5), vec![])
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished(), "the copy did not wait");
    // Worker 1 stops in the middle of the run and starts again: a new
    // start, whose hello the others see. The run's effect may or may not
    // have taken place, so nobody runs it again.
    let stopped = workers.remove(1);
    stopped.shutdown().await;
    let at = workers[0].addrs()[0].clone();
    workers.push(start(&ledger, Some(&at), Some(&dir.path().join("w1"))).await);
    for w in &workers {
        w.view_complete().await;
    }
    ledger.held.lock().unwrap().clear();
    ledger.wake.notify_waiters();
    let copy = waiting.await.unwrap().unwrap_err();
    assert_eq!(copy.kind, FailureKind::Failed, "{copy}");
    let later = workers[0]
        .call_any("pay.charge", args("o-9", 5), vec![])
        .await
        .unwrap_err();
    assert_eq!(later, copy);
    assert_eq!(ledger.runs("o-9"), 1);
    let _ = pending.await;
    for w in workers {
        w.shutdown().await;
    }
}
