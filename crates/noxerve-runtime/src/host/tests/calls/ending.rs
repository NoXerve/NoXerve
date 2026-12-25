//! What ends a call that runs: its deadline, and the CPU bound for a task
//! that never waits, once its call is cancelled or its worker stops.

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
    // The fault says why, for the program to start the worker again.
    let why = loop {
        match events.recv().await.unwrap() {
            Event::Fault(why) if why.contains("instance ended") => break why,
            _ => continue,
        }
    };
    assert!(
        why.contains("`probe.spin` ran") && why.contains("its deadline passed"),
        "{why}"
    );
    let notes = park.seen.lock().unwrap().notes.clone();
    assert_eq!(notes, [(a.id(), "spin:s".to_string())]);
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
