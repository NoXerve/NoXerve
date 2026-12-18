//! A worker that starts with state another start of it passed, or with
//! none: it recovers before it answers, so no read is older than a write
//! that was told done.

use std::path::Path;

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

/// The incarnation that the last start on this machine took.
fn last_start(world: &World, machine: u64) -> u64 {
    let files = world.files(machine);
    let text = String::from_utf8(files[Path::new("data/incarnation")].clone()).unwrap();
    text.trim().parse().expect("a number, and no mark")
}

impl Group {
    /// Nobody yet, in the world of `seed`.
    pub(super) fn new(seed: u64) -> Self {
        Group {
            seed,
            world: World::new(seed),
            up: Arc::default(),
            ledger: Arc::default(),
        }
    }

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
    pub(super) async fn see(&self, machines: &[u64], n: usize) {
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
            let group = Group::new(seed);
            group.world.clone().run(group.comes_back(back));
        }
    }
}

/// Worker 3 starts with an empty directory, and worker 2 waits for it to be
/// admitted. Only then does worker 1, which knew worker 3, say that this
/// start is not its last: worker 3 goes on as a later one, and admits worker
/// 2 as that.
#[test]
fn a_worker_that_is_passed_while_it_joins_admits_those_that_wait_for_it() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let group = Group::new(seed);
        let world = group.world.clone();
        world.run(async move {
            let world = &group.world;
            let start = |machine: u64, through: Option<u64>| {
                let key = World::key(machine);
                let home = world.home(machine, &key);
                let mut builder = Worker::builder(SERVICE)
                    .key(key)
                    .admit_any()
                    .listen(format!("quic://127.0.0.1:{machine}"))
                    .founding(crate::Founding::Wait)
                    .data_dir("data")
                    .register("marks")
                    .driver(home.driver());
                if let Some(through) = through {
                    builder = builder.join(format!("quic://127.0.0.1:{through}"));
                }
                let group = group.clone();
                home.driver().spawn(async move {
                    let worker = builder.start().await.expect("a start");
                    group.up.lock().unwrap().insert(machine, (home, worker));
                    std::future::pending::<()>().await;
                });
            };
            start(1, None);
            group
                .until("worker 1 is up", || group.worker(1).is_some())
                .await;
            start(3, Some(1));
            group
                .until("worker 3 is up", || group.worker(3).is_some())
                .await;
            group.see(&[1, 3], 2).await;
            let before = last_start(world, 3);
            group.stop(3).await;
            world.set_files(3, BTreeMap::new());
            world.cut(1, 3);
            start(3, Some(1));
            start(2, Some(3));
            world.sleep(millis(5_000)).await;
            assert!(group.worker(2).is_none() && group.worker(3).is_none());
            world.heal(1, 3);
            group.see(&[1, 2, 3], 3).await;
            let three = group.worker(3).unwrap();
            let now = last_start(world, 3);
            assert!(crate::incarnation::passes(now, before), "seed {seed}");
            group
                .until("worker 3 has caught up", || !three.is_catching_up())
                .await;
        });
    }
}
