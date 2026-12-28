//! The host holds every call to its law across workers, callables,
//! streams and `start`. A callable runs under the law of the call that
//! made it, `start` included, on whichever worker invokes it, and is gone
//! once its instance ended. A file stream kept from a call that changed
//! something writes nothing in a call that reads, even while that call
//! waits, and `start` reads.
//!
//! The tests run when `NOXERVE_CALLS_GUEST` names the guest.

use super::*;

/// The arguments of `charge`, which the guest's callable calls, as the
/// data of a payload.
fn charge_args() -> Vec<u8> {
    let order = Value::List(vec![Value::Text("closure".into())]);
    noxerve_datatype::Payload::<()>::encode(&order, Vec::new())
        .unwrap()
        .data
}

/// The answer of the `apply` that `lend` called, as text.
fn applied(answer: Result<Value, Failure>) -> String {
    let elements = elements(answer).expect("lend's call answers");
    elements.join(" ")
}

/// Whether `charge` ran for the order `closure`, on any worker.
fn charged(park: &Park) -> bool {
    let seen = park.seen.lock().unwrap();
    seen.notes.iter().any(|(_, n)| n == "charge:closure")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_callable_runs_under_the_law_of_the_call_that_made_it_on_any_worker() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    let lend = |function: &str, target: &str| {
        let args = vec![
            Value::Bytes(to_b.clone()),
            Value::Text(target.into()),
            Value::Bytes(charge_args()),
        ];
        let function = function.to_string();
        async move { call(a, &function, args).await }
    };

    // Made in a call that changes something, and invoked from `b` in a
    // call that reads, it is refused by `a`, its owner, since the
    // invocation says that its caller reads.
    let refused = applied(lend("probe.lend", "probe.apply").await);
    assert!(
        refused.contains("read-only: ") && refused.contains("minted in a call that changes"),
        "{refused}"
    );

    // Made in a call that reads and invoked from a call that reads, it
    // runs as a call that reads, so its call of `charge` is refused.
    let reader = applied(lend("probe.lend-reading", "probe.apply").await);
    assert!(
        reader.contains("read-only: ") && reader.contains("probe.charge"),
        "{reader}"
    );
    assert!(!reader.contains("minted"), "{reader}");

    // Made in a call that reads and invoked from a call that changes
    // something, it still runs as a call that reads.
    let still = applied(lend("probe.lend-reading", "probe.apply-changing").await);
    assert!(
        still.contains("read-only: ") && still.contains("probe.charge"),
        "{still}"
    );

    // Made in `lifecycle.start`, which reads, it runs as a call that
    // reads wherever it is invoked from.
    let started = applied(lend("probe.lend-started", "probe.apply-changing").await);
    assert!(
        started.contains("read-only: ") && started.contains("probe.charge"),
        "{started}"
    );
    assert!(!charged(&park), "a callable that reads charged");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_callable_made_and_invoked_in_calls_that_change_something_changes_something() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 3).await;
    let (a, b, c) = (&workers[0], &workers[1], &workers[2]);
    // `a` lends its callable to `b`, which invokes it, and the callable
    // calls `charge` on `c`. Each of `a` and `b` waits in a call while a
    // worker after it in that chain runs, so the chain comes back to
    // neither.
    let args = vec![
        Value::Bytes(key_of(&workers, b.id())),
        Value::Text("probe.apply-changing".into()),
        Value::Bytes(charge_args()),
        Value::Bytes(key_of(&workers, c.id())),
    ];
    let ran = applied(call(a, "probe.lend-routed", args).await);
    assert!(ran.contains("text:ran"), "{ran}");
    let seen = park.seen.lock().unwrap();
    let on = seen.notes.iter().find(|(_, n)| n == "charge:closure");
    assert_eq!(on.map(|(w, _)| *w), Some(c.id()), "{:?}", seen.notes);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_callable_of_an_instance_that_ended_is_gone_for_a_call_that_reads() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    let starts = |seen: &Seen| {
        let started = seen
            .notes
            .iter()
            .filter(|(_, n)| n.starts_with("start-charge:"));
        started.count()
    };
    park.until(|s| starts(s) == 1).await;
    // Minted in a call that changes something, by the instance that then
    // traps and is made again.
    let mut minted = a
        .call(a.id(), "probe.mint", Vec::new(), Vec::new())
        .await
        .unwrap();
    let handle = minted.callables.remove(0).0;
    assert!(call(a, "probe.trap", Vec::new()).await.is_err());
    park.until(|s| starts(s) == 2).await;
    // A call that reads invokes it. It is gone, and not refused for its
    // law, so the caller learns the true answer.
    let mesh = a.mesh();
    let deadline = mesh.driver.deadline(Duration::from_secs(60));
    let answer = mesh
        .invoke(&handle, Value::Null, Vec::new(), None, deadline, true)
        .await;
    let failure = answer.expect_err("a callable of an instance that ended answers");
    assert_eq!(failure.kind, FailureKind::NotFound, "{failure:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn start_reads() {
    let dir = tempfile::tempdir().unwrap();
    let (_, _, notes) = start_one_that_calls(dir.path()).await;
    let charged: Vec<&String> = notes
        .iter()
        .filter(|n| n.starts_with("start-charge:"))
        .collect();
    assert_eq!(charged.len(), 1, "{notes:?}");
    assert!(
        charged[0].starts_with("start-charge:refused:") && charged[0].contains("read-only: "),
        "{charged:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_kept_stream_writes_only_in_calls_that_change_something() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let manifest = format!("{MANIFEST}\n[storage.data]\nsize-mb = 1\n");
    let workers = group_with(&host(&park), dir.path(), 1, &manifest, false).await;
    let a = workers[0].clone();

    // `keep` opens the file in a call that changes something, writes, and
    // waits. Meanwhile `scribble`, in a call that reads, writes to the
    // same file through what `keep` keeps, and is refused. Then `keep`
    // goes on, and writes again.
    let kept =
        tokio::spawn(async move { call(&a, "probe.keep", vec![Value::Text("kept".into())]).await });
    park.until(|s| s.parked.contains_key("kept")).await;
    let scribbled = call(&workers[0], "probe.scribble", Vec::new())
        .await
        .unwrap();
    let Value::Text(scribbled) = scribbled else {
        panic!("{scribbled:?}")
    };
    assert!(
        scribbled.starts_with("b:") && scribbled != "b:ok" && scribbled != "b:none",
        "{scribbled}"
    );
    park.release("kept", "go");
    let got = kept.await.unwrap().unwrap();
    assert_eq!(
        got,
        Value::Map([("ok".to_string(), Value::Text("ac".into()))].into()),
        "the call that reads wrote nothing, and the one that waited wrote after it"
    );
}
