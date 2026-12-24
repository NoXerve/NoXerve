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
                    parked.released = true;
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
    let mut expected: Vec<String> = workers[1..]
        .iter()
        .map(|w| format!("text:{}:hi", w.id()))
        .collect();
    expected.sort();
    assert_eq!(got, Ok(expected));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_gather_answers_with_the_first_and_leaves_the_rest() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let a = workers[0].clone();
    let tags = Value::List(vec![Value::Text("t1".into()), Value::Text("t2".into())]);
    let first = tokio::spawn(async move { call(&a, "probe.first", vec![tags]).await });
    park.until(|s| s.parked.len() == 2).await;
    park.release("t1", "one");
    let got = elements(first.await.unwrap()).unwrap();
    let b = workers[1].id();
    assert_eq!(got, [format!("text:{b}:one")]);
    // The other wait is not waited for any more; it still runs on the
    // worker it went to, until it ends.
    assert_eq!(park.parked().into_keys().collect::<Vec<_>>(), ["t2"]);
    park.release("t2", "two");
    park.until(|s| s.parked.is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_failure_ends_a_gather_while_its_other_calls_wait() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let a = workers[0].clone();
    let tags = Value::List(vec![Value::Text("slow".into())]);
    // The wait is never released: the failure ends the gather all the same.
    let failed = elements(call(&a, "probe.failfast", vec![tags]).await).unwrap_err();
    assert!(failed.contains("failed on purpose"), "{failed}");
}
