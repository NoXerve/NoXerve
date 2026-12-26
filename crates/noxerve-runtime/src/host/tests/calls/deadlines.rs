//! Deadlines: a call ends by the deadline of the call it runs for, or a
//! sooner one it states, never later, and so does what it calls. Each
//! test holds the pacers until what it waits for is in place, so that no
//! deadline passes before it.

use super::*;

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
    // drops the wait, which frees its slot. The deadline passes only once
    // `b` waits.
    hold(&workers, true);
    let args = vec![Value::Bytes(to_b), Value::Text("inherited".into())];
    let asking = {
        let a = a.clone();
        tokio::spawn(
            async move { call_within(&a, "probe.ask", args, Duration::from_millis(300)).await },
        )
    };
    park.until(|s| s.parked.contains_key("inherited")).await;
    assert_eq!(park.parked()["inherited"], b.id());
    hold(&workers, false);
    // `a` hears its deadline pass, or the failure of the call it made,
    // whichever ends first.
    ended_by_deadline(asking.await.unwrap(), "Failure::Cancelled");
    park.until(|s| s.dropped.contains("inherited")).await;
    // A callee that answers `timeout` is not tried again: the deadline it
    // passed is that of every attempt.
    assert_eq!(park.parked().len(), 0);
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
    // the one it runs for, and the guest hears `cancelled`. The bound
    // passes only once `b` waits.
    hold(&workers, true);
    let soon = Duration::from_millis(200).as_nanos() as u64;
    let args = vec![
        Value::Bytes(to_b.clone()),
        Value::Text("sooner".into()),
        Value::Int(soon as i64),
    ];
    let sooner = {
        let a = a.clone();
        tokio::spawn(async move { call(&a, "probe.within", args).await })
    };
    park.until(|s| s.parked.contains_key("sooner")).await;
    hold(&workers, false);
    assert_eq!(
        elements(sooner.await.unwrap()),
        Err("cancelled".to_string())
    );
    park.until(|s| s.dropped.contains("sooner")).await;
    // Never later: a bound of an hour does not outlive the call it runs
    // for, which ends soon. `b` drops the wait when that call ends.
    hold(&workers, true);
    let hour = Duration::from_secs(3600).as_nanos() as u64;
    let args = vec![
        Value::Bytes(to_b),
        Value::Text("later".into()),
        Value::Int(hour as i64),
    ];
    let later = {
        let a = a.clone();
        tokio::spawn(async move {
            call_within(&a, "probe.within", args, Duration::from_millis(300)).await
        })
    };
    park.until(|s| s.parked.contains_key("later")).await;
    hold(&workers, false);
    ended_by_deadline(later.await.unwrap(), "cancelled");
    park.until(|s| s.dropped.contains("later")).await;
    assert!(park.parked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_nested_call_has_the_deadline_of_its_call_or_a_sooner_one() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = &workers[0];
    // No tick counts meanwhile, so the deadlines compare as the host
    // gives them.
    hold(&workers, true);
    let ticks = |shorten: Value| async move {
        let got = call_within(a, "probe.nests", vec![shorten], Duration::from_secs(60)).await;
        let got = elements(got).unwrap();
        let tick = |t: &String| -> u64 {
            let t = t.strip_prefix("text:Some(").expect("a deadline");
            t.strip_suffix(')').unwrap().parse().unwrap()
        };
        let [outer, inner] = got.as_slice() else {
            panic!("{got:?}");
        };
        (tick(outer), tick(inner))
    };
    // Without a bound of its own, the nested call has its call's deadline.
    let (outer, inner) = ticks(Value::Null).await;
    assert_eq!(inner, outer);
    // A bound past it does not extend it.
    let hour = Duration::from_secs(3600).as_nanos() as i64;
    let (outer, inner) = ticks(Value::Int(hour)).await;
    assert_eq!(inner, outer);
    // A sooner one ends it sooner.
    let second = Duration::from_secs(1).as_nanos() as i64;
    let (outer, inner) = ticks(Value::Int(second)).await;
    assert!(inner < outer, "{inner} {outer}");
    hold(&workers, false);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_level_one_call_from_level_two_ends_by_the_deadline_of_its_call() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 2).await;
    let (a, b) = (&workers[0], &workers[1]);
    let to_b = key_of(&workers, b.id());
    let empty = noxerve_datatype::Payload::<()>::encode(&Value::List(Vec::new()), Vec::new())
        .unwrap()
        .data;
    // No tick counts meanwhile, so `b` sees the deadline that `a` gave.
    hold(&workers, true);
    let within = Duration::from_secs(3);
    let args = vec![Value::Bytes(to_b), Value::Bytes(empty)];
    let got = call_within(a, "probe.peered", args, within).await.unwrap();
    let Value::Map(m) = got else {
        panic!("a result is a map: {got:?}");
    };
    let Some(Value::Bytes(data)) = m.get("ok") else {
        panic!("{m:?}");
    };
    let reply = noxerve_datatype::Payload::<()> {
        data: data.clone(),
        callables: Vec::new(),
    };
    let Value::Text(deadline) = reply.decode().unwrap() else {
        panic!("a deadline as text");
    };
    let deadline: u64 = (deadline
        .strip_prefix("Some(")
        .and_then(|d| d.strip_suffix(')')))
    .expect("a deadline")
    .parse()
    .unwrap();
    // `peer.call-key` states no bound, which at level 1 is the host's
    // own; at level 2 the call it runs for ends sooner, and so does it.
    let left = deadline - b.mesh().driver.now();
    let ticks = (within.as_millis() / crate::machines::pacer::PACE.as_millis()) as u64;
    assert!(left <= ticks, "{left} ticks left, more than {ticks}");
    hold(&workers, false);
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
    // Bob's deadline passes only once both wait.
    hold(&workers, true);
    let ada = run("ada", Duration::from_secs(60));
    let bob = run("bob", Duration::from_secs(2));
    park.until(|s| s.parked.contains_key("ada") && s.parked.contains_key("bob"))
        .await;
    hold(&workers, false);
    // Bob's call ends by its deadline, and so does the call it made: its
    // wait is dropped, while ada's waits on. Bob hears the deadline pass,
    // or the failure of the call it made, whichever ends first.
    // Either way the call that bob's call made ended by bob's deadline,
    // which it inherited: it states none of its own. Ada's answer below
    // shows that each nested call sees its own call's caller.
    ended_by_deadline(bob.await.unwrap(), "Failure::Cancelled");
    park.until(|s| s.dropped.contains("bob")).await;
    assert!(park.parked().contains_key("ada"));
    park.release("ada", "go");
    let got = elements(ada.await.unwrap()).unwrap();
    assert_eq!(got, ["text:ada"]);
}
