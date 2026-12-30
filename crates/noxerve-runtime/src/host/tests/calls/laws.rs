//! The host holds every call to its law across workers, callables,
//! streams and `start`. A callable runs under the law of the call that
//! made it, `start` included, on whichever worker invokes it, and one that
//! calls back into the worker that invoked it runs while that worker
//! waits. An invocation is a step of the chain of calls in place, which is
//! refused when it comes back to its path or goes too deep. A file stream
//! kept from a call that changed something writes nothing in a call that
//! reads, even while that call waits, and `start` reads.
//!
//! The tests run when `NOXERVE_CALLS_GUEST` names the guest.

use super::*;

/// The answer of the `apply` that `lend` called, as text.
fn applied(answer: Result<Value, Failure>) -> String {
    let elements = elements(answer).expect("lend's call answers");
    elements.join(" ")
}

/// Whether `charge` ran for the order `closure`, on any worker.
fn charged(park: &Park) -> bool {
    noted(&park.seen.lock().unwrap(), "charge:closure")
}

/// Whether the guest noted `note`, on any worker.
fn noted(seen: &Seen, note: &str) -> bool {
    seen.notes.iter().any(|(_, n)| n == note)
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
            Value::Text("closure".into()),
        ];
        let function = function.to_string();
        async move { call(a, &function, args).await }
    };

    // Made in a call that changes something, and invoked from `b` in a
    // call that reads, it is refused by `b` itself, on the law its id
    // carries, before the invocation goes to `a`. So the refusal is
    // `read-only`, where `a`'s would have come over the wire as `invalid`.
    let refused = applied(lend("probe.lend", "probe.apply").await);
    assert!(
        refused.contains("ReadOnly(") && refused.contains("minted in a call that changes"),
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

    // Made in `lifecycle.start`, which reads, and invoked from a call that
    // changes something, it still runs as a call that reads. A function
    // that reads cannot call one that changes, so `start` is where a call
    // that changes something gets one.
    let started = applied(lend("probe.lend-started", "probe.apply-changing").await);
    assert!(
        started.contains("read-only: ") && started.contains("probe.charge"),
        "{started}"
    );
    assert!(!charged(&park), "a callable that reads charged");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_callable_that_calls_back_into_its_invoker_runs_while_its_invoker_waits() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    for (target, case) in [
        (key_of(&workers, b.id()), "b"),
        (key_of(&workers, a.id()), "a"),
    ] {
        // `a` lends its callable to `target`'s `apply-changing`, and waits.
        // That invokes the callable, which runs on `a` while `a`'s call
        // still waits, and calls `charge` on `b`, which waits on the
        // invocation in the first case. Each wait gives up its worker, so
        // the chain comes back into both. That it ends with its answer is
        // the proof, as a wait that held its worker ends only at its
        // deadline, without the answer. When the target is `a` itself, its
        // own callable runs there as another task.
        let args = vec![
            Value::Bytes(target),
            Value::Text("probe.apply-changing".into()),
            Value::Text(format!("closure-{case}")),
            Value::Bytes(to_b.clone()),
        ];
        let waiting = format!("apply:waiting:closure-{case}");
        let answered = format!("apply:answered:closure-{case}");
        // No deadline passes until `apply-changing` waits on the
        // invocation, or until the call answers first, so whether the
        // invocation began is settled before any wait can end late.
        hold(&workers, true);
        let mut lent = {
            let a = a.clone();
            tokio::spawn(async move { call(&a, "probe.lend-routed", args).await })
        };
        let early = tokio::select! {
            got = &mut lent => Some(got.unwrap()),
            () = park.until(|s| noted(s, &waiting)) => None,
        };
        hold(&workers, false);
        // An invocation that began is waited for to its end, which its
        // note shows, as well as the call. A wait that holds its worker
        // ends only at the invocation's own deadline, which may come after
        // the call's, and a test that failed before then would leave the
        // runtime waiting at its end for the thread that still waits,
        // with no tick left to end it.
        let got = match early {
            Some(got) => got,
            None => {
                let got = lent.await.unwrap();
                park.until(|s| noted(s, &answered)).await;
                got
            }
        };
        let ran = applied(got);
        assert!(ran.contains("text:ran"), "{case}: {ran}");
        // `charge` ran on `b` while `apply-changing` waited on the
        // callable, which the order of the notes shows.
        let seen = park.seen.lock().unwrap();
        let at = |note: String| {
            let found = seen.notes.iter().position(|(_, n)| *n == note);
            found.unwrap_or_else(|| panic!("{case}: no {note} in {:?}", seen.notes))
        };
        let waiting = at(format!("apply:waiting:closure-{case}"));
        let charged = at(format!("charge:closure-{case}"));
        let answered = at(format!("apply:answered:closure-{case}"));
        assert!(
            waiting < charged && charged < answered,
            "{case}: {:?}",
            seen.notes
        );
        assert_eq!(seen.notes[charged].0, b.id(), "{case}: {:?}", seen.notes);
    }
}

/// The text a guest function of a `result<string, string>` gives.
fn text_answer(answer: Result<Value, Failure>) -> Result<String, String> {
    let Value::Map(m) = answer.expect("the guest's function answers") else {
        panic!("a result is a map");
    };
    match (m.get("ok"), m.get("err")) {
        (Some(Value::Text(t)), None) => Ok(t.clone()),
        (None, Some(Value::Text(e))) => Err(e.clone()),
        other => panic!("not a result of text: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn an_invocation_that_comes_back_to_its_chain_is_a_cycle() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let a = &workers[0];
    // `recur` invokes its own callable, which calls `recur` in place
    // again. An invocation is a step of the chain of calls in place, so
    // that call comes back to a function on its path, and is refused.
    let args = vec![Value::Bytes(key_of(&workers, a.id()))];
    let refused = text_answer(call(a, "probe.recur", args).await).unwrap_err();
    assert_eq!(
        cycle(&refused),
        [
            "probe.recur".to_string(),
            invoked(RECUR),
            "probe.recur".to_string()
        ],
        "{refused}"
    );
    // `reinvoke` invokes its own callable, which invokes itself again in
    // place, so the step that comes back is the invocation.
    let refused = text_answer(call(a, "probe.reinvoke", Vec::new()).await).unwrap_err();
    assert_eq!(
        cycle(&refused),
        ["probe.reinvoke".to_string(), invoked(AGAIN), invoked(AGAIN)],
        "{refused}"
    );
}

/// The ids the calls guest gives its callables for `recur` and
/// `reinvoke`.
const RECUR: u64 = 3;
const AGAIN: u64 = 4;

/// The path of a `cycle` failure as the calls guest writes it, with each
/// invocation's id put back to the one the guest chose, as the host adds
/// the instance's generation to it.
fn cycle(refused: &str) -> Vec<String> {
    let list = match (refused.find("Cycle(["), refused.rfind(']')) {
        (Some(at), Some(end)) => &refused[at + "Cycle([".len()..end],
        _ => panic!("not a cycle: {refused}"),
    };
    list.split(", ")
        .map(|step| {
            let step = step.trim_matches('"');
            match step.strip_prefix("callables.invoke:") {
                Some(id) => {
                    let id: u64 = id.parse().unwrap();
                    invoked(id & ((1 << crate::host::renew::LOCAL_BITS) - 1))
                }
                None => step.to_string(),
            }
        })
        .collect()
}

/// The step of a path that an invocation of the guest's callable `id` is.
fn invoked(id: u64) -> String {
    crate::host::tasks::invocation(id)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_chain_through_invocations_deeper_than_its_bound_is_refused() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let a = &workers[0];
    // `deepen` and the invocations of its callables are steps of one chain
    // in place: `deepen` itself, then one invocation for each step from 0
    // to `hops`. Fifteen of them make a chain of 16, the bound.
    let deepest = text_answer(call(a, "probe.deepen", vec![Value::Int(14)]).await);
    assert_eq!(deepest.as_deref(), Ok("text:bottom"), "{deepest:?}");
    // The step past the bound is refused before it runs. The callables
    // before it ran, and pass the refusal up, so `deepen` hears an outcome
    // not known.
    let refused = text_answer(call(a, "probe.deepen", vec![Value::Int(15)]).await).unwrap_err();
    assert!(
        refused.contains("Unavailable")
            && refused.contains("passed up a refusal")
            && refused.contains("at most 16 deep"),
        "{refused}"
    );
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
        charged[0].starts_with("start-charge:read-only:") && charged[0].contains("read-only: "),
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

/// A call with an effect key that its worker refuses at its limit leaves
/// the key unclaimed, since the worker admits a call before it claims the
/// key. Once there is room, the same call runs, once, and a copy of it
/// replays its answer.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_call_refused_at_its_limit_leaves_its_key_unclaimed() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    // `a` is full. Every slot runs a wait, and its queue is full too.
    let full = tasks::TASK_SLOTS + tasks::WAITING;
    let mut waits = Vec::new();
    for i in 0..full {
        waits.push(start(a, "probe.wait", vec![Value::Text(format!("a{i}"))]));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS).await;
    let mut waiting = a.mesh().in_flight.waiting.subscribe();
    waiting.wait_for(|&n| n == tasks::WAITING).await.unwrap();
    let order = || vec![Value::Text("k1".into())];
    let refused = call(a, "probe.charge", order()).await.unwrap_err();
    assert_eq!(refused.kind, FailureKind::Refused, "{refused}");
    let mut released = 0;
    while released < full {
        park.until(|s| s.parked.values().any(|(_, r)| r.is_some()))
            .await;
        released += park.release_all("ok");
    }
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
    let charged = call(a, "probe.charge", order()).await;
    assert!(charged.is_ok(), "{charged:?}");
    assert_eq!(call(a, "probe.charge", order()).await, charged);
    let notes = park.seen.lock().unwrap().notes.clone();
    assert_eq!(notes, [(a.id(), "charge:k1".to_string())]);
}
