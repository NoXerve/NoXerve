//! Leases between workers in one process: exactly one holder at a time,
//! tokens that only grow, release, handover, a holder that stops, voters
//! that restart with their stored state, and workers without a data
//! directory.
//!
//! A recorder polls every worker's `held()` in turn, in one task, so its
//! records are in real-time order: the tokens it sees must never go down,
//! and each token must belong to one worker.
//!
//! A release and a handover are checked by what the voters decide, not by
//! how long they take: the unit tests of `noxerve-replication`'s lease time
//! them on a simulated clock. Here a wall clock would time the machine
//! too, and a runner that stalls for a second (a slow disk flush under a
//! voter's durable write, say) is no fault of the lease.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noxerve_runtime::placement::ClusterSalt;
use noxerve_runtime::replication::lease::succession;
use noxerve_runtime::{
    Lease, LeaseError, LeaseEvent, LeaseOptions, Refusal, SinkFence, SinkRefusal, Token, Worker,
    WorkerId,
};

const SERVICE: &str = "org.example.lease";

const LEASE: &str = "leader";

fn options(length_ms: u64) -> LeaseOptions {
    LeaseOptions::new()
        .length(Duration::from_millis(length_ms))
        .margin(Duration::from_millis(length_ms / 10))
        .wait(Duration::from_secs(20))
}

/// Starts worker `i` under `dir`, with its own key and, if `durable`, its
/// own data directory.
async fn worker(
    dir: &Path,
    i: usize,
    join: Option<&str>,
    opts: &LeaseOptions,
    durable: bool,
) -> Worker {
    let mut b = Worker::builder(SERVICE)
        .admit_any()
        .key_file(dir.join(format!("{i}.key")))
        .lease_with(LEASE, opts.clone());
    if durable {
        b = b.data_dir(dir.join(format!("{i}")));
    }
    if let Some(at) = join {
        b = b.join(at);
    }
    b.start().await.unwrap()
}

async fn group(dir: &Path, n: usize, opts: &LeaseOptions, durable: bool) -> Vec<Worker> {
    let first = worker(dir, 0, None, opts, durable).await;
    let at = first.addrs()[0].clone();
    let mut workers = vec![first];
    for i in 1..n {
        workers.push(worker(dir, i, Some(&at), opts, durable).await);
    }
    until("every worker sees every other", || {
        workers.iter().all(|w| w.peers().len() == n)
    })
    .await;
    workers
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

/// Polls every lease's `held()` in turn and keeps what it sees, in order.
struct Recorder {
    seen: Arc<Mutex<Vec<(usize, Token, Instant)>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Recorder {
    fn start(leases: Vec<Lease>) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let task = tokio::spawn(async move {
            loop {
                for (i, lease) in leases.iter().enumerate() {
                    if let Some(t) = lease.held() {
                        log.lock().unwrap().push((i, t, Instant::now()));
                    }
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        Recorder { seen, task }
    }

    /// Whether the recorder has seen a worker hold `token`.
    fn saw(&self, token: Token) -> bool {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .any(|&(_, t, _)| t == token)
    }

    /// Checks the records: tokens never go down, and each belongs to one
    /// worker. Returns the tenures: (worker, token, first seen, last seen).
    fn check(self) -> Vec<(usize, Token, Instant, Instant)> {
        self.task.abort();
        let seen = self.seen.lock().unwrap();
        let mut tenures: Vec<(usize, Token, Instant, Instant)> = Vec::new();
        for &(i, t, at) in seen.iter() {
            match tenures.last_mut() {
                Some(last) if last.1 == t => {
                    assert_eq!(last.0, i, "token {t:?} held by two workers");
                    last.3 = at;
                }
                Some(last) => {
                    assert!(
                        t > last.1,
                        "worker {i} held {t:?} after worker {} held {:?}",
                        last.0,
                        last.1
                    );
                    tenures.push((i, t, at, at));
                }
                None => tenures.push((i, t, at, at)),
            }
        }
        tenures
    }
}

/// The worker that holds the lease once it has kept it for 1.5 s, several
/// renewals, and its token. Before that, the lease may only move to a worker
/// of an earlier rank.
async fn settled(leases: &[Lease], rank: impl Fn(usize) -> usize) -> (usize, Token) {
    let start = Instant::now();
    let mut current: Option<(usize, Token, Instant)> = None;
    loop {
        // The polls are one after the other, so a handover between two of
        // them shows both holders; the newer token is the holder now. The
        // recorder checks that tenures do not overlap.
        let held = (0..leases.len())
            .filter_map(|i| Some((i, leases[i].held()?)))
            .max_by_key(|&(_, t)| t);
        if let Some((i, t)) = held {
            match current {
                Some((j, u, since)) if (j, u) == (i, t) => {
                    if since.elapsed() >= Duration::from_millis(1_500) {
                        return (i, t);
                    }
                }
                Some((j, u, _)) => {
                    assert!(
                        t > u && rank(i) < rank(j),
                        "worker {j} (rank {}) lost {u:?}, then worker {i} (rank {}) held {t:?}",
                        rank(j),
                        rank(i)
                    );
                    current = Some((i, t, Instant::now()));
                }
                None => current = Some((i, t, Instant::now())),
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the lease never settled"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn one_holder_at_a_time(n: usize) {
    let dir = tempfile::tempdir().unwrap();
    let opts = options(1_000);
    let workers = group(dir.path(), n, &opts, true).await;
    let leases: Vec<Lease> = workers.iter().map(|w| w.lease(LEASE).unwrap()).collect();
    let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
    let recorder = Recorder::start(leases.clone());
    let mut tokens = Vec::new();

    // Every worker contends; exactly one wins.
    let mut contenders = tokio::task::JoinSet::new();
    for lease in &leases {
        let lease = lease.clone();
        contenders.spawn(async move { lease.acquire().await });
    }
    contenders.join_next().await.unwrap().unwrap().unwrap();
    contenders.abort_all();
    let order = succession(
        &ClusterSalt::derive(SERVICE.as_bytes()),
        &workers[0].view(),
        LEASE.as_bytes(),
    );
    let index = |w: WorkerId| ids.iter().position(|&i| i == w).unwrap();
    let rank = |i: usize| order.iter().position(|&w| w == ids[i]).unwrap();
    // The first to win need not rank first: under load, a worker that
    // ranks earlier can ask after it, and the holder then hands the lease
    // over to it. Only such handovers may move the lease before it settles.
    let (a, first) = settled(&leases, &rank).await;
    tokens.push(first);
    for (i, lease) in leases.iter().enumerate() {
        if i != a {
            assert_eq!(lease.release().await, Err(LeaseError::NotHeld));
        }
    }
    let voters = leases[a].voters().expect("a pinned voter set");
    assert_eq!(voters.len(), n.min(5));
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(voters, sorted);
    // Roles by succession rank, so that no contender ranks before the
    // holder (it would ask the holder to hand the lease over): `b` ranks
    // last, `c` is the best-ranked of the rest.
    let b = index(order[n - 1]);
    assert_ne!(a, b, "the worker ranked last won");
    let c = index(*order.iter().find(|&&w| w != ids[a] && w != ids[b]).unwrap());
    let d = b;
    // The others hear who holds it.
    until("the others know the holder", || {
        leases[b].holder() == Some((ids[a], first))
    })
    .await;

    // A release lets another worker take the lease without waiting for
    // it to expire: the voters refuse an attempt while they keep their
    // promise to the holder, and grant the next one once it released.
    assert_eq!(
        leases[b].try_acquire().await,
        Err(LeaseError::Refused(Refusal::Held { holder: ids[a] }))
    );
    assert!(leases[b].held().is_none());
    leases[a].release().await.unwrap();
    assert!(leases[a].held().is_none());
    let second = leases[b].try_acquire().await.unwrap();
    assert!(second > first);
    tokens.push(second);
    until("the recorder sees the second tenure", || {
        recorder.saw(second)
    })
    .await;

    // A handover reaches the named worker, which was not contending.
    let mut news = leases[c].watch();
    leases[b].handover(ids[c]).await.unwrap();
    let third = loop {
        match tokio::time::timeout(Duration::from_secs(5), news.recv()).await {
            Ok(Ok(LeaseEvent::Held(t))) => break t,
            Ok(Ok(_)) => {}
            other => panic!("no Held event: {other:?}"),
        }
    };
    assert!(third > second);
    assert_eq!(leases[c].held(), Some(third));
    assert!(leases[b].held().is_none());
    tokens.push(third);
    until("the recorder sees the third tenure", || recorder.saw(third)).await;

    // The holder's worker stops without a word; another takes the lease
    // once the voters' promises run out.
    let waiting = {
        let lease = leases[d].clone();
        tokio::spawn(async move { lease.acquire().await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stopped = Instant::now();
    let mut workers = workers;
    let holder = workers.remove(c);
    holder.shutdown().await;
    let fourth = waiting.await.unwrap().unwrap();
    let took = stopped.elapsed();
    assert!(fourth > third);
    tokens.push(fourth);
    // Not before the promises the holder last renewed ran out (lease −
    // renewal interval), and well within lease + retry + ranks.
    assert!(took >= Duration::from_millis(550), "took {took:?}");
    assert!(took < Duration::from_millis(3_000), "took {took:?}");
    until("the recorder sees the fourth tenure", || {
        recorder.saw(fourth)
    })
    .await;

    let tenures = recorder.check();
    assert!(tenures.len() >= tokens.len(), "{tenures:?}");
    let (early, late) = tenures.split_at(tenures.len() - tokens.len());
    let seen: Vec<Token> = late.iter().map(|t| t.1).collect();
    assert_eq!(seen, tokens);
    let owners: Vec<usize> = late.iter().map(|t| t.0).collect();
    assert_eq!(owners, vec![a, b, c, d]);
    for pair in tenures[..=early.len()].windows(2) {
        assert!(rank(pair[1].0) < rank(pair[0].0), "{tenures:?}");
    }
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_workers_hold_one_at_a_time() {
    one_holder_at_a_time(3).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn five_workers_hold_one_at_a_time() {
    one_holder_at_a_time(5).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn voters_keep_their_state_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let opts = options(3_000);
    let workers = group(dir.path(), 3, &opts, true).await;
    let lease = workers[0].lease(LEASE).unwrap();
    let before = lease.acquire().await.unwrap();
    let voters = lease.voters().unwrap();
    lease.release().await.unwrap();
    for w in workers {
        w.shutdown().await;
    }
    for i in 0..3 {
        assert!(
            dir.path()
                .join(i.to_string())
                .join("leases")
                .join("6c6561646572")
                .exists()
        );
    }

    // Every worker restarts with its key and its data directory.
    let restarted = Instant::now();
    let workers = group(dir.path(), 3, &opts, true).await;
    let leases: Vec<Lease> = workers.iter().map(|w| w.lease(LEASE).unwrap()).collect();
    for l in &leases {
        assert_eq!(l.voters().as_ref(), Some(&voters), "the pin is stored");
    }
    // Within one lease period of their start, the voters refuse grants.
    let refused = leases[1].try_acquire().await;
    assert!(restarted.elapsed() < Duration::from_millis(3_000));
    assert_eq!(refused, Err(LeaseError::Refused(Refusal::Restarting)));
    // Afterwards they grant, with a token newer than any before.
    let after = leases[1].acquire().await.unwrap();
    assert!(restarted.elapsed() >= Duration::from_millis(3_000));
    assert!(after > before, "{after:?} after {before:?}");
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_without_a_data_directory_do_not_vote() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(1_000), false).await;
    let refused = workers[0].lease(LEASE).unwrap().try_acquire().await;
    assert_eq!(refused, Err(LeaseError::Refused(Refusal::Restarting)));
    for w in workers {
        w.shutdown().await;
    }
}

#[test]
fn a_sink_fences_former_holders() {
    let mut sink = SinkFence::new();
    let old = Token {
        epoch: 1,
        sequence: 1,
    };
    let new = Token {
        epoch: 1,
        sequence: 2,
    };
    assert_eq!(sink.accept(old, "job 1"), Ok(()));
    assert_eq!(sink.accept(new, "job 2"), Ok(()));
    assert_eq!(
        sink.accept(old, "job 3"),
        Err(SinkRefusal::Stale { newest: new })
    );
    assert_eq!(sink.accept(new, "job 2"), Err(SinkRefusal::Duplicate));
}
