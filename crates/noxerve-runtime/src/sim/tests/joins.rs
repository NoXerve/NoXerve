//! A worker joins one that holds more pins than a frame: they come in
//! parts, also when the link breaks between two of them. A worker that
//! joins answers a request `recovering` until it caught up, and then
//! answers it again unasked; so does one that lost its state, for a key it
//! withholds, once it heard the worker it waited for.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::wire::{
    self, Frame, PinsMessage, RegisterAnswer, RegisterId, RegisterRequest, RegisterTag, StateFrame,
    StateMessage,
};

/// The keys, whose pins take more than a frame of 1 MiB.
const KEYS: u64 = 1_200;

/// What one machine sent of its pins: the bytes of each part, whether the
/// part followed another, and how often the names of the objects were asked
/// for.
#[derive(Default)]
struct Sent {
    parts: Vec<(usize, bool)>,
    names: usize,
}

fn key(n: u64) -> Vec<u8> {
    let mut key = vec![b'k'; 1_000];
    key.extend(n.to_be_bytes());
    key
}

impl Group {
    /// Starts the worker of `machine`, which joins through machine 1.
    async fn start_with(&self, machine: u64, registers: &[&str]) -> Worker {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .driver(home.driver());
        for name in registers {
            builder = builder.register(*name);
        }
        if machine != 1 {
            builder = builder.join("quic://127.0.0.1:1");
        }
        let worker = builder.start().await.expect("a start");
        let up = (home, worker.clone());
        self.up.lock().unwrap().insert(machine, up);
        worker
    }

    async fn many_pins(self) {
        let world = &self.world;
        let one = self.start_with(1, &["marks"]).await;
        for n in 0..KEYS {
            let marks = one.register("marks").unwrap();
            let put = marks.put(&key(n), &Value::Int(1), vec![]).await;
            put.expect("a worker alone");
        }

        let sent: Arc<Mutex<Sent>> = Arc::default();
        world.hold({
            let sent = sent.clone();
            move |from, _, frame| {
                let mut sent = sent.lock().unwrap();
                match frame {
                    Frame::Pins(PinsMessage::Answer { after, .. }) if from == 1 => {
                        let bytes = wire::encode(frame).expect("a frame").len();
                        sent.parts.push((bytes, after.is_some()));
                    }
                    Frame::Pins(PinsMessage::ObjectsQuery { .. }) => sent.names += 1,
                    _ => {}
                }
                false
            }
        });
        // The links break once the second part is on its way.
        world.spawn({
            let (world, sent) = (world.clone(), sent.clone());
            async move {
                while sent.lock().unwrap().parts.len() < 2 {
                    world.sleep(millis(1)).await;
                }
                world.snap(1, 2);
            }
        });
        let two = self.start_with(2, &["marks", "others"]).await;
        self.until("worker 2 has caught up", || !two.is_catching_up())
            .await;

        let seed = self.seed;
        let pins = two.mesh().state.pinned_keys("marks");
        let pins: BTreeMap<_, _> = pins.into_iter().collect();
        assert_eq!(pins.len() as u64, KEYS, "seed {seed}");
        for n in 0..KEYS {
            assert_eq!(pins.get(&key(n)), Some(&vec![one.id()]), "seed {seed}: {n}");
        }
        let sent = sent.lock().unwrap();
        let parts = &sent.parts;
        assert!(sent.names > 0, "seed {seed}: the objects differ");
        assert!(parts.len() >= 5 + 2, "seed {seed}: {parts:?}");
        let begun = parts.iter().filter(|(_, after)| !after).count();
        assert!(begun >= 2, "seed {seed}: it starts over: {parts:?}");
        let largest = parts.iter().map(|(bytes, _)| *bytes).max();
        assert!(largest < Some(300 * 1024), "seed {seed}: {parts:?}");
    }
}

#[test]
fn more_pins_than_a_frame_holds_arrive_whole() {
    for seed in 0..3 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.many_pins());
    }
}

impl Group {
    /// Worker 1 reads a key whose replicas are worker 1 and worker 2, once
    /// worker 2 joined and before it caught up: worker 2 answers
    /// `recovering`, keeps the request, and answers it again once its
    /// catch-up is stored. The read ends on that answer: it sends its query
    /// no more after the catch-up. Worker 1 holds back its answer to
    /// worker 2's catch-up until worker 2 has answered the read
    /// `recovering`: worker 2 asks only once worker 1 is in its view, and
    /// without that its catch-up may end before worker 1 places keys on it.
    /// Gives how many `recovering` answers worker 2 sent, and how often the
    /// read sent its query again in all.
    async fn read_while_catching_up(self) -> (u64, u64) {
        let one = self.start_with(1, &["marks"]).await;
        let slow = one.mesh().state.slow_answers.clone();
        slow.send_replace(true);
        self.read_placed_on_two(&one, Some(slow)).await
    }

    /// Worker 2 joins worker 1, and worker 1 reads key `k`, which nobody
    /// wrote, right once it places keys on worker 2. Worker 1 places keys
    /// on a worker as it is asked by it, before it reads the pins it
    /// answers with, so worker 2 either still catches up and answers
    /// `recovering`, or caught up on every pin worker 1 held: the read
    /// gives none in either order. `slow`: worker 1 holds back its answer
    /// to worker 2's catch-up until worker 2 has answered the read
    /// `recovering`, so the read comes while worker 2 catches up, and the
    /// read must end on worker 2's answer unasked.
    async fn read_placed_on_two(
        &self,
        one: &Worker,
        slow: Option<tokio::sync::watch::Sender<bool>>,
    ) -> (u64, u64) {
        let (world, seed) = (&self.world, self.seed);
        let held_back = slow.is_some();
        let release = slow.clone();
        let recovering = Arc::new(AtomicU64::new(0));
        world.hold({
            let recovering = recovering.clone();
            move |from, _, frame| {
                if let Frame::State(StateFrame {
                    message: StateMessage::RegisterReply { reply, .. },
                    ..
                }) = frame
                    && from == 2
                    && matches!(reply.answer, RegisterAnswer::Recovering {})
                {
                    recovering.fetch_add(1, Ordering::Relaxed);
                    if let Some(slow) = &slow {
                        slow.send_replace(false);
                    }
                }
                false
            }
        });
        let two = self.start_with(2, &["marks"]).await;
        let id = two.id();
        let both = || one.mesh().pins(|p| p.base(&[])).contains(&id);
        self.until("worker 1 places keys on worker 2", both).await;
        if !held_back {
            let got = one.register("marks").unwrap().get(b"k").await;
            assert!(matches!(got, Ok(None)), "seed {seed}: {got:?}");
            return (recovering.load(Ordering::Relaxed), 0);
        }
        assert!(
            two.is_catching_up(),
            "seed {seed}: caught up before the read"
        );
        // How often the read had sent its query again when the catch-up
        // ended.
        let resent = |w: &Worker| w.mesh().state.resent.load(Ordering::Relaxed);
        let at_catch_up = Arc::new(Mutex::new(None));
        world.look({
            let (one, two, at) = (one.clone(), two.clone(), at_catch_up.clone());
            move || {
                let mut at = at.lock().unwrap();
                if at.is_none() && !two.is_catching_up() {
                    *at = Some(resent(&one));
                }
            }
        });
        // The read ends by the state deadline, whatever happens: if worker
        // 2 never answered it `recovering`, nothing released worker 1's
        // answer, and the test says so rather than waiting.
        let marks = one.register("marks").unwrap();
        let got = marks.get(b"k").await;
        if let Some(release) = &release {
            release.send_replace(false);
        }
        assert!(
            recovering.load(Ordering::Relaxed) > 0,
            "seed {seed}: worker 2 never answered the read recovering, so worker 1 held its \
             answer back for good: {got:?}"
        );
        assert!(matches!(got, Ok(None)), "seed {seed}: {got:?}");
        let at = *at_catch_up.lock().unwrap();
        assert_eq!(
            at,
            Some(resent(&one)),
            "seed {seed}: sent again after the catch-up"
        );
        (recovering.load(Ordering::Relaxed), resent(&one))
    }
}

impl Group {
    /// The read of [`Group::read_placed_on_two`] in the order the join's
    /// frames come in, with nothing held back.
    async fn read_placed_as_it_comes(self) {
        let one = self.start_with(1, &["marks"]).await;
        self.read_placed_on_two(&one, None).await;
    }

    /// Worker 1 writes key `a` alone, then worker 2 joins. Right once
    /// worker 1 places keys on worker 2, each reads `a`, and a key nobody
    /// wrote, and worker 1 writes key `b`, which each reads at once. A read
    /// gives what was written, or none for a key nobody wrote, or fails as
    /// unavailable while worker 2 catches up; never none or an older value
    /// for a key that was written. Worker 2 learned `a`'s set from worker
    /// 1's answer, which worker 1 read after it placed keys on worker 2;
    /// `b`'s set is placed with worker 2, which takes part in its write.
    async fn written_then_placed(self) {
        let seed = self.seed;
        let one = self.start_with(1, &["marks"]).await;
        let marks = |w: &Worker| w.register("marks").unwrap();
        marks(&one).put(b"a", &Value::Int(1), vec![]).await.unwrap();
        let two = self.start_with(2, &["marks"]).await;
        let id = two.id();
        let both = || one.mesh().pins(|p| p.base(&[])).contains(&id);
        self.until("worker 1 places keys on worker 2", both).await;
        let reads = |key: &'static [u8], want: Option<Value>| {
            let (one, two) = (one.clone(), two.clone());
            async move {
                for w in [&two, &one] {
                    match marks(w).get(key).await {
                        Ok(got) => {
                            let got = got.map(|r| r.value);
                            assert_eq!(got, want, "seed {seed}: {key:?} at {}", w.id());
                        }
                        Err(e) => {
                            assert_eq!(e.kind, FailureKind::Unavailable, "seed {seed}: {e:?}")
                        }
                    }
                }
            }
        };
        reads(&b"a"[..], Some(Value::Int(1))).await;
        reads(&b"never"[..], None).await;
        marks(&one).put(b"b", &Value::Int(2), vec![]).await.unwrap();
        reads(&b"b"[..], Some(Value::Int(2))).await;
    }
}

/// Worker 1 reads a key nobody wrote right once it places keys on worker 2
/// that joins, in whatever order the join's frames come: none.
#[test]
fn a_read_placed_on_a_joiner_gives_none_whichever_ends_first() {
    for seed in seeds().0 {
        let world = World::new(seed);
        world.run(Group::new(seed, &world).read_placed_as_it_comes());
    }
}

/// Keys written before and after a worker joins read as written right once
/// they are placed on it.
#[test]
fn keys_read_right_once_placed_on_a_joiner_give_what_was_written() {
    for seed in seeds().0 {
        let world = World::new(seed);
        world.run(Group::new(seed, &world).written_then_placed());
    }
}

/// A read that a joining replica answered `recovering` ends on the answer
/// that replica sends unasked once it caught up, with no round between.
#[test]
fn a_read_that_a_joiner_answered_recovering_ends_when_it_caught_up() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let (recovering, _) = world.run(group.read_while_catching_up());
        assert!(
            recovering > 0,
            "seed {seed}: worker 2 never answered recovering"
        );
    }
}

/// In seed 0 the catch-up ends between two rounds of the read: the read
/// never sends its query again, where it would on its next round if
/// nothing answered it unasked.
#[test]
fn a_catch_up_that_ends_between_two_rounds_answers_at_once() {
    let world = World::new(0);
    let group = Group::new(0, &world);
    let (recovering, resent) = world.run(group.read_while_catching_up());
    assert!(recovering > 0);
    assert_eq!(resent, 0);
}

impl Group {
    /// Starts the worker of `machine` with a data directory, joining
    /// through every machine that is up.
    pub(super) async fn start_stored(&self, machine: u64) -> Worker {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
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

    /// Worker 2 lost its state while worker 3 was down, so it withholds a
    /// key that nobody named, whose set holds worker 3. Worker 1 looks at
    /// that key there once: worker 2 answers `recovering` and keeps the
    /// look. When worker 3 is back and named its pins, worker 2 answers the
    /// look again unasked. Gives the answers worker 1 got.
    async fn look_while_withheld(self) -> Vec<RegisterAnswer> {
        let (world, seed) = (&self.world, self.seed);
        for machine in 1..=3 {
            self.start_stored(machine).await;
        }
        let peers = |m: u64, n: usize| self.worker(m).is_some_and(|w| w.peers().len() == n);
        self.until("all see three", || (1..=3).all(|m| peers(m, 3)))
            .await;
        let one = self.worker(1).unwrap();
        let marks = one.register("marks").unwrap();
        marks.put(b"used", &Value::Int(1), vec![]).await.unwrap();
        let three = self.worker(3).unwrap().id();
        self.crash(3);
        self.until("3 is out of view", || peers(1, 2) && peers(2, 2))
            .await;
        self.crash(2);
        world.set_files(2, BTreeMap::new());
        let two = self.start_stored(2).await;
        self.until("2 caught up", || !two.is_catching_up()).await;
        assert_eq!(two.unheard(), [three], "seed {seed}");

        let answers: Arc<Mutex<Vec<RegisterAnswer>>> = Arc::default();
        world.hold({
            let answers = answers.clone();
            move |from, to, frame| {
                if let Frame::State(StateFrame {
                    message: StateMessage::RegisterReply { key, reply },
                    ..
                }) = frame
                    && (from, to, key.as_slice()) == (2, 1, b"fresh")
                {
                    answers.lock().unwrap().push(reply.answer.clone());
                }
                false
            }
        });
        let mut set = vec![one.id(), two.id(), three];
        set.sort_unstable();
        let look = RegisterRequest::Freeze {
            id: RegisterId {
                incarnation: 1,
                op: u64::MAX,
                attempt: 0,
            },
            epoch: 0,
            ballot: RegisterTag::default(),
            to: set.clone(),
        };
        let frame = StateFrame {
            name: "marks".into(),
            message: StateMessage::RegisterRequest {
                key: b"fresh".to_vec(),
                set,
                request: look,
            },
        };
        one.mesh().send_state(two.id(), frame);
        let got = || answers.lock().unwrap().len();
        self.until("2 answered the look", || got() == 1).await;
        assert!(
            matches!(answers.lock().unwrap()[0], RegisterAnswer::Recovering {}),
            "seed {seed}: {:?}",
            answers.lock().unwrap()
        );

        self.start_stored(3).await;
        self.until("2 heard 3", || two.unheard().is_empty()).await;
        self.until("2 answered the look again", || got() == 2).await;
        answers.lock().unwrap().clone()
    }
}

/// A look that a worker which lost its state withheld is answered once
/// the worker it waited for is heard, with nobody asking again.
#[test]
fn a_withheld_look_is_answered_once_the_unheard_worker_is_heard() {
    for seed in 0..2 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let answers = world.run(group.look_while_withheld());
        let again = &answers[1];
        assert!(
            !matches!(again, RegisterAnswer::Recovering {}),
            "seed {seed}: {answers:?}"
        );
    }
}
