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

/// Waits until the worker says that a later start passed it.
async fn superseded(events: &mut tokio::sync::broadcast::Receiver<Event>) {
    loop {
        match events.recv().await {
            Ok(Event::Superseded { .. }) => return,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                panic!("the worker ended without saying that a later start passed it")
            }
            _ => {}
        }
    }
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
            .map("notes")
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
                superseded(&mut events).await;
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
            Back::EmptyAfterLeaving => {
                self.stop(third).await;
            }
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
            let group = Group::new(seed, &world);
            world.run(group.comes_back(back));
        }
    }
}

/// Worker 3 starts with an empty directory, and worker 2 waits for it to be
/// admitted. Only then does worker 1, which knew worker 3, say that this
/// start is not its last: worker 3 goes on as a later one, and admits worker
/// 2 as that.
#[test]
fn a_worker_that_goes_on_until_passed_it_joins_admits_those_that_wait_for_it() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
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

/// What a start does when it learns that a later one passed it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Busy {
    /// Its program writes one note after another to a map.
    Writing,
    /// It leaves, and waits for a worker to take its notes.
    Leaving,
}

impl Group {
    /// Worker 3 was cut off when it was started elsewhere, and took notes
    /// that no other worker has.
    async fn goes_on_until_passed(self, busy: Busy) {
        let world = &self.world;
        for machine in 1..=2 {
            self.start(machine).await;
        }
        let old = self.start_third(3).await;
        self.see(&[1, 2, 3], 3).await;
        let mut events = old.events();
        world.cut(1, 3);
        world.cut(2, 3);
        let new = self.start_third(4).await;
        self.up.lock().unwrap().remove(&3);
        for n in 0..3 {
            self.note(&old, format!("cut off, {n}")).await;
        }

        let heal = |after: Duration| {
            let world = world.clone();
            async move {
                world.sleep(after).await;
                world.heal(1, 3);
            }
        };
        let passed = || old.mesh().is_passed();
        let after = millis(world.draw(2_000));
        if busy == Busy::Leaving {
            let over = async {
                superseded(&mut events).await;
                world.now()
            };
            let (over, (handover, left), ()) = tokio::join!(
                over,
                async { (old.clone().shutdown().await, world.now()) },
                async {
                    heal(after).await;
                    assert!(!passed(), "seed {}", self.seed);
                    self.until("the leave is under way", || old.mesh().leaving.begun())
                        .await;
                }
            );
            self.befell(&format!("passed by {over:?}, left by {left:?}"));
            assert_eq!(handover, Handover::Incomplete, "seed {}", self.seed);
            // It waits for no tick and no worker from then on.
            assert!(left <= over + millis(10), "seed {}", self.seed);
        } else {
            let write = async {
                for n in 0.. {
                    let before = passed();
                    let name = format!("at {n}");
                    let notes = old.map("notes").unwrap();
                    let wrote = notes.put(name.as_bytes(), &Value::Int(n), vec![]).await;
                    if before {
                        let refused = wrote.expect_err("no write is told done any more");
                        assert_eq!(refused.kind, FailureKind::Unavailable);
                        return;
                    }
                    world.sleep(millis(world.draw(5))).await;
                }
            };
            tokio::join!(heal(after), write);
            let asked = world.now();
            assert_eq!(old.clone().shutdown().await, Handover::Incomplete);
            assert!(world.now() <= asked + millis(10), "seed {}", self.seed);
            superseded(&mut events).await;
        }

        // The worker did not leave: its later start stays in the group.
        world.heal(2, 3);
        world.sleep(millis(5_000)).await;
        self.see(&[1, 2, 4], 3).await;
        let notes = new.map("notes").unwrap();
        notes
            .put(b"later", &Value::Int(1), vec![])
            .await
            .expect("the later start takes writes");
        assert_eq!(new.shutdown().await, Handover::Complete);
        assert!(
            world.files(3)[Path::new("data/incarnation")].ends_with(b" passed\n"),
            "seed {}: the directory is marked",
            self.seed
        );
    }
}

/// For its maps, a start that a later one passed is like one that crashed:
/// from the moment it knows, it takes no write and hands nothing over, and
/// its program is told so at once, also in the middle of a leave.
#[test]
fn a_start_that_is_passed_ends_at_once_and_says_that_it_handed_nothing_over() {
    let (seeds, _) = seeds();
    for seed in seeds {
        for busy in [Busy::Writing, Busy::Leaving] {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            world.run(group.goes_on_until_passed(busy));
        }
    }
}

/// Worker 2 is restarted with its data before it heard of worker 3's last
/// start, so it knows only the start before. Worker 3 then starts again
/// with an empty directory, and asks 1 and 2 at once: each refuses it,
/// naming the start it knows, and the start that joins passes both. No
/// worker of the group refuses it as passed afterwards.
#[test]
fn a_start_raised_past_a_refusal_passes_every_start_refused_with() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let world = &group.world;
            for machine in 1..=2 {
                group.start(machine).await;
            }
            group.start_third(3).await;
            group.see(&[1, 2, 3], 3).await;
            // Worker 2 hears nothing of the next start of worker 3.
            world.cut(1, 2);
            world.cut(2, 3);
            group.crash(3);
            group.start_third(3).await;
            let known = last_start(world, 3);
            group.crash(2);
            world.heal(1, 2);
            world.heal(2, 3);
            group.start(2).await;
            group.crash(3);
            world.set_files(3, BTreeMap::new());
            let third = group.start_third(3).await;
            group.befell(&format!("worker 3 joined as {}", third.mesh().incarnation));
            world.sleep(millis(5_000)).await;
            assert!(
                !third.mesh().is_passed(),
                "seed {seed}: worker 3 was passed"
            );
            let now = last_start(world, 3);
            assert!(
                crate::incarnation::passes(now, known),
                "seed {seed}: {now} after {known}"
            );
        });
    }
}
