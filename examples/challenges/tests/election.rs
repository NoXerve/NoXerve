//! Leader election: one acting leader through crashes, restarts and
//! partitions, checked at the sink.
#![cfg(unix)]

use noxerve_example_challenges::cluster::{Cluster, eventually, say};
use noxerve_example_challenges::election::{self, HOLD, Leader, Sink};
use noxerve_runtime::placement::GroupSalt;
use noxerve_runtime::replication::hold::succession;
use noxerve_runtime::{HoldError, Refusal, SinkRefusal};
use tokio::sync::broadcast::error::RecvError;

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

/// Takes the hold on worker `i`, trying until a majority grants it.
async fn taken(c: &Cluster, i: usize) -> noxerve_runtime::Token {
    for _ in 0..100 {
        if let Ok(t) = c.worker(i).hold(HOLD).unwrap().try_acquire().await {
            return t;
        }
    }
    panic!("no majority grants worker {i} the hold");
}

/// Where worker `i` keeps its voter's state.
fn voter_file(c: &Cluster, i: usize) -> std::path::PathBuf {
    c.data_dir(i)
        .join("holds")
        .join(HOLD.bytes().map(|b| format!("{b:02x}")).collect::<String>())
}

/// Whether worker `i`'s voter has its state: what it stores holds the
/// field `lost` until it has recovered.
fn votes(c: &Cluster, i: usize) -> bool {
    std::fs::read(voter_file(c, i)).is_ok_and(|state| !state.windows(4).any(|w| w == b"lost"))
}

/// Worker 0 holds the hold, granted by every voter; then it and worker 1
/// go down, and worker 1 comes back without its voter's state, its file
/// gone (`whole` false) or its whole data directory (`whole` true). With
/// the holder down, worker 1's voter is all that worker 2 needs for a
/// majority. Returns the first epoch.
async fn lose_a_voter(c: &mut Cluster, whole: bool) -> noxerve_runtime::Token {
    let hold = |c: &Cluster, i: usize| c.worker(i).hold(HOLD).unwrap();
    let first = hold(c, 0).acquire().await.unwrap();
    let file = voter_file(c, 1);
    // A worker hears of the holder before its own voter takes the grant,
    // which the holder's confirms bring if it was catching up.
    eventually("worker 1's voter stores its state", || file.exists()).await;
    eventually("every worker hears of the grant", || {
        (0..3).all(|i| hold(c, i).holder().is_some_and(|(_, t)| t == first))
    })
    .await;
    // Worker 1 is declared dead before it comes back: the others know it
    // all the same. A worker left alone accuses nobody, so worker 0's death
    // is declared once worker 1 is back.
    c.crash(1).await;
    c.until_views(&[0, 2]).await;
    c.crash(0).await;
    if whole {
        c.restart(1, false).await;
    } else {
        std::fs::remove_file(&file).unwrap();
        c.restart(1, true).await;
    }
    c.until_views(&[1, 2]).await;
    // Worker 1's voter lost its state: it may have voted in a round it no
    // longer knows of. It recovers before it votes, from the others of its
    // set, and worker 0 is down: no majority.
    for _ in 0..ATTEMPTS {
        assert!(
            hold(c, 2).try_acquire().await.is_err(),
            "a voter that lost its state voted before it recovered"
        );
    }
    first
}

/// Worker 0 comes back with its data: worker 1's voter recovers from it
/// and worker 2, and votes again, only for newer epochs. Each grant after
/// is newer than the last: with worker 0 down again, worker 2's grant
/// takes worker 1's vote.
async fn recover_the_voter(c: &mut Cluster, first: noxerve_runtime::Token) {
    let hold = |c: &Cluster, i: usize| c.worker(i).hold(HOLD).unwrap();
    c.restart(0, true).await;
    c.until_views(&[0, 1, 2]).await;
    let next = taken(c, 2).await;
    assert!(next > first, "{next:?} after {first:?}");
    hold(c, 2).release().await.unwrap();
    // Worker 0's vote was enough for that grant. Worker 1's voter needs its
    // answer too, before worker 0 goes down again.
    eventually("worker 1's voter recovers", || votes(c, 1)).await;
    c.crash(0).await;
    c.until_views(&[1, 2]).await;
    let last = taken(c, 2).await;
    assert!(last > next, "{last:?} after {next:?}");
}

/// A voter whose hold file is lost, with the rest of its data directory,
/// comes back lost, not new: the mark it wrote before its first state says
/// it voted. It recovers from the others of its set before it votes, the
/// voters it read record the recovery in its new incarnation and name it
/// in every reply, so that no vote of its lifetime before counts: no epoch
/// is held twice, and every grant is newer than the last.
#[tokio::test(flavor = "multi_thread")]
async fn a_voter_that_lost_its_hold_file_recovers_before_it_votes() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| election::declare(b)).await;
    let first = lose_a_voter(&mut c, false).await;
    recover_the_voter(&mut c, first).await;
}

/// A worker whose whole data directory is lost comes back under its known
/// identity: the set its voter is in, which the others name as it catches
/// up, holds it, so it is lost, not new. It recovers before it votes, and
/// votes again only for newer epochs.
#[tokio::test(flavor = "multi_thread")]
async fn a_voter_that_lost_its_data_directory_recovers_before_it_votes() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| election::declare(b)).await;
    let first = lose_a_voter(&mut c, true).await;
    recover_the_voter(&mut c, first).await;
}
