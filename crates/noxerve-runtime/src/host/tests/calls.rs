//! The `call` interface, with a guest whose exports are async and call
//! each other through NoXerve (tests/calls-guest). The guest waits on the
//! test through the `park` import, which only these tests link: a wait
//! ends when the test releases its tag, never by time.
//!
//! The tests run when `NOXERVE_CALLS_GUEST` names the guest component,
//! which CI builds: `cargo test -p noxerve-runtime --lib calls -- --ignored`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};
use wasmtime::StoreContextMut;
use wasmtime::component::Accessor;

use super::*;
use crate::worker::{Event, Wasm, Worker};

/// The guest's manifest: its laws, as its WIT states them.
const MANIFEST: &str = r#"
[service]
id = "org.noxerve.test.calls"
name = "Calls"
version = "0.1.0"
min-level = 2
world = "test:calls/guest@0.1.0"

[interfaces]
exports = ["test:calls/probe@0.1.0"]
imports = []

[laws]
"test:calls/probe@0.1.0#echo" = "read-only"
"test:calls/probe@0.1.0#relay" = "read-only"
"test:calls/probe@0.1.0#whoami" = "read-only"
"test:calls/probe@0.1.0#wait" = "read-only"
"test:calls/probe@0.1.0#ask" = "read-only"
"test:calls/probe@0.1.0#bounce" = "read-only"
"test:calls/probe@0.1.0#every" = "read-only"
"test:calls/probe@0.1.0#first" = "read-only"
"test:calls/probe@0.1.0#failfast" = "read-only"
"test:calls/probe@0.1.0#fail" = "read-only"
"test:calls/probe@0.1.0#charge" = { law = "once", effect-key = "order" }
"test:calls/probe@0.1.0#restock" = "idempotent"
"test:calls/probe@0.1.0#hold" = "once"
"test:calls/probe@0.1.0#spray" = "read-only"
"test:calls/probe@0.1.0#bomb" = "read-only"
"test:calls/probe@0.1.0#within" = "read-only"
"test:calls/probe@0.1.0#commit" = "read-only"
"test:calls/probe@0.1.0#caller" = "read-only"
"test:calls/probe@0.1.0#relayed" = "read-only"
"test:calls/probe@0.1.0#spin" = "read-only"
"#;

/// What the guest's waits and notes left, for the test to look at.
#[derive(Default)]
pub(crate) struct Seen {
    /// The waits not released yet, by tag: the worker that waits, and how
    /// to release it.
    parked: BTreeMap<String, (WorkerId, Option<oneshot::Sender<String>>)>,
    /// The tags whose wait was dropped before it was released.
    dropped: BTreeSet<String>,
    /// What the guest noted, with the worker that noted it.
    notes: Vec<(WorkerId, String)>,
}

/// The `park` import's side in the test.
#[derive(Default)]
pub(crate) struct Park {
    seen: Mutex<Seen>,
    changed: Notify,
    /// Whether `lifecycle.start` waits on the tag `start` and then calls
    /// the group.
    starting: AtomicBool,
}

impl Park {
    /// Waits until `done` holds of what the guest left.
    pub(crate) async fn until(&self, done: impl Fn(&Seen) -> bool) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if done(&self.seen.lock().unwrap()) {
                return;
            }
            changed.await;
        }
    }

    /// Releases the wait with `tag`, which gives `with`.
    pub(crate) fn release(&self, tag: &str, with: &str) {
        let mut seen = self.seen.lock().unwrap();
        let (_, sender) = seen.parked.get_mut(tag).expect("the tag waits");
        let _ = sender.take().expect("released once").send(with.to_string());
    }

    /// Releases every wait not released yet, which gives `with`, and
    /// says how many it released.
    pub(crate) fn release_all(&self, with: &str) -> usize {
        let mut seen = self.seen.lock().unwrap();
        let waiting = seen.parked.values_mut().filter_map(|(_, s)| s.take());
        let mut released = 0;
        for s in waiting {
            let _ = s.send(with.to_string());
            released += 1;
        }
        released
    }

    /// The workers that wait now, by tag.
    pub(crate) fn parked(&self) -> BTreeMap<String, WorkerId> {
        let seen = self.seen.lock().unwrap();
        seen.parked
            .iter()
            .map(|(t, (w, _))| (t.clone(), *w))
            .collect()
    }

    fn changed(&self) {
        self.changed.notify_waiters();
    }
}

/// A wait of the guest. Dropped before it is released, it says so.
struct Parked {
    park: Arc<Park>,
    tag: String,
    released: bool,
}

impl Parked {
    /// The test released the wait.
    fn release(&mut self) {
        self.released = true;
    }
}

impl Drop for Parked {
    fn drop(&mut self) {
        let mut seen = self.park.seen.lock().unwrap();
        seen.parked.remove(&self.tag);
        if !self.released {
            seen.dropped.insert(self.tag.clone());
        }
        drop(seen);
        self.park.changed();
    }
}

/// A host whose guests reach `park`.
pub(crate) fn host(park: &Arc<Park>) -> Arc<Host> {
    let mut host = Host::new(None).unwrap();
    let mut linker = host
        .user_linker(noxerve_version::ApiLevel::new(2).unwrap())
        .instance("test:calls/park@0.1.0")
        .unwrap();
    let waits = park.clone();
    linker
        .func_wrap_concurrent(
            "park",
            move |accessor: &Accessor<WorkerState>, (tag,): (String,)| {
                let (me, cancelled) = accessor.with(|mut s| (s.get().me, s.get().cancelled()));
                let (release, released) = oneshot::channel();
                let mut parked = Parked {
                    park: waits.clone(),
                    tag: tag.clone(),
                    released: false,
                };
                {
                    let mut seen = waits.seen.lock().unwrap();
                    assert!(
                        seen.parked.insert(tag, (me, Some(release))).is_none(),
                        "each tag waits once"
                    );
                }
                waits.changed();
                Box::pin(async move {
                    // A cancelled call's wait ends unreleased: dropped.
                    tokio::select! {
                        with = released => {
                            parked.release();
                            Ok((with.unwrap_or_default(),))
                        }
                        () = cancelled => Ok((String::new(),)),
                    }
                })
            },
        )
        .unwrap();
    let starting = park.clone();
    linker
        .func_wrap(
            "starting",
            move |_: StoreContextMut<'_, WorkerState>, (): ()| {
                Ok((starting.starting.load(Ordering::SeqCst),))
            },
        )
        .unwrap();
    let notes = park.clone();
    linker
        .func_wrap(
            "note",
            move |store: StoreContextMut<'_, WorkerState>, (what,): (String,)| {
                let me = store.data().me;
                notes.seen.lock().unwrap().notes.push((me, what));
                notes.changed();
                Ok(())
            },
        )
        .unwrap();
    Arc::new(host)
}

/// The guest component, if CI built it.
fn guest() -> Vec<u8> {
    let path = std::env::var("NOXERVE_CALLS_GUEST").expect("NOXERVE_CALLS_GUEST names the guest");
    std::fs::read(path).unwrap()
}

/// Starts `n` workers of the guest in one group, and waits until each
/// sees all of them. `dir` holds their directories.
pub(crate) async fn group(host: &Arc<Host>, dir: &Path, n: usize) -> Vec<Worker> {
    let wasm = guest();
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let mut workers: Vec<Worker> = Vec::new();
    for i in 0..n {
        let root = dir.join(format!("w{i}"));
        std::fs::create_dir_all(&root).unwrap();
        let w = Wasm::new(host.clone(), &wasm, manifest.clone(), "calls", root).unwrap();
        let mut b = Worker::builder("org.noxerve.test.calls")
            .admit_any()
            .wasm(w);
        if let Some(first) = workers.first() {
            b = b.join(first.addrs()[0].clone());
        }
        workers.push(b.start().await.unwrap());
    }
    for w in &workers {
        let mut events = w.events();
        w.view_complete().await;
        while w.peers().len() < n {
            let _ = events.recv().await;
        }
    }
    workers
}

/// A key that placement gives to `owner` first.
pub(crate) fn key_of(workers: &[Worker], owner: WorkerId) -> Vec<u8> {
    (0u32..)
        .map(|i| format!("key-{i}").into_bytes())
        .find(|k| workers[0].place(k, 1) == [owner])
        .unwrap()
}

/// The guest's item, as a value.
fn item() -> Value {
    Value::Map(BTreeMap::from([
        ("name".into(), Value::Text("ada".into())),
        (
            "tags".into(),
            Value::List(vec![Value::Text("x".into()), Value::Text("y".into())]),
        ),
        ("n".into(), Value::Int(-3)),
        ("ratio".into(), Value::Float(0.5)),
        ("data".into(), Value::Bytes(vec![1, 2])),
        ("maybe".into(), Value::Int(7)),
    ]))
}

/// Calls `function` on worker `w` itself, with `args`.
pub(crate) async fn call(w: &Worker, function: &str, args: Vec<Value>) -> Result<Value, Failure> {
    w.call(w.id(), function, args, Vec::new())
        .await
        .map(|r| r.value)
}

/// The elements a guest function that calls another describes, from its
/// `result<list<string>, string>`: `Ok` with the elements' texts, or `Err`
/// with the failure it saw.
pub(crate) fn elements(answer: Result<Value, Failure>) -> Result<Vec<String>, String> {
    let Value::Map(m) = answer.expect("the guest's function answers") else {
        panic!("a result is a map");
    };
    match (m.get("ok"), m.get("err")) {
        (Some(Value::List(ok)), None) => Ok(ok
            .iter()
            .map(|v| match v {
                Value::Text(t) => t.clone(),
                other => panic!("an element's text: {other:?}"),
            })
            .collect()),
        (None, Some(Value::Text(err))) => Err(err.clone()),
        _ => panic!("ok or err: {m:?}"),
    }
}

fn texts(of: &[&str]) -> Vec<String> {
    of.iter().map(|s| s.to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_typed_value_goes_through_elements_to_another_worker_and_back() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let b = workers[1].id();
    let to_b = key_of(&workers, b);
    let expected = texts(&[
        "map:6",
        "text:data",
        "bytes:[1, 2]",
        "text:maybe",
        "int:7",
        "text:n",
        "int:-3",
        "text:name",
        "text:ada",
        "text:ratio",
        "float:0.5",
        "text:tags",
        "list:2",
        "text:x",
        "text:y",
    ]);
    for key in [Value::Null, Value::Bytes(to_b)] {
        let got = call(&workers[0], "probe.relay", vec![key, item()]).await;
        assert_eq!(elements(got), Ok(expected.clone()));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_gather_of_every_worker_hears_each_worker_once() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 3).await;
    let got = elements(call(&workers[0], "probe.every", vec![Value::Text("hi".into())]).await);
    // This worker too: it runs its own call in place.
    let mut expected: Vec<String> = workers
        .iter()
        .map(|w| format!("text:{}:hi", w.id()))
        .collect();
    expected.sort();
    assert_eq!(got, Ok(expected));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_gather_cancels_what_it_no_longer_needs() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let a = workers[0].clone();
    let a_id = a.id();
    let tags = Value::List(vec![Value::Text("t1".into()), Value::Text("t2".into())]);
    let first = tokio::spawn(async move { call(&a, "probe.first", vec![tags]).await });
    park.until(|s| s.parked.len() == 2).await;
    let at = park.parked()["t1"];
    let t2_at = park.parked()["t2"];
    park.release("t1", "one");
    let got = elements(first.await.unwrap()).unwrap();
    assert_eq!(got, [format!("text:{at}:one")]);
    // The gather no longer waits for the other call. In place, the call
    // hears that its caller went away, and its wait ends. On another
    // worker it runs on to its end, as no frame cancels it yet.
    if t2_at == a_id {
        park.until(|s| s.dropped.contains("t2")).await;
    } else {
        assert_eq!(park.parked().into_keys().collect::<Vec<_>>(), ["t2"]);
        park.release("t2", "two");
    }
    park.until(|s| s.parked.is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn an_error_cancels_the_siblings() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let a = workers[0].clone();
    let tags = Value::List(vec![Value::Text("slow".into())]);
    // The wait is never released: the failure ends the gather all the same.
    let failed = elements(call(&a, "probe.failfast", vec![tags]).await).unwrap_err();
    assert!(failed.contains("failed on purpose"), "{failed}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_call_to_its_own_worker_runs_in_place() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    // Alone in its group, the worker runs the call itself, as a task of
    // the same instance, while the call that made it waits.
    let got = elements(call(a, "probe.relay", vec![Value::Null, item()]).await).unwrap();
    assert_eq!(got.first().map(String::as_str), Some("map:6"));
    let got = elements(call(a, "probe.every", vec![Value::Text("hi".into())]).await);
    assert_eq!(got, Ok(vec![format!("text:{}:hi", a.id())]));
    // A read-only call in place may wait, and the worker serves other
    // calls meanwhile.
    let key = key_of(&workers, a.id());
    let b = a.clone();
    let asked = tokio::spawn(async move {
        call(
            &b,
            "probe.ask",
            vec![Value::Bytes(key), Value::Text("here".into())],
        )
        .await
    });
    park.until(|s| s.parked.contains_key("here")).await;
    let other = call(a, "probe.whoami", vec![Value::Text("meanwhile".into())]).await;
    assert_eq!(other, Ok(Value::Text(format!("{}:meanwhile", a.id()))));
    park.release("here", "done");
    let got = elements(asked.await.unwrap()).unwrap();
    assert_eq!(got, [format!("text:{}:done", a.id())]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_keyed_call_to_its_own_worker_runs_through_its_record() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    // `restock`, an idempotent function, calls `charge` twice for one
    // order, as a retried caller would. Both run in place, through the
    // effect record: the body runs once, and both get its answer.
    let got = elements(call(a, "probe.restock", vec![Value::Text("o1".into())]).await);
    assert_eq!(got, Ok(texts(&["text:charged o1", "text:charged o1"])));
    let notes = park.seen.lock().unwrap().notes.clone();
    assert_eq!(notes, [(a.id(), "charge:o1".to_string())]);
}

/// Starts `function` on `w` with `args`, for the test to wait on later.
fn start(
    w: &Worker,
    function: &'static str,
    args: Vec<Value>,
) -> tokio::task::JoinHandle<Result<Value, Failure>> {
    let w = w.clone();
    tokio::spawn(async move { call(&w, function, args).await })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_worker_at_its_limit_hears_the_answers_it_waits_for_and_finishes() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // Every slot of `a` runs a call that waits on `b`.
    let mut asked = Vec::new();
    for i in 0..tasks::TASK_SLOTS {
        let args = vec![Value::Bytes(to_b.clone()), Value::Text(format!("t{i}"))];
        asked.push(start(a, "probe.ask", args));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS).await;
    // Most wait on `b`; bounded loads may keep some on `a`, in place.
    let at = park.parked();
    // One more waits in the queue, unstarted.
    let args = vec![Value::Bytes(to_b.clone()), Value::Text("late".into())];
    let late = start(a, "probe.ask", args);
    let mut waiting = a.mesh().in_flight.waiting.subscribe();
    waiting.wait_for(|&n| n == 1).await.unwrap();
    assert!(!park.parked().contains_key("late"), "the queued call waits");
    // The answers arrive while `a` is full, and its calls end.
    for i in 0..tasks::TASK_SLOTS {
        park.release(&format!("t{i}"), "ok");
    }
    for (i, got) in asked.into_iter().enumerate() {
        let got = elements(got.await.unwrap()).unwrap();
        assert_eq!(
            got,
            [format!("text:{}:ok", at[&format!("t{i}")])],
            "call {i}"
        );
    }
    // A slot frees, and the queued call runs.
    park.until(|s| s.parked.contains_key("late")).await;
    park.release("late", "ok");
    assert!(elements(late.await.unwrap()).is_ok());
    assert_eq!(a.mesh().in_flight.budget.refusals(), 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_chain_that_comes_back_to_a_full_worker_runs_there() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let (to_a, to_b) = (key_of(&workers, a.id()), key_of(&workers, b.id()));
    // All slots of `a` but one wait.
    let mut waits = Vec::new();
    for i in 0..tasks::TASK_SLOTS - 1 {
        waits.push(start(a, "probe.wait", vec![Value::Text(format!("w{i}"))]));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS - 1)
        .await;
    // A.bounce takes the last slot, and calls B.ask, which calls A.wait:
    // the chain comes back to `a` while it is full, and runs there, since
    // its call tree runs there already.
    let args = vec![
        Value::Bytes(to_b),
        Value::Bytes(to_a),
        Value::Text("back".into()),
    ];
    let bounced = start(a, "probe.bounce", args);
    park.until(|s| s.parked.contains_key("back")).await;
    assert_eq!(park.parked()["back"], a.id());
    park.release("back", "home");
    let got = elements(bounced.await.unwrap()).unwrap();
    assert!(
        got.iter().any(|e| e.contains(&format!("{}:home", a.id()))),
        "{got:?}"
    );
    for i in 0..tasks::TASK_SLOTS - 1 {
        park.release(&format!("w{i}"), "ok");
    }
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_full_queue_refuses_a_call_at_once_and_counts_it() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    // One call more than the slots and the queue hold.
    let admitted = tasks::TASK_SLOTS + tasks::WAITING;
    let (done, mut ended) = tokio::sync::mpsc::unbounded_channel();
    for i in 0..=admitted {
        let (a, done) = (a.clone(), done.clone());
        tokio::spawn(async move {
            let got = call(&a, "probe.wait", vec![Value::Text(format!("w{i}"))]).await;
            let _ = done.send((i, got));
        });
    }
    // The others wait for the test, so the first to end is the one that
    // arrived last: refused at once, and counted.
    let (_, refused) = ended.recv().await.unwrap();
    let refused = refused.unwrap_err();
    assert_eq!(refused.kind, FailureKind::Unavailable);
    assert_eq!(refused.local, tasks::refused().local, "{refused}");
    assert_eq!(a.mesh().in_flight.budget.refusals(), 1);
    assert_eq!(park.parked().len(), tasks::TASK_SLOTS);
    // Every admitted call runs, in turn, as slots free.
    let mut released = 0;
    while released < admitted {
        park.until(|s| s.parked.values().any(|(_, r)| r.is_some()))
            .await;
        released += park.release_all("ok");
    }
    for _ in 0..admitted {
        let (i, got) = ended.recv().await.unwrap();
        assert!(got.is_ok(), "call {i}: {got:?}");
    }
    assert_eq!(a.mesh().in_flight.budget.refusals(), 1);
}

/// Calls `function` on worker `w` itself, with `args`, ending `within`
/// from now.
async fn call_within(
    w: &Worker,
    function: &str,
    args: Vec<Value>,
    within: Duration,
) -> Result<Value, Failure> {
    call_as(w, None, function, args, within).await
}

/// A caller whose credential names `subject`.
fn caller(subject: &str) -> Arc<crate::credentials::Caller> {
    let issuer = noxerve_credential::IssuerKey::from_seed(&[5; 32]);
    let credentials = crate::Credentials::new(
        noxerve_credential::TrustSet::new([issuer.public_key()]),
        Default::default(),
    );
    let claims = noxerve_credential::Claims::new(subject, 0);
    let bytes = noxerve_credential::Credential::issue(&issuer, &claims)
        .unwrap()
        .to_bytes();
    crate::credentials::admit_call(
        Some(&credentials),
        &crate::credentials::Access::new(Vec::new(), vec![noxerve_pkg::Who::Authenticated]),
        crate::credentials::Asked {
            service: "org.noxerve.test.calls",
            function: "probe.relayed",
            law: noxerve_pkg::Law::ReadOnly,
            held: Some(Arc::new(crate::credentials::Held::new(bytes))),
            peer: noxerve_net::PeerId([1; 32]),
            from_group: false,
        },
    )
    .unwrap()
    .expect("a caller with a credential")
}

/// Calls `function` on worker `w` itself, with `args`, for `caller`,
/// ending `within` from now.
async fn call_as(
    w: &Worker,
    caller: Option<Arc<crate::credentials::Caller>>,
    function: &str,
    args: Vec<Value>,
    within: Duration,
) -> Result<Value, Failure> {
    let mesh = w.mesh();
    let (pedigree, _root) = mesh.begin(None, function, &args);
    let from = crate::mesh::Origin {
        pedigree: Some(pedigree),
        caller,
        ..Default::default()
    };
    let deadline = mesh.driver.deadline(within);
    mesh.call_local(function.into(), args, Vec::new(), from, deadline)
        .await
        .map(|(value, _)| value)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_call_ends_by_the_deadline_of_the_call_it_runs_for() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // `a.ask` runs for a call that ends soon, and calls `b.wait`, which
    // waits for the test. Its call ends with the call it runs for: `b`
    // drops the wait, which frees its slot.
    let args = vec![Value::Bytes(to_b), Value::Text("inherited".into())];
    let asked = call_within(a, "probe.ask", args, Duration::from_millis(300)).await;
    assert!(
        asked.is_err() || elements(asked.clone()).is_err(),
        "{asked:?}"
    );
    park.until(|s| s.dropped.contains("inherited")).await;
    assert_eq!(park.parked().len(), 0);
    let _ = b;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn shortening_ends_a_call_sooner_and_never_extends_it() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // Sooner: the call the guest makes ends by its own bound, long before
    // the one it runs for, and the guest hears `cancelled`.
    let soon = Duration::from_millis(200).as_nanos() as u64;
    let args = vec![
        Value::Bytes(to_b.clone()),
        Value::Text("sooner".into()),
        Value::Int(soon as i64),
    ];
    let got = call(a, "probe.within", args).await;
    assert_eq!(elements(got), Err("cancelled".to_string()));
    park.until(|s| s.dropped.contains("sooner")).await;
    // Never later: a bound of an hour does not outlive the call it runs
    // for, which ends soon. `b` drops the wait when that call ends.
    let hour = Duration::from_secs(3600).as_nanos() as u64;
    let args = vec![
        Value::Bytes(to_b),
        Value::Text("later".into()),
        Value::Int(hour as i64),
    ];
    let got = call_within(a, "probe.within", args, Duration::from_millis(300)).await;
    assert!(got.is_err() || elements(got.clone()).is_err(), "{got:?}");
    park.until(|s| s.dropped.contains("later")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_running_call_is_dropped_when_its_deadline_passes() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    // Every slot runs a wait, and one of them ends soon.
    let mut waits = Vec::new();
    for i in 0..tasks::TASK_SLOTS - 1 {
        waits.push(start(a, "probe.wait", vec![Value::Text(format!("w{i}"))]));
    }
    let b = a.clone();
    let soon = tokio::spawn(async move {
        let args = vec![Value::Text("parked".into())];
        call_within(&b, "probe.wait", args, Duration::from_millis(500)).await
    });
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS).await;
    // The next call waits in the queue.
    let next = start(a, "probe.wait", vec![Value::Text("next".into())]);
    let mut waiting = a.mesh().in_flight.waiting.subscribe();
    waiting.wait_for(|&n| n == 1).await.unwrap();
    // The export parks on a guest future. Its caller's deadline passes:
    // the host answers, the wait is dropped, and the slot it held goes to
    // the queued call.
    assert_eq!(soon.await.unwrap().unwrap_err().kind, FailureKind::Timeout);
    park.until(|s| s.dropped.contains("parked")).await;
    park.until(|s| s.parked.contains_key("next")).await;
    assert_eq!(
        park.seen.lock().unwrap().dropped,
        BTreeSet::from(["parked".to_string()])
    );
    let mut released = 0;
    while released < tasks::TASK_SLOTS {
        park.until(|s| s.parked.values().any(|(_, r)| r.is_some()))
            .await;
        released += park.release_all("ok");
    }
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
    assert!(next.await.unwrap().is_ok());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_cancelled_call_that_never_waits_ends_its_instance() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    let mut events = a.events();
    // `spin` runs on without waiting on the host, so cancelling it cannot
    // end it at a wait. Its caller hears the deadline pass; some epoch
    // ticks later the instance traps, which ends the task and gives back
    // its slot and its share of the budget.
    let args = vec![Value::Text("s".into())];
    let got = call_within(a, "probe.spin", args, Duration::from_millis(300)).await;
    assert_eq!(got.unwrap_err().kind, FailureKind::Timeout);
    loop {
        match events.recv().await.unwrap() {
            Event::Fault(_) => break,
            _ => continue,
        }
    }
    let notes = park.seen.lock().unwrap().notes.clone();
    assert_eq!(notes, [(a.id(), "spin:s".to_string())]);
    assert_eq!(a.mesh().in_flight.budget.used(), 0);
}

/// Starts a group of one, then a second worker whose `start` waits for
/// the test, which lets it go once the group sees it. Its `start` then
/// calls every worker of the group. Gives both workers' ids, and what the
/// second noted.
async fn start_one_that_calls(dir: &Path) -> (WorkerId, WorkerId, Vec<String>) {
    let park = Arc::new(Park::default());
    let host = host(&park);
    let workers = group(&host, dir, 1).await;
    let a = workers[0].clone();
    park.starting.store(true, Ordering::SeqCst);
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let root = dir.join("w1");
    std::fs::create_dir_all(&root).unwrap();
    let w = Wasm::new(host.clone(), &guest(), manifest, "calls", root).unwrap();
    let b = Worker::builder("org.noxerve.test.calls")
        .admit_any()
        .wasm(w)
        .join(a.addrs()[0].clone());
    let started = tokio::spawn(async move { b.start().await });
    park.until(|s| s.parked.contains_key("start")).await;
    let mut events = a.events();
    while a.peers().len() < 2 {
        let _ = events.recv().await;
    }
    let b_id = park.parked()["start"];
    park.release("start", "go");
    let b = started.await.unwrap().unwrap();
    assert_eq!(b.id(), b_id);
    let notes = park.seen.lock().unwrap().notes.clone();
    let notes = notes
        .into_iter()
        .filter(|(w, _)| *w == b_id)
        .map(|(_, n)| n)
        .collect();
    drop((a, b));
    (workers[0].id(), b_id, notes)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn calls_made_from_start_run_in_place_and_on_other_workers() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, notes) = start_one_that_calls(dir.path()).await;
    // Each call states its bound. One ran on `b` itself, in place, and
    // one on `a`.
    let mut answers: Vec<&String> = notes.iter().filter(|n| n.starts_with("start:")).collect();
    answers.sort();
    let mut expected = vec![
        format!("start:text:{a}:start"),
        format!("start:text:{b}:start"),
    ];
    expected.sort();
    assert_eq!(answers, expected.iter().collect::<Vec<_>>(), "{notes:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_call_outside_any_call_without_a_bound_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (_, _, notes) = start_one_that_calls(dir.path()).await;
    // `start` runs for no call, so a call it makes without a bound of its
    // own is refused, naming the rule.
    let unbounded: Vec<&String> = notes
        .iter()
        .filter(|n| n.starts_with("start-unbounded:"))
        .collect();
    assert_eq!(unbounded.len(), 1, "{notes:?}");
    assert!(
        unbounded[0].starts_with("start-unbounded:invalid:") && unbounded[0].contains("shorten"),
        "{unbounded:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_loop_of_adds_is_refused_past_the_budget() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    let budget = &a.mesh().in_flight.budget;
    // `spray` runs on one share of the budget, and adds calls without
    // waiting, each of which takes one more, and one more again if it
    // starts in place meanwhile. The last share goes, and the next add is
    // refused at once.
    let got = elements(call(a, "probe.spray", vec![Value::Text("x".into())]).await).unwrap();
    let [added, refused] = got.as_slice() else {
        panic!("{got:?}");
    };
    let added: usize = added.strip_prefix("text:").unwrap().parse().unwrap();
    assert_eq!(refused, "text:refused");
    assert!(
        (crate::budget::BUDGET / 2 - 1..crate::budget::BUDGET).contains(&added),
        "{added}"
    );
    // A refusal comes only once every share is taken, and never later.
    assert_eq!(budget.peak(), crate::budget::BUDGET);
    assert!(budget.refusals() >= 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_gather_of_itself_ends_refused_and_stays_bounded() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    // Alone, the bomb's call to itself comes back in place: a cycle.
    let workers = group(&host(&park), dir.path().join("one").as_path(), 1).await;
    let got = elements(call(&workers[0], "probe.bomb", Vec::new()).await);
    assert_eq!(got, Ok(texts(&["text:cycle"])));
    // Two workers call each other's bomb, back and forth. The chain ends
    // where a worker's budget runs out, and no worker holds more.
    let park = Arc::new(Park::default());
    let workers = group(&host(&park), dir.path().join("two").as_path(), 2).await;
    let got = elements(call(&workers[0], "probe.bomb", Vec::new()).await).unwrap();
    assert!(got.contains(&"text:cycle".to_string()), "{got:?}");
    assert!(
        got.iter()
            .any(|k| k == "text:refused" || k == "text:unavailable"),
        "{got:?}"
    );
    let mut refusals = 0;
    for w in &workers {
        let budget = &w.mesh().in_flight.budget;
        assert!(budget.peak() <= crate::budget::BUDGET);
        refusals += budget.refusals();
    }
    assert!(refusals >= 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_queued_call_ends_by_its_deadline() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    let mut waits = Vec::new();
    for i in 0..tasks::TASK_SLOTS {
        waits.push(start(a, "probe.wait", vec![Value::Text(format!("w{i}"))]));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS).await;
    // Every slot is taken: the next call waits in the queue, unstarted,
    // and ends there by its deadline.
    let args = vec![Value::Text("queued".into())];
    let late = call_within(a, "probe.wait", args, Duration::from_millis(200)).await;
    assert_eq!(late.unwrap_err().kind, FailureKind::Timeout);
    let mut waiting = a.mesh().in_flight.waiting.subscribe();
    waiting.wait_for(|&n| n == 0).await.unwrap();
    assert!(!park.parked().contains_key("queued"));
    park.release_all("ok");
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
    assert!(!park.seen.lock().unwrap().dropped.contains("queued"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_refused_call_goes_to_another_worker_when_its_law_allows() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    // `b` is full: every slot runs a wait, and its queue is full too.
    let full = tasks::TASK_SLOTS + tasks::WAITING;
    let mut waits = Vec::new();
    for i in 0..full {
        waits.push(start(b, "probe.wait", vec![Value::Text(format!("b{i}"))]));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS).await;
    let mut waiting = b.mesh().in_flight.waiting.subscribe();
    waiting.wait_for(|&n| n == tasks::WAITING).await.unwrap();
    // `a.ask` calls `wait`, a read-only function, by the key of `b`: `b`
    // refuses it before it starts, and NoXerve sends it to the next
    // worker of the key's order, `a`, where it runs.
    let args = vec![Value::Bytes(to_b), Value::Text("moved".into())];
    let asked = start(a, "probe.ask", args);
    park.until(|s| s.parked.contains_key("moved")).await;
    assert_eq!(park.parked()["moved"], a.id());
    assert!(b.mesh().in_flight.budget.refusals() >= 1);
    park.release("moved", "here");
    let got = elements(asked.await.unwrap()).unwrap();
    assert_eq!(got, [format!("text:{}:here", a.id())]);
    // `hold` is `once`, with no effect key: it goes to one worker and is
    // never sent again, not even after a refusal. `b` refuses it, and the
    // caller hears so.
    let refusals = b.mesh().in_flight.budget.refusals();
    let args = vec![
        Value::Bytes(key_of(&workers, b.id())),
        Value::Text("once".into()),
    ];
    let failed = elements(call(a, "probe.commit", args).await).unwrap_err();
    assert!(failed.contains("refused"), "{failed}");
    assert_eq!(b.mesh().in_flight.budget.refusals(), refusals + 1);
    assert!(!park.parked().contains_key("once"));
    let mut released = 0;
    while released < full {
        park.until(|s| s.parked.values().any(|(_, r)| r.is_some()))
            .await;
        released += park.release_all("ok");
    }
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_nested_call_inherits_the_deadline_and_caller_of_its_own_call() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = workers[0].clone();
    let here = key_of(&workers, a.id());
    // Two calls run at once in the one instance, for two callers, with
    // two deadlines. Each makes a call in place, which waits for the test.
    let run = |who: &'static str, within: Duration| {
        let (a, here) = (a.clone(), here.clone());
        tokio::spawn(async move {
            let args = vec![Value::Bytes(here), Value::Text(who.into())];
            call_as(&a, Some(caller(who)), "probe.relayed", args, within).await
        })
    };
    let ada = run("ada", Duration::from_secs(60));
    let bob = run("bob", Duration::from_secs(2));
    park.until(|s| s.parked.contains_key("ada")).await;
    // Bob's call ends by its deadline, and so does the call it made: its
    // wait is dropped, while ada's waits on.
    assert!(bob.await.unwrap().is_err());
    park.until(|s| s.dropped.contains("bob")).await;
    assert!(park.parked().contains_key("ada"));
    park.release("ada", "go");
    let got = elements(ada.await.unwrap()).unwrap();
    assert_eq!(got, ["text:ada"]);
}
