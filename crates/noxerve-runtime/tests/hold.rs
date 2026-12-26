//! Holds between workers in one process: one holder per epoch, epochs that
//! only grow, certificates a sink's fence checks, release, handover,
//! confirm, a holder that stops, a voter convicted of signing two grants of
//! one epoch, voters that restart with their stored state, and workers
//! without a data directory.
//!
//! A recorder polls every worker's `held()` in turn, in one task, so its
//! records are in real-time order: the tokens it sees must never go down,
//! and each token must belong to one worker.
//!
//! Every check is of what the workers decide and report, never of how long
//! it took: the hold reads no clock, and a runner that stalls (a slow disk
//! flush under a voter's write, say) changes when things happen, not what.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_runtime::placement::GroupSalt;
use noxerve_runtime::replication::hold::{Holder, Instance, SignedVote, succession};
use noxerve_runtime::{
    Assign, Certificate, Fence, FenceRefusal, Hold, HoldError, HoldEvent, HoldOptions, LostReason,
    PeerKey, Refusal, Scope, SinkFence, SinkRefusal, Token, VoterSet, Worker, WorkerId,
};
use tokio::sync::broadcast::error::TryRecvError;

const SERVICE: &str = "org.example.hold";

const HOLD: &str = "leader";

fn options() -> HoldOptions {
    HoldOptions::new().pace(Duration::from_millis(20))
}

/// Starts worker `i` under `dir`, with its own key and, if `durable`, its
/// own data directory.
async fn worker(
    dir: &Path,
    i: usize,
    join: Option<&str>,
    opts: &HoldOptions,
    durable: bool,
) -> Worker {
    let mut b = Worker::builder(SERVICE)
        .admit_any()
        .key_file(dir.join(format!("{i}.key")))
        .hold_with(HOLD, opts.clone());
    if durable {
        b = b.data_dir(dir.join(format!("{i}")));
    }
    if let Some(at) = join {
        b = b.join(at);
    }
    b.start().await.unwrap()
}

async fn group(dir: &Path, n: usize, opts: &HoldOptions, durable: bool) -> Vec<Worker> {
    let first = worker(dir, 0, None, opts, durable).await;
    let at = first.addrs()[0].clone();
    let mut workers = vec![first];
    for i in 1..n {
        workers.push(worker(dir, i, Some(&at), opts, durable).await);
    }
    // A worker with a data directory that has not caught up cannot vote
    // yet: it answers nothing until it has, and stores no vote.
    until("every worker sees every other and caught up", || {
        let ready = |w: &Worker| w.peers().len() == n && !(durable && w.is_catching_up());
        workers.iter().all(ready)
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

/// Waits [`until`] `pick` takes one of the events of `news`, and gives what
/// it took; events it leaves do not extend the wait.
async fn next<T>(
    news: &mut tokio::sync::broadcast::Receiver<HoldEvent>,
    mut pick: impl FnMut(HoldEvent) -> Option<T>,
) -> T {
    let mut taken = None;
    until("such an event", || {
        loop {
            match news.try_recv() {
                Ok(e) => taken = pick(e),
                Err(TryRecvError::Empty) => return false,
                Err(e) => panic!("the events ended: {e:?}"),
            }
            if taken.is_some() {
                return true;
            }
        }
    })
    .await;
    taken.expect("the event taken")
}

/// The voters' keys a sink pins, once the worker knows them all.
async fn voter_set(hold: &Hold) -> VoterSet {
    until("the worker knows every voter's key", || {
        hold.voter_set().is_some()
    })
    .await;
    hold.voter_set().unwrap()
}

/// One attempt that a majority of the voters answers: an attempt that too
/// few answered within its rounds (a cold start, a slow disk) decides
/// nothing, and is made again.
async fn try_once(hold: &Hold) -> Result<Token, HoldError> {
    loop {
        match hold.try_acquire().await {
            Err(HoldError::NoMajority) => {}
            other => return other,
        }
    }
}

/// Polls every hold's `held()` in turn and keeps what it sees, in order.
struct Recorder {
    seen: Arc<Mutex<Vec<(usize, Token)>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Recorder {
    fn start(holds: Vec<Hold>) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let task = tokio::spawn(async move {
            loop {
                for (i, hold) in holds.iter().enumerate() {
                    if let Some(t) = hold.held() {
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
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
    let recorder = Recorder::start(holds.clone());
    let mut tokens = Vec::new();
    let order = succession(
        &GroupSalt::derive(SERVICE.as_bytes()),
        &workers[0].view(),
        HOLD.as_bytes(),
    );
    let index = |w: WorkerId| ids.iter().position(|&i| i == w).unwrap();

    // Every worker contends. The first to win need not rank first: a worker
    // that ranks earlier and asks after it is handed the hold. While all
    // contend, the hold ends with the first-ranked worker. On the way it may
    // go to a later rank: a handover that too few voters take in time is a
    // plain release, after which any contender may be next.
    let mut contenders = tokio::task::JoinSet::new();
    for hold in &holds {
        let hold = hold.clone();
        contenders.spawn(async move { hold.acquire().await });
    }
    contenders.join_next().await.unwrap().unwrap().unwrap();
    let a = index(order[0]);
    // Its own call returns before the others are dropped: a hold that came
    // for a dropped call alone is let go.
    let first = tokio::time::timeout(Duration::from_secs(60), holds[a].acquire())
        .await
        .expect("the first-ranked worker holds")
        .unwrap();
    contenders.abort_all();
    tokens.push(first);
    until("the recorder sees the first tenure", || recorder.saw(first)).await;
    for (i, hold) in holds.iter().enumerate() {
        if i != a {
            assert_eq!(hold.release().await, Err(HoldError::NotHeld));
        }
    }
    let voters = holds[a].voters().expect("a pinned voter set");
    assert_eq!(voters.len(), n.min(5));
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(voters, sorted);
    // A majority still answers that the epoch is the holder's.
    assert_eq!(holds[a].confirm().await, Ok(first));
    // A sink outside the group pins the voters' keys, and takes the
    // holder's effects with the certificate of its grant; an epoch that
    // nobody granted does not fence the holder out.
    let mut sink: Fence<&str> = Fence::new(voter_set(&holds[a]).await);
    let certificate = holds[a].certificate().expect("a holder has a certificate");
    assert_eq!(certificate.token, first);
    assert_eq!(certificate.holder.worker, ids[a]);
    assert_eq!(sink.accept(first, &certificate, "effect 1"), Ok(()));
    let mut invented = certificate.clone();
    invented.token.epoch += 1;
    assert!(matches!(
        sink.raise(invented.token, &invented),
        Err(FenceRefusal::Uncertified(_))
    ));
    assert_eq!(sink.newest(), Some(first));
    let first_certificate = certificate;
    // Roles by succession rank: `b` ranks last, `c` is the best-ranked of
    // the rest.
    let b = index(order[n - 1]);
    let c = index(*order.iter().find(|&&w| w != ids[a] && w != ids[b]).unwrap());
    let d = b;
    // The others hear who holds it.
    until("the others know the holder", || {
        holds[b].holder() == Some((ids[a], first))
    })
    .await;

    // The voters refuse another worker while the holder keeps the hold,
    // however long; once it released, the next attempt is granted a newer
    // epoch, unless a voter of the release's majority still keeps another
    // worker's stray grant from the first race (the regression test
    // `a_release_majority_may_count_a_voter_that_keeps_another_stray_grant`):
    // then the refused attempt tells that worker, which releases its
    // stray, and a later attempt is granted.
    assert_eq!(
        try_once(&holds[b]).await,
        Err(HoldError::Refused(Refusal::Held { holder: ids[a] }))
    );
    assert!(holds[b].held().is_none());
    let mut news_a = holds[a].watch();
    let released = holds[a].release().await;
    assert!(holds[a].held().is_none());
    assert_eq!(
        next(&mut news_a, |e| match e {
            HoldEvent::Lost(t, why) => Some((t, why)),
            _ => None,
        })
        .await,
        (first, LostReason::Released)
    );
    // A release returns once a majority took it, however slow their disks.
    assert_eq!(released, Ok(()));
    let mut refusals = Vec::new();
    let second = loop {
        match try_once(&holds[b]).await {
            Ok(t) => break t,
            // Refused by a worker that holds nothing: a stray grant, or a
            // voter that has not taken the release yet.
            // Or refused by a voter that names a better-ranked contender of
            // the first race whose withdrawal has not reached it yet.
            Err(HoldError::Refused(Refusal::Held { holder } | Refusal::Named { holder }))
                if refusals.len() < 8 && holds[index(holder)].held().is_none() =>
            {
                refusals.push(holder);
            }
            Err(e) => panic!(
                "after {:?} released {first:?}, {:?} was refused: {e:?}, after {refusals:?}; \
                 workers {ids:?}",
                ids[a], ids[b]
            ),
        }
    };
    assert!(second > first && second.sequence == 0);
    tokens.push(second);
    until("the recorder sees the second tenure", || {
        recorder.saw(second)
    })
    .await;

    // A handover reaches the named worker, which was not contending: it
    // holds the next epoch under the certificate the former holder sends
    // it.
    let mut news = holds[c].watch();
    let handed = holds[b].handover(ids[c]).await;
    match handed {
        Ok(()) => {}
        // Too few voters took the handover within the round: it became a
        // release, and the named worker was told to ask.
        Err(HoldError::NoMajority) => {}
        Err(e) => panic!("handover: {e:?}"),
    }
    let third = next(&mut news, |e| match e {
        HoldEvent::Held(t) => Some(t),
        _ => None,
    })
    .await;
    assert!(third > second);
    if handed.is_ok() {
        assert_eq!(third.epoch, second.epoch + 1, "no gap");
    }
    if holds[c].held() != Some(third) {
        let mut after = Vec::new();
        while let Ok(e) = news.try_recv() {
            after.push(e);
        }
        panic!(
            "{:?} held {third:?} and then {:?}; its events since: {after:?}",
            ids[c],
            holds[c].held()
        );
    }
    assert!(holds[b].held().is_none());
    let certificate = holds[c].certificate().unwrap();
    assert_eq!(certificate.holder.worker, ids[c]);
    assert_eq!(sink.raise(third, &certificate), Ok(()));
    // The first holder's late effect is refused.
    assert_eq!(
        sink.accept(first, &first_certificate, "late"),
        Err(FenceRefusal::Stale { newest: third })
    );
    tokens.push(third);
    until("the recorder sees the third tenure", || recorder.saw(third)).await;

    // The holder's worker stops; once membership tells the voters it is
    // gone, another worker is granted a newer epoch.
    let waiting = {
        let hold = holds[d].clone();
        tokio::spawn(async move { hold.acquire().await })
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
    let late = &tenures[tenures.len() - tokens.len()..];
    let seen: Vec<Token> = late.iter().map(|t| t.1).collect();
    assert_eq!(seen, tokens);
    let owners: Vec<usize> = late.iter().map(|t| t.0).collect();
    assert_eq!(owners, vec![a, b, c, d]);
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
    let hold = workers[0].hold(HOLD).unwrap();
    let mut news = hold.watch();
    let token = hold.acquire().await.unwrap();
    // A sink refused an effect: it took one under a newer epoch.
    hold.observe(token);
    assert_eq!(hold.held(), Some(token), "its own epoch changes nothing");
    let newer = Token {
        epoch: token.epoch + 1,
        sequence: 0,
    };
    hold.observe(newer);
    assert_eq!(hold.held(), None);
    let lost = next(&mut news, |e| match e {
        HoldEvent::Lost(t, why) => Some((t, why)),
        _ => None,
    })
    .await;
    assert_eq!(lost, (token, LostReason::Superseded));
    assert_eq!(hold.confirm().await, Err(HoldError::NotHeld));
    for w in workers {
        w.shutdown().await;
    }
}

/// Two voters sign a second grant of the holder's epoch, to another
/// worker. The holder is shown the second certificate: the two together
/// prove that the voters in both lied. Their answers no longer count, the
/// proof is kept in the data directory, and the other workers hear of it.
#[tokio::test(flavor = "multi_thread")]
async fn voters_that_sign_two_grants_of_one_epoch_are_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(), true).await;
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    let token = holds[0].acquire().await.unwrap();
    let honest = holds[0].certificate().unwrap();
    let mut news: Vec<_> = holds.iter().map(Hold::watch).collect();
    // The liars: workers 1 and 2, with their own keys.
    let keys: Vec<PeerKey> = (1..3)
        .map(|i| PeerKey::load(dir.path().join(format!("{i}.key"))).unwrap())
        .collect();
    struct Lie<'a>(&'a PeerKey);
    impl noxerve_runtime::replication::hold::Signer for Lie<'_> {
        fn key(&self) -> [u8; 32] {
            self.0.public_key()
        }
        fn sign(&self, message: &[u8]) -> [u8; 64] {
            self.0.sign(message)
        }
    }
    let rival = Holder {
        worker: workers[1].id(),
        incarnation: 1,
    };
    let instance = Instance::new(SERVICE, HOLD, "group", None);
    // Each lie signs the incarnation of its voter's honest vote: in one
    // incarnation, the two votes are a proof.
    let life = |k: &PeerKey| {
        let honest = honest.votes.iter().find(|v| v.key == k.public_key());
        honest.map_or(0, |v| v.incarnation)
    };
    let lie = Certificate::from_votes(
        token,
        rival,
        keys.iter()
            .map(|k| SignedVote::sign(&instance, 0, token, rival, life(k), &Lie(k))),
    );
    holds[0].observe_certified(&lie);
    let liars: Vec<WorkerId> = honest
        .votes
        .iter()
        .map(|v| v.key)
        .filter(|k| keys.iter().any(|l| l.public_key() == *k))
        .map(|k| noxerve_runtime::replication::hold::worker_of_key(&k))
        .collect();
    assert!(!liars.is_empty(), "two quorums of three meet");
    for (i, n) in news.iter_mut().enumerate() {
        let evicted = next(n, |e| match e {
            HoldEvent::Evicted(w) => Some(w),
            _ => None,
        })
        .await;
        assert!(liars.contains(&evicted), "worker {i} evicted {evicted}");
    }
    // The proof is kept, by the worker that found it and by those that
    // heard of it.
    for i in 0..3 {
        let evidence = dir.path().join(i.to_string()).join("evidence");
        until("the proof is stored", || {
            std::fs::read_dir(&evidence).is_ok_and(|d| d.count() >= liars.len())
        })
        .await;
    }
    if liars.len() == 1 {
        // The holder's epoch stands: the lie names the same epoch, not a
        // newer one, and two honest voters confirm it. A slow host may
        // still end it the ordinary way, on membership's word that the
        // holder reaches too few voters; never by the lie.
        let held = holds[0].held();
        let ended = holds[0].ended();
        match held {
            Some(held) => assert_eq!(held, token),
            None => assert!(
                matches!(
                    ended,
                    Some((t, LostReason::OutOfReach)) if t == token
                ),
                "the epoch ended by the lie: {ended:?}"
            ),
        }
    } else {
        // Both signed the holder's certificate: one honest voter is left,
        // and nobody can confirm or win the hold.
        until("the hold ends", || holds[0].held().is_none()).await;
    }
    for w in workers {
        w.shutdown().await;
    }
}

/// The runtime library keeps an assigned hold on the first candidate of
/// the succession order, with no worker asking; it cannot be released by
/// hand; and when its holder leaves, it hands the hold to the next
/// candidate under the next epoch.
#[tokio::test(flavor = "multi_thread")]
async fn an_assigned_hold_stays_on_the_first_candidate_and_moves_on() {
    let dir = tempfile::tempdir().unwrap();
    // Three voters, declared: the hold outlives its first candidate only
    // with more than one, and a set chosen while the first worker is
    // alone has one.
    let opts = options().assign(Assign::Runtime).voters(3);
    let mut workers = group(dir.path(), 3, &opts, true).await;
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
    let order = succession(
        &GroupSalt::derive(SERVICE.as_bytes()),
        &workers[0].view(),
        HOLD.as_bytes(),
    );
    let index = |w: WorkerId| ids.iter().position(|&i| i == w).unwrap();
    let (a, b) = (index(order[0]), index(order[1]));
    until("the first candidate holds", || holds[a].held().is_some()).await;
    let first = holds[a].held().unwrap();
    assert_eq!(holds[a].release().await, Err(HoldError::Assigned));
    assert_eq!(holds[a].held(), Some(first));
    let mut news = holds[b].watch();
    let holder = workers.remove(a);
    holder.shutdown().await;
    let next_token = next(&mut news, |e| match e {
        HoldEvent::Held(t) => Some(t),
        _ => None,
    })
    .await;
    // Handed over under the next epoch, or, when the next candidate's own
    // attempt was under way, under the epoch it asked for.
    assert!(next_token > first, "{next_token:?} after {first:?}");
    for w in workers {
        w.shutdown().await;
    }
}

/// A worker that starts alone with an assigned hold holds it with a voter
/// set of itself. Workers that join it afterwards, two at once, with rounds
/// of 1 ms, so that a count of rounds would long have run out before their
/// view settled, learn that set as they catch up and never choose one of
/// their own: every worker uses the first worker's set.
#[tokio::test(flavor = "multi_thread")]
async fn joiners_use_the_voter_set_pinned_before_they_joined() {
    let opts = options().assign(Assign::Runtime);
    let fast = opts.clone().pace(Duration::from_millis(1));
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let first = worker(dir.path(), 0, None, &opts, true).await;
        let hold = first.hold(HOLD).unwrap();
        // Holding it, its voter has pinned the set of itself alone.
        until("the first worker holds the hold", || hold.held().is_some()).await;
        assert_eq!(hold.voters(), Some(vec![first.id()]));
        let at = first.addrs()[0].clone();
        let (b, c) = tokio::join!(
            worker(dir.path(), 1, Some(&at), &fast, true),
            worker(dir.path(), 2, Some(&at), &fast, true),
        );
        let joined = [b, c];
        // A joiner uses the pinned set, or the one the holder moved it to,
        // which keeps the first worker: never one of its own choice.
        for w in &joined {
            let h = w.hold(HOLD).unwrap();
            until("a joiner knows the voters", || h.voters().is_some()).await;
            let voters = h.voters().unwrap();
            assert!(
                voters == [first.id()] || (voters.len() == 3 && voters.contains(&first.id())),
                "a joiner chose its own voters: {voters:?}"
            );
        }
        for w in joined {
            w.shutdown().await;
        }
        first.shutdown().await;
    }
}

/// A hold first used by one worker moves to three voters as two more join,
/// while its holder holds it: the holder keeps its epoch across the move
/// and confirms it on the new voters; a sink that pinned the first voter's
/// key takes the holder's certificate after the move, by the moves it
/// carries; and the next epoch, granted by the new voters, is newer.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_used_alone_moves_to_three_voters_with_its_holder() {
    // Only the first worker asks for the hold: the others vote.
    let opts = options();
    for _ in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let first = worker(dir.path(), 0, None, &opts, true).await;
        let hold = first.hold(HOLD).unwrap();
        let token = hold.acquire().await.unwrap();
        let mut sink: Fence<&str> = Fence::new(voter_set(&hold).await);
        sink.accept(token, &hold.certificate().unwrap(), "before")
            .unwrap();
        let at = first.addrs()[0].clone();
        let (b, c) = tokio::join!(
            worker(dir.path(), 1, Some(&at), &opts, true),
            worker(dir.path(), 2, Some(&at), &opts, true),
        );
        let ids = {
            let mut ids = vec![first.id(), b.id(), c.id()];
            ids.sort_unstable();
            ids
        };
        let holds = [hold.clone(), b.hold(HOLD).unwrap(), c.hold(HOLD).unwrap()];
        until("every worker uses the three voters", || {
            holds.iter().all(|h| h.voters().as_ref() == Some(&ids))
        })
        .await;
        // The holder confirms its epoch on the new voters, and holds on.
        until("the holder's certificate is the new voters'", || {
            hold.certificate()
                .is_some_and(|c| c.token == token && c.votes.len() >= 2 && !c.moves.is_empty())
        })
        .await;
        assert_eq!(hold.confirm().await, Ok(token), "the holder kept its epoch");
        assert_eq!(hold.held(), Some(token), "the holder kept its epoch");
        let certificate = hold.certificate().unwrap();
        sink.accept(token, &certificate, "after").unwrap();
        // The next epoch is the new voters' to grant, and newer.
        // A voter that the release has not reached yet keeps the epoch for
        // the former holder, and may refuse an attempt: the next one goes.
        hold.release().await.unwrap();
        let mut later = None;
        for _ in 0..20 {
            match try_once(&holds[1]).await {
                Ok(t) => {
                    later = Some(t);
                    break;
                }
                Err(HoldError::Refused(_)) => {}
                Err(e) => panic!("the next attempt failed: {e:?}"),
            }
        }
        let later = later.expect("the next epoch is granted");
        assert!(later > token, "{later:?} after {token:?}");
        sink.accept(later, &holds[1].certificate().unwrap(), "next")
            .unwrap();
        for w in [b, c, first] {
            w.shutdown().await;
        }
    }
}

/// A machine hold has one instance per node: workers on two nodes hold
/// their node's hold at once, each voted on by the workers of its node
/// alone, and each certificate names its node's instance.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_hold_has_one_instance_per_node() {
    let dir = tempfile::tempdir().unwrap();
    let opts = options().scope(Scope::Machine);
    let start = |i: usize, node: &'static str, join: Option<String>| {
        let mut b = Worker::builder(SERVICE)
            .admit_any()
            .key_file(dir.path().join(format!("{i}.key")))
            .data_dir(dir.path().join(format!("{i}")))
            .node(node)
            .hold_with(HOLD, opts.clone());
        if let Some(at) = join {
            b = b.join(at);
        }
        async move { b.start().await.unwrap() }
    };
    let first = start(0, "a", None).await;
    let at = first.addrs()[0].clone();
    let mut workers = vec![first];
    for (i, node) in [(1, "a"), (2, "b"), (3, "b")] {
        workers.push(start(i, node, Some(at.clone())).await);
    }
    until("every worker sees every other", || {
        workers.iter().all(|w| w.peers().len() == 4)
    })
    .await;
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    let on_a = holds[0].acquire().await.unwrap();
    let on_b = holds[2].acquire().await.unwrap();
    assert!(holds[0].held() == Some(on_a) && holds[2].held() == Some(on_b));
    let mut node_a = [workers[0].id(), workers[1].id()];
    node_a.sort_unstable();
    let mut node_b = [workers[2].id(), workers[3].id()];
    node_b.sort_unstable();
    // Two workers on a node: one voter, odd, among them.
    let voters_a = holds[0].voters().unwrap();
    let voters_b = holds[2].voters().unwrap();
    assert!(voters_a.len() == 1 && node_a.contains(&voters_a[0]));
    assert!(voters_b.len() == 1 && node_b.contains(&voters_b[0]));
    let set_a = voter_set(&holds[0]).await;
    let set_b = voter_set(&holds[2]).await;
    assert_eq!(
        set_a.instance(),
        &Instance::new(SERVICE, HOLD, "machine/a", None)
    );
    assert_ne!(set_a.instance(), set_b.instance());
    // Node a's certificate passes a fence of node a's hold, not node b's.
    let cert_a = holds[0].certificate().unwrap();
    assert_eq!(Fence::<u8>::new(set_a).raise(on_a, &cert_a), Ok(()));
    assert!(Fence::<u8>::new(set_b).raise(on_a, &cert_a).is_err());
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn voters_keep_their_state_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let opts = options();
    let workers = group(dir.path(), 3, &opts, true).await;
    let hold = workers[0].hold(HOLD).unwrap();
    let before = hold.acquire().await.unwrap();
    let voters = hold.voters().unwrap();
    hold.release().await.unwrap();
    for w in workers {
        w.shutdown().await;
    }
    for i in 0..3 {
        assert!(
            dir.path()
                .join(i.to_string())
                .join("holds")
                .join("6c6561646572")
                .exists()
        );
    }

    // A data directory that keeps the voter's state in the older place,
    // `leases/`, has it moved on start.
    for i in 0..3 {
        let w = dir.path().join(i.to_string());
        std::fs::rename(w.join("holds"), w.join("leases")).unwrap();
    }

    // Every worker restarts with its key and its data directory, and votes
    // at once, for a newer epoch than any before.
    let workers = group(dir.path(), 3, &opts, true).await;
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    for l in &holds {
        assert_eq!(l.voters().as_ref(), Some(&voters), "the pin is stored");
    }
    let after = try_once(&holds[1]).await.unwrap();
    for i in 0..3 {
        let w = dir.path().join(i.to_string());
        assert!(w.join("holds").join("6c6561646572").exists());
        assert!(!w.join("leases").join("6c6561646572").exists());
    }
    assert!(after.epoch > before.epoch, "{after:?} after {before:?}");
    for w in workers {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_without_a_data_directory_do_not_vote() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(), false).await;
    let refused = try_once(&workers[0].hold(HOLD).unwrap()).await;
    assert_eq!(refused, Err(HoldError::Refused(Refusal::Recovering)));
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

/// Every worker's hold events, in the order they arrive, and how often each
/// came in a row at that worker: confirms come by the dozen.
struct Journal {
    events: Arc<Mutex<Vec<(usize, HoldEvent, u32)>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Journal {
    fn start(holds: &[Hold]) -> Self {
        let events = Arc::new(Mutex::new(Vec::<(usize, HoldEvent, u32)>::new()));
        let tasks = holds
            .iter()
            .enumerate()
            .map(|(i, hold)| {
                let (mut news, log) = (hold.watch(), events.clone());
                tokio::spawn(async move {
                    while let Ok(e) = news.recv().await {
                        let mut log = log.lock().unwrap();
                        match log.iter_mut().rev().find(|(at, ..)| *at == i) {
                            Some((_, last, times)) if *last == e => *times += 1,
                            _ => log.push((i, e, 1)),
                        }
                    }
                })
            })
            .collect();
        Journal { events, tasks }
    }

    fn text(&self) -> String {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .map(|(i, e, times)| format!("{i}: {times} x {e:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for Journal {
    /// Shows every event of a test that fails.
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", self.text());
        }
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Hands `hold` over to `to`, once a link has told this worker `to`'s
/// lifetime: until then the handover is refused, and nothing changes.
async fn hand_over(hold: &Hold, to: WorkerId) -> Result<(), HoldError> {
    for _ in 0..1_000 {
        match hold.handover(to).await {
            Err(HoldError::UnknownSuccessor) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            done => return done,
        }
    }
    panic!("never: a link tells the holder its successor's lifetime");
}

/// Every worker contends, as a service with one holder process per node
/// does. The first-ranked worker hands the hold to the second, which hands
/// it back, again and again: each successor holds the epoch it is handed,
/// or a newer one it asked for itself meanwhile, and keeps it, for the
/// worker that ranks last asks in vain and nobody else asks. A successor
/// never loses the hold unless it hands it on.
#[tokio::test(flavor = "multi_thread")]
async fn a_successor_keeps_the_hold_it_was_handed() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(), true).await;
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
    let order = succession(
        &GroupSalt::derive(SERVICE.as_bytes()),
        &workers[0].view(),
        HOLD.as_bytes(),
    );
    let index = |w: WorkerId| ids.iter().position(|&i| i == w).unwrap();
    let (a, b, c) = (index(order[0]), index(order[1]), index(order[2]));
    let journal = Journal::start(&holds);
    let mut contenders = tokio::task::JoinSet::new();
    for hold in &holds {
        let hold = hold.clone();
        contenders.spawn(async move { hold.acquire().await });
    }
    until("the first-ranked worker holds", || {
        holds[a].held().is_some()
    })
    .await;
    let mut held = holds[a].held().unwrap();
    for round in 0..8 {
        let (from, to) = if round % 2 == 0 { (a, b) } else { (b, a) };
        let mut news = holds[to].watch();
        let handed = hand_over(&holds[from], ids[to]).await;
        assert!(
            matches!(handed, Ok(()) | Err(HoldError::NoMajority)),
            "handover {round}: {handed:?}\n{}",
            journal.text()
        );
        let token = next(&mut news, |e| match e {
            HoldEvent::Held(t) => Some(t),
            _ => None,
        })
        .await;
        assert!(token > held, "handover {round}: {token:?} after {held:?}");
        held = token;
        // The voters confirm it to the successor from the first question on,
        // while the last-ranked worker keeps asking: a majority took the
        // handover before the successor heard of it.
        for question in 0..10 {
            assert_eq!(
                holds[to].confirm().await,
                Ok(token),
                "handover {round}, question {question}\n{}",
                journal.text()
            );
        }
        assert_eq!(holds[to].held(), Some(token));
        assert!(holds[c].held().is_none());
    }
    contenders.abort_all();
    for w in workers {
        w.shutdown().await;
    }
}

/// Every worker contends all along, as a service with one holder process
/// per node does: the first-ranked worker hands the hold to another and
/// asks for it again at once. Told by the first-ranked worker that it is
/// back, the successor hands the hold on, and the hold ends with the
/// first-ranked worker again, every time: someone always holds it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_handed_hold_returns_to_the_first_ranked_contender() {
    let dir = tempfile::tempdir().unwrap();
    let workers = group(dir.path(), 3, &options(), true).await;
    let holds: Vec<Hold> = workers.iter().map(|w| w.hold(HOLD).unwrap()).collect();
    let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
    let order = succession(
        &GroupSalt::derive(SERVICE.as_bytes()),
        &workers[0].view(),
        HOLD.as_bytes(),
    );
    let index = |w: WorkerId| ids.iter().position(|&i| i == w).unwrap();
    let a = index(order[0]);
    let recorder = Recorder::start(holds.clone());
    let journal = Journal::start(&holds);
    let mut contenders = tokio::task::JoinSet::new();
    for hold in &holds {
        let hold = hold.clone();
        contenders.spawn(async move { hold.acquire().await });
    }
    until("the first-ranked worker holds", || {
        holds[a].held().is_some()
    })
    .await;
    let mut held = holds[a].held().unwrap();
    for round in 0..6 {
        let to = index(order[1 + round % 2]);
        let handed = hand_over(&holds[a], ids[to]).await;
        assert!(
            matches!(handed, Ok(()) | Err(HoldError::NoMajority)),
            "handover {round}: {handed:?}\n{}",
            journal.text()
        );
        // The first-ranked worker contends again at once.
        let hold = holds[a].clone();
        contenders.spawn(async move { hold.acquire().await });
        for _ in 0..1_000 {
            if holds[a].held().is_some_and(|t| t > held) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            holds[a].held().is_some_and(|t| t > held),
            "handover {round}: the hold never returned\n{}",
            journal.text()
        );
        held = holds[a].held().unwrap();
    }
    contenders.abort_all();
    // Each epoch had one holder, and epochs only grew.
    recorder.check();
    for w in workers {
        w.shutdown().await;
    }
}
