//! What a worker gives a call it admits, and when it takes it back. A
//! call holds a slot, a permit and its staged arguments only while it may
//! run. A copy of a call with an effect key that waits for another run
//! holds none of them, so many copies refuse no other caller. A call
//! admitted and never started leaves the sessions it would take with
//! their client. And once a send of a call went out and gave no answer,
//! a refusal after it is not the call's answer, which is not known.
//!
//! The tests run when `NOXERVE_CALLS_GUEST` names the guest.

use noxerve_net::PeerKey;

use super::*;
use crate::serve::Told;

/// Many copies of a call with an effect key wait for its one long run,
/// more than the worker has slots and room in its queue. None holds a
/// slot while it waits, so another caller is not refused, and when the
/// run ends every copy answers with its outcome. The function ran once.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn copies_that_wait_for_a_run_hold_no_slot() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    let book = || vec![Value::Text("k".into()), Value::Text("long".into())];
    let first = start(a, "probe.book", book());
    park.until(|s| s.parked.contains_key("long")).await;
    // Each copy is a root of its own, and waits once it is admitted.
    let copies = tasks::TASK_SLOTS + tasks::WAITING + 1;
    let mut waiting = Vec::new();
    for n in 1..=copies {
        let waits = a.mesh().effects.waits.notified();
        tokio::pin!(waits);
        waits.as_mut().enable();
        waiting.push(start(a, "probe.book", book()));
        waits.await;
        assert_eq!(a.mesh().effects.copies(), n);
    }
    let other = call(a, "probe.whoami", vec![Value::Text("other".into())]).await;
    assert_eq!(other, Ok(Value::Text(format!("{}:other", a.id()))));
    park.release("long", "");
    let booked = first.await.unwrap();
    assert_eq!(booked, Ok(Value::Text("booked k".into())));
    for copy in waiting {
        assert_eq!(copy.await.unwrap(), booked);
    }
    assert_eq!(a.mesh().effects.copies(), 0);
    let notes = park.seen.lock().unwrap().notes.clone();
    let id = a.id();
    let ran = [(id, "book:start:k".to_string()), (id, "book:k".to_string())];
    assert_eq!(notes, ran);
}

/// A call that takes a client's session, admitted and dropped before it
/// starts, leaves the session with the client's connection, where a later
/// call takes it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_session_stays_with_its_client_when_the_call_that_takes_it_never_starts() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let host = host(&park);
    let mut w = super::super::spawn_on(&host, dir.path(), &guest(), manifest, None, None)
        .await
        .unwrap();
    w.start(&mut None).await.unwrap().unwrap();
    let client = 7;
    let ada = [Value::Text("ada".into())];
    let opened = w.call_for("probe.[constructor]ticket", &ada, client, None);
    let opened = opened.await.unwrap().expect("it ran");
    let Value::Text(session) = opened.value else {
        panic!("a session: {:?}", opened.value);
    };
    let punch = [Value::Text(session.clone())];
    // Admitted, and dropped before it starts.
    let (admitted, was_admitted) = oneshot::channel();
    let (go, told) = oneshot::channel::<()>();
    drop(go);
    let told = Some(Told { admitted, go: told });
    let unstarted = w.call_for("probe.punch", &punch, client, told).await;
    assert!(matches!(unstarted, Ok(None)), "{unstarted:?}");
    assert!(was_admitted.await.is_ok());
    // The session is still the client's, and a call takes it.
    let punched = w.call_for("probe.punch", &punch, client, None).await;
    let punched = punched.unwrap().expect("it ran");
    assert_eq!(punched.value, Value::Text("ada".into()));
    let gone = w.call_for("probe.punch", &punch, client, None).await;
    assert!(matches!(gone, Err(HostError::Types { .. })), "{gone:?}");
    w.stop().await.unwrap();
}

/// Starts a worker of the guest with `key`, the `n`th in `dir`, which
/// joins through `join`.
async fn keyed(host: &Arc<Host>, dir: &Path, n: usize, key: PeerKey, join: &[Worker]) -> Worker {
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let root = dir.join(format!("w{n}"));
    std::fs::create_dir_all(&root).unwrap();
    let w = Wasm::new(host.clone(), &guest(), manifest, "calls", &root).unwrap();
    let mut b = Worker::builder("org.noxerve.test.calls")
        .admit_any()
        .key(key)
        .wasm(w);
    if let Some(first) = join.first() {
        b = b.join(first.addrs()[0].clone());
    }
    b.start().await.unwrap()
}

/// A call with an effect key that goes to worker `c` through a relay, as
/// `a` has no direct link to it. `c` runs it, and its answer is lost as
/// the relayed link ends, so `a` sends it again through the next relay.
/// `c` is full by then, and refuses it. Its first send ran, so the call's
/// outcome is not known, and it fails with `unavailable`, never `refused`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_refusal_after_a_relay_ended_under_the_call_is_unknown() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let host = host(&park);
    let [ka, kc, k1, k2] = std::array::from_fn(|_| PeerKey::generate().unwrap());
    crate::mesh::relay::forbid_direct(ka.peer_id(), kc.peer_id());
    let a = keyed(&host, dir.path(), 0, ka, &[]).await;
    let r1 = keyed(&host, dir.path(), 1, k1, std::slice::from_ref(&a)).await;
    let r2 = keyed(&host, dir.path(), 2, k2, std::slice::from_ref(&a)).await;
    let c = keyed(&host, dir.path(), 3, kc, std::slice::from_ref(&r1)).await;
    for w in [&r1, &r2, &a, &c] {
        let mut events = w.events();
        w.view_complete().await;
        while w.peers().len() < 4 {
            let _ = events.recv().await;
        }
    }
    // `a` reaches `c` through a relay, once its links machine has had a
    // round that lists one.
    let mut rounds = a.mesh().rounds();
    while a.mesh().relay_order(c.id()).is_empty() {
        rounds.changed().await.expect("the worker left");
    }
    let link = a
        .mesh()
        .relay_to(c.id())
        .await
        .expect("a relayed link to c");
    assert!(link.relayed && link.via.is_some(), "a relayed link");
    let pooled = a.mesh().pooled_link(c.id());
    assert!(
        pooled.is_some_and(|l| Arc::ptr_eq(&l, &link)),
        "the link pooled"
    );
    // `c` runs the call.
    let booked = {
        let (a, to) = (a.clone(), c.id());
        let args = vec![Value::Text("k".into()), Value::Text("first".into())];
        tokio::spawn(async move { a.call(to, "probe.book", args, Vec::new()).await })
    };
    park.until(|s| s.parked.contains_key("first")).await;
    // `c` is full, as every other slot runs a wait and its queue is full.
    let mut waits = Vec::new();
    for i in 1..tasks::TASK_SLOTS + tasks::WAITING {
        waits.push(start(&c, "probe.wait", vec![Value::Text(format!("c{i}"))]));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS).await;
    let mut queued = c.mesh().in_flight.waiting.subscribe();
    queued.wait_for(|&n| n == tasks::WAITING).await.unwrap();
    // The run ends, and its answer waits to be lost. A queued wait takes
    // its slot, and one more fills the queue again.
    let (waits_lost, lose) = crate::mesh::post::lose_next_answer(a.id());
    park.release("first", "");
    waits_lost.notified().await;
    queued.wait_for(|&n| n < tasks::WAITING).await.unwrap();
    waits.push(start(&c, "probe.wait", vec![Value::Text("more".into())]));
    queued.wait_for(|&n| n == tasks::WAITING).await.unwrap();
    let refusals = c.mesh().in_flight.budget.refusals();
    // The relayed link ends without the answer, as when its relay fails.
    lose.notify_one();
    let got = booked.await.unwrap().map(|r| r.value);
    let failed = got.expect_err("the call fails");
    assert_eq!(failed.kind, FailureKind::Unavailable, "{failed}");
    assert!(c.mesh().in_flight.budget.refusals() > refusals);
    let mut released = 0;
    while released < tasks::TASK_SLOTS + tasks::WAITING {
        park.until(|s| s.parked.values().any(|(_, r)| r.is_some()))
            .await;
        released += park.release_all("ok");
    }
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
    let notes = park.seen.lock().unwrap().notes.clone();
    let books = notes.iter().filter(|(_, n)| n == "book:k").count();
    assert_eq!(books, 1, "{notes:?}");
}

/// A call by key that goes to `b` first, and may run on `a`, its caller,
/// too. `b` runs it, and the link to `b` ends under the call, so its
/// outcome is not known. `a`, at its limit, refuses the next attempt, and
/// the call fails with `unavailable`, never `refused`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_routed_call_refused_after_an_unknown_attempt_is_unknown() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let key = key_of(&workers, b.id());
    let routed = {
        let a = a.clone();
        let args = vec![Value::Text("first".into())];
        tokio::spawn(async move { a.call_key(&key, "probe.wait", args, Vec::new()).await })
    };
    park.until(|s| s.parked.get("first").is_some_and(|(at, _)| *at == b.id()))
        .await;
    // `a` is full, as every slot runs a wait and its queue is full too.
    let mut waits = Vec::new();
    for i in 0..tasks::TASK_SLOTS + tasks::WAITING {
        waits.push(start(a, "probe.wait", vec![Value::Text(format!("a{i}"))]));
    }
    park.until(|s| s.parked.len() == tasks::TASK_SLOTS + 1)
        .await;
    let mut queued = a.mesh().in_flight.waiting.subscribe();
    queued.wait_for(|&n| n == tasks::WAITING).await.unwrap();
    let refusals = a.mesh().in_flight.budget.refusals();
    a.mesh().abort_pooled(b.id());
    let failed = routed.await.unwrap().map(|r| r.value).unwrap_err();
    assert_eq!(failed.kind, FailureKind::Unavailable, "{failed}");
    assert_eq!(a.mesh().in_flight.budget.refusals(), refusals + 1);
    // The waits of `a`, and the first attempt's at `b`.
    let mut released = 0;
    while released < tasks::TASK_SLOTS + tasks::WAITING + 1 {
        park.until(|s| s.parked.values().any(|(_, r)| r.is_some()))
            .await;
        released += park.release_all("ok");
    }
    for got in waits {
        assert!(got.await.unwrap().is_ok());
    }
}
