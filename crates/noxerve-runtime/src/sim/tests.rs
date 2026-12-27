//! Groups of whole workers in a world: joins, calls, state and blobs under
//! cut links and crashes, each run a function of its seed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::worker::{Functions, Swap};
use crate::{BlobId, FailureKind, Handover, Law, Reply, Value, Worker, WorkerId};

mod costs;
mod depth;
mod entries;
mod leaves;
mod roots;

mod catch_up;
mod deadlines;
mod failover;
mod fences;
mod first_sets;
mod gone;
mod grown;
mod holds;
mod isolated;
mod joins;
mod keeps;
mod lifetimes;
mod links;
mod moves;
mod nearby;
mod passed;
mod placing;
mod regrowth;
mod relayed;
mod sizes;
mod starts;
mod strays;
mod twice;
mod voters;

const SERVICE: &str = "org.example.world";

/// The machines of a group.
const MACHINES: u64 = 4;

pub(super) fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What the programs did, as someone outside the group saw it.
#[derive(Default)]
struct Ledger {
    /// Additions begun, and those that were told done.
    begun: u64,
    done: u64,
    /// Calls that were answered, and calls that failed.
    answered: u64,
    failed: u64,
    /// The runs of `w.where`, by worker.
    ran: BTreeMap<WorkerId, u64>,
    /// The runs of the keyed function, by key.
    runs: BTreeMap<String, u64>,
    /// The keys of the map whose write was told done, but for those that
    /// only a worker that crashed held.
    written: BTreeSet<Vec<u8>>,
    /// The blobs whose write was told done, with their bytes.
    blobs: BTreeMap<BlobId, Vec<u8>>,
    /// Register writes told done that another worker then read.
    read: u64,
    /// Workers shut down, not crashed.
    stopped: u64,
    /// What the functions of `roots` were run as.
    run_as: Vec<(&'static str, crate::pedigree::Pedigree)>,
}

/// What befalls the group while its programs run, besides cut links and
/// crashes.
#[derive(Clone, Copy, Default)]
struct Plan {
    /// Workers are shut down too, while programs keep their handles.
    stops: bool,
    /// How the group grows to its size.
    growth: Growth,
}

/// How a group grows.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Growth {
    /// Every program starts once every worker has started.
    #[default]
    First,
    /// Each program starts with its worker, and workers crash and come back
    /// between additions and during them. A worker is added only while every
    /// other is up, has caught up and is in the view of all the others.
    Patient,
    /// The same, with no such wait; and the last worker may join through
    /// one that is cut off from the others.
    Hasty,
}

/// A group of workers, one per machine.
#[derive(Clone)]
struct Group {
    seed: u64,
    world: World,
    up: Arc<Mutex<BTreeMap<u64, (Home, Worker)>>>,
    /// The workers whose `shutdown` has not returned yet.
    leaving: Arc<Mutex<BTreeMap<u64, Worker>>>,
    ledger: Arc<Mutex<Ledger>>,
}

impl Group {
    fn new(seed: u64, world: &World) -> Self {
        Self {
            seed,
            world: world.clone(),
            up: Arc::default(),
            leaving: Arc::default(),
            ledger: Arc::default(),
        }
    }

    /// Starts the worker of `machine`, which joins through the others.
    async fn start(&self, machine: u64) {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let ledger = self.ledger.clone();
        let group = self.clone();
        let (asked, world) = (self.ledger.clone(), self.world.clone());
        let tallied = self.ledger.clone();
        let functions = Functions::new()
            .add("w.tally", move |req| {
                let tallied = tallied.clone();
                async move {
                    let call = req.text(0)?.to_string();
                    *tallied.lock().unwrap().runs.entry(call).or_default() += 1;
                    Ok(Reply::new(Value::Text(req.worker.id().to_string())))
                }
            })
            .add_with("w.where", Law::ReadOnly, move |req| {
                let mut ledger = asked.lock().unwrap();
                *ledger.ran.entry(req.worker.id()).or_default() += 1;
                drop(ledger);
                let world = world.clone();
                async move {
                    // It may be told which worker refuses it.
                    if let Ok(Value::Text(refuses)) = req.arg(1)
                        && *refuses == req.worker.id().to_string()
                    {
                        let refused = crate::wire::FailureKind::Unavailable;
                        return Err(crate::wire::Failure::new(refused, "it refuses"));
                    }
                    // It may be told how many milliseconds to take.
                    if let Ok(Value::Int(takes)) = req.arg(0) {
                        world.sleep(millis(*takes as u64)).await;
                    }
                    Ok(Reply::new(Value::Text(req.worker.id().to_string())))
                }
            })
            .add("w.echo", |req| async move {
                Ok(Reply::new(req.arg(0)?.clone()))
            })
            .add_keyed("w.once", 0, move |req| {
                let ledger = ledger.clone();
                let group = group.clone();
                async move {
                    let key = req.text(0)?.to_string();
                    if group.traces(key.as_bytes()) {
                        group.befell(&format!("machine {machine} runs {key}"));
                    }
                    *ledger.lock().unwrap().runs.entry(key).or_default() += 1;
                    Ok(Reply::new(Value::Int(1)))
                }
            });
        let functions = roots::add(functions, &self.ledger);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .register("sum")
            .register("marks")
            .map("notes")
            .blob("files")
            .hold("lead")
            .functions(functions)
            .driver(home.driver());
        if machine != 1 || self.up.lock().unwrap().len() > 1 {
            for other in (1..=MACHINES).filter(|&m| m != machine) {
                if self.up.lock().unwrap().contains_key(&other) {
                    builder = builder.join(format!("quic://127.0.0.1:{other}"));
                }
            }
        }
        match builder.start().await {
            Ok(worker) => {
                let peers = worker.peers();
                let id = worker.id();
                self.befell(&format!(
                    "machine {machine} has joined as {id}, sees {peers:?}"
                ));
                self.up.lock().unwrap().insert(machine, (home, worker));
            }
            Err(e) => panic!("worker {machine} did not start: {e}"),
        }
    }

    /// Whether a run is to follow this key: `NOXERVE_SIM_TRACE` is in it.
    fn traces(&self, key: &[u8]) -> bool {
        let wanted = std::env::var("NOXERVE_SIM_TRACE");
        wanted.is_ok_and(|w| String::from_utf8_lossy(key).contains(&w))
    }

    /// Notes each new set that a worker's replica of the effect record of a
    /// followed key is pinned to.
    fn follow(&self, seen: &mut BTreeSet<(u64, Vec<u8>, Vec<WorkerId>)>) {
        let up: Vec<(u64, Worker)> = {
            let up = self.up.lock().unwrap();
            up.iter().map(|(&m, (_, w))| (m, w.clone())).collect()
        };
        for (m, w) in up {
            let pins = w.mesh().state.pinned_keys(crate::effects::EFFECTS);
            for (key, set) in pins.into_iter().filter(|(k, _)| self.traces(k)) {
                if seen.insert((m, key.clone(), set.clone())) {
                    let key = String::from_utf8_lossy(&key).into_owned();
                    self.befell(&format!(
                        "machine {m} ({}) holds {key:?} of {set:?}",
                        w.id()
                    ));
                }
            }
        }
    }

    /// Notes what befell the group; a failing test prints it.
    fn befell(&self, what: &str) {
        eprintln!("seed {}, {:?}: {what}", self.seed, self.world.now());
    }

    fn worker(&self, machine: u64) -> Option<Worker> {
        let up = self.up.lock().unwrap();
        up.get(&machine).map(|(_, w)| w.clone())
    }

    /// The process of `machine` ends at once.
    fn crash(&self, machine: u64) {
        let gone = self.up.lock().unwrap().remove(&machine);
        if let Some((home, worker)) = gone {
            self.befell(&format!("machine {machine} crashes"));
            self.write_off(&worker);
            self.world.crash(&home);
            drop(worker);
        }
    }

    /// A note that only `gone`, which crashes, holds goes with it: that its
    /// write was told done says that the worker that took it holds it. Any
    /// other note stays while one of its holders lives.
    fn write_off(&self, gone: &Worker) {
        let holds = |w: &Worker, key: &[u8]| w.mesh().state.holds_entry("notes", key);
        let others = self.others();
        let mut ledger = self.ledger.lock().unwrap();
        let before = ledger.written.len();
        ledger
            .written
            .retain(|key| !holds(gone, key) || others.iter().any(|w| holds(w, key)));
        let lost = before - ledger.written.len();
        if lost > 0 {
            drop(ledger);
            self.befell(&format!("{lost} notes were on that worker alone"));
        }
    }

    /// The worker of `machine` is shut down; its process goes on, and its
    /// program keeps using the handle it has. If it says that a worker that
    /// stays holds its notes, one does.
    async fn stop(&self, machine: u64) -> Option<Handover> {
        let (home, worker) = self.up.lock().unwrap().remove(&machine)?;
        self.befell(&format!("machine {machine} shuts down"));
        let left = worker.clone();
        self.leaving.lock().unwrap().insert(machine, left.clone());
        let handover = worker.shutdown().await;
        self.leaving.lock().unwrap().remove(&machine);
        self.befell(&format!("machine {machine} has shut down: {handover:?}"));
        self.world.silence(&home);
        self.ledger.lock().unwrap().stopped += 1;
        match handover {
            Handover::Complete => self.handed_over(&left),
            Handover::Incomplete => self.write_off(&left),
        }
        Some(handover)
    }

    /// Every note told done that `left` holds is on a worker that is up, or
    /// on one that began to leave after it took the note, and so hands it
    /// over itself.
    fn handed_over(&self, left: &Worker) {
        let holds = |w: &Worker, key: &[u8]| w.mesh().state.holds_entry("notes", key);
        let others = self.others();
        for key in &self.ledger.lock().unwrap().written {
            assert!(
                !holds(left, key) || others.iter().any(|w| holds(w, key)),
                "seed {}, {:?}: worker {} left, and only it holds {:?}",
                self.seed,
                self.world.now(),
                left.id(),
                String::from_utf8_lossy(key),
            );
        }
    }

    /// The workers that are up, or not done leaving.
    fn others(&self) -> Vec<Worker> {
        let up = self.up.lock().unwrap();
        let leaving = self.leaving.lock().unwrap();
        let up = up.values().map(|(_, w)| w);
        up.chain(leaving.values()).cloned().collect()
    }

    /// A few notes on `machine`, all told done.
    async fn notes(&self, machine: u64) {
        let worker = self.worker(machine).expect("a worker");
        for n in 0..1 + self.world.draw(4) {
            let name = format!("{machine}, {n}, at {:?}", self.world.now());
            self.note(&worker, name).await;
        }
    }

    /// Runs the program of `machine` until `end`, as part of its process.
    fn program(&self, machine: u64, end: Duration) {
        let Some(worker) = self.worker(machine) else {
            return;
        };
        let group = self.clone();
        let driver = worker.mesh().driver.clone();
        driver.spawn(async move {
            while group.world.now() < end {
                let wait = millis(20 + group.world.draw(300));
                group.world.sleep(wait).await;
                let name = format!("{machine} at {:?}", group.world.now());
                match group.world.draw(6) {
                    0 => group.add(&worker).await,
                    1 => group.call(&worker).await,
                    2 => group.once(&worker, name).await,
                    3 => group.note(&worker, name).await,
                    4 => group.mark(&worker, name).await,
                    _ => group.file(&worker).await,
                }
            }
        });
    }

    /// What the register `sum` holds, as `worker` reads it: no addition
    /// told done before the read is missing from it.
    async fn sum(&self, worker: &Worker) -> Option<i64> {
        let done = self.ledger.lock().unwrap().done;
        let found = worker.register("sum").unwrap().get(b"n").await.ok()?;
        let found = match found.map(|r| r.value) {
            Some(Value::Int(n)) => n,
            _ => 0,
        };
        assert!(
            found >= i64::try_from(done).unwrap(),
            "seed {}, {:?}: worker {} read {found} after {done} additions were told done",
            self.seed,
            self.world.now(),
            worker.id(),
        );
        Some(found)
    }

    /// Adds one to the register.
    async fn add(&self, worker: &Worker) {
        if self.ledger.lock().unwrap().begun == 0 {
            let up = self.up.lock().unwrap().len();
            self.befell(&format!(
                "first addition, on {}, which sees {} of {up} workers up",
                worker.id(),
                worker.peers().len(),
            ));
        }
        let began = self.world.now();
        let Some(found) = self.sum(worker).await else {
            let took = self.world.now() - began;
            self.befell(&format!("{} could not read in {took:?}", worker.id()));
            return;
        };
        let next = found + 1;
        let found = (found > 0).then_some(Value::Int(found));
        let sum = worker.register("sum").unwrap();
        self.ledger.lock().unwrap().begun += 1;
        let next = Value::Int(next);
        let swap = sum.compare_and_set(b"n", found.as_ref(), Some(&next), vec![]);
        match swap.await {
            Ok(Swap::Done) => self.ledger.lock().unwrap().done += 1,
            Ok(Swap::Found(_)) => self.ledger.lock().unwrap().begun -= 1,
            Err(f) => self.befell(&format!("{} adds: {f:?}", worker.id())),
        }
    }

    async fn call(&self, worker: &Worker) {
        let peers = worker.peers();
        let to = peers[self.world.draw(peers.len() as u64) as usize];
        let given = Value::Int(self.world.draw(1_000) as i64);
        match worker.call(to, "w.echo", vec![given.clone()], vec![]).await {
            Ok(reply) => {
                assert_eq!(reply.value, given);
                self.ledger.lock().unwrap().answered += 1;
            }
            Err(f) => {
                assert_ne!(f.kind, FailureKind::NotFound, "{f:?}");
                self.ledger.lock().unwrap().failed += 1;
            }
        }
    }

    /// Calls the keyed function twice at once with the key `order`.
    async fn once(&self, worker: &Worker, order: String) {
        let args = vec![Value::Text(order.clone())];
        let key = order.as_bytes();
        let one = worker.call_key(key, "w.once", args.clone(), vec![]);
        let two = worker.call_key(key, "w.once", args, vec![]);
        let _ = tokio::join!(one, two);
    }

    async fn note(&self, worker: &Worker, key: String) {
        let notes = worker.map("notes").unwrap();
        let value = Value::Text(key.clone());
        if notes.put(key.as_bytes(), &value, vec![]).await.is_ok() {
            self.ledger.lock().unwrap().written.insert(key.into_bytes());
        }
    }

    /// Writes a register key nobody has used, and once that is told done,
    /// reads it on some worker.
    async fn mark(&self, worker: &Worker, key: String) {
        let value = Value::Text(key.clone());
        let marks = worker.register("marks").unwrap();
        if marks.put(key.as_bytes(), &value, vec![]).await.is_err() {
            return;
        }
        let Some(reader) = self.worker(1 + self.world.draw(MACHINES)) else {
            return;
        };
        let marks = reader.register("marks").unwrap();
        if let Ok(found) = marks.get(key.as_bytes()).await {
            assert_eq!(
                found.map(|r| r.value),
                Some(value),
                "seed {}, {:?}: worker {} read the mark of {key}, which worker {} was told done",
                self.seed,
                self.world.now(),
                reader.id(),
                worker.id(),
            );
            self.ledger.lock().unwrap().read += 1;
        }
    }

    async fn file(&self, worker: &Worker) {
        let mut bytes = vec![0; 1 + self.world.draw(3_000) as usize];
        bytes[0] = self.world.draw(250) as u8;
        let files = worker.blob("files").unwrap();
        if let Ok(written) = files.put(&bytes).await {
            self.ledger
                .lock()
                .unwrap()
                .blobs
                .insert(written.id(), bytes);
        }
    }
}

/// What one run ends with.
struct Ended {
    steps: Vec<Step>,
    ledger: Ledger,
    sum: i64,
    /// What workers did after they were shut down.
    noise: Vec<String>,
    /// The shutdowns the plan drew.
    stops: u64,
}

/// One run: the group starts, its programs run while links are cut and
/// workers crash or stop, the faults end, and the group is whole again.
/// The faults, and the times between them, are drawn from a source of
/// their own: those of a seed stay the same whatever the workers draw.
fn run(seed: u64, plan: Plan) -> Ended {
    let world = World::new(seed);
    let group = Group::new(seed, &world);
    let mut faults = Rng(!seed);
    let mut stops = 0;
    let (sum, stops) = world.run({
        let group = group.clone();
        async move {
            let world = group.world.clone();
            let end = world.now() + millis(30_000);
            if std::env::var("NOXERVE_SIM_TRACE").is_ok() {
                let group = group.clone();
                let mut seen = BTreeSet::new();
                world.look(move || group.follow(&mut seen));
            }
            if plan.growth == Growth::First {
                for machine in 1..=MACHINES {
                    group.start(machine).await;
                }
                for machine in 1..=MACHINES {
                    group.program(machine, end);
                }
            } else {
                group.grow(plan.growth == Growth::Patient, end).await;
            }
            while world.now() < end {
                world.sleep(millis(500 + faults.below(4_000))).await;
                let a = 1 + faults.below(MACHINES);
                let b = 1 + (a + faults.below(MACHINES - 1)) % MACHINES;
                if faults.below(3) == 0 {
                    if plan.stops && faults.below(2) == 0 {
                        stops += 1;
                        group.stop(a).await;
                    } else {
                        group.crash(a);
                    }
                    world.sleep(millis(faults.below(6_000))).await;
                    group.start(a).await;
                    group.program(a, end);
                } else {
                    group.befell(&format!("machines {a} and {b} are cut off"));
                    world.cut(a, b);
                    world.sleep(millis(faults.below(6_000))).await;
                    world.heal(a, b);
                    group.befell(&format!("machines {a} and {b} reach each other"));
                }
            }
            (group.settled().await, stops)
        }
    });
    assert_eq!(world.rootless(), [""; 0], "seed {seed}");
    let ledger = std::mem::take(&mut *group.ledger.lock().unwrap());
    Ended {
        steps: world.steps(),
        noise: world.noise(),
        ledger,
        sum,
        stops,
    }
}

impl Group {
    /// Waits until `ready` holds, for at most a minute of the world.
    async fn until(&self, what: &str, ready: impl Fn() -> bool) {
        for _ in 0..600 {
            if ready() {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        panic!("after a minute without faults, not yet: {what}");
    }

    /// Grows the group by one worker at a time, while programs run.
    async fn grow(&self, patient: bool, end: Duration) {
        for machine in 1..=MACHINES {
            if machine > 1 && self.world.draw(2) == 0 {
                let a = 1 + self.world.draw(machine - 1);
                self.crash(a);
                self.world.sleep(millis(self.world.draw(3_000))).await;
                self.start(a).await;
                self.program(a, end);
            }
            if patient && machine > 1 {
                self.whole().await;
                self.caught_up().await;
            }
            let apart = !patient && machine == MACHINES && self.world.draw(2) == 0;
            let cuts = (1..machine - 1).flat_map(|a| [(a, machine - 1), (a, machine)]);
            for (a, b) in cuts.clone().filter(|_| apart) {
                self.befell(&format!("machines {a} and {b} are cut off"));
                self.world.cut(a, b);
            }
            self.start(machine).await;
            self.program(machine, end);
            if patient && machine > 1 && self.world.draw(2) == 0 {
                // A crash is no step of an operator: it comes at any time.
                let a = 1 + self.world.draw(machine - 1);
                self.world.sleep(millis(self.world.draw(400))).await;
                self.crash(a);
                self.world.sleep(millis(self.world.draw(3_000))).await;
                self.start(a).await;
                self.program(a, end);
            }
            if patient {
                self.caught_up().await;
            }
            if apart {
                self.world.sleep(millis(self.world.draw(3_000))).await;
                for (a, b) in cuts {
                    self.world.heal(a, b);
                }
            }
            self.world.sleep(millis(self.world.draw(1_500))).await;
        }
    }

    async fn caught_up(&self) {
        let workers: Vec<Worker> = (1..=MACHINES).filter_map(|m| self.worker(m)).collect();
        let caught_up = || workers.iter().all(|w| !w.is_catching_up());
        self.until("every worker has caught up", caught_up).await;
    }

    /// Waits until every worker sees every other.
    async fn whole(&self) {
        let workers: Vec<Worker> = {
            let up = self.up.lock().unwrap();
            up.values().map(|(_, w)| w.clone()).collect()
        };
        let mut ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
        ids.sort_unstable();
        let whole = || workers.iter().all(|w| w.peers() == ids);
        self.until("every worker sees every other", whole).await;
    }

    /// The group once the faults are over: every worker sees every other,
    /// the map is the same everywhere, every blob told stored is read
    /// everywhere, and the register is read the same by all. Gives what it
    /// holds.
    async fn settled(&self) -> i64 {
        let workers: Vec<Worker> = (1..=MACHINES)
            .map(|m| self.worker(m).expect("a worker"))
            .collect();
        self.whole().await;
        // The calls the programs still wait for end.
        self.world.sleep(millis(35_000)).await;

        let written = self.ledger.lock().unwrap().written.clone();
        for w in &workers {
            let notes = w.map("notes").unwrap();
            let mut missing = written.clone();
            for _ in 0..600 {
                let keys = notes.keys(b"", None, 100_000).await.unwrap().keys;
                missing = written
                    .difference(&keys.into_iter().collect())
                    .cloned()
                    .collect();
                if missing.is_empty() {
                    break;
                }
                self.world.sleep(millis(100)).await;
            }
            for key in &missing {
                let mut on = Vec::new();
                for w in &workers {
                    let found = w.map("notes").unwrap().get(key).await.unwrap();
                    on.push((w.id(), found.is_some()));
                }
                self.befell(&format!("{:?}: {on:?}", String::from_utf8_lossy(key)));
            }
            assert_eq!(missing, BTreeSet::new(), "notes missing on {}", w.id());
        }

        let blobs = self.ledger.lock().unwrap().blobs.clone();
        for w in &workers {
            let files = w.blob("files").unwrap();
            for (id, bytes) in &blobs {
                let read = files.get(*id).await;
                let mut reader = read.unwrap_or_else(|f| panic!("blob {id}: {f:?}"));
                let mut got = Vec::new();
                tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut got)
                    .await
                    .unwrap();
                assert_eq!(&got, bytes);
            }
        }

        for w in &workers {
            let began = self.world.now();
            let got = w.register("sum").unwrap().get(b"n").await;
            let took = self.world.now() - began;
            let got = got.map(|r| r.map(|r| r.value));
            let sets = w.mesh().state.sets_of("sum", b"n");
            self.befell(&format!("{} reads {got:?} in {took:?}; {sets}", w.id()));
        }
        let mut sums = BTreeSet::new();
        for w in &workers {
            sums.insert(self.sum(w).await.expect("a read without faults"));
        }
        assert_eq!(sums.len(), 1, "{sums:?}");
        sums.pop_first().expect("a sum")
    }
}

/// The first step at which two runs differ, with the steps before it.
fn assert_same(a: &[Step], b: &[Step]) {
    let differs = a.iter().zip(b).position(|(a, b)| a != b);
    if let Some(i) = differs {
        let from = i.saturating_sub(10);
        panic!(
            "the runs differ at step {i}: {:?}\n{:?}",
            &a[from..=i],
            &b[from..=i]
        );
    }
    assert_eq!(a.len(), b.len());
}

/// The seeds a test runs, and whether they are its own: from
/// `NOXERVE_SIM_FIRST` (0 by default), as many as `NOXERVE_SIM_SEEDS` says,
/// or 6.
pub(super) fn seeds() -> (std::ops::Range<u64>, bool) {
    let number = |name| std::env::var(name).ok().and_then(|n| n.parse().ok());
    let (first, count) = (number("NOXERVE_SIM_FIRST"), number("NOXERVE_SIM_SEEDS"));
    let start = first.unwrap_or(0);
    let range = start..start + count.unwrap_or(6);
    (range, first.is_none() && count.is_none())
}

#[test]
fn a_run_is_a_function_of_its_seed() {
    let plan = Plan::default();
    let (a, b) = (run(1, plan), run(1, plan));
    assert_same(&a.steps, &b.steps);
    assert_eq!(a.sum, b.sum);
    assert_ne!(a.steps, run(2, plan).steps);
}

/// What every run ends with: the register holds the additions told done and
/// perhaps some that failed, and no keyed function ran twice.
fn check(seed: u64, ledger: &Ledger, sum: i64) {
    let sum = u64::try_from(sum).unwrap();
    assert!(
        (ledger.done..=ledger.begun).contains(&sum),
        "seed {seed}: the register holds {sum}, after {} additions of {}",
        ledger.done,
        ledger.begun
    );
    for (key, runs) in &ledger.runs {
        assert_eq!(*runs, 1, "seed {seed}: {key} ran {runs} times");
    }
}

#[test]
fn a_group_keeps_its_promises_through_cuts_and_crashes() {
    let (mut done, mut answered, mut failed, mut blobs, mut once, mut read) = (0, 0, 0, 0, 0, 0);
    let (seeds, usual) = seeds();
    for seed in seeds {
        let Ended { ledger, sum, .. } = run(seed, Plan::default());
        check(seed, &ledger, sum);
        done += ledger.done;
        answered += ledger.answered;
        failed += ledger.failed;
        blobs += ledger.blobs.len();
        once += ledger.runs.len();
        read += ledger.read;
    }
    if !usual {
        return;
    }
    // The runs met what they are for.
    assert!(done > 50, "{done} additions");
    assert!(answered > 50, "{answered} calls answered");
    assert!(failed > 0, "no call failed");
    assert!(blobs > 50, "{blobs} blobs");
    assert!(once > 50, "{once} keys");
    assert!(read > 50, "{read} marks read");
}

#[test]
fn a_group_keeps_its_promises_while_it_grows() {
    grows(Growth::Patient);
}

/// The same without the rule: some run pins two sets.
#[test]
#[ignore = "breaks the rule on purpose"]
fn a_group_that_grows_in_haste_splits() {
    grows(Growth::Hasty);
}

fn grows(growth: Growth) {
    for seed in seeds().0 {
        let Ended { ledger, sum, .. } = run(
            seed,
            Plan {
                growth,
                ..Plan::default()
            },
        );
        check(seed, &ledger, sum);
    }
}

/// A call over a link that has just opened carries its root. The worker
/// that ran it crashes and comes back, and the same key is called again:
/// its record is still there, for the caller's root is still kept, though
/// every root of the worker that ran it is over.
#[test]
fn a_call_on_a_new_link_is_recorded_under_its_callers_root() {
    let (seeds, _) = seeds();
    for seed in seeds.start..seeds.start + 4 * (seeds.end - seeds.start) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run({
            let group = group.clone();
            async move {
                for machine in 1..=3 {
                    group.start(machine).await;
                }
                // Worker 3 has just joined: it opens a link to worker 2 as
                // soon as it sees it.
                let caller = group.worker(3).unwrap();
                let ran = group.worker(2).unwrap().id();
                while !caller.peers().contains(&ran) {
                    group.world.sleep(Duration::from_micros(100)).await;
                }
                let args = || vec![Value::Text("order".into())];
                let first = caller.call(ran, "w.once", args(), vec![]).await;
                assert_eq!(first.unwrap().value, Value::Int(1));
                group.crash(2);
                group.world.sleep(millis(2_000)).await;
                group.start(2).await;
                group.world.sleep(millis(5_000)).await;
                let to = group.worker(1).unwrap().id();
                let again = caller.call(to, "w.once", args(), vec![]).await;
                assert_eq!(again.unwrap().value, Value::Int(1));
            }
        });
        let rootless = world.rootless();
        let runs = group.ledger.lock().unwrap().runs["order"];
        assert_eq!(runs, 1, "seed {seed}: without their root: {rootless:?}");
        assert_eq!(rootless, [""; 0], "seed {seed}");
    }
}

/// A peer that takes connections and never says hello is one that does not
/// answer: the dial ends after its counted ticks, the connection closes,
/// and the next dials fail at once, while calls and joins go on.
#[test]
fn a_peer_that_never_says_hello_holds_nothing_up() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    let tick = crate::machines::pacer::PACE;
    world.run(async move {
        let world = group.world.clone();
        group.start(1).await;
        group.start(2).await;
        let one = group.worker(1).unwrap();
        let two = group.worker(2).unwrap().id();
        while !one.peers().contains(&two) {
            world.sleep(millis(1)).await;
        }
        let addr: LinkAddr = "quic://127.0.0.1:4".parse().unwrap();
        let silent = world.home(4, &World::key(4));
        let listener = silent.driver().listen(&addr).await.ok().unwrap();
        let closed = Arc::new(Mutex::new(0));
        world.spawn({
            let (world, closed) = (world.clone(), closed.clone());
            async move {
                while let Ok(conn) = listener.accept().await {
                    let closed = closed.clone();
                    world.spawn(async move {
                        while let Ok(Some(_)) = conn.recv().await {}
                        *closed.lock().unwrap() += 1;
                    });
                }
            }
        });

        let began = world.now();
        let ended = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..3 {
            let (mesh, world) = (one.mesh().clone(), world.clone());
            let (addr, ended) = (addr.to_string(), ended.clone());
            group.world.spawn(async move {
                let failure = mesh.dial(&addr).await.unwrap_err();
                ended.lock().unwrap().push((world.now(), failure.kind));
            });
        }
        world.sleep(millis(100)).await;
        // Meanwhile calls are answered, and a worker joins.
        let called = world.now();
        let hi = Value::Int(1);
        let answer = one.call(two, "w.echo", vec![hi.clone()], vec![]).await;
        assert_eq!(answer.unwrap().value, hi);
        group.start(3).await;
        let three = group.worker(3).unwrap().id();
        while !one.peers().contains(&three) {
            world.sleep(millis(1)).await;
        }
        assert!(world.now() - called < millis(2_000), "{:?}", world.now());
        assert!(ended.lock().unwrap().is_empty());

        let ticks = u32::try_from(crate::driver::DIAL_TICKS).unwrap();
        world.sleep(began + tick * (ticks + 20) - world.now()).await;
        let ended = ended.lock().unwrap().clone();
        let kinds: Vec<FailureKind> = ended.iter().map(|e| e.1).collect();
        let (timeout, refused) = (FailureKind::Timeout, FailureKind::Unavailable);
        assert_eq!(kinds, [timeout, refused, refused], "{ended:?}");
        assert!(ended[2].0 - ended[0].0 < tick, "{ended:?}");
        assert_eq!(*closed.lock().unwrap(), 1);
    });
}

/// A hold is asked of a frame with the world free: one that wakes a task
/// that waits, as a test's hook that lets an answer go does, freezes
/// nothing. A task's waker takes the world, which the sender held while it
/// asked.
#[test]
fn a_hold_that_wakes_a_task_freezes_nothing() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let (go, mut gone) = tokio::sync::watch::channel(false);
        let woke = Arc::new(Mutex::new((false, false)));
        let waits = woke.clone();
        group.world.spawn(async move {
            waits.lock().unwrap().0 = true;
            let _ = gone.wait_for(|&go| go).await;
            waits.lock().unwrap().1 = true;
        });
        group
            .until("the task waits", || woke.lock().unwrap().0)
            .await;
        group.world.hold(move |_, _, _| {
            go.send_replace(true);
            false
        });
        group.start(1).await;
        group.start(2).await;
        group
            .until("the task the hold woke goes on", || woke.lock().unwrap().1)
            .await;
    });
}
