//! Leases between workers in one process: one holder per epoch, epochs that
//! only grow, release, handover, confirm, a holder that stops, voters that
//! restart with their stored state, and workers without a data directory.
//!
//! A recorder polls every worker's `held()` in turn, in one task, so its
//! records are in real-time order: the tokens it sees must never go down,
//! and each token must belong to one worker.
//!
//! Every check is of what the workers decide and report, never of how long
//! it took: the lease reads no clock, and a runner that stalls (a slow disk
//! flush under a voter's write, say) changes when things happen, not what.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::placement::ClusterSalt;
use noxerve_runtime::replication::lease::succession;
use noxerve_runtime::{
    Lease, LeaseError, LeaseEvent, LeaseOptions, LostReason, Refusal, SinkFence, SinkRefusal,
    Token, Worker, WorkerId,
};

const SERVICE: &str = "org.example.lease";

const LEASE: &str = "leader";

fn options() -> LeaseOptions {
    LeaseOptions::new().pace(Duration::from_millis(20))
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

/// Polls `done` until it holds; a test that never gets there fails, after
/// many polls, rather than hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never: {what}");
}

/// The next event of `news` that `pick` takes.
async fn next<T>(
    news: &mut tokio::sync::broadcast::Receiver<LeaseEvent>,
    mut pick: impl FnMut(LeaseEvent) -> Option<T>,
) -> T {
    loop {
        match tokio::time::timeout(Duration::from_secs(20), news.recv()).await {
            Ok(Ok(e)) => {
                if let Some(t) = pick(e) {
                    return t;
                }
            }
            other => panic!("no such event: {other:?}"),
        }
    }
}

/// One attempt that a majority of the voters answers: an attempt that too
/// few answered within its rounds (a cold start, a slow disk) decides
/// nothing, and is made again.
async fn try_once(lease: &Lease) -> Result<Token, LeaseError> {
    loop {
        match lease.try_acquire().await {
            Err(LeaseError::NoMajority) => {}
            other => return other,
        }
    }
}

/// Polls every lease's `held()` in turn and keeps what it sees, in order.
struct Recorder {
    seen: Arc<Mutex<Vec<(usize, Token)>>>,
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
                        log.lock().unwrap().push((i, t));
                    }
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        Recorder { seen, task }
    }

    /// Whether the recorder has seen a worker hold `token`.
    fn saw(&self, token: Token) -> bool {
        self.seen.lock().unwrap().iter().any(|&(_, t)| t == token)
    }

    /// Checks the records: tokens never go down, and each belongs to one
    /// worker. Returns the tenures: (worker, token).
    fn check(self) -> Vec<(usize, Token)> {
        self.task.abort();
        let seen = self.seen.lock().unwrap();
        let mut tenures: Vec<(usize, Token)> = Vec::new();
        for &(i, t) in seen.iter() {
            match tenures.last() {
                Some(&(j, u)) if u == t => assert_eq!(j, i, "token {t:?} held by two workers"),
                Some(&(j, u)) => {
                    assert!(t > u, "worker {i} held {t:?} after worker {j} held {u:?}");
                    tenures.push((i, t));
                }
                None => tenures.push((i, t)),
            }
        }
        tenures
    }
}

async fn one_holder_per_epoch(n: usize) {
    let dir = tempfile::tempdir().unwrap();
    let opts = options();
    let workers = group(dir.path(), n, &opts, true).await;
    let leases: Vec<Lease> = workers.iter().map(|w| w.lease(LEASE).unwrap()).collect();
    let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
    let recorder = Recorder::start(leases.clone());
    let mut tokens = Vec::new();
    let order = succession(
        &ClusterSalt::derive(SERVICE.as_bytes()),
        &workers[0].view(),
        LEASE.as_bytes(),
    );
    let index = |w: WorkerId| ids.iter().position(|&i| i == w).unwrap();
    let rank = |i: usize| order.iter().position(|&w| w == ids[i]).unwrap();

    // Every worker contends. The first to win need not rank first: a worker
    // that ranks earlier and asks after it is handed the lease. While all
    // contend, the lease ends with the first-ranked worker.
    let mut contenders = tokio::task::JoinSet::new();
    for lease in &leases {
        let lease = lease.clone();
        contenders.spawn(async move { lease.acquire().await });
    }
    contenders.join_next().await.unwrap().unwrap().unwrap();
    let a = index(order[0]);
    until("the first-ranked worker holds", || {
        leases[a].held().is_some()
    })
    .await;
    contenders.abort_all();
    let first = leases[a].held().unwrap();
    tokens.push(first);
    until("the recorder sees the first tenure", || recorder.saw(first)).await;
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
    // A majority still answers that the epoch is the holder's.
    assert_eq!(leases[a].confirm().await, Ok(first));
    // Roles by succession rank: `b` ranks last, `c` is the best-ranked of
    // the rest.
    let b = index(order[n - 1]);
    let c = index(*order.iter().find(|&&w| w != ids[a] && w != ids[b]).unwrap());
    let d = b;
    // The others hear who holds it.
    until("the others know the holder", || {
        leases[b].holder() == Some((ids[a], first))
    })
    .await;

    // The voters refuse another worker while the holder keeps the lease,
    // however long; once it released, the next attempt is granted a newer
    // epoch at once.
    assert_eq!(
        try_once(&leases[b]).await,
        Err(LeaseError::Refused(Refusal::Held { holder: ids[a] }))
    );
    assert!(leases[b].held().is_none());
    let mut news_a = leases[a].watch();
    let released = leases[a].release().await;
    assert!(leases[a].held().is_none());
    assert_eq!(
        next(&mut news_a, |e| match e {
            LeaseEvent::Lost(t, why) => Some((t, why)),
            _ => None,
        })
        .await,
        (first, LostReason::Released)
    );
    // A release that too few voters stored within its round (a slow disk)
    // leaves the token at some of them; the next contender's `back` makes
    // the former holder release it again.
    let second = match released {
        Ok(()) => try_once(&leases[b]).await.unwrap(),
        Err(LeaseError::NoMajority) => leases[b].acquire().await.unwrap(),
        Err(e) => panic!("release: {e:?}"),
    };
    assert!(second > first && second.sequence == 0);
    tokens.push(second);
    until("the recorder sees the second tenure", || {
        recorder.saw(second)
    })
    .await;

    // A handover reaches the named worker, which was not contending.
    let mut news = leases[c].watch();
    match leases[b].handover(ids[c]).await {
        Ok(()) => {}
        // Too few voters stored the reservation within the round: the
        // named worker asks on its own, as a contender.
        Err(LeaseError::NoMajority) => {
            let lease = leases[c].clone();
            tokio::spawn(async move { lease.acquire().await });
        }
        Err(e) => panic!("handover: {e:?}"),
    }
    let third = next(&mut news, |e| match e {
        LeaseEvent::Held(t) => Some(t),
        _ => None,
    })
    .await;
    assert!(third > second);
    assert_eq!(leases[c].held(), Some(third));
    assert!(leases[b].held().is_none());
    tokens.push(third);
    until("the recorder sees the third tenure", || recorder.saw(third)).await;

    // The holder's worker stops; once membership tells the voters it is
    // gone, another worker is granted a newer epoch.
    let waiting = {
        let lease = leases[d].clone();
        tokio::spawn(async move { lease.acquire().await })
    };
    let mut workers = workers;
    let holder = workers.remove(c);
    holder.shutdown().await;
    let fourth = waiting.await.unwrap().unwrap();
    assert!(fourth > third);
    tokens.push(fourth);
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
    // Before the first-ranked worker, the lease moved only to workers that
    // rank earlier.
    for pair in tenures[..=early.len()].windows(2) {
        assert!(rank(pair[1].0) < rank(pair[0].0), "{tenures:?}");
    }
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_workers_hold_one_per_epoch() {
    one_holder_per_epoch(3).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn five_workers_hold_one_per_epoch() {
    one_holder_per_epoch(5).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_holder_that_learns_of_a_newer_epoch_stops() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(), true).await;
    let lease = workers[0].lease(LEASE).unwrap();
    let mut news = lease.watch();
    let token = lease.acquire().await.unwrap();
    // A sink refused an effect: it took one under a newer epoch.
    lease.observe(token);
    assert_eq!(lease.held(), Some(token), "its own epoch changes nothing");
    let newer = Token {
        epoch: token.epoch + 1,
        sequence: 0,
    };
    lease.observe(newer);
    assert_eq!(lease.held(), None);
    let lost = next(&mut news, |e| match e {
        LeaseEvent::Lost(t, why) => Some((t, why)),
        _ => None,
    })
    .await;
    assert_eq!(lost, (token, LostReason::Superseded));
    assert_eq!(lease.confirm().await, Err(LeaseError::NotHeld));
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn voters_keep_their_state_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let opts = options();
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

    // Every worker restarts with its key and its data directory, and votes
    // at once, for a newer epoch than any before.
    let workers = group(dir.path(), 3, &opts, true).await;
    let leases: Vec<Lease> = workers.iter().map(|w| w.lease(LEASE).unwrap()).collect();
    for l in &leases {
        assert_eq!(l.voters().as_ref(), Some(&voters), "the pin is stored");
    }
    let after = try_once(&leases[1]).await.unwrap();
    assert!(after.epoch > before.epoch, "{after:?} after {before:?}");
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_without_a_data_directory_do_not_vote() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(), false).await;
    let refused = try_once(&workers[0].lease(LEASE).unwrap()).await;
    assert_eq!(refused, Err(LeaseError::Refused(Refusal::Recovering)));
    for w in workers {
        w.shutdown().await;
    }
}

#[test]
fn a_sink_fences_former_holders() {
    let mut sink = SinkFence::new();
    let old = Token {
        epoch: 1,
        sequence: 0,
    };
    let new = Token {
        epoch: 2,
        sequence: 0,
    };
    assert_eq!(sink.accept(old, "job 1"), Ok(()));
    // The new holder raises the fence before it reads.
    assert_eq!(sink.raise(new), Ok(()));
    assert_eq!(
        sink.accept(old, "job 3"),
        Err(SinkRefusal::Stale { newest: new })
    );
    assert_eq!(sink.accept(new, "job 2"), Ok(()));
    assert_eq!(sink.accept(new, "job 2"), Err(SinkRefusal::Duplicate));
}
