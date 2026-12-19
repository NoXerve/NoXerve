//! A worker enters a group, and the member that admits it crashes at once:
//! one fault, which no rule for operators can forbid.

use super::*;
use crate::Failure;

/// The groups of these tests: a worker per machine, with one register.
#[derive(Clone)]
struct Entry {
    seed: u64,
    world: World,
    up: Arc<Mutex<BTreeMap<u64, (Home, Worker)>>>,
}

impl Entry {
    fn new(seed: u64, world: &World) -> Self {
        Entry {
            seed,
            world: world.clone(),
            up: Arc::default(),
        }
    }

    /// Starts a machine with the data directory `dir`, to join through the
    /// machines `through`.
    async fn start(&self, machine: u64, dir: &str, through: &[u64]) {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder("org.example.entries")
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir(dir)
            .replicas(3)
            .register("sums")
            .driver(home.driver());
        for other in through {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("a start");
        self.up.lock().unwrap().insert(machine, (home, worker));
    }

    fn one(&self, machine: u64) -> Worker {
        self.up.lock().unwrap()[&machine].1.clone()
    }

    fn crash(&self, machine: u64) {
        let (home, worker) = self.up.lock().unwrap().remove(&machine).unwrap();
        self.world.crash(&home);
        drop(worker);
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

    /// Waits until each of `machines` has `count` workers in view and has
    /// caught up.
    async fn settles(&self, machines: &[u64], count: usize) {
        let settled = |m: &u64| {
            let w = self.one(*m);
            w.peers().len() == count && !w.is_catching_up() && w.unresolved() == 0
        };
        self.until("settled", || machines.iter().all(settled)).await;
    }

    async fn put(&self, machine: u64, k: u8, value: i64) -> Result<(), Failure> {
        let sums = self.one(machine).register("sums").unwrap();
        let put = sums.put(&[k], &Value::Int(value), vec![]).await;
        put.map(|_| ())
    }

    async fn get(&self, machine: u64, k: u8) -> Result<Option<Value>, Failure> {
        let sums = self.one(machine).register("sums").unwrap();
        Ok(sums.get(&[k]).await?.map(|r| r.value))
    }

    /// Workers 1 and 2 hold keys 0 to 3. Worker 3 joins through worker 2,
    /// which crashes `after` so long.
    async fn loses_its_member(&self, after: Duration) {
        self.start(1, "data", &[]).await;
        self.start(2, "data", &[1]).await;
        self.settles(&[1, 2], 2).await;
        for k in 0..4 {
            self.put(1, k, 7).await.unwrap();
        }
        self.start(3, "data", &[2]).await;
        self.world.sleep(after).await;
        self.crash(2);
        self.world.sleep(millis(30_000)).await;
        // Those keys have a replica on each of two workers, and one is down:
        // nobody reads one as if it was never written.
        for (m, k) in [(1, 0), (3, 1)] {
            let read = self.get(m, k).await;
            assert_eq!(read.unwrap_err().kind, FailureKind::Timeout);
        }
    }

    /// Every worker reads keys 0 to 3 as they were written, and one set
    /// serves a key that is new.
    async fn is_whole(&self) {
        self.settles(&[1, 2, 3], 3).await;
        for m in 1..=3 {
            for k in 0..4 {
                assert_eq!(self.get(m, k).await.unwrap(), Some(Value::Int(7)));
            }
            self.put(m, 8, m as i64).await.unwrap();
            for by in 1..=3 {
                assert_eq!(self.get(by, 8).await.unwrap(), Some(Value::Int(m as i64)));
            }
        }
    }
}

/// How far worker 3 comes before its member crashes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Far {
    /// It is admitted, and has no list of the members yet.
    Admitted,
    /// It has the list, and waits for the answers to its questions.
    Listed,
    /// It has caught up.
    Settled,
}

const FAR: [(Far, u64); 3] = [
    (Far::Admitted, 0),
    (Far::Listed, 100),
    (Far::Settled, 1_000),
];

/// What worker 3 can do without its member, and what it tells its program.
async fn waits_alone(g: &Entry, far: Far) {
    let (one, three) = (g.one(1), g.one(3));
    // Its admission names the others by id. Their addresses come with the
    // list: it then reaches worker 1 on its own, which accepts it.
    let in_view = if far == Far::Admitted { 1 } else { 2 };
    assert_eq!((one.peers().len(), three.peers().len()), (in_view, in_view));
    assert_eq!(three.is_view_complete(), far != Far::Admitted);
    assert_eq!(three.is_catching_up(), far != Far::Settled);
    let new = g.put(3, 9, 5).await;
    if far == Far::Settled {
        // A new key has a set of three, and two are up.
        new.unwrap();
        return;
    }
    // Worker 2 may be the only one that knows a key's set: worker 3 waits
    // for it, and says so.
    let why = new.unwrap_err();
    assert_eq!(why.kind, FailureKind::Timeout);
    let two = crate::serve::worker_id(&World::key(2).peer_id());
    assert!(why.message.contains("has not caught up"), "{why:?}");
    assert!(why.message.contains(&two.to_string()), "{why:?}");
}

/// A crash right after an admission is one fault, and no step of an
/// operator. Nothing is lost, no second set is made, and all goes on by
/// itself once the member is back, with its state or without.
#[test]
fn a_worker_whose_member_crashes_goes_on_once_that_one_is_back() {
    for (far, after) in FAR {
        for dir in ["data", "empty"] {
            for seed in 1..=3 {
                let world = World::new(seed);
                let g = Entry::new(seed, &world);
                world.run(async move {
                    g.loses_its_member(millis(after)).await;
                    waits_alone(&g, far).await;
                    g.start(2, dir, &[1]).await;
                    g.is_whole().await;
                });
            }
        }
    }
}

/// If the member never comes back, a person starts the newcomer again with
/// the address of another, once the group dropped the one that is gone, and
/// replaces that one by a worker with its key and an empty directory.
#[test]
fn a_worker_whose_member_is_gone_for_good_starts_again_through_another() {
    for (_, after) in FAR {
        for seed in 1..=3 {
            let world = World::new(seed);
            let g = Entry::new(seed, &world);
            world.run(async move {
                g.loses_its_member(millis(after)).await;
                let one = g.one(1);
                let two = crate::serve::worker_id(&World::key(2).peer_id());
                g.until("worker 2 is dropped", || !one.peers().contains(&two))
                    .await;
                g.crash(3);
                g.start(3, "data", &[1]).await;
                g.settles(&[1, 3], 2).await;
                g.put(3, 9, 5).await.unwrap();
                g.start(2, "empty", &[1]).await;
                g.is_whole().await;
            });
        }
    }
}
