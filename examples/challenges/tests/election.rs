//! Leader election: one acting leader through crashes, restarts and
//! partitions, checked at the sink.
#![cfg(unix)]

use noxerve_example_challenges::cluster::{Cluster, eventually};
use noxerve_example_challenges::election::{self, Leader, Sink};
use noxerve_runtime::{LeaseError, Refusal};

const SERVICE: &str = "org.example.challenges.election";

/// Offers job `job` to every live worker; returns the indexes of those
/// that acted on it.
fn offer(c: &Cluster, leaders: &[Option<Leader>], job: u64) -> Vec<usize> {
    c.live()
        .into_iter()
        .filter(|&i| leaders[i].as_ref().and_then(|l| l.act(job)).is_some())
        .collect()
}

/// Offers jobs from `*job` on until worker `who` (any, with `None`) has
/// acted on one; returns the worker that acted.
async fn until_led(
    c: &Cluster,
    leaders: &[Option<Leader>],
    job: &mut u64,
    who: impl Fn(usize) -> bool,
) -> usize {
    let mut by = None;
    eventually("a leader acts", || {
        *job += 1;
        by = offer(c, leaders, *job).into_iter().find(|&i| who(i));
        by.is_some()
    })
    .await;
    by.unwrap()
}

fn start(c: &Cluster, i: usize, sink: &std::sync::Arc<std::sync::Mutex<Sink>>) -> Leader {
    let leader = Leader::new(c.worker(i), sink.clone());
    let l = leader.clone();
    tokio::spawn(async move { l.campaign().await });
    leader
}

#[tokio::test(flavor = "multi_thread")]
async fn one_acting_leader_through_crashes_and_partitions() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| election::declare(b)).await;
    let sink = Sink::shared();
    let mut leaders: Vec<Option<Leader>> = (0..3).map(|i| Some(start(&c, i, &sink))).collect();
    let mut job = 0;

    // Someone leads, and keeps leading while nothing fails.
    let first = until_led(&c, &leaders, &mut job, |_| true).await;
    for _ in 0..20 {
        job += 1;
        assert_eq!(offer(&c, &leaders, job), [first]);
    }

    // The leader crashes: another one leads, under a newer term.
    c.crash(first).await;
    leaders[first] = None;
    let second = until_led(&c, &leaders, &mut job, |i| i != first).await;

    // It comes back with its data: still one leader.
    c.restart(first, true).await;
    leaders[first] = Some(start(&c, first, &sink));
    c.until_views(&[0, 1, 2]).await;
    for _ in 0..20 {
        job += 1;
        assert!(offer(&c, &leaders, job).len() <= 1);
    }

    // The leader is cut off: the majority side elects another, and the
    // cut-off one stops acting before then.
    let current = until_led(&c, &leaders, &mut job, |_| true).await;
    let others: Vec<usize> = (0..3).filter(|&i| i != current).collect();
    c.net.partition(&[&[current], &others]);
    until_led(&c, &leaders, &mut job, |i| i != current).await;
    for _ in 0..20 {
        job += 1;
        let acting = offer(&c, &leaders, job);
        assert!(
            acting.len() <= 1,
            "two leaders acted on job {job}: {acting:?}"
        );
    }
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    until_led(&c, &leaders, &mut job, |_| true).await;

    let sink = sink.lock().unwrap();
    election::check(&sink).unwrap();
    assert!(sink.refused.is_empty(), "{:?}", sink.refused);
    let terms: std::collections::BTreeSet<_> = sink.taken.iter().map(|e| e.token).collect();
    assert!(terms.len() >= 3, "a new term after each fault: {terms:?}");
    assert_ne!(first, second);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_data_directories_nobody_votes() {
    let c = Cluster::start(SERVICE, 3, false, |b, _| election::declare(b)).await;
    let lease = c.worker(0).lease(election::LEASE).unwrap();
    match lease.try_acquire().await {
        Err(LeaseError::Refused(Refusal::Restarting)) | Err(LeaseError::Timeout) => {}
        other => panic!("{other:?}"),
    }
}
