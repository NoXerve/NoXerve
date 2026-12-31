//! A worker enters a group, and the member that admits it crashes at once:
//! one fault, which no rule for operators can forbid.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::Failure;
use crate::wire::{Frame, PinsMessage};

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

    /// Waits until each of `machines` has `count` workers in view, its
    /// first view is complete, and it has caught up.
    async fn settles(&self, machines: &[u64], count: usize) {
        let settled = |m: &u64| {
            let w = self.one(*m);
            let caught_up = !w.is_catching_up() && w.unresolved() == 0;
            w.peers().len() == count && w.is_view_complete() && caught_up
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

    /// Workers 1 and 2 hold keys 0 to 3. Worker 3, given the addresses of
    /// `through`, is admitted by worker 2, which crashes once worker 3 has
    /// come as `far`.
    async fn loses_its_admitter(&self, through: &[u64], far: Far) {
        self.start(1, "data", &[]).await;
        self.start(2, "data", &[1]).await;
        self.settles(&[1, 2], 2).await;
        for k in 0..4 {
            self.put(1, k, 7).await.unwrap();
        }
        // Given the address of worker 1 too, worker 3 does not reach it
        // until worker 2 has admitted it.
        let both = through.contains(&1);
        if both {
            self.world.cut(1, 3);
        }
        // Whether worker 2 sent worker 3 a complete answer. Unanswered,
        // worker 2 holds its answers back: a link keeps its order, so
        // holding the answer on its way would hold the list of members
        // behind it as well.
        let answered = Arc::new(AtomicBool::new(false));
        self.world.hold({
            let answered = answered.clone();
            move |from, to, frame| {
                if let Frame::Pins(PinsMessage::Answer { complete, .. }) = frame
                    && (from, to) == (2, 3)
                {
                    answered.fetch_or(*complete, Ordering::Relaxed);
                }
                false
            }
        });
        if far == Far::Unanswered {
            self.one(2).mesh().state.slow_answers.send_replace(true);
        }
        self.start(3, "data", through).await;
        if both {
            self.world.heal(1, 3);
        }
        let two = crate::serve::worker_id(&World::key(2).peer_id());
        let three = self.one(3);
        // Past its admission, worker 3 has the list of members and its
        // first view is complete before worker 2 crashes.
        let listed = || three.is_view_complete();
        match far {
            Far::Admitted => {}
            Far::Answered => {
                let counted = || {
                    listed()
                        && answered.load(Ordering::Relaxed)
                        && !three.mesh().pins(|p| p.awaited()).contains(&two)
                };
                self.until("worker 3 has the list and worker 2's whole answer", counted)
                    .await;
            }
            Far::Unanswered => {
                self.until("worker 3 has the list", listed).await;
                assert!(!answered.load(Ordering::Relaxed));
            }
            Far::Settled => self.world.sleep(millis(1_000)).await,
        }
        self.crash(2);
        self.world.hold(|_, _, _| false);
        self.world.sleep(millis(30_000)).await;
        // Those keys have a replica on each of two workers, and one is down:
        // nobody reads one as if it was never written.
        // It is unavailable, and the program is told why.
        for (m, k) in [(1, 0), (3, 1)] {
            let why = self.get(m, k).await.unwrap_err();
            assert_eq!(why.kind, FailureKind::Unavailable, "{why:?}");
            assert!(why.message.contains(&two.to_string()), "{why:?}");
        }
    }

    /// The one start of worker 3 that every worker up knows, and that the
    /// answer of its admitter is still the one it got.
    fn three_started_once(&self, admitted: &Option<crate::wire::Admitted>) {
        let three = self.one(3);
        let start = three.mesh().incarnation;
        assert_eq!(three.admitted(), admitted.as_ref());
        for (m, (_, worker)) in self.up.lock().unwrap().iter() {
            let known = worker.mesh().other_starts(three.id(), start);
            assert_eq!(known, (None, None), "worker {m}");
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
    /// It has the list, and took worker 2's complete answer to its
    /// question.
    Answered,
    /// It has the list, and worker 2 holds back its answer to the
    /// question until it crashes.
    Unanswered,
    /// It has caught up.
    Settled,
}

const FAR: [Far; 4] = [Far::Admitted, Far::Answered, Far::Unanswered, Far::Settled];

/// What worker 3 can do without its admitter, and what it tells its
/// program. `alone`: it had no other address, and the admitter crashed
/// before the list of members came.
async fn waits_alone(g: &Entry, far: Far, one_address: bool) {
    let (one, three) = (g.one(1), g.one(3));
    // Its admission names the others by id. Their addresses come with the
    // list, or it was given one: it then reaches worker 1, which accepts it.
    let alone = one_address && far == Far::Admitted;
    let in_view = if alone { 1 } else { 2 };
    assert_eq!((one.peers().len(), three.peers().len()), (in_view, in_view));
    assert_eq!(three.is_view_complete(), !alone);
    // It has caught up once each worker it asked answered in full, and an
    // answer counts on once the worker that gave it is out of a complete
    // view: so once worker 2 answered, whether or not it crashed then, and
    // never while an answer of worker 2 is missing. Alone, it asked
    // nobody. With two addresses it reaches worker 1 later, through the
    // second.
    let caught_up = !three.is_catching_up();
    if one_address {
        let whole = matches!(far, Far::Answered | Far::Settled);
        assert_eq!(caught_up, whole, "{far:?}");
    }
    let new = g.put(3, 9, 5).await;
    if caught_up {
        // A new key has a set of three, and two are up.
        new.unwrap();
        return;
    }
    // Worker 2 may be the only one that knows a key's set: worker 3 waits
    // for it, and says so.
    let why = new.unwrap_err();
    assert_eq!(why.kind, FailureKind::Unavailable);
    let two = crate::serve::worker_id(&World::key(2).peer_id());
    assert!(
        why.message.contains("unavailable until workers [")
            && why.message.contains(&two.to_string()),
        "{why:?}"
    );
    assert!(why.message.contains("replace"), "{why:?}");
}

/// A crash right after an admission is one fault, and no step of an
/// operator. Nothing is lost, no second set is made, and all goes on by
/// itself once the member is back, with its state or without. Admitted in
/// limbo, worker 3 is admitted again by the member that comes back, which
/// knows it from the admission before: so worker 3 counts as one that lost
/// its state, as section 9.5 of the protocol allows, and catches up and
/// serves all the same.
#[test]
fn a_worker_whose_member_crashes_goes_on_once_that_one_is_back() {
    for far in FAR {
        for dir in ["data", "empty"] {
            for seed in 1..=3 {
                let world = World::new(seed);
                let g = Entry::new(seed, &world);
                world.run(async move {
                    g.loses_its_admitter(&[2], far).await;
                    waits_alone(&g, far, true).await;
                    g.start(2, dir, &[1]).await;
                    g.is_whole().await;
                });
            }
        }
    }
}

/// If the member never comes back, a person replaces it by a worker with
/// its key and an empty directory, and the newcomer goes on by itself.
#[test]
fn a_worker_whose_member_is_gone_for_good_goes_on_once_it_is_replaced() {
    for far in FAR {
        for seed in 1..=3 {
            let world = World::new(seed);
            let g = Entry::new(seed, &world);
            world.run(async move {
                g.loses_its_admitter(&[2], far).await;
                let one = g.one(1);
                let two = crate::serve::worker_id(&World::key(2).peer_id());
                g.until("worker 2 is dropped", || !one.peers().contains(&two))
                    .await;
                waits_alone(&g, far, true).await;
                g.start(2, "empty", &[1]).await;
                g.is_whole().await;
            });
        }
    }
}

/// Given two addresses, a newcomer whose admitter crashes enters through
/// the other as soon as the first is unreachable. It is admitted once: one
/// start, known as such by every worker, and the answer of its admitter
/// stays, also once that admitter is back, late with its data or replaced.
#[test]
fn a_worker_given_two_addresses_enters_through_the_other() {
    for far in FAR {
        for dir in ["data", "empty"] {
            for seed in 1..=3 {
                let world = World::new(seed);
                let g = Entry::new(seed, &world);
                world.run(async move {
                    g.loses_its_admitter(&[2, 1], far).await;
                    let admitted = g.one(3).admitted().cloned();
                    let two = crate::serve::worker_id(&World::key(2).peer_id());
                    assert_eq!(
                        admitted.as_ref().map(|a| a.members.contains(&two)),
                        Some(true)
                    );
                    waits_alone(&g, far, false).await;
                    g.three_started_once(&admitted);
                    g.start(2, dir, &[1]).await;
                    g.is_whole().await;
                    g.three_started_once(&admitted);
                });
            }
        }
    }
}
