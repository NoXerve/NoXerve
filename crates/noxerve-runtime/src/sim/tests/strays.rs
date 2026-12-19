//! First sets that one replica alone pinned: a worker uses a key for the
//! first time while it reaches nobody, and crashes. No quorum belongs to
//! that set, and the workers that join later place the key over more
//! workers, on another one.
//!
//! Nothing says yet that the first one is void. The tests that expect a
//! failure hold what can go wrong for that reason; each fails once it is
//! repaired, and then expects none.

use super::*;

/// The replicas of a key, if the group has as many workers.
const REPLICAS: usize = 3;

/// The keys of a run, each used first by one worker alone.
const KEYS: u8 = 40;

/// How many runs a test makes, each from a seed of its own.
const RUNS: u64 = 3;

/// The groups of these tests: a worker per machine, with one register.
#[derive(Clone)]
struct Strays {
    seed: u64,
    world: World,
    up: Arc<Mutex<BTreeMap<u64, (Home, Worker)>>>,
}

impl Strays {
    /// Starts a machine with the data directory `dir`, and waits until
    /// every worker sees all of them and knows what it holds. Another
    /// directory than it had is a loss of its state.
    async fn start_from(&self, machine: u64, dir: &str) {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder("org.example.strays")
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir(dir)
            .replicas(REPLICAS)
            .register("sums")
            .driver(home.driver());
        let others: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
        for other in others {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("a start");
        self.up.lock().unwrap().insert(machine, (home, worker));
        for _ in 0..1200 {
            if self.is_whole() {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        panic!("seed {}: not whole after two minutes", self.seed);
    }

    fn is_whole(&self) -> bool {
        let up = self.up.lock().unwrap();
        up.values()
            .all(|(_, w)| w.peers().len() == up.len() && w.is_restored())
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

    /// Whether worker `machine` reads what was written to key `k`.
    async fn reads(&self, machine: u64, k: u8) -> bool {
        let read = self.one(machine).register("sums").unwrap().get(&[k]).await;
        matches!(read, Ok(Some(r)) if r.value == Value::Int(7))
    }
}

/// Runs `scenario` from several seeds; it gives how many of its keys went
/// wrong.
fn expect_none<F>(scenario: fn(Strays) -> F)
where
    F: Future<Output = usize> + Send + 'static,
{
    let mut wrong = 0;
    for seed in 1..=RUNS {
        let world = World::new(seed);
        let group = Strays {
            seed,
            world: world.clone(),
            up: Arc::default(),
        };
        wrong += world.run(scenario(group));
    }
    let all = RUNS * u64::from(KEYS);
    assert!(wrong == 0, "{wrong} of {all} keys went wrong");
}

/// Two workers, then four. Worker 1 alone pinned each key to the first two.
/// Worker 3 writes it while worker 2 is slow to hear of it, and worker 1
/// reads it.
async fn a_growth(g: Strays) -> usize {
    g.start(1).await;
    g.start(2).await;
    g.uses_alone(1).await;
    g.start(3).await;
    g.start(4).await;
    let mut wrong = 0;
    for k in 0..KEYS {
        g.world.cut(3, 2);
        let done = g.puts(3, k).await;
        let read = g.reads(1, k).await;
        g.world.heal(3, 2);
        wrong += usize::from(done && !read);
        g.world.sleep(millis(500)).await;
    }
    wrong
}

/// Three workers, then five. Worker 1 alone pinned each key to the first
/// three, and then worker 2 loses its state.
async fn a_recovery(g: Strays) -> usize {
    for m in 1..=3 {
        g.start(m).await;
    }
    g.uses_alone(1).await;
    for m in 4..=5 {
        g.start(m).await;
    }
    g.crash(2);
    g.start_from(2, "empty").await;
    let mut wrong = 0;
    for k in 0..KEYS {
        let done = g.puts(4, k).await;
        let mut all = true;
        for m in 1..=5 {
            all &= g.reads(m, k).await;
        }
        wrong += usize::from(done && !all);
    }
    wrong
}

/// Worker 1 alone pinned each key to the first three of five workers, and
/// worker 2 alone to a set of the first four. Everyone is up, and a key
/// counts that no worker can read in the end.
async fn two_strays(g: Strays) -> usize {
    for m in 1..=3 {
        g.start(m).await;
    }
    g.uses_alone(1).await;
    g.start(4).await;
    g.uses_alone(2).await;
    g.start(5).await;
    let mut wrong = 0;
    for k in 0..KEYS {
        let mut read = false;
        for _ in 0..3 {
            for m in 1..=5 {
                let sums = g.one(m).register("sums").unwrap();
                read = sums.get(&[k]).await.is_ok();
            }
            g.world.sleep(millis(2_000)).await;
        }
        wrong += usize::from(!read);
    }
    wrong
}

/// Worker 1 alone pinned each key to the first three of four workers. Every
/// key is written and read, and then worker 4 goes down: the others are up,
/// three replicas or two of three for every key.
async fn one_down(g: Strays) -> usize {
    for m in 1..=3 {
        g.start(m).await;
    }
    g.uses_alone(1).await;
    g.start(4).await;
    let mut wrong = 0;
    for k in 0..KEYS {
        wrong += usize::from(!g.puts(4, k).await);
        for m in 1..=4 {
            g.reads(m, k).await;
        }
    }
    g.world.sleep(millis(10_000)).await;
    g.crash(4);
    g.world.sleep(millis(10_000)).await;
    for k in 0..KEYS {
        let mut all = true;
        for m in 1..=3 {
            all &= g.reads(m, k).await;
        }
        wrong += usize::from(!all);
    }
    wrong
}

#[test]
fn a_growth_does_not_revive_a_stray_first_set() {
    expect_none(a_growth);
}

#[test]
#[should_panic(expected = "keys went wrong")]
fn a_recovery_revives_a_stray_first_set() {
    expect_none(a_recovery);
}

#[test]
#[should_panic(expected = "keys went wrong")]
fn two_stray_first_sets_block_a_key() {
    expect_none(two_strays);
}

#[test]
#[should_panic(expected = "keys went wrong")]
fn a_stray_replica_never_counts() {
    expect_none(one_down);
}
