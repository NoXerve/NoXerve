//! First sets that one replica alone pinned: a worker uses a key for the
//! first time while it reaches nobody, and crashes. No quorum belongs to
//! that set, and the workers that join later place the key over more
//! workers, on another one.
//!
//! A replica on the first one that holds nothing of it goes over once a
//! quorum belongs to the second. Nothing else says yet that the first one is
//! void. No write is lost for that, but a key may stop: the test that
//! expects a failure holds how; it fails once that is repaired, and then
//! expects none.

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::broadcast::error::RecvError;

use super::*;
use crate::Event;

/// The keys of a run, each used first by one worker alone.
const KEYS: u8 = 40;

/// How many runs a test makes, each from a seed of its own.
const RUNS: u64 = 3;

/// What went wrong, by keys: a key counts once in each.
#[derive(Debug, Default, PartialEq, Eq)]
struct Wrong {
    /// The write was not told done.
    unwritten: usize,
    /// A read ended without the write that was told done.
    lost: usize,
    /// A read failed.
    unread: usize,
    /// A read failed, though the write was told done.
    stopped: usize,
}

impl Wrong {
    /// Counts a key: whether its write was told done, and its reads.
    fn count(&mut self, done: bool, reads: &[Read]) {
        self.unwritten += usize::from(!done);
        self.lost += usize::from(done && reads.contains(&Read::Missed));
        let failed = reads.contains(&Read::Failed);
        self.unread += usize::from(failed);
        self.stopped += usize::from(done && failed);
    }
}

/// How a read ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Found,
    Missed,
    Failed,
}

/// The groups of these tests: a worker per machine, with one register.
/// Each machine's program does what a program must once its worker's
/// start was passed: it starts the worker again ([`Strays::keep_up`]).
#[derive(Clone)]
struct Strays {
    seed: u64,
    /// The replicas of a key, if the group has as many workers.
    replicas: usize,
    world: World,
    up: Arc<Mutex<BTreeMap<u64, (Home, Worker)>>>,
    /// How many starts the programs began again, since a later start of
    /// their worker passed them.
    again: Arc<AtomicUsize>,
}

impl Strays {
    fn new(seed: u64, world: &World, replicas: usize) -> Self {
        Self {
            seed,
            replicas,
            world: world.clone(),
            up: Arc::default(),
            again: Arc::default(),
        }
    }

    /// Starts a machine with the data directory `dir`, and waits until
    /// every worker sees all of them and has caught up. Another directory
    /// than it had is a loss of its state.
    async fn start_from(&self, machine: u64, dir: &str) {
        self.begin(machine, dir).await;
        self.becomes_whole().await;
    }

    async fn begin(&self, machine: u64, dir: &str) {
        let (home, worker) = self.launch(machine, dir).await;
        self.keep_up(machine, dir, &worker);
        self.up.lock().unwrap().insert(machine, (home, worker));
    }

    /// Starts the worker of `machine` with the data directory `dir`,
    /// through the others that are up.
    async fn launch(&self, machine: u64, dir: &str) -> (Home, Worker) {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder("org.example.strays")
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir(dir)
            .replicas(self.replicas)
            .register("sums")
            .driver(home.driver());
        let others: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
        for other in others.into_iter().filter(|&m| m != machine) {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("a start");
        (home, worker)
    }

    /// What the program of `machine` does once a member of the group knows
    /// a later start of its worker than `worker`'s, which then ends
    /// ([`Event::Superseded`]): it starts the worker again with its data
    /// directory, and that start goes on past the one the member knows. A
    /// worker that comes back without its state may be admitted by members
    /// that know none of its starts, as one that lost its own.
    fn keep_up(&self, machine: u64, dir: &str, worker: &Worker) {
        let (g, dir, mut events) = (self.clone(), dir.to_string(), worker.events());
        let start = worker.mesh().incarnation;
        self.world.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(Event::Superseded { .. }) => break,
                    Err(RecvError::Closed) => return,
                    _ => {}
                }
            }
            // The ended start stays in its place until the next is up.
            let home = {
                let up = g.up.lock().unwrap();
                match up.get(&machine) {
                    Some((home, w)) if w.mesh().incarnation == start => home.clone(),
                    // The test stopped this start meanwhile.
                    _ => return,
                }
            };
            g.world.crash(&home);
            g.again.fetch_add(1, Ordering::Relaxed);
            g.begin(machine, &dir).await;
        });
    }

    async fn becomes_whole(&self) {
        self.until("the group is whole", || self.is_whole()).await;
    }

    async fn until(&self, what: &str, holds: impl Fn() -> bool) {
        for _ in 0..1200 {
            if holds() {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        panic!("seed {}: not within two minutes: {what}", self.seed);
    }

    fn is_whole(&self) -> bool {
        let up = self.up.lock().unwrap();
        up.values()
            .all(|(_, w)| w.peers().len() == up.len() && !w.is_catching_up() && !w.mesh().is_over())
    }

    async fn start(&self, machine: u64) {
        self.start_from(machine, "data").await;
    }

    fn crash(&self, machine: u64) {
        let (home, worker) = self.up.lock().unwrap().remove(&machine).unwrap();
        self.world.crash(&home);
        drop(worker);
    }

    fn one(&self, machine: u64) -> Worker {
        self.up.lock().unwrap()[&machine].1.clone()
    }

    /// Worker `machine` reads each key for the first time while it is cut
    /// off, and crashes; then it comes back with its data.
    async fn uses_alone(&self, machine: u64) {
        let others: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
        let others = || others.iter().copied().filter(|&m| m != machine);
        for other in others() {
            self.world.cut(machine, other);
        }
        let (home, _) = self.up.lock().unwrap()[&machine].clone();
        for k in 0..KEYS {
            let worker = self.one(machine);
            home.driver().spawn(async move {
                let _ = worker.register("sums").unwrap().get(&[k]).await;
            });
        }
        drop(home);
        self.world.sleep(millis(60)).await;
        self.crash(machine);
        for other in others() {
            self.world.heal(machine, other);
        }
        self.start(machine).await;
    }

    /// Whether worker `machine` is told that it wrote key `k` first.
    async fn puts(&self, machine: u64, k: u8) -> bool {
        let sums = self.one(machine).register("sums").unwrap();
        let (key, value) = ([k], Value::Int(7));
        let put = sums.compare_and_set(&key, None, Some(&value), vec![]);
        matches!(put.await, Ok(Swap::Done))
    }

    /// Worker `machine` reads what was written to key `k`.
    async fn reads(&self, machine: u64, k: u8) -> Read {
        let read = self.one(machine).register("sums").unwrap().get(&[k]).await;
        match read {
            Ok(Some(r)) if r.value == Value::Int(7) => Read::Found,
            Ok(_) => Read::Missed,
            Err(_) => Read::Failed,
        }
    }

    /// Every worker up to `last` reads key `k`.
    async fn all_read(&self, last: u64, k: u8) -> Vec<Read> {
        let mut reads = Vec::new();
        for m in 1..=last {
            reads.push(self.reads(m, k).await);
        }
        reads
    }
}

/// Runs `scenario` from several seeds, and adds up what went wrong.
fn all_runs<F>(scenario: fn(Strays) -> F) -> Wrong
where
    F: Future<Output = Wrong> + Send + 'static,
{
    let mut all = Wrong::default();
    for seed in 1..=RUNS {
        let world = World::new(seed);
        let group = Strays::new(seed, &world, 3);
        let wrong = world.run(scenario(group));
        all.unwritten += wrong.unwritten;
        all.lost += wrong.lost;
        all.unread += wrong.unread;
        all.stopped += wrong.stopped;
    }
    let keys = RUNS * u64::from(KEYS);
    eprintln!("of {keys} keys went wrong: {all:?}");
    all
}

/// No key goes wrong in any run of `scenario`.
fn expect_none<F>(scenario: fn(Strays) -> F)
where
    F: Future<Output = Wrong> + Send + 'static,
{
    let wrong = all_runs(scenario);
    assert!(wrong == Wrong::default(), "keys went wrong: {wrong:?}");
}

/// Two workers, then four. Worker 1 alone pinned each key to the first two.
/// Worker 3 writes it while worker 2 is slow to hear of it, and worker 1
/// reads it.
async fn a_growth(g: Strays) -> Wrong {
    g.start(1).await;
    g.start(2).await;
    g.uses_alone(1).await;
    g.start(3).await;
    g.start(4).await;
    let mut wrong = Wrong::default();
    for k in 0..KEYS {
        g.world.cut(3, 2);
        let done = g.puts(3, k).await;
        let read = g.reads(1, k).await;
        g.world.heal(3, 2);
        wrong.count(done, &[read]);
        g.world.sleep(millis(500)).await;
    }
    wrong
}

/// Three workers, then five. Worker 1 alone pinned each key to the first
/// three, and then worker 2 loses its state: it cannot tell whether it
/// pinned them too.
async fn a_recovery(g: Strays) -> Wrong {
    for m in 1..=3 {
        g.start(m).await;
    }
    g.uses_alone(1).await;
    for m in 4..=5 {
        g.start(m).await;
    }
    g.crash(2);
    g.start_from(2, "empty").await;
    g.world.sleep(millis(10_000)).await;
    let mut wrong = Wrong::default();
    for k in 0..KEYS {
        let done = g.puts(4, k).await;
        wrong.count(done, &g.all_read(5, k).await);
    }
    wrong
}

/// Worker 1 alone pinned each key to the first three of five workers, and
/// worker 2 alone to a set of the first four. Everyone is up, and a key
/// counts that no worker can read in the end.
async fn two_strays(g: Strays) -> Wrong {
    for m in 1..=3 {
        g.start(m).await;
    }
    g.uses_alone(1).await;
    g.start(4).await;
    g.uses_alone(2).await;
    g.start(5).await;
    let mut wrong = Wrong::default();
    for k in 0..KEYS {
        let mut read = false;
        for _ in 0..3 {
            for m in 1..=5 {
                let sums = g.one(m).register("sums").unwrap();
                read = sums.get(&[k]).await.is_ok();
            }
            g.world.sleep(millis(2_000)).await;
        }
        wrong.unread += usize::from(!read);
    }
    wrong
}

/// Worker 1 alone pinned each key to the first three of four workers. Every
/// key is written and read, and then worker 4 goes down: the others are up,
/// three replicas or two of three for every key.
async fn one_down(g: Strays) -> Wrong {
    for m in 1..=3 {
        g.start(m).await;
    }
    g.uses_alone(1).await;
    g.start(4).await;
    let mut done = Vec::new();
    for k in 0..KEYS {
        done.push(g.puts(4, k).await);
        g.all_read(4, k).await;
    }
    g.world.sleep(millis(10_000)).await;
    g.crash(4);
    g.world.sleep(millis(10_000)).await;
    let mut wrong = Wrong::default();
    for (k, done) in (0..KEYS).zip(done) {
        let reads = g.all_read(3, k).await;
        wrong.count(done, &reads);
    }
    wrong
}

/// Workers 1 to `size` use each key while worker 1 is down, so one replica
/// misses the first use: half of the keys are written, and half only read.
/// Worker 1 comes back, `joins` more workers join, and worker 2 loses its
/// state. Returns how many keys it cannot tell its set of.
async fn wait_after_a_loss(g: Strays, size: u64, joins: u64) -> usize {
    for m in 1..=size {
        g.start(m).await;
    }
    g.crash(1);
    for k in 0..KEYS {
        match k % 2 {
            0 => assert!(g.puts(3, k).await, "seed {}: key {k}", g.seed),
            _ => assert_eq!(g.reads(3, k).await, Read::Missed, "key {k}"),
        }
    }
    for m in [1].into_iter().chain(size + 1..=size + joins) {
        g.start(m).await;
    }
    g.crash(2);
    g.start_from(2, "empty").await;
    g.world.sleep(millis(10_000)).await;
    g.one(2).unresolved()
}

/// Counts the keys that wait in the runs of [`wait_after_a_loss`].
fn waiting(size: u64, joins: u64) -> usize {
    let runs = (1..=RUNS).map(|seed| {
        let world = World::new(seed);
        let group = Strays::new(seed, &world, 3);
        world.run(wait_after_a_loss(group, size, joins))
    });
    let waiting = runs.sum();
    let keys = RUNS * u64::from(KEYS);
    eprintln!("{size} workers, then {joins} more: {waiting} of {keys} keys wait");
    waiting
}

/// A group that nobody joined: placement still gives every first set, so no
/// key waits after a loss, though a replica of each missed its first use.
#[test]
fn no_key_waits_after_a_loss_in_a_group_that_nobody_joined() {
    assert_eq!((waiting(3, 0), waiting(5, 0)), (0, 0));
}

/// With a worker more, half of the keys still find their set, by the value
/// that another replica holds. A key that was only read may wait: nothing
/// tells its set from a stray one.
#[test]
fn only_keys_never_written_wait_after_a_join_and_a_loss() {
    let waiting = waiting(3, 1);
    assert!(
        waiting <= usize::from(KEYS) / 2 * RUNS as usize,
        "{waiting}"
    );
}

/// Worker 1 alone writes each key, two more join, and then worker 1 loses
/// its state. Every worker reads some of the keys, twice.
async fn the_only_replica_is_lost(g: Strays) -> Vec<Read> {
    g.start(1).await;
    for k in 0..KEYS {
        assert!(g.puts(1, k).await, "key {k}");
    }
    for m in 2..=3 {
        g.start(m).await;
    }
    g.crash(1);
    g.start_from(1, "empty").await;
    g.world.sleep(millis(10_000)).await;
    assert_eq!(g.one(1).unresolved(), usize::from(KEYS));
    let mut reads = Vec::new();
    for k in [0, 1, 2, 0, 1, 2] {
        reads.extend(g.all_read(3, k).await);
    }
    reads
}

/// The value is gone with the only replica, and everyone is told: the
/// workers that joined learned the key's set of one. No read finds the key
/// as if it was never written.
#[test]
fn the_loss_of_an_only_replica_is_told() {
    for replicas in [1, 3] {
        let world = World::new(1);
        let group = Strays::new(1, &world, replicas);
        let reads = world.run(the_only_replica_is_lost(group));
        assert!(reads.iter().all(|r| *r == Read::Failed), "{reads:?}");
    }
}

/// With `replicas = 1`, a key first used after everyone joined is known to
/// its replica alone. Once that one lost its state, nobody can tell that
/// the key was ever written, and it reads as a new one.
#[test]
fn a_key_that_only_its_lost_replica_knew_reads_as_new() {
    let world = World::new(1);
    let g = Strays::new(1, &world, 1);
    let reads = world.run(async move {
        for m in 1..=3 {
            g.start(m).await;
        }
        for k in 0..KEYS {
            assert!(g.puts(3, k).await, "key {k}");
        }
        g.crash(2);
        g.start_from(2, "empty").await;
        let mut reads = Vec::new();
        for k in 0..KEYS {
            reads.extend(g.all_read(3, k).await);
        }
        reads
    });
    let missed = reads.iter().filter(|r| **r == Read::Missed).count();
    eprintln!("{missed} of {} reads missed the write", reads.len());
    assert!(missed > 0 && !reads.contains(&Read::Failed));
}

/// No write is lost. Some are not told done: worker 3 cannot reach worker
/// 2, and worker 1's replica counts in the key's set only once a quorum
/// belongs to that set without it.
#[test]
fn a_growth_does_not_revive_a_stray_first_set() {
    let wrong = all_runs(a_growth);
    assert!(wrong.lost == 0 && wrong.unread == 0, "{wrong:?}");
}

/// No write is lost, and every worker reads every key that was written. A
/// key stops before its first write whose set over all five holds both
/// worker 1, which is on the stray set, and worker 2, which waits for a
/// quorum of the others.
#[test]
fn a_recovery_does_not_revive_a_stray_first_set() {
    let wrong = all_runs(a_recovery);
    assert!(wrong.lost == 0 && wrong.stopped == 0, "{wrong:?}");
}

/// A replica goes over to the key's set only if a quorum belongs to it
/// without that replica. With two replicas on two stray sets, one is left.
#[test]
#[should_panic(expected = "keys went wrong")]
fn two_stray_first_sets_block_a_key() {
    expect_none(two_strays);
}

/// Worker 1's replica holds nothing of the stray set, so it goes over to
/// the key's set as soon as a request names that one, and counts there once
/// worker 4 is down.
#[test]
fn a_replica_leaves_a_stray_first_set() {
    expect_none(one_down);
}

/// Each key grows from three workers to five while worker 2 is cut off, and
/// the others go down one by one. Workers 1 and 3 come back without their
/// state while only worker 2 is up, which says the key is on the first
/// three. Their catch-ups wait, and name whom they wait for, so each key is
/// read again only if workers 1 and 3 take in the wider set once workers 4
/// and 5 are back. Worker 1, which knows none of 3's starts, may admit 3 at
/// a start that the one worker 2 knows passes: 3 then starts again
/// ([`admitted_by_one_that_knows_none_of_its_starts`]).
async fn a_growth_heard_of_late(g: Strays) -> Wrong {
    for m in 1..=3 {
        g.start(m).await;
    }
    for k in 0..3 {
        assert!(g.puts(3, k).await, "seed {}: key {k}", g.seed);
    }
    for m in 4..=5 {
        g.start(m).await;
    }
    for m in [1, 3, 4, 5] {
        g.world.cut(2, m);
    }
    for k in 0..3 {
        assert_eq!(g.reads(4, k).await, Read::Found, "seed {}", g.seed);
    }
    for m in [1, 3, 4, 5] {
        g.world.heal(2, m);
    }
    for m in [4, 5, 3, 1] {
        g.crash(m);
        let (two, left) = (g.one(2), g.up.lock().unwrap().len().max(2));
        g.until("worker 2 sees it gone", || two.peers().len() == left)
            .await;
    }
    for m in [1, 3] {
        g.begin(m, "empty").await;
        let worker = g.one(m);
        // Its catch-up waits for the workers it asks, each of which
        // answers only in part, and names them: worker 2 for worker 1, and
        // workers 1 and 2 for worker 3.
        let asked: &[u64] = if m == 1 { &[2] } else { &[1, 2] };
        let mut named: Vec<_> = asked.iter().map(|&a| g.one(a).id()).collect();
        named.sort_unstable();
        let waits = || worker.mesh().state.catch_up_blocked(worker.mesh()) == named;
        g.until("a worker's catch-up is told whom it waits for", waits)
            .await;
    }
    for m in [4, 5] {
        g.start(m).await;
    }
    g.world.sleep(millis(10_000)).await;
    let mut wrong = Wrong::default();
    for k in 0..3 {
        wrong.count(true, &g.all_read(5, k).await);
    }
    for m in [1, 3] {
        assert_eq!(g.one(m).unresolved(), 0, "seed {}: worker {m}", g.seed);
    }
    wrong
}

/// Worker 3 comes back without its state while it is cut off from worker
/// 2, which knows its last start, so only worker 1 admits it, which lost
/// its own state. If 1 knows none of 3's starts, 3 goes on as a start of
/// the same count as the last, which that one passes (protocol.md, section
/// 2.5). Once 3 reaches 2, 2 refuses it, 3 ends, and its program starts it
/// again: past the start that 2 knows. But 1 joined through 2 after 3 was
/// declared dead, and the list 2 gave it may hold the tombstone of 3's last
/// start, which names that start: then 1 admits 3 past it at once. Either
/// way 3 ends on a later start than its last, and the group becomes whole.
async fn admitted_by_one_that_knows_none_of_its_starts(g: Strays) {
    for m in 1..=3 {
        g.start(m).await;
    }
    let last = g.one(3).mesh().incarnation;
    for m in [3, 1] {
        g.crash(m);
        let (two, left) = (g.one(2), g.up.lock().unwrap().len().max(2));
        g.until("worker 2 sees it gone", || two.peers().len() == left)
            .await;
    }
    g.start_from(1, "empty").await;
    g.world.cut(2, 3);
    g.begin(3, "empty").await;
    let admitted = g.one(3).mesh().incarnation;
    let count = |incarnation: u64| incarnation >> 32;
    assert!(count(admitted) >= count(last), "seed {}", g.seed);
    let passed = count(admitted) == count(last);
    eprintln!(
        "seed {}: worker 3 admitted {}",
        g.seed,
        match passed {
            true => "at the start that was passed",
            false => "past its last start, by the tombstone",
        }
    );
    assert_eq!(g.again.load(Ordering::Relaxed), 0, "seed {}", g.seed);
    g.world.heal(2, 3);
    g.becomes_whole().await;
    let again = g.again.load(Ordering::Relaxed);
    assert_eq!(again, usize::from(passed), "seed {}", g.seed);
    let now = g.one(3).mesh().incarnation;
    assert!(count(now) > count(last), "seed {}", g.seed);
}

#[test]
fn a_worker_admitted_at_a_start_that_was_passed_starts_again() {
    for seed in 1..=RUNS {
        let world = World::new(seed);
        world.run(admitted_by_one_that_knows_none_of_its_starts(Strays::new(
            seed, &world, 3,
        )));
    }
}

#[test]
fn a_recovery_takes_in_a_growth_it_hears_of_late() {
    let runs = (1..=RUNS).map(|seed| {
        let world = World::new(seed);
        let group = Strays::new(seed, &world, 5);
        world.run(a_growth_heard_of_late(group))
    });
    for wrong in runs {
        assert_eq!(wrong, Wrong::default());
    }
}
