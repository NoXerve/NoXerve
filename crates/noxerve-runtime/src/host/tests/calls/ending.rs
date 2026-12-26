//! What ends a call that runs: its deadline, its caller going away, and
//! the CPU bound for a task that never waits, once its deadline passes or
//! its worker stops.

use super::*;
use crate::worker::Event;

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
    // Its deadline passes only once every slot waits.
    hold(&workers, true);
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
    hold(&workers, false);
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

/// Waits for the fault that says the worker's instance ended, and gives
/// it.
async fn instance_ended(events: &mut tokio::sync::broadcast::Receiver<Event>) -> String {
    loop {
        match events.recv().await.unwrap() {
            Event::Fault(why) if why.contains("instance ended") => return why,
            _ => continue,
        }
    }
}

/// Whether a fault that says the worker's instance ended came so far.
fn ended_yet(events: &mut tokio::sync::broadcast::Receiver<Event>) -> bool {
    use tokio::sync::broadcast::error::TryRecvError;
    loop {
        match events.try_recv() {
            Ok(Event::Fault(why)) if why.contains("instance ended") => return true,
            Ok(_) | Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => return false,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_call_that_never_waits_ends_its_instance_once_its_deadline_passes() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = workers[0].clone();
    let mut events = a.events();
    // `spin` runs on without waiting on the host, so cancelling it cannot
    // end it at a wait. Its deadline passes only once it runs. Its caller
    // hears the deadline pass; some epoch ticks later the instance ends,
    // which ends the task and gives back its slot and its share of the
    // budget.
    hold(&workers, true);
    let spinning = {
        let a = a.clone();
        tokio::spawn(async move {
            let args = vec![Value::Text("s".into())];
            call_within(&a, "probe.spin", args, Duration::from_millis(300)).await
        })
    };
    park.until(|s| s.notes.iter().any(|(_, n)| n == "spin:s"))
        .await;
    // A call comes while `spin` runs, and waits: nothing else runs in the
    // instance meanwhile.
    let mut running = a.mesh().in_flight.running();
    let queued = {
        let a = a.clone();
        tokio::spawn(async move { call(&a, "probe.whoami", vec![Value::Text("q".into())]).await })
    };
    running.wait_for(|&n| n == 2).await.unwrap();
    hold(&workers, false);
    assert_eq!(
        spinning.await.unwrap().unwrap_err().kind,
        FailureKind::Timeout
    );
    // The fault names the function and its deadline, for the program to
    // see what spun.
    let why = instance_ended(&mut events).await;
    assert!(
        why.contains("`probe.spin`")
            && why.contains("its deadline passed (tick ")
            && why.contains("must wait or yield within its deadline"),
        "{why}"
    );
    // A new instance serves in its place, in the same worker: first the
    // call that waited, then the next.
    assert!(queued.await.unwrap().is_ok());
    let notes = park.seen.lock().unwrap().notes.clone();
    assert_eq!(notes, [(a.id(), "spin:s".to_string())]);
    assert_eq!(a.mesh().in_flight.budget.used(), 0);
    let after = call(&a, "probe.whoami", vec![Value::Text("x".into())]).await;
    assert!(after.is_ok(), "{after:?}");
    assert!(a.peers().contains(&a.id()));
}

/// The calls guest's manifest with a hold that the runtime library keeps
/// on one of three workers, each a voter: a hold has an odd number.
fn with_hold() -> String {
    format!("{MANIFEST}\n[holds.lead]\nassign = \"runtime\"\nvoters = 3\n")
}

/// How many times `w`'s guest noted `what`.
fn heard(seen: &Seen, w: WorkerId, what: &str) -> usize {
    seen.notes
        .iter()
        .filter(|(by, n)| *by == w && n == what)
        .count()
}

/// Calls `spin` on `w`, which runs past its deadline, and waits until its
/// instance ends.
async fn stuck(workers: &[Worker], w: &Worker, tag: &str, park: &Park) {
    let mut events = w.events();
    hold(workers, true);
    let spinning = {
        let w = w.clone();
        let args = vec![Value::Text(tag.into())];
        tokio::spawn(async move {
            call_within(&w, "probe.spin", args, Duration::from_millis(300)).await
        })
    };
    let note = format!("spin:{tag}");
    park.until(|s| s.notes.iter().any(|(_, n)| *n == note))
        .await;
    hold(workers, false);
    assert!(spinning.await.unwrap().is_err());
    let why = instance_ended(&mut events).await;
    assert!(why.contains("its deadline passed"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_stuck_call_renews_the_instance_and_the_worker_keeps_its_place() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group_with(&host(&park), dir.path(), 3, &with_hold(), true).await;
    // The hold may pass between workers while the group forms; it settles
    // on the first candidate of its succession, which keeps it.
    let order = crate::replication::hold::succession(
        &crate::placement::GroupSalt::derive(b"org.noxerve.test.calls"),
        &workers[0].view(),
        b"lead",
    );
    let a = workers.iter().find(|w| w.id() == order[0]).unwrap().clone();
    let b = workers.iter().find(|w| w.id() != a.id()).unwrap().clone();
    let lead = a.hold("lead").unwrap();
    let mut changes = lead.watch();
    while lead.held().is_none() {
        let _ = changes.recv().await;
    }
    let token = lead.held().unwrap();
    // Every guest has heard what it holds: `a`'s once more `held` than
    // `lost`, each other's as many of both.
    let others: Vec<WorkerId> = (workers.iter().map(Worker::id))
        .filter(|&w| w != a.id())
        .collect();
    let told =
        |s: &Seen, w: WorkerId| heard(s, w, "held:lead").saturating_sub(heard(s, w, "lost:lead"));
    park.until(|s| told(s, a.id()) == 1 && others.iter().all(|&w| told(s, w) == 0))
        .await;
    // The baseline, checked as taken: news may come between the wait and
    // the snapshot.
    let (held, lost, theirs) = {
        let seen = park.seen.lock().unwrap();
        let theirs: Vec<usize> = others
            .iter()
            .map(|&w| heard(&seen, w, "held:lead"))
            .collect();
        for &w in &others {
            assert_eq!(heard(&seen, w, "held:lead"), heard(&seen, w, "lost:lead"));
        }
        let (held, lost) = (
            heard(&seen, a.id(), "held:lead"),
            heard(&seen, a.id(), "lost:lead"),
        );
        assert_eq!(held, lost + 1);
        (held, lost, theirs)
    };
    // Each stuck call ends the instance, and a new one serves in its
    // place, however many there are: the worker stays in its group, keeps
    // its hold, and tells each new instance once that it holds it.
    for round in 1..=4 {
        stuck(&workers, &a, &format!("s{round}"), &park).await;
        let after = call(&a, "probe.whoami", vec![Value::Text("x".into())]).await;
        assert!(after.is_ok(), "{after:?}");
        park.until(|s| heard(s, a.id(), "held:lead") >= held + round)
            .await;
        let seen = park.seen.lock().unwrap();
        assert_eq!(heard(&seen, a.id(), "held:lead"), held + round);
        assert_eq!(heard(&seen, a.id(), "lost:lead"), lost);
        drop(seen);
        assert_eq!(lead.held(), Some(token));
        assert!(b.peers().contains(&a.id()));
        assert!(a.peers().contains(&b.id()));
    }
    // One more call goes through the last instance, after which no news of
    // the hold is left to come: each instance heard `held` once, and no
    // other worker heard anything more.
    let after = call(&a, "probe.whoami", vec![Value::Text("y".into())]).await;
    assert!(after.is_ok(), "{after:?}");
    let seen = park.seen.lock().unwrap();
    assert_eq!(heard(&seen, a.id(), "held:lead"), held + 4);
    assert_eq!(heard(&seen, a.id(), "lost:lead"), lost);
    let now: Vec<usize> = others
        .iter()
        .map(|&w| heard(&seen, w, "held:lead"))
        .collect();
    assert_eq!(now, theirs);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_caller_that_goes_away_ends_no_instance() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = workers[0].clone();
    let mut events = a.events();
    // `settle` waits, then runs on without waiting. Its caller goes away
    // while it waits: the wait ends, and the task runs on.
    hold(&workers, true);
    let caller = {
        let a = a.clone();
        tokio::spawn(async move {
            let args = vec![Value::Text("g".into())];
            call_within(&a, "probe.settle", args, Duration::from_millis(300)).await
        })
    };
    park.until(|s| s.parked.contains_key("g")).await;
    caller.abort();
    park.until(|s| s.notes.iter().any(|(_, n)| n == "settle:g"))
        .await;
    // A caller that leaves counts no tick: the store sees many more epoch
    // ticks than the bound while the task runs on, counts none of them,
    // and the instance lives on.
    let mut epochs = a.mesh().in_flight.epochs.subscribe();
    let (seen, counted) = *epochs.borrow();
    let past = seen + 5 * u64::from(tasks::TICKS_TO_END);
    let (_, now) = *epochs.wait_for(|&(s, _)| s >= past).await.unwrap();
    assert_eq!(now, counted, "a caller that left counted ticks");
    assert!(
        !ended_yet(&mut events),
        "a caller that left ended the instance"
    );
    // Its own deadline still bounds it.
    hold(&workers, false);
    let why = instance_ended(&mut events).await;
    assert!(
        why.contains("`probe.settle`") && why.contains("its deadline passed"),
        "{why}"
    );
    assert_eq!(a.mesh().in_flight.budget.used(), 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_start_that_never_waits_ends_when_the_worker_is_told_to_stop() {
    let park = Arc::new(Park::default());
    park.spinning.store(true, Ordering::SeqCst);
    let host = host(&park);
    let dir = tempfile::tempdir().unwrap();
    let manifest = Manifest::parse(MANIFEST).unwrap();
    let mut w = spawn_on(&host, dir.path(), &guest(), manifest, None, None)
        .await
        .unwrap();
    // `start` runs on without waiting. Telling the worker to stop cannot
    // end it at a wait; some epoch ticks later its instance ends, and so
    // does `start`.
    let (stop, stopped) = oneshot::channel();
    let mut stopped = Some(stopped);
    let stopping = w.stopping();
    let told = async {
        park.until(|s| s.notes.iter().any(|(_, n)| n == "start-spin"))
            .await;
        // As the worker does: the flag, which the spinning task reads,
        // then the signal, which the serving loop reads once it runs.
        stopping.send_replace(true);
        stop.send(()).unwrap();
    };
    let (started, ()) = tokio::join!(w.start(&mut stopped), told);
    let ended = started.unwrap_err();
    let why = ended.ended().expect("the instance ended");
    assert!(
        why.contains("`lifecycle.start` ran") && why.contains("told to stop"),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the calls guest, named by NOXERVE_CALLS_GUEST"]
async fn a_cancelled_gather_answers_each_call_cancelled_and_sends_no_more() {
    let park = Arc::new(Park::default());
    let dir = tempfile::tempdir().unwrap();
    let workers = group(&host(&park), dir.path(), 1).await;
    let a = workers[0].clone();
    let caller =
        tokio::spawn(
            async move { call(&a, "probe.gathered", vec![Value::Text("g".into())]).await },
        );
    park.until(|s| s.parked.contains_key("g")).await;
    // The caller goes away, which cancels the call where it runs: the
    // gather's call answers `cancelled`, so that `none` still means every
    // call answered, and the gather sends nothing more.
    caller.abort();
    park.until(|s| s.notes.iter().any(|(_, n)| n.starts_with("then:")))
        .await;
    let notes: Vec<String> = (park.seen.lock().unwrap().notes.iter())
        .map(|(_, n)| n.clone())
        .collect();
    assert_eq!(notes, ["next:0:cancelled", "add:cancelled", "then:none"]);
    park.until(|s| s.dropped.contains("g")).await;
}
