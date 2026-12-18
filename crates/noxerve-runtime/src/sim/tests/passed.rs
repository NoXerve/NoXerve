//! A worker that starts with state another start of it passed, or with
//! none: it recovers before it answers, so no read is older than a write
//! that was told done.

use super::*;
use crate::Event;

/// How worker 3 comes to start with state that is not the last it had.
#[derive(Clone, Copy, Debug)]
enum Back {
    /// With a copy of its directory made before the write: it learns of the
    /// later start as it joins.
    Copy,
    /// The start that has the directory was passed by one elsewhere, which
    /// took part in the write; it learned so while it ran, and ended.
    Elsewhere,
    /// With an empty directory, after it was declared dead.
    EmptyAfterCrash,
    /// With an empty directory, after it left.
    EmptyAfterLeaving,
}

/// The files of the directories that were set aside.
fn aside(files: &BTreeMap<std::path::PathBuf, Vec<u8>>) -> usize {
    files
        .keys()
        .filter(|f| f.starts_with("data/passed"))
        .count()
}

impl Group {
    /// Starts worker 3 on `machine`, where it joins through the others.
    async fn start_third(&self, machine: u64) -> Worker {
        let key = World::key(3);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .register("marks")
            .driver(home.driver());
        for other in [1, 2] {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("worker 3 starts");
        let up = (home, worker.clone());
        self.up.lock().unwrap().insert(machine, up);
        worker
    }

    /// Waits until each of `machines` sees `n` workers.
    async fn see(&self, machines: &[u64], n: usize) {
        let see = |m: &u64| self.worker(*m).is_some_and(|w| w.peers().len() == n);
        let what = format!("{machines:?} see {n} workers");
        self.until(&what, || machines.iter().all(see)).await;
    }

    async fn comes_back(self, back: Back) {
        let world = &self.world;
        let mark = |n: i64| Value::Int(n);
        for machine in 1..=2 {
            self.start(machine).await;
        }
        let first = self.start_third(3).await;
        self.see(&[1, 2, 3], 3).await;
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap());
        let marks = |w: &Worker| w.register("marks").unwrap();
        marks(&one).put(b"k", &mark(1), vec![]).await.unwrap();
        world.sleep(millis(1_000)).await;

        // Worker 3 is passed by a later start of itself.
        let mut events = first.events();
        let copy = world.files(3);
        match back {
            Back::Copy => {
                self.crash(3);
                self.start_third(3).await;
                self.see(&[1, 2, 3], 3).await;
            }
            Back::Elsewhere => {
                self.start_third(4).await;
                loop {
                    let event = events.recv().await.expect("an event");
                    if let Event::Superseded { .. } = event {
                        break;
                    }
                }
                self.crash(3);
                self.see(&[1, 2, 4], 3).await;
            }
            Back::EmptyAfterCrash | Back::EmptyAfterLeaving => {}
        }
        self.until("worker 3 has caught up", || {
            let up = self.worker(4).or(self.worker(3));
            up.is_some_and(|w| !w.is_catching_up())
        })
        .await;

        // Its replica recovers when it is first asked.
        marks(&one).get(b"k").await.unwrap();
        world.sleep(millis(2_000)).await;

        // Worker 1 misses the second write, which 2 and 3 are told done.
        let third = if self.worker(4).is_some() { 4 } else { 3 };
        world.cut(1, 2);
        world.cut(1, third);
        marks(&two).put(b"k", &mark(2), vec![]).await.unwrap();
        match back {
            Back::EmptyAfterLeaving => self.stop(third).await,
            _ => self.crash(third),
        }
        world.heal(1, 2);
        world.heal(1, third);
        self.see(&[1, 2], 2).await;

        match back {
            Back::Copy => world.set_files(3, copy),
            Back::Elsewhere => {}
            _ => world.set_files(3, BTreeMap::new()),
        }
        let third = self.start_third(3).await;
        assert!(third.is_catching_up() || !third.mesh().state.is_amnesic());
        assert_eq!(
            aside(&world.files(3)) > 0,
            matches!(back, Back::Copy | Back::Elsewhere),
            "seed {}: {back:?}",
            self.seed
        );
        // Workers 1 and 3 alone are a majority, and one of them missed the
        // write, the other lost it: no read ends while worker 2 is away.
        world.cut(1, 2);
        world.cut(2, 3);
        let (early, group) = (Arc::new(Mutex::new(None)), self.clone());
        let found = early.clone();
        world.spawn(async move {
            let read = one.register("marks").unwrap().get(b"k").await;
            let read = read.map(|r| r.map(|r| r.value));
            group.befell(&format!("worker 1 read {read:?}"));
            *found.lock().unwrap() = Some(read);
        });
        world.sleep(millis(3_000)).await;
        if let Some(Ok(read)) = &*early.lock().unwrap() {
            assert_eq!(*read, Some(mark(2)), "seed {}: {back:?}", self.seed);
        }
        world.heal(1, 2);
        world.heal(2, 3);
        self.see(&[1, 2, 3], 3).await;
        self.until("worker 3 has caught up", || !third.is_catching_up())
            .await;
        for w in [&third, &two] {
            let read = marks(w).get(b"k").await.unwrap().map(|r| r.value);
            assert_eq!(read, Some(mark(2)), "seed {}: {back:?}", self.seed);
        }
    }
}

#[test]
fn a_worker_without_the_last_state_it_had_recovers_before_it_answers() {
    let (seeds, _) = seeds();
    for seed in seeds {
        for back in [
            Back::Copy,
            Back::Elsewhere,
            Back::EmptyAfterCrash,
            Back::EmptyAfterLeaving,
        ] {
            let world = World::new(seed);
            let group = Group {
                seed,
                world: world.clone(),
                up: Arc::default(),
                ledger: Arc::default(),
            };
            world.run(group.comes_back(back));
        }
    }
}
