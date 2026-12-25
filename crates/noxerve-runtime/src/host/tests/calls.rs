//! The `call` interface, with a guest whose exports are async and call
//! each other through NoXerve (tests/calls-guest). The guest waits on the
//! test through the `park` import, which only these tests link: a wait
//! ends when the test releases its tag, never by time.
//!
//! The tests run when `NOXERVE_CALLS_GUEST` names the guest component,
//! which CI builds: `cargo test -p noxerve-runtime --lib calls -- --ignored`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use tokio::sync::{Notify, oneshot};
use wasmtime::StoreContextMut;
use wasmtime::component::Accessor;

use super::*;
use crate::worker::{Wasm, Worker};

/// The guest's manifest: its laws, as its WIT states them.
const MANIFEST: &str = r#"
[service]
id = "org.noxerve.test.calls"
name = "Calls"
version = "0.1.0"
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
        .user_linker()
        .instance("test:calls/park@0.1.0")
        .unwrap();
    let waits = park.clone();
    linker
        .func_wrap_concurrent(
            "park",
            move |accessor: &Accessor<WorkerState>, (tag,): (String,)| {
                let me = accessor.with(|mut s| s.get().me);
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
                    let with = released.await.unwrap_or_default();
                    parked.release();
                    Ok((with,))
                })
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
    let tags = Value::List(vec![Value::Text("t1".into()), Value::Text("t2".into())]);
    let first = tokio::spawn(async move { call(&a, "probe.first", vec![tags]).await });
    park.until(|s| s.parked.len() == 2).await;
    let at = park.parked()["t1"];
    park.release("t1", "one");
    let got = elements(first.await.unwrap()).unwrap();
    assert_eq!(got, [format!("text:{at}:one")]);
    // The gather no longer waits for the other call. NoXerve cannot stop
    // a task that runs, so the call runs on, where it went, to its end.
    assert_eq!(park.parked().into_keys().collect::<Vec<_>>(), ["t2"]);
    park.release("t2", "two");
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
    assert_eq!(a.mesh().refusals(), 0);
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
    assert!(refused.message.starts_with(tasks::REFUSED), "{refused}");
    assert_eq!(a.mesh().refusals(), 1);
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
    assert_eq!(a.mesh().refusals(), 1);
}
