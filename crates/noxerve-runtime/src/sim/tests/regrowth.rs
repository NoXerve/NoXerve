//! Groups that grow from one worker while workers crash at any time and
//! come back soon, much later, or, one of a run, never. Every worker writes
//! one register key once, if nothing is there yet, and takes one hold once.
//! A run **splits** if two workers are told that they wrote first, if two
//! reads in the end differ or miss the first write, or if two workers hold
//! the hold at once. A worker that is up in the end and cannot read the
//! key **stalls**: for a told reason if the read fails as `unavailable`
//! and names whom it waits for, else without one.
//!
//! It uses only what every version of the runtime library has, so that the
//! same seeds run on another one: the counts of two versions compare.

use super::*;
use crate::Failure;

/// The key every worker writes, and the hold every worker takes.
const KEY: &[u8] = b"k";
const HOLD: &str = "lead";

/// Until when workers crash, and how long the group then has to be whole.
const CALM: u64 = 60_000;
const WHOLE: u64 = 600_000;

/// What the workers of a run were told.
#[derive(Debug, Default)]
struct Told {
    /// The workers told that they wrote the key first, and when.
    first: BTreeMap<u64, Duration>,
    /// The workers that took each epoch of the hold.
    epochs: BTreeMap<u64, BTreeSet<u64>>,
    /// The times each worker held the hold, from when it was told until a
    /// confirm that succeeded began.
    held: Vec<(u64, Duration, Duration)>,
    /// The last failure of each worker's operations on the key.
    failed: BTreeMap<u64, Failure>,
}

/// How a run ended.
#[derive(Debug, PartialEq, Eq)]
enum End {
    Whole,
    Split(String),
    Told(String),
    Untold(String),
}

#[derive(Clone)]
struct Regrowth {
    seed: u64,
    size: u64,
    world: World,
    up: Arc<Mutex<BTreeMap<u64, (Home, Worker)>>>,
    told: Arc<Mutex<Told>>,
    /// Whether each worker runs its program.
    programs: bool,
    /// The machine that starts the group, and again if none is up.
    founder: u64,
}

impl Regrowth {
    fn new(seed: u64, world: &World, size: u64) -> Self {
        Self {
            seed,
            size,
            world: world.clone(),
            up: Arc::default(),
            told: Arc::default(),
            programs: true,
            founder: 1,
        }
    }

    /// Starts `machine` with its data directory. It joins through the
    /// workers that are up, and waits while none is; the first machine
    /// starts a group if none is up, as its founding rule says.
    async fn begin(self, machine: u64) {
        loop {
            let up: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
            if up.contains(&machine) {
                return;
            }
            if machine == self.founder || !up.is_empty() {
                let key = World::key(machine);
                let home = self.world.home(machine, &key);
                let mut builder = Worker::builder("org.example.regrowth")
                    .key(key)
                    .admit_any()
                    .listen(format!("quic://127.0.0.1:{machine}"))
                    .data_dir("data")
                    .replicas(3)
                    .register("marks")
                    .hold(HOLD)
                    .driver(home.driver());
                for other in up {
                    builder = builder.join(format!("quic://127.0.0.1:{other}"));
                }
                if let Ok(worker) = builder.start().await {
                    if self.programs {
                        let program = self.clone().program(machine, worker.clone());
                        let _ = home.driver().spawn(program);
                    }
                    self.up.lock().unwrap().insert(machine, (home, worker));
                    return;
                }
                self.world.crash(&home);
            }
            self.world.sleep(millis(1_000)).await;
        }
    }

    /// What the program of `machine` does once, again after each start
    /// until it is done: it writes the key if nothing is there, then takes
    /// the hold for a while.
    async fn program(self, machine: u64, worker: Worker) {
        self.world.sleep(millis(self.world.draw(3_000))).await;
        let marks = worker.register("marks").unwrap();
        let mine = Value::Int(i64::try_from(machine).unwrap());
        loop {
            match marks.compare_and_set(KEY, None, Some(&mine), vec![]).await {
                Ok(Swap::Done) => {
                    let now = self.world.now();
                    self.told.lock().unwrap().first.insert(machine, now);
                    break;
                }
                Ok(Swap::Found(Some(_))) => break,
                Ok(Swap::Found(None)) => {}
                Err(f) => {
                    self.told.lock().unwrap().failed.insert(machine, f);
                    self.world.sleep(millis(1_000)).await;
                }
            }
        }
        let hold = worker.hold(HOLD).unwrap();
        loop {
            if let Ok(token) = hold.try_acquire().await {
                let from = self.world.now();
                self.told
                    .lock()
                    .unwrap()
                    .epochs
                    .entry(token.epoch)
                    .or_default()
                    .insert(machine);
                // A confirm that succeeds shows it held from `from` until
                // the confirm began: two such spans of two workers must
                // not overlap. A release says nothing of that.
                self.world.sleep(millis(2_000)).await;
                let to = self.world.now();
                if hold.confirm().await.is_ok() {
                    self.told.lock().unwrap().held.push((machine, from, to));
                }
                let _ = hold.release().await;
                return;
            }
            self.world.sleep(millis(1_000)).await;
        }
    }

    /// Whether one of the workers `up` takes the hold in the end, within
    /// a minute, and releases it; else what the last attempt was told, or
    /// that it was told nothing within half a minute.
    async fn hold_taken(&self, up: &[(u64, Worker)]) -> Result<(), String> {
        let mut last = String::from("nobody is up");
        for _ in 0..12 {
            for (_, worker) in up {
                let hold = worker.hold(HOLD).unwrap();
                let attempt = tokio::select! {
                    got = hold.try_acquire() => Some(got),
                    () = self.world.sleep(millis(30_000)) => None,
                };
                match attempt {
                    Some(Ok(_)) => {
                        let _ = hold.release().await;
                        return Ok(());
                    }
                    Some(Err(e)) => last = e.to_string(),
                    None => return Err("an attempt was told nothing".into()),
                }
            }
            self.world.sleep(millis(5_000)).await;
        }
        Err(last)
    }

    /// Crashes `machine`: whether it was up.
    fn crash(&self, machine: u64) -> bool {
        let gone = self.up.lock().unwrap().remove(&machine);
        let Some((home, worker)) = gone else {
            return false;
        };
        self.world.crash(&home);
        drop(worker);
        true
    }

    /// Starts the others at times of the seed, crashes workers until
    /// `CALM`, each to come back soon, much later or never, then waits for
    /// the group to be whole and reads the key everywhere.
    async fn run(self) -> End {
        let draw = |n| self.world.draw(n);
        let spread = [1, 400, 8_000][draw(3) as usize];
        self.clone().begin(1).await;
        for machine in 2..=self.size {
            let g = self.clone();
            let at = 500 + draw(spread);
            self.world.spawn(async move {
                g.world.sleep(millis(at)).await;
                g.begin(machine).await;
            });
        }
        let mut gone = None;
        let mut now = 0;
        while now < CALM {
            let step = 500 + draw(8_000);
            self.world.sleep(millis(step)).await;
            now += step;
            let machine = 1 + draw(self.size);
            if !self.crash(machine) {
                continue;
            }
            let after = match draw(8) {
                // The founder comes back: it is the one that starts the
                // group again when all are down, which a person would
                // start otherwise.
                0 if gone.is_none() && machine != 1 => {
                    gone = Some(machine);
                    continue;
                }
                1 | 2 => 20_000 + draw(220_000),
                _ => 500 + draw(4_500),
            };
            let g = self.clone();
            self.world.spawn(async move {
                g.world.sleep(millis(after)).await;
                g.begin(machine).await;
            });
        }
        let back = (1..=self.size).filter(|m| Some(*m) != gone).count();
        let whole = || {
            let up = self.up.lock().unwrap();
            up.len() == back && up.values().all(|(_, w)| w.peers().len() == back)
        };
        for _ in 0..WHOLE / 1_000 {
            if whole() {
                break;
            }
            self.world.sleep(millis(1_000)).await;
        }
        self.end(gone).await
    }

    /// Reads the key on every worker that is up, for up to a minute each,
    /// and says how the run ended.
    async fn end(&self, gone: Option<u64>) -> End {
        let up: Vec<(u64, Worker)> = (self.up.lock().unwrap().iter())
            .map(|(m, (_, w))| (*m, w.clone()))
            .collect();
        // Programs may still write: each read keeps when it began and
        // ended, and what it must see follows from that.
        let mut read = BTreeMap::new();
        let mut found: Vec<(Duration, Duration, Option<String>)> = Vec::new();
        for (machine, worker) in &up {
            let marks = worker.register("marks").unwrap();
            for _ in 0..12 {
                let began = self.world.now();
                match marks.get(KEY).await {
                    Ok(value) => {
                        let value = value.map(|r| r.value);
                        found.push((
                            began,
                            self.world.now(),
                            value.as_ref().map(|v| format!("{v:?}")),
                        ));
                        read.insert(*machine, Ok(value));
                        break;
                    }
                    Err(f) => {
                        read.insert(*machine, Err(f));
                        self.world.sleep(millis(5_000)).await;
                    }
                }
            }
        }
        let held = self.hold_taken(&up).await;
        let told = self.told.lock().unwrap();
        // Two values, a value that a later read no longer finds, or a read
        // begun after the first write was told done that misses it.
        let values: BTreeSet<&String> = found.iter().filter_map(|f| f.2.as_ref()).collect();
        let vanished = found.iter().any(|(_, ended, v)| {
            v.is_some()
                && found
                    .iter()
                    .any(|(began, _, w)| began > ended && w.is_none())
        });
        let missed = (told.first.values()).any(|done| {
            found
                .iter()
                .any(|(began, _, v)| began > done && v.is_none())
        });
        let held_at_once = told.held.iter().any(|(a, from, to)| {
            let other = |(b, f, t): &&(u64, Duration, Duration)| b != a && f < to && from < t;
            told.held.iter().any(|h| other(&h))
        });
        let twice = told.epochs.values().any(|holders| holders.len() > 1);
        let what = format!("gone {gone:?}, first {:?}, read {found:?}", told.first);
        if told.first.len() > 1 || values.len() > 1 || vanished || missed || held_at_once || twice {
            return End::Split(format!(
                "{what}, epochs {:?}, held {:?}",
                told.epochs, told.held
            ));
        }
        drop(told);
        let reason =
            |f: &&Failure| f.kind == FailureKind::Unavailable && f.message.contains("until");
        let stalled: Vec<&Failure> = read.values().filter_map(|r| r.as_ref().err()).collect();
        let what = format!("{what}, hold {held:?}");
        match held {
            _ if stalled.iter().any(|f| !reason(f)) => End::Untold(what),
            Err(why) if !why.contains("until") => End::Untold(what),
            Err(_) => End::Told(what),
            Ok(()) if stalled.is_empty() => End::Whole,
            Ok(()) => End::Told(what),
        }
    }
}

/// How the runs of `seeds` ended, with groups of `size`: the seeds of each
/// split and each stall without a told reason, and how many stalled for one.
fn count(seeds: std::ops::Range<u64>, size: u64) -> (Vec<u64>, usize, Vec<u64>) {
    let (mut split, mut told, mut untold) = (Vec::new(), 0, Vec::new());
    for seed in seeds {
        let world = World::new(seed);
        let end = world.run(Regrowth::new(seed, &world, size).run());
        match end {
            End::Whole => {}
            End::Split(what) => {
                eprintln!("seed {seed}, {size} workers: split: {what}");
                split.push(seed);
            }
            End::Told(_) => told += 1,
            End::Untold(what) => {
                eprintln!("seed {seed}, {size} workers: stalls: {what}");
                untold.push(seed);
            }
        }
    }
    (split, told, untold)
}

/// No group of three or of five splits, for the seeds that
/// `NOXERVE_SIM_FIRST` and `NOXERVE_SIM_SEEDS` give. The stalls, with a
/// told reason or without one, are counted and printed.
#[test]
#[ignore = "runs in the growth check of protocol.yml"]
fn groups_that_grow_again_never_split() {
    let (seeds, _) = seeds();
    for size in [3, 5] {
        let (split, told, untold) = count(seeds.clone(), size);
        println!(
            "REGROWTH {size} workers, seeds {seeds:?}: told {told}, untold {} {untold:?}",
            untold.len()
        );
        assert!(split.is_empty(), "{size} workers: split at seeds {split:?}");
    }
}

/// How the shape of item 26's first case ended.
#[derive(Debug, PartialEq, Eq)]
enum Shape {
    /// Placement made the founder the only voter of the two: no such case.
    NotThisPair,
    /// Both took the hold and confirm it at once.
    TwoHolders,
    /// The founder could not take the hold.
    FounderWaits,
    /// The worker back could not take it while the founder holds it.
    OneHolder,
    /// The worker back knows both first sets: it holds neither, and its
    /// program is told, as the founder's is once it hears of the other.
    KnowsTwo {
        /// The founder still holds on its set.
        founder_holds: bool,
    },
}

impl Regrowth {
    /// Waits until the workers of `machines` are up and see each other, at
    /// most a minute.
    async fn see(&self, machines: &[u64]) {
        for _ in 0..600 {
            let seen = {
                let up = self.up.lock().unwrap();
                let sees = |m: &u64| {
                    up.get(m)
                        .is_some_and(|(_, w)| w.peers().len() == machines.len())
                };
                machines.iter().all(sees)
            };
            if seen {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        panic!("seed {}: {machines:?} do not see each other", self.seed);
    }

    /// Notes a step of a scripted run, for a failure's report.
    fn note(&self, what: &str) {
        eprintln!("seed {}, {:?}: {what}", self.seed, self.world.now());
    }

    /// Worker `m` tries to take the hold for up to `seconds`.
    async fn takes(&self, m: u64, seconds: u64) -> bool {
        for _ in 0..seconds {
            let worker = self.up.lock().unwrap()[&m].1.clone();
            let got = worker.hold(HOLD).unwrap().try_acquire().await;
            if got.is_ok() {
                return true;
            }
            self.world.sleep(millis(1_000)).await;
        }
        false
    }

    /// The founder `f` and worker `m`; then `f` is down, and `m` takes the hold
    /// alone, on a set of one placed over the two, and goes down. The
    /// founder comes back, starts the group again, and worker `c` joins it:
    /// the two place the hold over three. Then `m` comes back.
    async fn shape(mut self, f: u64, m: u64, c: u64) -> Shape {
        self.programs = false;
        self.founder = f;
        self.clone().begin(f).await;
        self.note("the founder is up");
        self.clone().begin(m).await;
        self.note(&format!("{m} up"));
        self.see(&[f, m]).await;
        let joiner = self.up.lock().unwrap()[&m].1.clone();
        for _ in 0..600 {
            if !joiner.is_catching_up() {
                break;
            }
            self.world.sleep(millis(100)).await;
        }
        self.note("they see each other, and it caught up");
        self.crash(f);
        self.note("the founder crashed");
        if !self.takes(m, 20).await {
            return Shape::NotThisPair;
        }
        self.note(&format!("{m} holds alone"));
        self.crash(m);
        self.clone().begin(f).await;
        self.clone().begin(c).await;
        self.see(&[f, c]).await;
        if !self.takes(f, 60).await {
            return Shape::FounderWaits;
        }
        self.note(&format!("{f} holds, with {c}"));
        self.clone().begin(m).await;
        self.see(&[f, c, m]).await;
        let founder = self.up.lock().unwrap()[&f].1.clone();
        if !self.takes(m, 60).await {
            let back = self.up.lock().unwrap()[&m].1.clone();
            let hold = back.hold(HOLD).unwrap();
            let told = matches!(hold.try_acquire().await, Err(crate::HoldError::FirstSets));
            if !told || hold.first_sets().is_none() {
                return Shape::OneHolder;
            }
            let founder_holds = founder.hold(HOLD).unwrap().confirm().await.is_ok();
            return Shape::KnowsTwo { founder_holds };
        }
        match founder.hold(HOLD).unwrap().confirm().await {
            Ok(_) => Shape::TwoHolders,
            Err(_) => Shape::OneHolder,
        }
    }
}

/// Item 26's first case of docs/protocol.md, as the growth model's seed
/// 1889 found it: a set of one, pinned by a worker that is down while the
/// group grows on, is named to no worker that joins meanwhile, and the
/// founder, started again, and the joiner pin a second set. The worker of
/// the set of one comes back knowing its own pin, and learns the other
/// set: it holds neither, and its program is told (voter set, rule 3).
/// The agreed stem set closes the case.
#[test]
fn an_only_voter_down_while_the_group_grows_again_holds_neither_set() {
    let mut shaped = None;
    'pairs: for f in 1..=4 {
        for m in (1..=4).filter(|&m| m != f) {
            let c = 5;
            let world = World::new(1);
            let end = world.run(Regrowth::new(1, &world, 5).shape(f, m, c));
            if end != Shape::NotThisPair {
                shaped = Some(((f, m), end));
                break 'pairs;
            }
        }
    }
    assert_eq!(
        shaped.as_ref().map(|(_, end)| end),
        Some(&Shape::KnowsTwo {
            founder_holds: false
        }),
        "{shaped:?}"
    );
}

impl Regrowth {
    /// Five workers; two leave as planned, one after the other. Gives the
    /// new keys that the first then cannot write.
    async fn after_leaves(mut self) -> Vec<u8> {
        self.programs = false;
        for m in 1..=5 {
            self.clone().begin(m).await;
            let up: Vec<u64> = (1..=m).collect();
            self.see(&up).await;
        }
        for m in [4, 5] {
            let (home, worker) = self.up.lock().unwrap().remove(&m).unwrap();
            let _ = worker.shutdown().await;
            self.world.silence(&home);
            self.world.sleep(millis(15_000)).await;
        }
        self.see(&[1, 2, 3]).await;
        let first = self.up.lock().unwrap()[&1].1.clone();
        let marks = first.register("marks").unwrap();
        let mut unwritten = Vec::new();
        for k in 0..40u8 {
            let one = Value::Int(1);
            if !matches!(
                marks.compare_and_set(&[k], None, Some(&one), vec![]).await,
                Ok(Swap::Done)
            ) {
                unwritten.push(k);
            }
        }
        unwritten
    }
}

/// After two of five left as planned, the three left cannot write some
/// new keys, as placement still places new keys on workers that left
/// (docs/protocol.md, open question 42). The placement rule that ends it
/// leaves a worker whose leave the group took out of every first set. Then
/// every new key is written, and this test asserts that instead.
#[test]
fn some_new_keys_are_not_written_after_two_of_five_leave() {
    let world = World::new(1);
    let unwritten = world.run(Regrowth::new(1, &world, 5).after_leaves());
    assert!(!unwritten.is_empty(), "every new key was written");
}
