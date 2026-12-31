//! Groups whose workers leave: what a worker that leaves was told done
//! stays in the group.

use super::*;
use crate::worker::Gone;

/// A worker that leaves right after its program wrote to a map does not
/// take the writes with it: with links still being opened or cut, with
/// another worker that leaves at the same time, and down to the last
/// worker, which says that nobody holds them.
#[test]
fn a_worker_that_leaves_leaves_its_writes_behind() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..40 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.clone().leaves());
    }
}

impl Group {
    async fn leaves(self) {
        let world = &self.world;
        for machine in 1..MACHINES {
            self.start(machine).await;
        }
        if !self.seed.is_multiple_of(4) {
            self.start(MACHINES).await;
            self.whole().await;
        }
        let a = 1 + world.draw(MACHINES);
        let b = 1 + (a + world.draw(MACHINES - 1)) % MACHINES;
        match self.seed % 4 {
            // It has just joined, and its links are still being opened.
            0 => {
                self.start(MACHINES).await;
                self.notes(MACHINES).await;
                let handover = self.stop(MACHINES).await;
                assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
            }
            // One of its links is cut, just now or for a while.
            1 => {
                self.befell(&format!("machines {a} and {b} are cut off"));
                world.cut(a, b);
                world.sleep(millis(world.draw(3_000))).await;
                self.notes(a).await;
                let handover = self.stop(a).await;
                assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
                world.heal(a, b);
            }
            // Two leave at once.
            2 => {
                tokio::join!(self.notes(a), self.notes(b));
                let later = world.draw(40);
                let (one, two) = tokio::join!(self.stop(a), async {
                    world.sleep(millis(later)).await;
                    self.stop(b).await
                });
                let complete = Some(Handover::Complete);
                assert_eq!((one, two), (complete, complete), "seed {}", self.seed);
            }
            // All leave, one after another or the last two at once.
            _ => {
                let mut order: Vec<u64> = (1..=MACHINES).collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, world.draw(i as u64 + 1) as usize);
                }
                for &machine in &order[..2] {
                    self.notes(machine).await;
                    let handover = self.stop(machine).await;
                    assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
                }
                let (c, d) = (order[2], order[3]);
                self.notes(c).await;
                let written = self.ledger.lock().unwrap().written.len();
                if world.draw(2) == 0 {
                    let handover = self.stop(c).await;
                    assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
                    let keys = self.worker(d).unwrap().map("notes").unwrap();
                    let keys = keys.keys(b"", None, 1_000).await.unwrap().keys;
                    assert_eq!(keys.len(), written, "seed {}", self.seed);
                    assert_eq!(self.stop(d).await, Some(Handover::Incomplete));
                } else {
                    // Neither may count the other, whichever is first.
                    let (one, two) = tokio::join!(self.stop(c), self.stop(d));
                    assert!(
                        one == Some(Handover::Incomplete) || two == Some(Handover::Incomplete),
                        "seed {}: both left, each held by the other",
                        self.seed
                    );
                }
            }
        }
    }
}

/// Register keys that a worker wrote by compare-and-set, and that another
/// worker read, are read by every worker that stays, as soon as it hears
/// that the writer left and again once the leave is over, and once another
/// worker has joined, since at least two of each key's three replicas
/// stay. In groups of three and of four workers.
#[test]
fn a_register_that_a_worker_that_left_wrote_is_read_by_those_that_stay() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.clone().reads_after_a_leave(3 + seed % 2, false));
    }
}

/// The same, with keys that the writer first read as soon as it joined,
/// while the group held only the first worker and itself. Once the others
/// have joined, each key still has three replicas to keep, and two of them
/// stay when the writer leaves.
#[test]
fn a_register_first_used_by_two_workers_is_read_once_one_of_them_left() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.clone().reads_after_a_leave(3 + seed % 2, true));
    }
}

/// A worker that leaves while a register key's set has no majority without
/// it, and no other worker is there to grow the set to, leaves
/// incomplete, and its program is told: two workers, whose key is on both,
/// and one leaves.
#[test]
fn a_worker_whose_register_has_no_majority_without_it_leaves_incomplete() {
    let world = World::new(0);
    let group = Group::new(0, &world);
    world.run(async move {
        for machine in 1..=2 {
            group.start(machine).await;
        }
        group.see_each_other(&[1, 2]).await;
        let marks = group.worker(2).unwrap().register("marks").unwrap();
        let value = Value::Text("a mark".into());
        let swap = marks.compare_and_set(b"key", None, Some(&value), vec![]);
        let swap = swap.await;
        assert!(matches!(swap, Ok(Swap::Done)), "{swap:?}");
        assert_eq!(group.stop(2).await, Some(Handover::Incomplete));
    });
}

/// A worker that still owes a catch-up its complete answer when it leaves
/// says no goodbye. Its handover is incomplete, and the others hear that
/// it failed, as of a worker that is down, so the catch-up that waits for
/// it passes over nothing only it may know. Worker 2 answered worker 3
/// that its answer was not complete, as one that lost its state and has
/// not caught up answers.
#[test]
fn a_worker_that_owes_a_catch_up_its_answer_leaves_with_no_goodbye() {
    let world = World::new(0);
    let group = Group::new(0, &world);
    world.run(async move {
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.see_each_other(&[1, 2, 3]).await;
        let (asker, leaver) = (group.worker(3).unwrap(), group.worker(2).unwrap());
        let start = asker.mesh().incarnation;
        let owed = crate::machines::pins::Input::Incomplete {
            asker: asker.id(),
            start,
            lost: true,
        };
        leaver.mesh().step_pins(owed);
        let mut events = group.worker(1).unwrap().events();
        let gone = leaver.id();
        assert_eq!(group.stop(2).await, Some(Handover::Incomplete));
        assert_eq!(group.goodbye(&mut events, gone).await, Gone::Failed);
    });
}

/// Worker 2 is slow to read its pins as worker 4 joins and asks it, and
/// begins to leave while that answer is under way. A question is owed from
/// its arrival until its whole answer is posted, so worker 2 says goodbye
/// only once the answer is posted: worker 1 hears no goodbye before.
#[test]
fn a_leave_says_goodbye_only_once_an_answer_under_way_is_posted() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..8 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.see_each_other(&[1, 2, 3]).await;
            let leaver = group.worker(2).unwrap();
            let slow = leaver.mesh().state.slow_answers.clone();
            slow.send_replace(true);
            group.start(4).await;
            let asker = group.worker(4).unwrap().id();
            group
                .until("worker 2 reads its answer to worker 4", || {
                    leaver.mesh().pins(|p| p.owed().reading.contains(&asker))
                })
                .await;
            let mut events = group.worker(1).unwrap().events();
            let left = group.leave_in_turn(2);
            group.world.sleep(millis(3_000)).await;
            let gone = leaver.id();
            assert!(
                !said_goodbye(&mut events, gone),
                "seed {}: a goodbye before the answer",
                group.seed
            );
            assert!(left.lock().unwrap().is_none(), "seed {}", group.seed);
            slow.send_replace(false);
            assert_eq!(
                group.goodbye(&mut events, gone).await,
                Gone::Left,
                "seed {}",
                group.seed
            );
        });
    }
}

/// Worker 2's answer to worker 4 waits for a newcomer, and the push that
/// completes it is under way, slow to read, as worker 2 begins to leave.
/// The question is owed until that push is posted, so worker 2 says
/// goodbye only then.
#[test]
fn a_leave_says_goodbye_only_once_a_push_under_way_is_posted() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..8 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.see_each_other(&[1, 2, 3]).await;
            let leaver = group.worker(2).unwrap();
            let mesh = leaver.mesh();
            // Its answer waits for the newcomer alone, not for its first view.
            group
                .until("worker 2's first view is complete", || {
                    mesh.pins(|p| p.is_view_complete())
                })
                .await;
            group.newcomer(mesh, NEWCOMER);
            group.start(4).await;
            let asker = group.worker(4).unwrap().id();
            group
                .until("worker 2 owes worker 4 a push", || {
                    mesh.pins(|p| p.owed().waits.contains(&asker))
                })
                .await;
            let slow = mesh.state.slow_answers.clone();
            slow.send_replace(true);
            mesh.step_pins(crate::machines::pins::Input::Gone(NEWCOMER));
            assert_eq!(
                mesh.pins(|p| p.owed().reading),
                [asker],
                "seed {}",
                group.seed
            );
            let mut events = group.worker(1).unwrap().events();
            let left = group.leave_in_turn(2);
            group.world.sleep(millis(3_000)).await;
            let gone = leaver.id();
            assert!(
                !said_goodbye(&mut events, gone),
                "seed {}: a goodbye before the push",
                group.seed
            );
            assert!(left.lock().unwrap().is_none(), "seed {}", group.seed);
            slow.send_replace(false);
            let how = group.goodbye(&mut events, gone).await;
            assert_eq!(how, Gone::Left, "seed {}", group.seed);
        });
    }
}

/// Worker 4 joins, and its first view never completes, as when a member
/// buried before its join holds it back. Worker 5 joins and asks worker 4,
/// whose answer is not complete. Worker 4 leaves: it does not wait for its
/// first view, but says to worker 5 that it cannot answer, which ends
/// what it owes, and says goodbye.
#[test]
fn a_leave_does_not_wait_for_its_first_view_to_answer() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..8 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.see_each_other(&[1, 2, 3]).await;
            group.start(4).await;
            let leaver = group.worker(4).unwrap();
            leaver.mesh().hold_first_view();
            group.start(5).await;
            let asker = group.worker(5).unwrap().id();
            group
                .until("worker 4 owes worker 5 a push", || {
                    leaver.mesh().pins(|p| p.owed().waits.contains(&asker))
                })
                .await;
            // Worker 1, which hears the goodbye, has worker 4 in its view.
            group.see_each_other(&[1, 4]).await;
            let mut events = group.worker(1).unwrap().events();
            group.leave_in_turn(4);
            let gone = leaver.id();
            let how = group.goodbye(&mut events, gone).await;
            assert_eq!(how, Gone::Left, "seed {}", group.seed);
        });
    }
}

/// Worker 2 answered worker 3, which then crashed and was declared dead,
/// before 3 entered its view: a newcomer that never will. Worker 4 joins
/// and asks worker 2, whose answer waits for that newcomer. Worker 2
/// leaves: it says to worker 4 that it cannot answer, and says goodbye.
#[test]
fn a_leave_does_not_wait_for_a_newcomer_that_never_enters_its_view() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..8 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.see_each_other(&[1, 2, 3]).await;
            let leaver = group.worker(2).unwrap();
            let stuck = group.worker(3).unwrap().id();
            group
                .until("worker 2's first view is complete", || {
                    leaver.mesh().pins(|p| p.is_view_complete())
                })
                .await;
            group.crash(3);
            group
                .until("worker 2 dropped worker 3", || {
                    !leaver.peers().contains(&stuck)
                })
                .await;
            group.newcomer(leaver.mesh(), stuck);
            group.start(4).await;
            let asker = group.worker(4).unwrap().id();
            group
                .until("worker 2 owes worker 4 a push", || {
                    leaver.mesh().pins(|p| p.owed().waits.contains(&asker))
                })
                .await;
            let mut events = group.worker(1).unwrap().events();
            group.leave_in_turn(2);
            let gone = leaver.id();
            assert_eq!(
                group.goodbye(&mut events, gone).await,
                Gone::Left,
                "seed {}",
                group.seed
            );
        });
    }
}

/// Whether worker `gone` said goodbye, by the events so far.
fn said_goodbye(
    events: &mut tokio::sync::broadcast::Receiver<crate::Event>,
    gone: WorkerId,
) -> bool {
    let mut said = false;
    while let Ok(event) = events.try_recv() {
        said |= matches!(event, crate::Event::Left { worker, .. } if worker == gone);
    }
    said
}

/// A worker that asked and was answered, and never enters the view.
const NEWCOMER: WorkerId = 99;

impl Group {
    /// What the runtime steps for a question of `newcomer` and its whole
    /// answer, had it asked before it entered the view.
    fn newcomer(&self, mesh: &Arc<crate::mesh::Mesh>, newcomer: WorkerId) {
        use crate::machines::pins::Input;
        mesh.step_pins(Input::Asked(newcomer));
        let view = mesh.pins(|p| p.digests(newcomer, mesh.state.losses_digest()).view);
        mesh.step_pins(Input::Answered {
            asker: newcomer,
            view,
            fresh: true,
            whole: true,
        });
    }

    /// How worker `gone` left, once it did, within a minute of the world.
    async fn goodbye(
        &self,
        events: &mut tokio::sync::broadcast::Receiver<crate::Event>,
        gone: WorkerId,
    ) -> Gone {
        use tokio::sync::broadcast::error::RecvError;
        let heard = async {
            loop {
                match events.recv().await {
                    Ok(crate::Event::Left { worker, how }) if worker == gone => return how,
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(e) => panic!("the worker stopped: {e:?}"),
                }
            }
        };
        tokio::select! {
            how = heard => how,
            () = self.world.sleep(millis(60_000)) => {
                panic!("seed {}: no goodbye of {gone} after a minute", self.seed)
            }
        }
    }

    /// Worker `machine` leaves, in a task of its own: what its leave gave,
    /// once it is done.
    fn leave_in_turn(&self, machine: u64) -> Arc<Mutex<Option<Option<Handover>>>> {
        let left = Arc::new(Mutex::new(None));
        let (group, done) = (self.clone(), left.clone());
        self.world.spawn(async move {
            let handover = group.stop(machine).await;
            *done.lock().unwrap() = Some(handover);
        });
        left
    }
}

impl Group {
    /// Workers 1 to `n` start; if `early`, worker 2 first reads the keys
    /// once it sees worker 1, before the others start. Worker 2 writes the
    /// keys by compare-and-set and worker 1 reads them. Worker 2 leaves;
    /// each worker that stays reads them as soon as it hears it, and again
    /// once the leave is over. A worker joins, and once each has heard
    /// that, each reads them again.
    async fn reads_after_a_leave(self, n: u64, early: bool) {
        let keys: Vec<String> = (0..8).map(|i| format!("key {i}")).collect();
        let first = if early { 2 } else { n };
        for machine in 1..=first {
            self.start(machine).await;
        }
        if early {
            self.see_each_other(&[1, 2]).await;
            let marks = self.worker(2).expect("worker 2").register("marks").unwrap();
            for key in &keys {
                let found = marks.get(key.as_bytes()).await;
                assert!(matches!(found, Ok(None)), "seed {}: {found:?}", self.seed);
            }
            self.befell("worker 2 read every key, with worker 1 alone besides");
            for machine in 3..=n {
                self.start(machine).await;
            }
        }
        let all: Vec<u64> = (1..=n).collect();
        self.see_each_other(&all).await;
        let writer = self.worker(2).expect("worker 2");
        let marks = writer.register("marks").unwrap();
        for key in &keys {
            let value = Value::Text(key.clone());
            let swap = marks.compare_and_set(key.as_bytes(), None, Some(&value), vec![]);
            let swap = swap.await;
            assert!(
                matches!(swap, Ok(Swap::Done)),
                "seed {}: {swap:?}",
                self.seed
            );
        }
        self.befell("worker 2 wrote every key");
        let failed = self.read_on(&[1], &keys, "before the leave").await;
        assert!(failed.is_empty(), "seed {}: {failed:#?}", self.seed);

        let stay: Vec<u64> = (1..=n).filter(|&m| m != 2).collect();
        let gone = writer.id();
        let (told, mut on_leave) = tokio::sync::mpsc::unbounded_channel();
        for &m in &stay {
            let worker = self.worker(m).expect("a worker");
            let (mut events, keys, told) = (worker.events(), keys.clone(), told.clone());
            self.world.spawn(async move {
                wait_for(&mut events, || !worker.peers().contains(&gone)).await;
                let _ = told.send(reads(m, &worker, &keys).await);
            });
        }
        drop(told);
        self.stop(2).await;
        let mut failed = Vec::new();
        while let Some(reads) = on_leave.recv().await {
            failed.extend(reads.into_iter().map(|f| format!("on the leave: {f}")));
        }
        failed.extend(self.read_on(&stay, &keys, "after the leave").await);

        let joiner = n + 1;
        let mut heard: Vec<_> = stay
            .iter()
            .map(|&m| self.worker(m).expect("a worker").events())
            .collect();
        self.start(joiner).await;
        let joined = self.worker(joiner).expect("the joiner").id();
        for (events, &m) in heard.iter_mut().zip(&stay) {
            let worker = self.worker(m).expect("a worker");
            wait_for(events, || worker.peers().contains(&joined)).await;
        }
        let mut now: Vec<u64> = stay.clone();
        now.push(joiner);
        self.see_each_other(&now).await;
        failed.extend(self.read_on(&now, &keys, "after the join").await);
        assert!(
            failed.is_empty(),
            "seed {}, {:?}: reads failed: {failed:#?}",
            self.seed,
            self.world.now()
        );
    }

    /// Waits, by their events, until each worker of `machines` sees all of
    /// them.
    async fn see_each_other(&self, machines: &[u64]) {
        let workers: Vec<Worker> = machines
            .iter()
            .map(|&m| self.worker(m).expect("a worker"))
            .collect();
        let ids: Vec<WorkerId> = workers.iter().map(Worker::id).collect();
        for worker in &workers {
            let mut events = worker.events();
            wait_for(&mut events, || {
                ids.iter().all(|id| worker.peers().contains(id))
            })
            .await;
        }
    }

    /// Each worker of `machines` reads every key of `keys`, and finds what
    /// worker 2 wrote there. Gives the reads that failed, `when` first.
    async fn read_on(&self, machines: &[u64], keys: &[String], when: &str) -> Vec<String> {
        self.befell(&format!("machines {machines:?} read, {when}"));
        let mut failed = Vec::new();
        for &m in machines {
            let worker = self.worker(m).expect("a worker");
            let reads = reads(m, &worker, keys).await;
            failed.extend(reads.into_iter().map(|f| format!("{when}: {f}")));
        }
        failed
    }
}

/// `worker`, of machine `m`, reads every key of `keys`, and finds the key
/// written there as text. Gives the reads that failed.
async fn reads(m: u64, worker: &Worker, keys: &[String]) -> Vec<String> {
    let marks = worker.register("marks").unwrap();
    let mut failed = Vec::new();
    for key in keys {
        match marks.get(key.as_bytes()).await {
            Ok(found) => assert_eq!(found.map(|r| r.value), Some(Value::Text(key.clone()))),
            Err(f) => failed.push(format!("machine {m} ({}), {key}: {f:?}", worker.id())),
        }
    }
    failed
}

/// Waits on `events` until `ready` holds. It is checked first, and again
/// after each event, so a change that came before the wait is not missed.
async fn wait_for(
    events: &mut tokio::sync::broadcast::Receiver<crate::Event>,
    ready: impl Fn() -> bool,
) {
    use tokio::sync::broadcast::error::RecvError;
    while !ready() {
        match events.recv().await {
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => panic!("the worker stopped while the test waited"),
        }
    }
}

/// A worker leaves while a link with no member holds a frame that its peer
/// does not take: a client that says hello and then reads nothing, so that
/// the worker's own hello waits to be sent. Nothing will ever pass a
/// verdict on that link, and the worker still ends.
#[test]
fn a_link_with_no_member_that_takes_nothing_holds_no_leave_up() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        group.start(1).await;
        group.start(2).await;
        group.whole().await;
        let client = world.home(4, &World::key(4));
        world.hold_sends(1, 4);
        let addr: LinkAddr = "quic://127.0.0.1:1".parse().unwrap();
        let conn = client.driver().dial(&addr).await.ok().unwrap();
        let hello = crate::wire::Hello {
            version: crate::wire::VERSION,
            service: None,
            digest: None,
            listen: None,
            incarnation: None,
            credential: Vec::new(),
            proof: Vec::new(),
            detail: BTreeMap::new(),
            asks: None,
        };
        let hello = crate::wire::encode(&crate::wire::Frame::Hello(hello)).unwrap();
        conn.send(hello).await.unwrap();
        // The worker answers with its own hello, which waits.
        world.until_held(1, 4).await;
        assert!(group.stop(1).await.is_some());
        drop(conn);
    });
}

/// A worker cut off from every other leaves once its links have broken: its
/// goodbye has no link and no relay to go by, and ends with the dials that
/// fail, so the worker ends.
#[test]
fn a_worker_cut_off_from_every_other_leaves() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        for machine in 2..=3 {
            world.cut(1, machine);
        }
        world.sleep(BREAK + millis(100)).await;
        assert!(group.stop(1).await.is_some());
    });
}

/// A dial for a member ends on the member's goodbye, and so does a second
/// caller's wait for the same address, which shares it. Nothing answers
/// the dial, and the dialer's pacer is held, so that the dial's own
/// deadline cannot end it either. The goodbye is the one event left. As
/// nobody else waits for the dial, it stops then, and the address is free
/// for a new dial at once.
#[test]
fn a_dial_for_a_member_ends_on_its_goodbye() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        let leaver = group.worker(1).unwrap().id();
        let mesh = group.worker(2).unwrap().mesh().clone();
        world.darken(9);
        mesh.driver.hold(true);
        let dial = |member| dial_to(&world, &mesh, member);
        let first = dial(Some(leaver));
        // The first dial is under way, and the second waits for it, before
        // the worker leaves.
        world.sleep(millis(100)).await;
        let second = dial(Some(leaver));
        world.sleep(millis(100)).await;
        assert_eq!(mesh.dials_at(DARK), 1, "the two callers share one dial");
        assert!(group.stop(1).await.is_some());
        for told in [first, second] {
            let failed = told.await.unwrap().expect("the dial opened a link");
            assert_eq!(failed.kind, FailureKind::NotFound, "{failed:?}");
        }
        assert_eq!(mesh.dials_at(DARK), 0, "the dial nobody waits for stopped");
        let again = dial(None);
        world.sleep(millis(100)).await;
        assert_eq!(mesh.dials_at(DARK), 1, "a new dial started at once");
        mesh.driver.hold(false);
        let failed = again.await.unwrap().expect("the dial opened a link");
        assert_eq!(failed.kind, FailureKind::Timeout, "{failed:?}");
    });
}

/// A dial that a caller for a member and a caller with no member share
/// lives while either waits for it. The member's goodbye fails the first
/// caller alone, and the second gets the dial's own outcome, here the end
/// of its deadline once the dialer's pacer goes on.
#[test]
fn a_shared_dial_lives_while_someone_waits_for_it() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        let leaver = group.worker(1).unwrap().id();
        let mesh = group.worker(2).unwrap().mesh().clone();
        world.darken(9);
        mesh.driver.hold(true);
        let for_member = dial_to(&world, &mesh, Some(leaver));
        world.sleep(millis(100)).await;
        let by_address = dial_to(&world, &mesh, None);
        world.sleep(millis(100)).await;
        assert_eq!(mesh.dials_at(DARK), 1, "the two callers share one dial");
        assert!(group.stop(1).await.is_some());
        let failed = for_member.await.unwrap().expect("the dial opened a link");
        assert_eq!(failed.kind, FailureKind::NotFound, "{failed:?}");
        assert_eq!(mesh.dials_at(DARK), 1, "the dial runs on for the other");
        mesh.driver.hold(false);
        let failed = by_address.await.unwrap().expect("the dial opened a link");
        assert_eq!(failed.kind, FailureKind::Timeout, "{failed:?}");
        assert_eq!(mesh.dials_at(DARK), 0);
    });
}

/// An address where nothing answers, once the test darkens port 9.
const DARK: &str = "quic://127.0.0.1:9";

/// Dials [`DARK`] from `mesh` for `member` in a task of its own, and tells
/// how the dial failed.
fn dial_to(
    world: &World,
    mesh: &Arc<crate::mesh::Mesh>,
    member: Option<WorkerId>,
) -> tokio::sync::oneshot::Receiver<Option<crate::wire::Failure>> {
    let (tell, told) = tokio::sync::oneshot::channel();
    let dialer = mesh.clone();
    world.spawn(async move {
        let dialed = dialer.reach(DARK, member).await;
        let _ = tell.send(dialed.err().map(|u| u.failure));
    });
    told
}
