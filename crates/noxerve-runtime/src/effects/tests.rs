//! Effect keys over real QUIC (protocol.md, section 9.11): a `once`
//! function that names an effect key runs at most once for each key
//! across the workers of its service. Copies of a call reach several
//! workers at once, a call that failed is retried, a caller repeats a call
//! it already made, and a worker stops in the middle of a run and starts
//! again; the function runs once per key all the same, and every copy
//! answers with that run's outcome.
//!
//! Every wait ends on an event. A copy that must wait for a run is seen
//! waiting when the run's worker keeps its `effect-wait`, and such a copy
//! has a deadline far past the guard of [`within`], so that a copy nothing
//! wakes hangs, and fails there.

// The tests act as programs do. They start tasks, and QUIC runs on the
// real clock, which the guard of `within` reads.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use crate::host::isolation::Account;
use crate::mesh::Origin;
use crate::{Failure, FailureKind, Functions, Reply, Value, Worker};

/// Fails a test instead of hanging it, before QUIC's idle limit of 30
/// seconds could end a wait.
async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

/// How many times each order was charged, across all workers.
#[derive(Default)]
struct Ledger {
    runs: Mutex<BTreeMap<String, u32>>,
    /// Told each time a run begins.
    begun: Notify,
    /// Orders whose run waits until it is woken.
    held: Mutex<Vec<String>>,
    wake: Notify,
}

impl Ledger {
    fn runs(&self, order: &str) -> u32 {
        self.runs.lock().unwrap().get(order).copied().unwrap_or(0)
    }

    /// Waits until a run of `order` has begun.
    async fn begun(&self, order: &str) {
        within(async {
            loop {
                let begun = self.begun.notified();
                if self.runs(order) > 0 {
                    return;
                }
                begun.await;
            }
        })
        .await;
    }

    /// Lets the held runs go on.
    fn release(&self) {
        self.held.lock().unwrap().clear();
        self.wake.notify_waiters();
    }
}

/// `pay.charge(order, amount)`: keyed by the order. An order whose name
/// starts with `fail` fails with `unavailable` on its first run, and one
/// whose name starts with `refuse` passes up a refusal on its first run;
/// an order in `held` waits to be woken.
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
            ledger.begun.notify_waiters();
            // The wake is taken before the look at `held`, so that a
            // release between the two is not lost.
            loop {
                let woken = ledger.wake.notified();
                if !ledger.held.lock().unwrap().contains(&order) {
                    break;
                }
                woken.await;
            }
            if order.starts_with("fail") && n == 1 {
                return Err(Failure::new(
                    FailureKind::Unavailable,
                    "the first run fails",
                ));
            }
            if order.starts_with("refuse") && n == 1 {
                return Err(Failure::refused("worker at its limit"));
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
        within(sees_all(w)).await;
    }
    vec![a, b, c]
}

/// Waits until `w`'s first view is complete and holds the three workers.
/// It subscribes before it looks at the view, so that no change of it is
/// missed.
async fn sees_all(w: &Worker) {
    let mut events = w.events();
    w.view_complete().await;
    while w.peers().len() < 3 {
        match events.recv().await {
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => panic!("the worker stopped"),
        }
    }
}

/// Waits until `w` keeps an `effect-wait` of another worker, which a copy
/// of a call there sends to wait for a run of `w`.
async fn asked(w: &Worker) {
    let effects = &w.mesh().effects;
    within(async {
        loop {
            let asked = effects.asked.notified();
            if effects.waiters() > 0 {
                return;
            }
            asked.await;
        }
    })
    .await;
}

/// Calls `pay.charge` with `args` on `w` itself, as [`Worker::call`] does,
/// but with a deadline far past the guard of [`within`]: a copy that waits
/// ends on the event the test is about, never on its deadline.
async fn call_far(w: &Worker, args: Vec<Value>) -> Result<Value, Failure> {
    let mesh = w.mesh();
    let deadline = mesh.driver.deadline(Duration::from_secs(120));
    let answer = mesh.call_local(
        "pay.charge".into(),
        args,
        vec![],
        Origin::default(),
        deadline,
    );
    answer.await.map(|(value, _)| value)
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
/// its record on a timer, and the run's end wakes it with an
/// `effect-done`. The copy also reads its record again when its view
/// changes or a link closes, which a group just formed still sees, so its
/// answer alone does not show that the `effect-done` went out. The test
/// waits for the end of the run to send it, then for the copy's answer.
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
    ledger.begun("o-held").await;
    assert_eq!(ledger.runs("o-held"), 1);
    let copy = {
        let b = b.clone();
        tokio::spawn(async move { call_far(&b, args("o-held", 5)).await })
    };
    // The copy reads the record, finds the run on A, and asks A to tell it
    // when the run ends.
    asked(&a).await;
    assert!(!copy.is_finished());
    // Taken before the release, so that the `effect-done` is not missed.
    let told = a.mesh().effects.told.notified();
    tokio::pin!(told);
    told.as_mut().enable();
    ledger.release();
    within(told).await;
    let first = within(first).await.unwrap().unwrap();
    let copy = within(copy).await.unwrap().unwrap();
    assert_eq!(copy, first.value);
    assert_eq!(ledger.runs("o-held"), 1);
    for w in workers {
        w.shutdown().await;
    }
}

/// A retry of a key that runs on A comes to B, whose caller holds all its
/// share of the copies that wait. The retry has read the key's record, and
/// the run on A goes on, so its answer is `unavailable`, an outcome not
/// known, never `refused`, which would say that the call ran nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_past_its_waiting_share_is_unknown_not_refused() {
    let ledger = Arc::new(Ledger::default());
    let workers = group(&ledger, None).await;
    let (a, b) = (workers[0].clone(), workers[1].clone());
    ledger.held.lock().unwrap().push("o-share".into());
    let first = {
        let a = a.clone();
        tokio::spawn(async move {
            a.call(a.id(), "pay.charge", args("o-share", 5), vec![])
                .await
        })
    };
    ledger.begun("o-share").await;
    // A copy made on B itself counts as the worker's own.
    let filled = b.mesh().effects.fill_copies(&Account::Worker);
    assert!(filled > 0);
    let copy = within(call_far(&b, args("o-share", 5))).await.unwrap_err();
    assert_eq!(copy.kind, FailureKind::Unavailable, "{copy}");
    ledger.release();
    within(first).await.unwrap().unwrap();
    assert_eq!(ledger.runs("o-share"), 1);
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

/// A run that passes up a refusal ran. Its key is taken once, and every
/// copy answers with the run's failure, `failed`, never with `refused`,
/// which would say that nothing ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_a_run_passes_up_takes_its_key_once() {
    let ledger = Arc::new(Ledger::default());
    let workers = group(&ledger, None).await;
    let first = workers[0]
        .call_any("pay.charge", args("refuse-1", 5), vec![])
        .await
        .unwrap_err();
    assert_eq!(first.kind, FailureKind::Failed, "{first}");
    for w in &workers {
        let again = w
            .call(workers[1].id(), "pay.charge", args("refuse-1", 5), vec![])
            .await
            .unwrap_err();
        assert_eq!(again, first);
    }
    assert_eq!(ledger.runs("refuse-1"), 1);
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
    ledger.begun("o-9").await;
    assert_eq!(ledger.runs("o-9"), 1);
    // A copy elsewhere waits for that run.
    let caller = workers[2].clone();
    let waiting = tokio::spawn(async move { call_far(&caller, args("o-9", 5)).await });
    asked(&workers[1]).await;
    assert!(!waiting.is_finished(), "the copy did not wait");
    // Worker 1 stops in the middle of the run and starts again: a new
    // start, whose hello the others see. The run's effect may or may not
    // have taken place, so nobody runs it again.
    let stopped = workers.remove(1);
    within(stopped.shutdown()).await;
    let at = workers[0].addrs()[0].clone();
    let again = within(start(&ledger, Some(&at), Some(&dir.path().join("w1")))).await;
    workers.push(again);
    within(async {
        for w in &workers {
            w.view_complete().await;
        }
    })
    .await;
    ledger.release();
    let copy = within(waiting).await.unwrap().unwrap_err();
    // Unknown, so `unavailable`, never the function's own failure.
    assert_eq!(copy.kind, FailureKind::Unavailable, "{copy}");
    let later = workers[0]
        .call_any("pay.charge", args("o-9", 5), vec![])
        .await
        .unwrap_err();
    assert_eq!(later, copy);
    assert_eq!(ledger.runs("o-9"), 1);
    let _ = within(pending).await;
    for w in workers {
        w.shutdown().await;
    }
}
