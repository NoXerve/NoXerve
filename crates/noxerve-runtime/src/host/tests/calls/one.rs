//! Components of platform level 1 still run: a guest written against
//! level 1's WIT with wit-bindgen alone (tests/level-one-guest), as the
//! SDK no longer builds one. Its plain calls answer, its calls by key go
//! through `peer`, a worker alone in its group refuses them in the words
//! the SDK of level 1 reads, an instance that traps is made again and
//! starts again, and a call that never waits on the host still yields.
//!
//! The tests run when `NOXERVE_LEVEL_ONE_WASM` names the guest, which CI
//! builds with the other test components (`.github/testdata.sh`).

use super::*;

/// The guest's manifest: no `min-level`, so level 1.
const MANIFEST: &str = r#"
[service]
id = "org.noxerve.test.calls"
name = "Level one"
version = "0.1.0"
world = "test:one/guest@0.1.0"

[interfaces]
exports = ["test:one/probe@0.1.0"]
imports = []

[laws]
"test:one/probe@0.1.0#echo" = "read-only"
"test:one/probe@0.1.0#relay" = "read-only"
"test:one/probe@0.1.0#trap" = "read-only"
"test:one/probe@0.1.0#spin" = "read-only"
"#;

/// A host whose level-1 guests reach `witness`: `note` goes to `park`'s
/// notes, and `released` reads `released`.
fn host(park: &Arc<Park>, released: &Arc<AtomicBool>) -> Arc<Host> {
    let mut host = crate::host::tests::test_host();
    let mut linker = host
        .user_linker(noxerve_version::ApiLevel::new(1).unwrap())
        .instance("test:one/witness@0.1.0")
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
    let released = released.clone();
    linker
        .func_wrap(
            "released",
            move |_: StoreContextMut<'_, WorkerState>, (): ()| {
                Ok((released.load(Ordering::SeqCst),))
            },
        )
        .unwrap();
    Arc::new(host)
}

/// `n` workers of the level-1 guest in one group.
async fn level_one(
    park: &Arc<Park>,
    released: &Arc<AtomicBool>,
    dir: &Path,
    n: usize,
) -> Vec<Worker> {
    let wasm = crate::testdata::level_one();
    group_of(&host(park, released), dir, n, MANIFEST, wasm, false).await
}

/// How many times worker `w` noted `what`.
fn noted(s: &Seen, w: WorkerId, what: &str) -> usize {
    s.notes
        .iter()
        .filter(|(by, n)| *by == w && n == what)
        .count()
}

/// A result's `ok` text, or its `err` text.
fn outcome(got: Result<Value, Failure>) -> Result<String, String> {
    let Value::Map(m) = got.expect("the guest's function answers") else {
        panic!("a result is a map");
    };
    match (m.get("ok"), m.get("err")) {
        (Some(Value::Text(ok)), None) => Ok(ok.clone()),
        (None, Some(Value::Text(err))) => Err(err.clone()),
        _ => panic!("ok or err: {m:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_one_component_answers_and_calls_by_key() {
    if crate::testdata::skip() {
        return;
    }
    let park = Arc::new(Park::default());
    let released = Arc::new(AtomicBool::new(false));
    let dir = tempfile::tempdir().unwrap();
    let workers = level_one(&park, &released, dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let hi = Value::Text("hi".into());
    assert_eq!(call(a, "probe.echo", vec![hi.clone()]).await.unwrap(), hi);
    // A call by key through level 1's `peer` reaches the worker for the
    // key, which answers.
    let to_b = key_of(&workers, b.id());
    let got = call(a, "probe.relay", vec![Value::Bytes(to_b)]).await;
    assert_eq!(outcome(got), Ok("hi".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_one_call_with_no_other_worker_is_refused_in_the_hosts_words() {
    if crate::testdata::skip() {
        return;
    }
    let park = Arc::new(Park::default());
    let released = Arc::new(AtomicBool::new(false));
    let dir = tempfile::tempdir().unwrap();
    let workers = level_one(&park, &released, dir.path(), 1).await;
    // Alone in its group, the worker has no other worker for the key: the
    // host refuses the call with the words the SDK of level 1 reads, and
    // the guest gives them back as it heard them.
    let got = call(
        &workers[0],
        "probe.relay",
        vec![Value::Bytes(b"ada".to_vec())],
    )
    .await;
    let refused = outcome(got).unwrap_err();
    assert!(
        refused.starts_with(crate::host::NO_OTHER_WORKER),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_level_one_instance_that_traps_is_made_again_and_starts_again() {
    if crate::testdata::skip() {
        return;
    }
    let park = Arc::new(Park::default());
    let released = Arc::new(AtomicBool::new(false));
    let dir = tempfile::tempdir().unwrap();
    let workers = level_one(&park, &released, dir.path(), 1).await;
    let a = &workers[0];
    let me = a.id();
    park.until(|s| noted(s, me, "start") == 1).await;
    // The call that traps fails; the worker makes a new instance in place
    // of the one that ended, and runs its `start` again.
    assert!(call(a, "probe.trap", vec![]).await.is_err());
    park.until(|s| noted(s, me, "start") == 2).await;
    // The new instance answers, and the worker keeps its place.
    let hi = Value::Text("hi".into());
    assert_eq!(call(a, "probe.echo", vec![hi.clone()]).await.unwrap(), hi);
    assert!(a.peers().contains(&me));
    assert_eq!(noted(&park.seen.lock().unwrap(), me, "start"), 2);
}

/// On one thread, a level-1 call that never waits on the host yields at
/// the engine's epochs, as level 1 does: the test runs on the same thread
/// while the call spins, and only it ends the spin.
#[tokio::test(flavor = "current_thread")]
async fn a_level_one_call_that_never_waits_still_yields() {
    if crate::testdata::skip() {
        return;
    }
    let park = Arc::new(Park::default());
    let released = Arc::new(AtomicBool::new(false));
    let dir = tempfile::tempdir().unwrap();
    let workers = level_one(&park, &released, dir.path(), 1).await;
    let a = workers[0].clone();
    let me = a.id();
    let spin = tokio::spawn(async move { call(&a, "probe.spin", vec![]).await });
    park.until(|s| noted(s, me, "spinning") == 1).await;
    released.store(true, Ordering::SeqCst);
    let turns = spin.await.unwrap();
    assert!(turns.is_ok(), "{turns:?}");
}
