//! Leader election: one acting leader through crashes, restarts and
//! partitions, checked at the sink.
#![cfg(unix)]

use noxerve_example_challenges::cluster::{Cluster, say};
use noxerve_example_challenges::election::{self, Leader, Sink};
use noxerve_runtime::{HoldError, Refusal, SinkRefusal};
use tokio::sync::broadcast::error::RecvError;

const SERVICE: &str = "org.example.challenges.election";

/// Offers job `job` to every live worker; returns the indexes of those
/// whose effect the sink took.
fn offer(c: &Cluster, leaders: &[Option<Leader>], job: u64) -> Vec<usize> {
    c.live()
        .into_iter()
        .filter(|&i| matches!(leaders[i].as_ref().and_then(|l| l.act(job)), Some(Ok(()))))
        .collect()
}

/// Offers jobs from `*job` on until a worker that `who` takes has acted on
/// one; returns that worker. It offers one job, then another each time the
/// hold changes on a worker that is up: a worker acts once it holds the
/// hold, and the sink takes its effect once its epoch is the newest.
async fn until_led(
    c: &Cluster,
    leaders: &[Option<Leader>],
    job: &mut u64,
    who: impl Fn(usize) -> bool,
) -> usize {
    let (tx, mut news) = tokio::sync::mpsc::unbounded_channel();
    let watches: Vec<_> = (c.live().into_iter())
        .filter_map(|i| Some((i, leaders[i].as_ref()?.hold().watch())))
        .map(|(i, mut events)| {
            let tx = tx.clone();
            tokio::spawn(async move {
                loop {
                    let event = match events.recv().await {
                        Ok(e) => format!("{e:?}"),
                        Err(RecvError::Lagged(n)) => format!("{n} events missed"),
                        Err(RecvError::Closed) => return,
                    };
                    if tx.send((i, event)).is_err() {
                        return;
                    }
                }
            })
        })
        .collect();
    let by = loop {
        *job += 1;
        let acting = offer(c, leaders, *job);
        if let Some(i) = acting.iter().copied().find(|&i| who(i)) {
            break i;
        }
        say(format_args!(
            "job {job}: the sink took it from {acting:?}; waits for news of the hold"
        ));
        let (i, event) = news.recv().await.expect("a watch runs");
        say(format_args!("worker {i}: {event}"));
    };
    for w in watches {
        w.abort();
    }
    say(format_args!("worker {by} leads, at job {job}"));
    by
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

    // The leader is cut off: once their membership declares it dead, the
    // majority side elects another under a newer epoch. The cut-off one may
    // still believe it leads for a while; the sink refuses its effects.
    let current = until_led(&c, &leaders, &mut job, |_| true).await;
    let others: Vec<usize> = (0..3).filter(|&i| i != current).collect();
    say(format_args!("worker {current} is cut off from {others:?}"));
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
    say("the partition heals");
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    until_led(&c, &leaders, &mut job, |_| true).await;

    let sink = sink.lock().unwrap();
    election::check(&sink).unwrap();
    // Whatever the sink refused came from a leader of an older epoch, or
    // came second for a job that the cut-off leader did first, before the
    // sink knew of the newer epoch: a holder that is cut off acts until it
    // learns that it lost the hold, and the fence keeps it out only once
    // the newer epoch reached the sink. Only in a group of three, where a
    // cut-off worker learns that it is degraded later than the others
    // convict it: until that is fixed, this case stays.
    for (effect, refusal) in &sink.refused {
        let first = |e: &&election::Effect| e.job == effect.job && e.by != effect.by;
        let done_before = sink.taken.iter().find(first);
        assert!(
            match refusal {
                SinkRefusal::Stale { newest } => *newest > effect.token,
                SinkRefusal::Duplicate => done_before.is_some_and(|e| e.token < effect.token),
            },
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
