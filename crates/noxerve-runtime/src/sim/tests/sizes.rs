//! What is too large for one frame: the program of the worker that cannot
//! send it hears of it once, and whoever waits for it gets an error.

use noxerve_membership::{Message, Status, Update};
use tokio::sync::broadcast::Receiver;

use super::*;
use crate::machines::view::Input;
use crate::wire::RefusedReason;
use crate::worker::{Event, Founding, WorkerError};
use crate::{Failure, JoinError, wire};

/// The faults that came on `events` since the last look.
fn faults(events: &mut Receiver<Event>) -> Vec<String> {
    let mut found = Vec::new();
    loop {
        match events.try_recv() {
            Ok(Event::Fault(message)) => found.push(message),
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => panic!("lagged"),
            Err(_) => return found,
        }
    }
}

/// Whether `message` names `what`, a size over the limit, and the limit.
fn names(message: &str, what: &str) -> bool {
    let limit = noxerve_net::DEFAULT_MAX_FRAME_SIZE;
    let size = message.split(" bytes").next();
    let size = size.and_then(|s| s.rsplit(' ').next()?.parse::<usize>().ok());
    message.contains(what)
        && message.contains(&format!("a frame holds {limit}"))
        && size.is_some_and(|s| s > limit)
}

/// Ends soon, without the wait for a deadline.
fn at_once(world: &World, since: Duration) {
    let took = world.now() - since;
    assert!(took < millis(1_000), "answered after {took:?}");
}

async fn keys(worker: &Worker) -> usize {
    let notes = worker.map("notes").unwrap();
    notes.keys(b"", None, usize::MAX).await.unwrap().keys.len()
}

impl Group {
    async fn put_all(&self, count: usize, size: usize) {
        for i in 0..count {
            let worker = self.worker(1 + i as u64 % 3).unwrap();
            let key = format!("key{i}");
            let value = Value::Bytes(vec![7; size]);
            let notes = worker.map("notes").unwrap();
            notes.put(key.as_bytes(), &value, vec![]).await.unwrap();
        }
    }

    async fn large_map(self) {
        for machine in 1..=3 {
            self.start(machine).await;
        }
        self.world.sleep(millis(5_000)).await;
        let mut heard: Vec<_> = (1..=3).map(|m| self.worker(m).unwrap().events()).collect();
        self.put_all(1_500, 1_000).await;
        self.world.sleep(millis(10_000)).await;
        for events in &mut heard {
            assert_eq!(faults(events), Vec::<String>::new());
        }
        self.start(4).await;
        let newcomer = self.worker(4).unwrap();
        // Some twenty rounds of anti-entropy of each worker.
        self.world.sleep(millis(40_000)).await;
        for events in &mut heard {
            let faults = faults(events);
            let [fault] = &faults[..] else {
                panic!("not one fault: {faults:?}");
            };
            assert!(names(fault, "the entries of [state.notes]"), "{fault}");
            assert!(
                fault.contains(&format!("worker {}", newcomer.id())),
                "{fault}"
            );
        }
        // Once the map is small enough, the newcomer gets it whole; when it
        // grows too large for another one, that is a new fault.
        self.put_all(1_500, 10).await;
        self.world.sleep(millis(40_000)).await;
        assert_eq!(keys(&newcomer).await, 1_500);
        for events in &mut heard {
            assert_eq!(faults(events), Vec::<String>::new());
        }
        self.crash(4);
        self.put_all(1_500, 1_000).await;
        self.world.sleep(millis(40_000)).await;
        self.start(4).await;
        self.world.sleep(millis(40_000)).await;
        for events in &mut heard {
            let faults = faults(events);
            assert_eq!(faults.len(), 1, "{faults:?}");
        }
    }

    /// Writes, reads and calls whose key or value no frame carries.
    async fn large_values(self) {
        for machine in 1..=3 {
            self.start(machine).await;
        }
        self.world.sleep(millis(5_000)).await;
        let worker = self.worker(1).unwrap();
        let mut events = worker.events();
        let large = Value::Bytes(vec![7; noxerve_net::DEFAULT_MAX_FRAME_SIZE]);
        let (notes, sum) = (
            worker.map("notes").unwrap(),
            worker.register("sum").unwrap(),
        );
        let refused = |what: &str, at: Duration, got: Result<(), Failure>| {
            at_once(&self.world, at);
            let f = got.expect_err(what);
            assert!(names(&f.message, what), "{f:?}");
        };
        let at = self.world.now();
        refused("[state.notes]", at, notes.put(b"a", &large, vec![]).await);
        assert!(notes.get(b"a").await.unwrap().is_none());
        let at = self.world.now();
        refused("[state.sum]", at, sum.put(b"a", &large, vec![]).await);
        let at = self.world.now();
        let swap = sum.compare_and_set(b"a", None, Some(&large), vec![]).await;
        refused("[state.sum]", at, swap.map(|_| ()));
        let key = vec![b'k'; noxerve_net::DEFAULT_MAX_FRAME_SIZE];
        let at = self.world.now();
        refused("[state.sum]", at, sum.get(&key).await.map(|_| ()));
        let at = self.world.now();
        refused("[state.notes]", at, notes.get(&key).await.map(|_| ()));
        refused("[state.notes]", at, notes.remove(&key).await);
        refused("[state.notes]", at, notes.watch(&key, None).map(|_| ()));
        // The largest that is taken reaches every worker.
        let most = Value::Bytes(vec![7; crate::mesh::post::REGISTER_MOST - 100]);
        notes.put(b"b", &most, vec![]).await.unwrap();
        sum.put(b"b", &most, vec![]).await.unwrap();
        self.world.sleep(millis(10_000)).await;
        for machine in 1..=3 {
            let other = self.worker(machine).unwrap();
            for store in [other.map("notes").unwrap(), other.register("sum").unwrap()] {
                let found = store.get(b"b").await.unwrap().expect("the value");
                assert!(found.value == most);
            }
        }
        // A call whose arguments no frame carries.
        let other = self.worker(2).unwrap().id();
        let at = self.world.now();
        let called = worker.call(other, "w.echo", vec![large], vec![]).await;
        refused("the call of w.echo", at, called.map(|_| ()));
        assert_eq!(faults(&mut events), Vec::<String>::new());
    }

    /// A member list that no frame carries: a newcomer is refused, and a
    /// member that asks for the list gets an error. The newcomer starts no
    /// group of its own beside the one that refuses it, although it may
    /// found one.
    async fn large_list(self) {
        self.start(1).await;
        self.start(2).await;
        self.world.sleep(millis(10_000)).await;
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap());
        let mut heard = one.events();
        let members: Vec<Update> = (0..120)
            .map(|i| Update {
                id: 1_000 + i,
                incarnation: 1,
                status: Status::Alive,
                addr: format!("quic://127.0.0.1:{}", 1_000 + i),
                meta: BTreeMap::from([("detail.note".to_string(), "x".repeat(10_000))]),
                accuser: None,
            })
            .collect();
        one.mesh().step_view(Input::Receive {
            from: 1_000,
            link: 0,
            message: Message::Sync {
                heartbeat: 1,
                members,
                reply: false,
            },
        });
        assert_eq!(one.peers().len(), 122);
        let mesh = two.mesh();
        let link = mesh.member_link(one.id()).await.unwrap();
        let at = self.world.now();
        let deadline = mesh.driver.deadline(millis(10_000));
        let (pedigree, _root) = mesh.begin(None, wire::MEMBERS, &[]);
        let asked = link
            .call(
                wire::MEMBERS,
                vec![],
                vec![],
                None,
                None,
                deadline,
                true,
                Some(&pedigree),
            )
            .await;
        at_once(&self.world, at);
        let f = asked.map(|_| ()).expect_err("no frame carries the list");
        assert!(names(&f.message, "the answer"), "{f:?}");

        let key = World::key(3);
        let home = self.world.home(3, &key);
        let refused = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen("quic://127.0.0.1:3")
            .join("quic://127.0.0.1:1")
            .founding(Founding::Found)
            .register("sum")
            .register("marks")
            .map("notes")
            .blob("files")
            .hold("lead")
            .driver(home.driver())
            .start()
            .await;
        let Err(WorkerError::Join(JoinError::Refused {
            reason, message, ..
        })) = &refused
        else {
            panic!("not refused: {refused:?}");
        };
        assert_eq!(*reason, RefusedReason::Denied);
        assert!(names(message, "the list of members"), "{message}");
        let faults = faults(&mut heard);
        assert_eq!(faults.len(), 1, "{faults:?}");
        assert!(names(&faults[0], "the list of members"), "{faults:?}");
    }

    /// A keyed function whose outcome no record holds.
    async fn large_outcome(self) {
        let mut up = Vec::new();
        for machine in 1..=3 {
            let key = World::key(machine);
            let home = self.world.home(machine, &key);
            let functions = Functions::new().add_keyed("w.much", 0, |_| async {
                let much = vec![1; noxerve_net::DEFAULT_MAX_FRAME_SIZE];
                Ok(Reply::new(Value::Bytes(much)))
            });
            let mut builder = Worker::builder(SERVICE)
                .key(key)
                .admit_any()
                .listen(format!("quic://127.0.0.1:{machine}"))
                .functions(functions)
                .driver(home.driver());
            if machine > 1 {
                builder = builder.join("quic://127.0.0.1:1");
            }
            up.push((home, builder.start().await.unwrap()));
        }
        self.world.sleep(millis(5_000)).await;
        for (_, worker) in &up {
            let at = self.world.now();
            let key = Value::Text("a".into());
            let got = worker.call_key(b"a", "w.much", vec![key], vec![]).await;
            at_once(&self.world, at);
            let f = got.map(|_| ()).expect_err("no record holds the outcome");
            assert!(names(&f.message, "the answer of w.much"), "{f:?}");
        }
    }
}

fn run<F: Future<Output = ()> + Send + 'static>(scene: impl Fn(Group) -> F) {
    for seed in 0..3 {
        let world = World::new(seed);
        world.run(scene(Group::new(seed, &world)));
    }
}

#[test]
fn a_map_too_large_for_a_newcomer_is_a_fault_once_until_it_fits() {
    run(Group::large_map);
}

#[test]
fn a_write_a_read_and_a_call_too_large_fail_at_once() {
    run(Group::large_values);
}

#[test]
fn a_member_list_too_large_refuses_a_newcomer_and_is_a_fault() {
    run(Group::large_list);
}

#[test]
fn an_outcome_too_large_to_record_fails_every_call_of_its_key() {
    run(Group::large_outcome);
}
