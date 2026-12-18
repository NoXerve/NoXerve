//! Whole workers that start together, and a worker that others reach while
//! it joins.

use super::*;
use crate::Founding;

/// A worker that has started: its id, the workers it sees, and whether it
/// founded the group.
type Seen = (WorkerId, Vec<WorkerId>, bool);

/// Workers of `machines` machines start at about the same time, each with
/// the addresses of all, and the first may found. Gives what each sees once
/// all have started, and the steps.
fn start_together(seed: u64, machines: u64) -> (Vec<Seen>, Vec<Step>) {
    let world = World::new(seed);
    let seen = world.run({
        let world = world.clone();
        async move {
            let started = Arc::new(Mutex::new(Vec::new()));
            for machine in 1..=machines {
                let key = World::key(machine);
                let home = world.home(machine, &key);
                let mut builder = Worker::builder(SERVICE)
                    .key(key)
                    .admit_any()
                    .listen(format!("quic://127.0.0.1:{machine}"))
                    .founding(match machine {
                        1 => Founding::Found,
                        _ => Founding::Wait,
                    })
                    .driver(home.driver());
                for other in 1..=machines {
                    builder = builder.join(format!("quic://127.0.0.1:{other}"));
                }
                let wait = millis(world.draw(3_000));
                let (world, started) = (world.clone(), started.clone());
                home.driver().spawn(async move {
                    world.sleep(wait).await;
                    let worker = builder.start().await.expect("a start");
                    started.lock().unwrap().push(worker);
                    // The process goes on.
                    std::future::pending::<()>().await;
                    drop(home);
                });
            }
            let count = usize::try_from(machines).unwrap();
            for _ in 0..1_200 {
                let workers = started.lock().unwrap().clone();
                if workers.len() == count && workers.iter().all(|w| w.peers().len() == count) {
                    break;
                }
                world.sleep(millis(100)).await;
            }
            let workers = started.lock().unwrap().clone();
            let saw = |w: &Worker| (w.id(), w.peers(), w.admitted().is_none());
            workers.iter().map(saw).collect::<Vec<_>>()
        }
    });
    (seen, world.steps())
}

/// Workers that start together, whatever the order and the delays, form
/// one group, founded by the one that may.
#[test]
fn workers_that_start_together_form_one_group() {
    let founder = crate::serve::worker_id(&World::key(1).peer_id());
    let (seeds, _) = seeds();
    for seed in seeds {
        for machines in [3, 5] {
            let (seen, steps) = start_together(seed, machines);
            let mut ids: Vec<WorkerId> = seen.iter().map(|(id, _, _)| *id).collect();
            ids.sort_unstable();
            assert_eq!(ids.len() as u64, machines, "seed {seed}: {seen:?}");
            for (id, sees, founded) in &seen {
                assert_eq!(*sees, ids, "seed {seed}: what {id} sees");
                assert_eq!(*founded, *id == founder, "seed {seed}: {id}");
            }
            assert_same(&steps, &start_together(seed, machines).1);
        }
    }
}

/// A worker that joins answers those that ask to join through it, and its
/// answer stays open until its own join ends. To any other peer it is one
/// that does not answer: a link to it does not open, so a call goes
/// elsewhere rather than wait for it.
#[test]
fn a_joining_worker_answers_joins_and_opens_no_other_link() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        world.run({
            let world = world.clone();
            async move {
                let started = Arc::new(Mutex::new(BTreeMap::new()));
                let start = |machine: u64, join: Option<u64>| {
                    let key = World::key(machine);
                    let home = world.home(machine, &key);
                    let mut builder = Worker::builder(SERVICE)
                        .key(key)
                        .admit_any()
                        .listen(format!("quic://127.0.0.1:{machine}"))
                        .founding(Founding::Wait)
                        .driver(home.driver());
                    if let Some(other) = join {
                        builder = builder.join(format!("quic://127.0.0.1:{other}"));
                    }
                    let started = started.clone();
                    home.driver().spawn(async move {
                        let worker = builder.start().await.expect("a start");
                        started.lock().unwrap().insert(machine, worker);
                        std::future::pending::<()>().await;
                        drop(home);
                    });
                };
                let has = |machine: u64| started.lock().unwrap().get(&machine).cloned();
                start(1, None);
                while has(1).is_none() {
                    world.sleep(millis(10)).await;
                }
                // Worker 2 waits for worker 4, which is not up, and worker
                // 3 for worker 2.
                start(2, Some(4));
                start(3, Some(2));
                world.sleep(millis(1_000)).await;
                let one = has(1).unwrap();
                let failure = one.mesh().dial("quic://127.0.0.1:2").await.unwrap_err();
                assert_eq!(failure.kind, FailureKind::Timeout, "seed {seed}");
                // Longer than any answer is waited for.
                world.sleep(millis(20_000)).await;
                assert!(has(2).is_none() && has(3).is_none(), "seed {seed}");
                start(4, Some(1));
                for _ in 0..600 {
                    let all: Vec<Worker> = started.lock().unwrap().values().cloned().collect();
                    if all.len() == 4 && all.iter().all(|w| w.peers().len() == 4) {
                        let two = one.mesh().dial("quic://127.0.0.1:2").await;
                        assert!(two.is_ok(), "seed {seed}");
                        return;
                    }
                    world.sleep(millis(100)).await;
                }
                panic!("seed {seed}: the workers that waited are not in the group");
            }
        });
    }
}
