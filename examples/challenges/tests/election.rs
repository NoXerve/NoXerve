//! Leader election: one acting leader through crashes, restarts and
//! partitions, checked at the sink.
#![cfg(unix)]

use noxerve_example_challenges::cluster::{Cluster, eventually};
use noxerve_example_challenges::election::{self, HOLD, Leader, Sink};
use noxerve_runtime::placement::GroupSalt;
use noxerve_runtime::replication::hold::succession;
use noxerve_runtime::{HoldError, Refusal, SinkRefusal};

const SERVICE: &str = "org.example.challenges.election";

/// Attempts that a lone voter must all refuse: enough that a second voter
/// that voted would make one of them a majority.
const ATTEMPTS: usize = 8;

/// Offers job `job` to every live worker; returns the indexes of those
/// whose effect the sink took.
fn offer(c: &Cluster, leaders: &[Option<Leader>], job: u64) -> Vec<usize> {
    c.live()
        .into_iter()
        .filter(|&i| matches!(leaders[i].as_ref().and_then(|l| l.act(job)), Some(Ok(()))))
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

    // The first-ranked worker leads, and keeps leading while nothing
    // fails. A worker that ranks later may lead first, while the
    // first-ranked one has not asked yet (its worker still catches up, say):
    // it hands the hold over at the first-ranked one's ask, under the next
    // epoch, and the sink takes that worker's effects from then on.
    let ids: Vec<_> = (0..3).map(|i| c.worker(i).id()).collect();
    let order = succession(
        &GroupSalt::derive(SERVICE.as_bytes()),
        &c.worker(0).view(),
        HOLD.as_bytes(),
    );
    let ranked_first = ids.iter().position(|&w| w == order[0]).unwrap();
    let first = until_led(&c, &leaders, &mut job, |i| i == ranked_first).await;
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

    // The leader is cut off: once their membership declares it dead, the
    // majority side elects another under a newer epoch. The cut-off one may
    // still believe it leads for a while; the sink refuses its effects.
    let current = until_led(&c, &leaders, &mut job, |_| true).await;
    let others: Vec<usize> = (0..3).filter(|&i| i != current).collect();
    c.net.partition(&[&[current], &others]);
    until_led(&c, &leaders, &mut job, |i| i != current).await;
    for _ in 0..20 {
        job += 1;
        let acting = offer(&c, &leaders, job);
        assert!(
            acting.len() <= 1,
            "the sink took job {job} from two leaders: {acting:?}"
        );
    }
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    until_led(&c, &leaders, &mut job, |_| true).await;

    let sink = sink.lock().unwrap();
    election::check(&sink).unwrap();
    // Whatever the sink refused came from a leader of an older epoch.
    for (effect, refusal) in &sink.refused {
        assert!(
            matches!(refusal, SinkRefusal::Stale { newest } if *newest > effect.token),
            "{effect:?}: {refusal:?}"
        );
    }
    let terms: std::collections::BTreeSet<_> = sink.taken.iter().map(|e| e.token).collect();
    assert!(terms.len() >= 3, "a new term after each fault: {terms:?}");
    assert_ne!(first, second);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_data_directories_nobody_votes() {
    let c = Cluster::start(SERVICE, 3, false, |b, _| election::declare(b)).await;
    let hold = c.worker(0).hold(election::HOLD).unwrap();
    match hold.try_acquire().await {
        Err(HoldError::Refused(Refusal::Recovering)) | Err(HoldError::NoMajority) => {}
        other => panic!("{other:?}"),
    }
}

/// No vote of a voter whose disk is lost, nor of a later start: a voter
/// that lost its state may have voted for an epoch that a round still
/// counts, and remembers none of it. With the holder down too, the one
/// voter left is no majority, and nobody is granted the hold; once the
/// holder's worker is back with its data, a majority grants a newer epoch.
/// A later start of the voter that lost its state, with its data
/// directory, still votes on nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_voter_that_lost_its_disk_votes_on_nothing() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| election::declare(b)).await;
    let hold = |c: &Cluster, i: usize| c.worker(i).hold(HOLD).unwrap();
    let first = hold(&c, 0).acquire().await.unwrap();
    // Every voter keeps the grant before the disk goes.
    eventually("every voter keeps the grant", || {
        (0..3).all(|i| hold(&c, i).holder().is_some_and(|(_, t)| t == first))
    })
    .await;
    c.crash(1).await;
    c.restart(1, false).await;
    c.until_views(&[0, 1, 2]).await;
    // The holder lets go, and its worker goes down: worker 2's voter would
    // grant, but is alone, whether worker 1 still catches up (it waits for
    // worker 0's answer) or not.
    hold(&c, 0).release().await.unwrap();
    c.crash(0).await;
    c.until_views(&[1, 2]).await;
    for _ in 0..ATTEMPTS {
        assert!(
            hold(&c, 2).try_acquire().await.is_err(),
            "a voter that lost its state voted"
        );
    }
    c.restart(0, true).await;
    c.until_views(&[0, 1, 2]).await;
    let mut next = None;
    for _ in 0..100 {
        if let Ok(t) = hold(&c, 2).try_acquire().await {
            next = Some(t);
            break;
        }
    }
    let next = next.expect("a majority grants the hold");
    assert!(next > first, "{next:?} after {first:?}");
    hold(&c, 2).release().await.unwrap();
    // Started again with its data directory, caught up by then, it still
    // votes on nothing: the attempts below would all be granted if it
    // did.
    c.crash(1).await;
    c.restart(1, true).await;
    c.until_views(&[0, 1, 2]).await;
    c.crash(0).await;
    c.until_views(&[1, 2]).await;
    for _ in 0..ATTEMPTS {
        assert!(
            hold(&c, 2).try_acquire().await.is_err(),
            "a voter that lost its state voted after a restart"
        );
    }
}
