//! A worker joins one that holds more pins than a frame: they come in
//! parts, also when the link breaks between two of them.

use super::*;
use crate::wire::{self, Frame, PinsMessage};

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
