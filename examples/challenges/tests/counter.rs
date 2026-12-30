//! The two counters: the merge counter loses no increment and keeps
//! counting on both sides of a partition; the linearizable counter never
//! goes back and counts each increment that succeeded.
#![cfg(unix)]

use std::sync::Arc;

use noxerve_example_challenges::cluster::{Cluster, on_news};
use noxerve_example_challenges::counter::{self, CasCounter, MergeCounter, Outcome};

const SERVICE: &str = "org.example.challenges.counter";

/// Waits until every counter reads `total`, each looking again when a
/// count reaches its worker.
async fn until_total(what: &str, counters: &[Option<MergeCounter>], total: i64) {
    for (i, m) in counters.iter().enumerate() {
        let m = m.as_ref().expect("a counter");
        on_news(&format!("worker {i} {what}"), &m.news, || m.read() == total).await;
    }
}

async fn bump(counters: &[Option<MergeCounter>], i: usize, n: usize) {
    let c = counters[i].as_ref().unwrap();
    for _ in 0..n {
        c.increment().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_merge_counter_counts_on_both_sides_of_a_partition() {
    let mut c = Cluster::start(SERVICE, 3, false, |b, _| counter::declare(b)).await;
    let mut counters: Vec<Option<MergeCounter>> = (0..3)
        .map(|i| Some(MergeCounter::new(c.worker(i), 1).unwrap()))
        .collect();
    let mut total = 0i64;
    for i in 0..3 {
        bump(&counters, i, 10).await;
        total += 10;
    }
    until_total("reads 30", &counters, total).await;

    // Both sides keep counting while they cannot reach each other; each
    // reads at least its own side's count.
    c.net.partition(&[&[0], &[1, 2]]);
    bump(&counters, 0, 7).await;
    bump(&counters, 1, 5).await;
    bump(&counters, 2, 5).await;
    total += 17;
    assert!(counters[0].as_ref().unwrap().read() >= 37);
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    until_total("reads the total", &counters, total).await;

    // A worker restarts without its data: it counts under a new life, and
    // the old life's count, kept by the others, still adds up.
    c.crash(1).await;
    counters[1] = None;
    c.restart(1, false).await;
    counters[1] = Some(MergeCounter::new(c.worker(1), 2).unwrap());
    bump(&counters, 1, 3).await;
    total += 3;
    c.until_views(&[0, 1, 2]).await;
    until_total("reads the total after the restart", &counters, total).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_linearizable_counter_counts_what_succeeded() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| counter::declare(b)).await;
    let counters: Vec<Arc<CasCounter>> = (0..3)
        .map(|i| Arc::new(CasCounter::new(c.worker(i)).unwrap()))
        .collect();
    let run = |n: usize| {
        let tasks: Vec<_> = counters
            .iter()
            .cloned()
            .map(|counter| {
                tokio::spawn(async move {
                    let mut outcomes = Vec::new();
                    for _ in 0..n {
                        outcomes.push(counter.increment().await);
                    }
                    outcomes
                })
            })
            .collect();
        async move {
            let mut all = Vec::new();
            for t in tasks {
                all.extend(t.await.unwrap());
            }
            all
        }
    };
    // Three workers increment at once, while links drop.
    let racing = run(10);
    c.net.sever();
    let mut outcomes = racing.await;
    // One crashes and comes back with its data; the others go on.
    c.crash(2).await;
    c.restart(2, true).await;
    c.until_views(&[0, 1, 2]).await;
    let fresh = Arc::new(CasCounter::new(c.worker(2)).unwrap());
    for _ in 0..5 {
        outcomes.push(fresh.increment().await);
    }

    let done: Vec<i64> = outcomes
        .iter()
        .filter_map(|o| match o {
            Ok(Outcome::Done(from)) => Some(*from),
            _ => None,
        })
        .collect();
    let unknown = outcomes.len() - done.len();
    // Each success moved the counter from a value no other success did.
    let mut froms = done.clone();
    froms.sort_unstable();
    froms.dedup();
    assert_eq!(froms.len(), done.len(), "two increments from one value");
    let value = counters[0].read().await.unwrap();
    assert!(
        value >= done.len() as i64 && value <= (done.len() + unknown) as i64,
        "value {value}, {} done, {unknown} unknown",
        done.len()
    );
    // Without contention, every increment is decided.
    let calm = &outcomes[outcomes.len() - 5..];
    assert!(
        calm.iter().all(|o| matches!(o, Ok(Outcome::Done(_)))),
        "{calm:?}"
    );
}

/// A program restarts a worker and keeps a handle on the start that has
/// left. The handle is used, and from then on worker 0 can reach nobody
/// but whoever that opened a link. The worker's new start increments with
/// worker 1; worker 0 must not read less from its own replica and that of
/// the start that has left.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_has_left_answers_no_read() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| counter::declare(b)).await;
    let reader = CasCounter::new(c.worker(0)).unwrap();
    let mut done = 0;
    for _ in 0..3 {
        assert!(matches!(reader.increment().await, Ok(Outcome::Done(_))));
        done += 1;
    }

    let left = c.worker(2).clone();
    c.stop(2).await;
    let both = [c.id(0), c.id(1)];
    eventually("worker 2 left", || {
        c.worker(0).peers().iter().all(|w| both.contains(w))
    })
    .await;
    let _ = left.call(c.id(0), "none", vec![], vec![]).await;
    c.net.refuse(0, 2);
    c.net.refuse(0, 1);
    c.net.sever_between(0, 1);

    c.restart(2, true).await;
    let fresh = CasCounter::new(c.worker(2)).unwrap();
    for _ in 0..5 {
        let outcome = fresh.increment().await;
        assert!(matches!(outcome, Ok(Outcome::Done(_))), "{outcome:?}");
        done += 1;
    }
    if let Ok(value) = reader.read().await {
        assert_eq!(value, done, "a read missed increments that succeeded");
    }
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    assert_eq!(reader.read().await.unwrap(), done);
}
