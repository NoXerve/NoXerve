//! Register keys that grow from three replicas to five, all at once, while
//! messages are late or lost and the workers that grow them crash.
//!
//! Three workers use many keys of a register that declares five replicas,
//! so each key is pinned to the three. Each crashes once in the middle of
//! its writes, which leaves values on some replicas that no write was told
//! done of, and comes back. Two more join by the rule. Then, key
//! by key, every worker uses a key at once: it grows to all five, by growths
//! of several workers that meet each other. Meanwhile what goes one way
//! between two machines is held for up to some seconds, links break and lose
//! what is under way, and a worker crashes. A key is a counter of its own,
//! so an addition told done that a later read misses is seen at once.
//!
//! A read that would miss one needs the right replicas to answer, which a
//! run seldom gives. So the test also asks what any read would find: it
//! copies the replicas of the workers that are up, and runs the register's
//! own read against every majority of every set that one is pinned to.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noxerve_replication::register::{Config, Operation, Outcome, RegisterReplica, Tag};

use super::tests::{millis, seeds};
use super::*;
use crate::replicas::Replicas;
use crate::worker::Swap;
use crate::{Value, Worker, WorkerId};

mod first_uses;
mod losses;
mod update;

/// The machines of the first three workers, and of all.
const FIRST: u64 = 3;
const ALL: u64 = 5;

/// The keys, each a growth of its own.
const KEYS: u64 = 40;

/// After how long one more key is used again: the first use grows it.
const PACE: u64 = 200;

/// The workers' programs: how many operations each runs at once.
const HANDS: u64 = 8;

/// Additions to one key: those begun, and those told done.
#[derive(Clone, Copy, Debug, Default)]
struct Additions {
    begun: i64,
    done: i64,
}

#[derive(Clone)]
struct Group {
    /// How many replicas a key has.
    replicas: usize,
    /// Whether its workers run the hold `lead` too.
    hold: bool,
    seed: u64,
    world: World,
    up: Arc<Mutex<BTreeMap<u64, (Home, Worker)>>>,
    keys: Arc<Mutex<BTreeMap<u64, Additions>>>,
    /// What the keys met, by what it was: the keys it befell.
    met: Arc<Mutex<BTreeMap<&'static str, BTreeSet<u64>>>>,
    /// How the operations of a scripted run ended, by name.
    ends: Arc<Mutex<BTreeMap<&'static str, String>>>,
    /// The newest tag each replica had, by key and worker.
    tags: Arc<Mutex<BTreeMap<(u64, WorkerId), Tag>>>,
    /// What befell the group, for a failure's report.
    log: Arc<Mutex<Vec<String>>>,
}

impl Group {
    fn new(seed: u64, replicas: u64, world: &World) -> Self {
        Self {
            replicas: replicas as usize,
            hold: false,
            seed,
            world: world.clone(),
            up: Arc::default(),
            keys: Arc::default(),
            met: Arc::default(),
            tags: Arc::default(),
            ends: Arc::default(),
            log: Arc::default(),
        }
    }

    fn befell(&self, what: &str) {
        let line = format!("{:?}: {what}", self.world.now());
        self.log.lock().unwrap().push(line);
    }

    fn workers(&self) -> Vec<(u64, Worker)> {
        let up = self.up.lock().unwrap();
        up.iter().map(|(&m, (_, w))| (m, w.clone())).collect()
    }

    async fn start(&self, machine: u64) {
        self.start_from(machine, "data").await;
    }

    /// Starts a machine with the data directory `dir`: another one than it
    /// had is a loss of its state.
    async fn start_from(&self, machine: u64, dir: &str) {
        if let Err(e) = self.start_or(machine, dir).await {
            panic!("machine {machine}: {e}");
        }
    }

    /// Starts a machine with the data directory `dir`, or says why its
    /// start ended before it joined.
    async fn start_or(&self, machine: u64, dir: &str) -> Result<(), String> {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder("org.example.growths")
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir(dir)
            .replicas(self.replicas)
            .register("sums")
            .driver(home.driver());
        if self.hold {
            builder = builder.hold("lead");
        }
        for (other, _) in self.workers() {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.map_err(|e| e.to_string())?;
        self.befell(&format!("machine {machine} joins as {}", worker.id()));
        self.up.lock().unwrap().insert(machine, (home, worker));
        Ok(())
    }

    fn crash(&self, machine: u64) {
        let gone = self.up.lock().unwrap().remove(&machine);
        if let Some((home, worker)) = gone {
            self.befell(&format!("machine {machine} crashes"));
            self.world.crash(&home);
            drop(worker);
        }
    }

    /// Waits until `ready` holds, for at most a minute of the world's time;
    /// then prints what befell and panics, naming `what`.
    async fn until(&self, what: &str, ready: impl Fn() -> bool) {
        for _ in 0..600 {
            if ready() {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        for line in self.log.lock().unwrap().iter() {
            eprintln!("{line}");
        }
        panic!("seed {}: {what} not after a minute", self.seed);
    }

    /// Waits until every worker sees every other and has caught up.
    async fn whole(&self, size: u64) {
        for _ in 0..600 {
            let workers = self.workers();
            let whole = |w: &Worker| w.peers().len() as u64 == size && !w.is_catching_up();
            if workers.len() as u64 == size && workers.iter().all(|(_, w)| whole(w)) {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        for line in self.log.lock().unwrap().iter() {
            eprintln!("{line}");
        }
        for (m, w) in self.workers() {
            eprintln!(
                "{m}: catching up {}, sees {:?}",
                w.is_catching_up(),
                w.peers()
            );
        }
        panic!("seed {}: not whole after a minute", self.seed);
    }

    /// Reads a key on `worker`: no addition told done before the read is
    /// missing from it.
    async fn read(&self, machine: u64, worker: &Worker, key: u64) -> Option<i64> {
        let done = self.keys.lock().unwrap().entry(key).or_default().done;
        let name = key.to_be_bytes();
        let found = worker.register("sums").unwrap().get(&name).await.ok()?;
        let found = match found.map(|r| r.value) {
            Some(Value::Int(n)) => n,
            _ => 0,
        };
        if found < done {
            let what = format!("machine {machine} read {found}");
            self.missed(key, done, &what);
        }
        Some(found)
    }

    /// A read gives less than the additions told done.
    fn missed(&self, key: u64, done: i64, what: &str) -> ! {
        for line in self.log.lock().unwrap().iter() {
            eprintln!("{line}");
        }
        for (m, w) in self.workers() {
            let state = &w.mesh().state;
            eprintln!("{m}: {}", state.sets_of("sums", &key.to_be_bytes()));
            eprintln!("{m}: {:?}", state.replica_of("sums", &key.to_be_bytes()));
        }
        panic!(
            "seed {}, {:?}: {what} from key {key} after {done} additions were told done",
            self.seed,
            self.world.now(),
        );
    }

    /// Notes what a key met that a growth must get right.
    fn note(&self, key: u64, replicas: &BTreeMap<WorkerId, RegisterReplica<Vec<u8>>>) {
        let mut met = self.met.lock().unwrap();
        let mut saw = |what| met.entry(what).or_default().insert(key);
        let small = replicas.values().filter(|r| r.set().len() as u64 == FIRST);
        let first: BTreeSet<Tag> = small.map(RegisterReplica::tag).collect();
        let seals: Vec<_> = (replicas.values())
            .filter_map(|r| r.durable().sealed.as_ref())
            .filter(|s| s.to.len() as u64 == ALL)
            .collect();
        if seals.is_empty() && first.len() > 1 {
            saw("a write unfinished as the growth begins");
        }
        if seals.len() == 1 {
            saw("one replica sealed");
        }
        let ballots: BTreeSet<Tag> = seals.iter().map(|s| s.ballot).collect();
        if ballots.len() > 1 {
            saw("seals of two growths");
        }
        let sealed: BTreeSet<Tag> = seals.iter().map(|s| s.tag).collect();
        if sealed.len() > 1 {
            saw("seals of two values");
        }
        let mut tags = self.tags.lock().unwrap();
        for (&w, r) in replicas {
            let last = tags.insert((key, w), r.tag());
            if last.is_some_and(|t| t > r.tag()) {
                saw("a replica put back");
            }
        }
    }

    /// Runs a read of a key against copies of the replicas as they are now,
    /// for every set one of them is pinned to and every majority of it:
    /// none misses an addition told done.
    fn check_reads(&self, key: u64) {
        let done = self.keys.lock().unwrap().entry(key).or_default().done;
        let replicas: BTreeMap<WorkerId, RegisterReplica<Vec<u8>>> = (self.workers().iter())
            .filter_map(|(_, w)| {
                let replica = w.mesh().state.replica_of("sums", &key.to_be_bytes())?;
                Some((w.id(), replica))
            })
            .collect();
        self.note(key, &replicas);
        let sets: BTreeSet<Vec<WorkerId>> = replicas.values().map(|r| r.set().to_vec()).collect();
        for set in sets.into_iter().filter(|s| !s.is_empty()) {
            let up: Vec<WorkerId> = (set.iter().copied())
                .filter(|w| replicas.contains_key(w))
                .collect();
            for some in 0_u32..1 << up.len() {
                let asked: Vec<WorkerId> = (up.iter().enumerate())
                    .filter(|(i, _)| some & (1 << i) != 0)
                    .map(|(_, &w)| w)
                    .collect();
                if asked.len() != set.len() / 2 + 1 {
                    continue;
                }
                if let Some(found) = read_of(&replicas, &set, &asked)
                    && found < done
                {
                    let what = format!("a read that {asked:?} of {set:?} answer gives {found}");
                    self.missed(key, done, &what);
                }
            }
        }
    }

    /// Adds one to a key on `worker`.
    async fn add(&self, machine: u64, worker: &Worker, key: u64) {
        let Some(found) = self.read(machine, worker, key).await else {
            return;
        };
        let note = |begun, done| {
            let mut keys = self.keys.lock().unwrap();
            let k = keys.entry(key).or_default();
            k.begun += begun;
            k.done += done;
        };
        let sums = worker.register("sums").unwrap();
        let name = key.to_be_bytes();
        let held = (found > 0).then_some(Value::Int(found));
        let next = Value::Int(found + 1);
        note(1, 0);
        match sums
            .compare_and_set(&name, held.as_ref(), Some(&next), vec![])
            .await
        {
            Ok(Swap::Done) => {
                note(0, 1);
                self.check_reads(key);
            }
            Ok(Swap::Found(_)) => note(-1, 0),
            Err(_) => {}
        }
    }

    /// How many keys have come into use since `from`.
    fn used(&self, from: Duration) -> u64 {
        let used = (self.world.now() - from).as_millis() / u128::from(PACE);
        KEYS.min(u64::try_from(used).unwrap() + 1)
    }

    /// Uses the keys on `machine` from `from` until `end`, some at once, and
    /// the last ones that came into use most.
    fn programs(&self, machine: u64, (from, end): (Duration, Duration)) {
        let up = self.up.lock().unwrap();
        let (home, worker) = up[&machine].clone();
        drop(up);
        for _ in 0..HANDS {
            let (group, worker) = (self.clone(), worker.clone());
            let program = async move {
                while group.world.now() < end {
                    let used = group.used(from);
                    let last = if group.world.draw(3) == 0 { used } else { 2 };
                    let key = used - 1 - group.world.draw(last.min(used));
                    if group.world.draw(2) == 0 {
                        group.add(machine, &worker, key).await;
                    } else {
                        group.read(machine, &worker, key).await;
                    }
                    let pause = millis(group.world.draw(40));
                    group.world.sleep(pause).await;
                }
            };
            home.driver().spawn(program);
        }
    }

    /// What befalls the links and the workers until `end`.
    async fn faults(&self, (from, end): (Duration, Duration)) {
        let mut down = None;
        while self.world.now() < end {
            let a = 1 + self.world.draw(ALL);
            let b = 1 + (a + self.world.draw(ALL - 1)) % ALL;
            match self.world.draw(12) {
                0..7 => {
                    let wait = millis(50 + self.world.draw(2_500));
                    self.befell(&format!("from {a} to {b} all waits for {wait:?}"));
                    self.world.stall_way(a, b, wait);
                }
                7..10 => {
                    self.befell(&format!("the links of {a} and {b} break"));
                    self.world.snap(a, b);
                }
                _ => match down.take() {
                    None => {
                        self.crash(a);
                        down = Some(a);
                    }
                    Some(a) => {
                        self.start(a).await;
                        self.programs(a, (from, end));
                    }
                },
            }
            self.world.sleep(millis(self.world.draw(250))).await;
        }
        if let Some(a) = down {
            self.start(a).await;
        }
    }
}

/// What a read of `set` gives when only `asked` answer, if it ends.
fn read_of(
    replicas: &BTreeMap<WorkerId, RegisterReplica<Vec<u8>>>,
    set: &[WorkerId],
    asked: &[WorkerId],
) -> Option<i64> {
    let mut replicas: BTreeMap<WorkerId, RegisterReplica<Vec<u8>>> =
        (asked.iter()).map(|w| (*w, replicas[w].clone())).collect();
    let epoch = replicas.values().map(RegisterReplica::epoch).max()?;
    let config = Config::majority(set.iter().copied()).ok()?;
    // A client that is no worker of the group.
    let client = (1, 1);
    let (mut read, out) = Operation::read(client, config, epoch, 1);
    let mut requests = VecDeque::from(out);
    while let Some((to, request)) = requests.pop_front() {
        if let Some(replica) = replicas.get_mut(&to) {
            // A notice gets no answer.
            if let Some(reply) = replica.handle(client.0, set, request) {
                requests.extend(read.handle(to, reply));
            }
        }
    }
    match read.outcome()? {
        Outcome::Read { value, .. } => match Replicas::value_of(value.clone()) {
            Some(Value::Int(n)) => Some(n),
            _ => Some(0),
        },
        _ => None,
    }
}

/// One run: the additions told done, and the keys that all five keep.
fn run(seed: u64) -> (i64, usize) {
    let world = World::new(seed);
    let group = Group::new(seed, ALL, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=FIRST {
            group.start(machine).await;
            group.whole(machine).await;
        }
        for key in 0..KEYS {
            let (machine, worker) = group.workers()[(key % FIRST) as usize].clone();
            group.add(machine, &worker, key).await;
        }
        for machine in 1..=FIRST {
            let (home, worker) = group.up.lock().unwrap()[&machine].clone();
            for key in 0..KEYS {
                let (group, worker) = (group.clone(), worker.clone());
                home.driver().spawn(async move {
                    group.world.sleep(millis(group.world.draw(60))).await;
                    group.add(machine, &worker, key).await;
                });
            }
            drop((home, worker));
            world.sleep(millis(world.draw(100))).await;
            group.crash(machine);
            group.start(machine).await;
            group.whole(FIRST).await;
        }
        for machine in FIRST + 1..=ALL {
            group.start(machine).await;
            group.whole(machine).await;
        }
        let from = world.now();
        let time = (from, from + millis(KEYS * PACE));
        for machine in 1..=ALL {
            group.programs(machine, time);
        }
        let reads = group.clone();
        world.spawn(async move {
            while reads.world.now() < time.1 {
                reads.world.sleep(millis(3)).await;
                let used = reads.used(from);
                for key in used.saturating_sub(6)..used {
                    reads.check_reads(key);
                }
            }
        });
        group.faults(time).await;
        group.whole(ALL).await;
        // The operations under way end.
        world.sleep(millis(35_000)).await;
        let keys = group.keys.lock().unwrap().clone();
        for (&key, additions) in &keys {
            let mut sums = Vec::new();
            for (machine, worker) in group.workers() {
                let sum = group.read(machine, &worker, key).await;
                sums.push(sum.unwrap_or_else(|| {
                    panic!("seed {seed}: without faults, {machine} cannot read key {key}")
                }));
            }
            assert!(
                sums.iter()
                    .all(|s| (additions.done..=additions.begun).contains(s)),
                "seed {seed}: key {key} is read as {sums:?} after {additions:?}"
            );
        }
        let (_, one) = group.workers().remove(0);
        let grown = (0..KEYS).filter(|key| {
            let replica = one.mesh().state.replica_of("sums", &key.to_be_bytes());
            replica.is_some_and(|r| r.set().len() as u64 == ALL)
        });
        for (what, keys) in group.met.lock().unwrap().iter() {
            eprintln!("met {}: {what}", keys.len());
        }
        (keys.values().map(|k| k.done).sum(), grown.count())
    })
}

#[test]
fn keys_that_grow_from_three_to_five_lose_no_write() {
    let (seeds, usual) = seeds();
    let (mut done, mut grown) = (0, 0);
    for seed in seeds.take(if usual { 2 } else { usize::MAX }) {
        let ended = run(seed);
        eprintln!("seed {seed}: {ended:?}");
        done += ended.0;
        grown += ended.1;
    }
    if usual {
        assert!(done > 400, "{done} additions");
        assert!(grown > 40, "{grown} keys grew");
    }
}

/// The kind of a register request that a frame carries.
fn request_of(frame: &wire::Frame) -> Option<&'static str> {
    let wire::Frame::State(frame) = frame else {
        return None;
    };
    let wire::StateMessage::RegisterRequest { request, .. } = &frame.message else {
        return None;
    };
    Some(match request {
        wire::RegisterRequest::Freeze { .. } => "freeze",
        wire::RegisterRequest::Seal { .. } => "seal",
        wire::RegisterRequest::Store { .. } => "store",
        _ => "other",
    })
}

impl Group {
    fn one(&self, machine: u64) -> Worker {
        self.up.lock().unwrap()[&machine].1.clone()
    }

    /// The replica of the only key on a machine.
    fn replica(&self, machine: u64) -> Option<RegisterReplica<Vec<u8>>> {
        self.one(machine).mesh().state.replica_of("sums", b"key")
    }

    fn holds(&self, machine: u64) -> Option<Value> {
        let replica = self.replica(machine)?;
        Replicas::value_of(replica.value().cloned())
    }

    async fn reaches(&self, what: &str, ready: impl Fn() -> bool) {
        for _ in 0..20_000 {
            if ready() {
                self.befell(what);
                return;
            }
            self.world.sleep(millis(1)).await;
        }
        for line in self.log.lock().unwrap().iter() {
            eprintln!("{line}");
        }
        for (m, _) in self.workers() {
            eprintln!("{m}: {:?}", self.replica(m));
        }
        panic!("not reached: {what}");
    }

    /// Starts one compare-and-set on a machine, or a read, and notes how it
    /// ends under `name`.
    fn begin(&self, machine: u64, name: &'static str, swap: Option<(i64, i64)>) {
        let (home, worker) = self.up.lock().unwrap()[&machine].clone();
        let group = self.clone();
        home.driver().spawn(async move {
            let sums = worker.register("sums").unwrap();
            let ended = match swap {
                Some((from, to)) => {
                    let held = (from > 0).then_some(Value::Int(from));
                    let next = Value::Int(to);
                    let swap = sums.compare_and_set(b"key", held.as_ref(), Some(&next), vec![]);
                    match swap.await {
                        Ok(Swap::Done) => "done".to_string(),
                        Ok(Swap::Found(found)) => format!("found {:?}", found.map(|r| r.value)),
                        Err(f) => format!("failed: {f}"),
                    }
                }
                None => match sums.get(b"key").await {
                    Ok(found) => format!("read {:?}", found.map(|r| r.value)),
                    Err(f) => format!("failed: {f}"),
                },
            };
            group.befell(&format!("{name} on machine {machine}: {ended}"));
            group.ends.lock().unwrap().insert(name, ended);
        });
    }

    fn end_of(&self, name: &str) -> Option<String> {
        self.ends.lock().unwrap().get(name).cloned()
    }
}

/// A growth's seal that arrives late takes no write back. Every frame is
/// held only as a link may hold it: what goes one way between two machines
/// waits, in order, and then arrives.
///
/// Workers 1 to 3 keep the key, and 3 alone holds an unfinished write of 2.
/// The growth of 4 freezes 1 and 2, so it has 1 as the value, seals 1
/// alone, and its owner crashes. The growth of 5 freezes 2 and 3, so it has
/// 2 as the value; they seal, and it ends. Then 3 writes 3, which 1, 3 and
/// 4 store. Only now does worker 5's seal reach 1. A read that 1, 2 and 5
/// answer must give 3.
#[test]
fn a_seal_that_comes_late_takes_no_write_back() {
    let world = World::new(1);
    let group = Group::new(1, ALL, &world);
    let last = world.run({
        let (world, group) = (world.clone(), group.clone());
        async move {
            let sealed = |m| {
                let replica = group.replica(m);
                replica.is_some_and(|r| r.durable().sealed.is_some())
            };
            for machine in 1..=FIRST {
                group.start(machine).await;
                group.whole(machine).await;
            }
            group.begin(1, "first", Some((0, 1)));
            let stored = || (1..=FIRST).all(|m| group.holds(m) == Some(Value::Int(1)));
            group.reaches("1 to 3 hold 1", stored).await;

            world.hold(|from, _, f| from == 3 && request_of(f) == Some("store"));
            group.begin(3, "unfinished", Some((1, 2)));
            let alone = || group.holds(3) == Some(Value::Int(2));
            group.reaches("3 alone holds 2", alone).await;
            world.sleep(millis(50)).await;
            group.crash(3);
            world.hold(|_, _, _| false);
            world.pass(3, 1);
            world.pass(3, 2);
            for machine in FIRST..=ALL {
                group.start(machine).await;
                group.whole(machine).await;
            }
            assert_eq!(group.holds(1), Some(Value::Int(1)));
            assert_eq!(group.holds(2), Some(Value::Int(1)));
            assert_eq!(group.holds(3), Some(Value::Int(2)));

            // The growth of 4: its seal goes to 1 alone.
            world.stop(4, 3);
            world.hold(|from, to, f| (from, to) == (4, 2) && request_of(f) == Some("seal"));
            group.begin(4, "growth of 4", None);
            group.reaches("1 sealed", || sealed(1)).await;
            group.crash(4);
            assert!(!sealed(2) && !sealed(3));
            world.hold(|_, _, _| false);
            world.pass(4, 2);
            world.pass(4, 3);
            group.start(4).await;
            group.whole(ALL).await;

            // The growth of 5: nothing of it reaches 1 for now.
            world.stop(5, 1);
            group.begin(5, "growth of 5", None);
            let installed = || {
                (2..=ALL).all(|m| {
                    group
                        .replica(m)
                        .is_some_and(|r| r.set().len() as u64 == ALL)
                })
            };
            group
                .reaches("2 to 5 are in the set of five", installed)
                .await;
            let ended = || group.end_of("growth of 5").is_some();
            group.reaches("the growth of 5 ended", ended).await;

            // A write that 1, 3 and 4 store.
            world.stop(3, 2);
            world.stop(3, 5);
            group.begin(3, "write", Some((2, 3)));
            let ended = || group.end_of("write").is_some();
            group.reaches("the write ended", ended).await;
            let write = group.end_of("write").unwrap();
            let before = (1..=ALL).map(|m| group.holds(m)).collect::<Vec<_>>();
            group.befell(&format!("the replicas hold {before:?}"));

            // Worker 5's seal comes, late.
            world.pass(5, 1);
            world.sleep(millis(100)).await;
            let after = (1..=ALL).map(|m| group.holds(m)).collect::<Vec<_>>();
            group.befell(&format!("the replicas hold {after:?}"));
            world.stop(3, 5);
            world.stop(4, 5);
            group.begin(5, "read", None);
            let ended = || group.end_of("read").is_some();
            group.reaches("the read ended", ended).await;
            (write, group.end_of("read").unwrap())
        }
    });
    for line in group.log.lock().unwrap().iter() {
        eprintln!("{line}");
    }
    let (write, read) = last;
    assert_eq!(write, "done");
    assert!(
        read == "read Some(Int(3))" || read.starts_with("failed"),
        "after 3 was told written: {read}"
    );
}

/// Worker 3 is down while 1 and 2 first use some keys, which are
/// placed on 1 to 3. Worker 4 joins, then 3 comes back with its state, and
/// the keys are used while all four are up. With 2 down then, 1 and 3 are a
/// majority of each key's set.
#[test]
fn a_replica_that_was_down_at_a_keys_first_use_takes_its_set() {
    const NAMES: u8 = 16;
    let world = World::new(1);
    let group = Group::new(1, FIRST, &world);
    let lost = world.run({
        let (world, group) = (world.clone(), group.clone());
        async move {
            for machine in 1..=FIRST {
                group.start(machine).await;
                group.whole(machine).await;
            }
            group.crash(3);
            let sums = group.one(1).register("sums").unwrap();
            for k in 0..NAMES {
                let (key, value) = ([k], Value::Int(7));
                let swap = sums.compare_and_set(&key, None, Some(&value), vec![]);
                assert!(matches!(swap.await, Ok(Swap::Done)));
            }
            for _ in 0..600 {
                if group.one(1).peers().len() == 2 {
                    break;
                }
                world.sleep(millis(100)).await;
            }
            group.start(4).await;
            group.whole(3).await;
            group.start(3).await;
            group.whole(4).await;
            for k in 0..NAMES {
                sums.get(&[k]).await.unwrap();
            }
            world.sleep(millis(1_000)).await;
            let third = group.one(3);
            let pins: Vec<_> = (0..NAMES)
                .map(|k| third.mesh().state.replica_of("sums", &[k]))
                .map(|r| r.map(|r| r.set().to_vec()))
                .collect();
            group.befell(&format!("3 is pinned to {pins:?}"));
            group.crash(2);
            world.sleep(millis(1_000)).await;
            let mut lost = Vec::new();
            for k in 0..NAMES {
                match sums.get(&[k]).await {
                    Ok(found) if found.as_ref().map(|r| &r.value) == Some(&Value::Int(7)) => {}
                    other => lost.push((k, format!("{other:?}"))),
                }
            }
            lost
        }
    });
    for line in group.log.lock().unwrap().iter() {
        eprintln!("{line}");
    }
    assert!(lost.is_empty(), "{} of {NAMES}: {:?}", lost.len(), lost[0]);
}

/// Worker 1 writes some keys while nothing it sends reaches 2. Then 2 and
/// 3 go down, and leave the view, and 1 loses its state. It comes back to
/// workers 4 and 5, which never held some of those keys, and then 2 comes
/// back. One worker lost its state, so every write is still read, or the
/// read waits for 3. Worker 1 has not heard 3: its catch-up waits for 3
/// if an answer named it, as for every worker it asks, which a worker that
/// never comes back holds up for good (docs/protocol.md, section 9.5, and
/// section 13, item 26), or it caught up without it and keeps it as not
/// heard. Once 3 is back, worker 1 has caught up and heard everyone, and
/// every write is read.
#[test]
fn a_worker_that_lost_its_state_asks_for_keys_that_only_workers_down_hold() {
    const NAMES: u8 = 60;
    let world = World::new(1);
    let group = Group::new(1, FIRST, &world);
    let lost = world.run({
        let (world, group) = (world.clone(), group.clone());
        async move {
            for machine in 1..=ALL {
                group.start(machine).await;
                group.whole(machine).await;
            }
            world.stop(1, 2);
            let sums = group.one(1).register("sums").unwrap();
            for k in 0..NAMES {
                let (key, value) = ([k], Value::Int(7));
                let swap = sums.compare_and_set(&key, None, Some(&value), vec![]);
                assert!(matches!(swap.await, Ok(Swap::Done)));
            }
            drop(sums);
            for (machine, left) in [(2, 4), (3, 3)] {
                group.crash(machine);
                for _ in 0..600 {
                    if group.one(4).peers().len() == left {
                        break;
                    }
                    world.sleep(millis(100)).await;
                }
            }
            group.befell(&format!("4 sees {:?}", group.one(4).peers()));
            world.pass(1, 2);
            group.crash(1);
            group.start_from(1, "empty").await;
            let first = group.one(1);
            group
                .until("machine 1 sees 4 and 5", || first.peers().len() == 3)
                .await;
            group.befell("machine 1 is back");
            group.start(2).await;
            group
                .until("machines 1 and 2 see each other", || {
                    first.peers().len() == 4 && group.one(2).peers().len() == 4
                })
                .await;
            let sums = group.one(2).register("sums").unwrap();
            let mut lost = Vec::new();
            for k in 0..NAMES {
                match sums.get(&[k]).await {
                    Ok(found) if found.as_ref().map(|r| &r.value) == Some(&Value::Int(7)) => {}
                    Err(_) => {}
                    other => lost.push((k, format!("{other:?}"))),
                }
            }
            // Worker 1 has not heard 3, and waits for it in its catch-up
            // or keeps it as not heard; it has heard everyone else.
            let three = crate::serve::worker_id(&World::key(3).peer_id());
            group
                .until("worker 1 has not heard worker 3 alone", || {
                    match first.is_catching_up() {
                        true => first.mesh().pins(|p| p.awaited()) == [three],
                        false => first.unheard() == [three],
                    }
                })
                .await;
            assert!(!first.is_restored());
            // Once worker 3 named its keys, the first one knows them all.
            group.start(3).await;
            first.restored().await;
            assert!(!first.is_catching_up());
            assert_eq!((first.unresolved(), first.unheard()), (0, vec![]));
            for k in 0..NAMES {
                let found = sums.get(&[k]).await.unwrap().map(|r| r.value);
                assert_eq!(found, Some(Value::Int(7)), "key {k}");
            }
            lost
        }
    });
    for line in group.log.lock().unwrap().iter() {
        eprintln!("{line}");
    }
    assert!(lost.is_empty(), "{} of {NAMES}: {:?}", lost.len(), lost[0]);
}
