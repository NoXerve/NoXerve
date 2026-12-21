//! A key with two first sets: a replica that missed the key's first
//! requests is pinned alone to another, wider set once a worker has joined.
//! A worker of both sets that lost its state must recover on the one whose
//! quorum holds the value.

use super::*;
use crate::wire::Frame;

/// The replicas of a key, if the group has as many workers.
const REPLICAS: usize = 5;

impl Group {
    /// Starts the worker of `machine`, which joins through the others.
    async fn start_wide(&self, machine: u64) -> Worker {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .replicas(REPLICAS)
            .register("marks")
            .driver(home.driver());
        let up: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
        for other in up {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("a start");
        let up = (home, worker.clone());
        self.up.lock().unwrap().insert(machine, up);
        worker
    }

    async fn two_first_sets(self) {
        let world = &self.world;
        let marks = |w: &Worker| w.register("marks").unwrap();
        let set = |w: &Worker| {
            let replica = w.mesh().state.replica_of("marks", b"k");
            replica.map_or_else(Vec::new, |r| r.set().to_vec())
        };
        for machine in 1..=3 {
            self.start_wide(machine).await;
        }
        self.see(&[1, 2, 3], 3).await;
        self.know_the_pins(&[1, 2, 3]).await;
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap());

        // Workers 1 and 3 hold the value, which worker 2 misses.
        world.cut(1, 2);
        world.cut(2, 3);
        marks(&one)
            .put(b"k", &Value::Int(1), vec![])
            .await
            .expect("a majority of three");
        let first = set(&one);
        assert_eq!(first.len(), 3);

        // Worker 2 sees worker 4, and takes the key to the four of them.
        self.start_wide(4).await;
        self.until("worker 2 sees worker 4", || two.peers().len() == 4)
            .await;
        world.cut(2, 4);
        let _ = marks(&two).get(b"k").await;
        assert_eq!(set(&two).len(), 4, "seed {}", self.seed);

        self.crash(3);
        world.set_files(3, BTreeMap::new());
        world.heal(1, 2);
        world.heal(2, 3);
        world.heal(2, 4);
        let third = self.start_wide(3).await;
        self.see(&[1, 2, 3, 4], 4).await;
        self.know_the_pins(&[1, 2, 3, 4]).await;
        third.restored().await;
        assert_eq!(set(&third), first, "seed {}", self.seed);
        for machine in [1, 3, 4, 2] {
            let read = marks(&self.worker(machine).unwrap()).get(b"k").await;
            let read = read.expect("a read").map(|r| r.value);
            let of = format!("seed {}: machine {machine}", self.seed);
            assert_eq!(read, Some(Value::Int(1)), "{of}");
        }
    }

    /// Worker 2 cannot store that it has seen worker 3, as the key is first
    /// used on the three of them.
    async fn a_full_disk(self) {
        let world = &self.world;
        let pinned = |m| {
            let replica = self
                .worker(m)
                .unwrap()
                .mesh()
                .state
                .replica_of("marks", b"k");
            replica.map_or(0, |r| r.set().len())
        };
        self.start_wide(1).await;
        self.start_wide(2).await;
        self.see(&[1, 2], 2).await;
        self.know_the_pins(&[1, 2]).await;
        world.fail_writes(|machine, file| machine == 2 && file.ends_with("universe"));
        self.start_wide(3).await;
        self.see(&[1, 2, 3], 3).await;
        let marks = |m| self.worker(m).unwrap().register("marks").unwrap();
        let _ = marks(2).put(b"k", &Value::Int(1), vec![]).await;
        assert_eq!(pinned(2), 0, "seed {}: it would forget worker 3", self.seed);
        world.fail_writes(|_, _| false);
        self.know_the_pins(&[1, 2, 3]).await;
        marks(2).put(b"k", &Value::Int(2), vec![]).await.unwrap();
        assert_eq!(pinned(2), 3, "seed {}", self.seed);
    }

    /// Worker 1 admits worker 2, which goes down before it is in worker 1's
    /// view, so before it asks worker 1 anything. Worker 1 goes down and
    /// comes back with its state, and uses a key first: worker 2 is among
    /// the workers its first set is placed over. Gives worker 2 and the set.
    async fn admitted_and_down(self) -> (WorkerId, Vec<WorkerId>) {
        let world = &self.world;
        self.start_wide(1).await;
        self.start_wide(3).await;
        self.see(&[1, 3], 2).await;
        self.know_the_pins(&[1, 3]).await;
        // Worker 2 reaches worker 1 alone, and says no more than its hello
        // and its join.
        world.cut(2, 3);
        let admitted = Arc::new(Mutex::new(None));
        world.hold({
            let admitted = admitted.clone();
            move |from, to, frame| {
                if let (1, 2, Frame::Admitted(a)) = (from, to, frame) {
                    *admitted.lock().unwrap() = Some(a.worker);
                }
                let says = matches!(frame, Frame::Hello(_) | Frame::Join(_));
                (from, to) == (2, 1) && !says
            }
        });
        let key = World::key(2);
        let home = world.home(2, &key);
        let builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen("quic://127.0.0.1:2")
            .data_dir("data")
            .replicas(REPLICAS)
            .register("marks")
            .driver(home.driver())
            .join("quic://127.0.0.1:1");
        world.spawn(async move {
            let _ = builder.start().await;
        });
        let two = || *admitted.lock().unwrap();
        self.until("worker 1 admits worker 2", || two().is_some())
            .await;
        world.crash(&home);
        world.hold(|_, _, _| false);
        self.crash(1);
        let one = self.start_wide(1).await;
        self.see(&[1, 3], 2).await;
        self.know_the_pins(&[1, 3]).await;
        let marks = one.register("marks").unwrap();
        marks.put(b"k", &Value::Int(1), vec![]).await.unwrap();
        let set = one.mesh().state.replica_of("marks", b"k").unwrap();
        (two().unwrap(), set.set().to_vec())
    }

    /// Worker 1 admits worker 2, a new worker, and goes down before its
    /// answer arrives; it comes back with its state, and worker 2 asks it
    /// again. Gives what each answer said of worker 2's earlier starts.
    async fn admitted_again_after_a_restart(self) -> Vec<Option<u64>> {
        let world = &self.world;
        self.start_wide(1).await;
        self.start_wide(3).await;
        self.see(&[1, 3], 2).await;
        self.know_the_pins(&[1, 3]).await;
        let answers = Arc::new(Mutex::new(Vec::new()));
        let record = {
            let answers = answers.clone();
            move |hold: bool| {
                let answers = answers.clone();
                move |from, to, frame: &Frame| {
                    let Frame::Admitted(a) = frame else {
                        return false;
                    };
                    let mine = (from, to) == (1, 2);
                    if mine {
                        answers.lock().unwrap().push(a.earlier);
                    }
                    hold && mine
                }
            }
        };
        // The first answer waits, and is lost as worker 1 goes down.
        world.hold(record(true));
        let key = World::key(2);
        let home = world.home(2, &key);
        let builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen("quic://127.0.0.1:2")
            .data_dir("data")
            .replicas(REPLICAS)
            .register("marks")
            .driver(home.driver())
            .join("quic://127.0.0.1:1");
        let two = Arc::new(Mutex::new(None));
        world.spawn({
            let two = two.clone();
            async move {
                *two.lock().unwrap() = Some(builder.start().await.is_ok());
            }
        });
        let asked = || answers.lock().unwrap().len();
        self.until("worker 1 admits worker 2", || asked() == 1)
            .await;
        self.crash(1);
        world.hold(record(false));
        world.pass(1, 2);
        self.start_wide(1).await;
        self.until("worker 2 joined", || two.lock().unwrap().is_some())
            .await;
        assert_eq!(*two.lock().unwrap(), Some(true), "seed {}", self.seed);
        world.crash(&home);
        answers.lock().unwrap().clone()
    }

    /// Waits until each of `machines` has caught up.
    async fn know_the_pins(&self, machines: &[u64]) {
        let knows = |m: &u64| self.worker(*m).is_some_and(|w| !w.is_catching_up());
        self.until("they have caught up", || machines.iter().all(knows))
            .await;
    }
}

#[test]
fn a_worker_that_cannot_store_whom_it_knows_accepts_no_first_set() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.a_full_disk());
    }
}

#[test]
fn a_worker_that_lost_its_state_recovers_on_the_first_set_in_use() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.two_first_sets());
    }
}

/// A worker that was admitted and went down before it was in its
/// admitter's view is in the admitter's universe for good: the admitter,
/// back with its state, places no first set without it.
#[test]
fn a_member_back_with_its_state_places_over_whom_it_admitted() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let (two, set) = world.run(group.admitted_and_down());
        assert!(set.contains(&two), "seed {seed}: {set:?} leaves out {two}");
    }
}

/// A start that its admitter admitted as new is new still when it asks
/// again after the admitter came back with its state: it is not taken for
/// one that lost its state.
#[test]
fn a_start_admitted_as_new_is_new_after_its_admitter_restarts() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let answers = world.run(group.admitted_again_after_a_restart());
        assert!(answers.len() >= 2, "seed {seed}: {answers:?}");
        assert!(
            answers.iter().all(Option::is_none),
            "seed {seed}: {answers:?}"
        );
    }
}
