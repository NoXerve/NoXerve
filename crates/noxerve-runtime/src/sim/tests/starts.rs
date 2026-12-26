//! Whole workers that start together, and a worker that others reach while
//! it joins.

use super::*;
use crate::{Event, Founding};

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

/// Starts worker `machine` of `group`, through `through`, set to
/// `founding`. Once it runs, `then` does its part.
fn start_in(
    group: &Group,
    machine: u64,
    (through, founding): (&[u64], Founding),
    then: impl FnOnce(&Group, &Worker) + Send + 'static,
) {
    start_seeded(group, machine, (through, founding, None), then);
}

/// [`start_in`], with the placement seed `seed` for a group it starts.
fn start_seeded(
    group: &Group,
    machine: u64,
    (through, founding, seed): (&[u64], Founding, Option<&[u8]>),
    then: impl FnOnce(&Group, &Worker) + Send + 'static,
) {
    let world = &group.world;
    let key = World::key(machine);
    let home = world.home(machine, &key);
    let mut builder = Worker::builder(SERVICE)
        .key(key)
        .admit_any()
        .listen(format!("quic://127.0.0.1:{machine}"))
        .founding(founding)
        .data_dir("data")
        .register("marks")
        .driver(home.driver());
    if let Some(seed) = seed {
        builder = builder.seed(seed);
    }
    for through in through {
        builder = builder.join(format!("quic://127.0.0.1:{through}"));
    }
    let group = group.clone();
    home.driver().spawn(async move {
        let worker = builder.start().await.expect("a start");
        then(&group, &worker);
        let id = worker.mesh().incarnation;
        group.befell(&format!("machine {machine} has started as {id}"));
        group.up.lock().unwrap().insert(machine, (home, worker));
        std::future::pending::<()>().await;
    });
}

/// Worker 2, admitted and not in the group yet: the gossip that would give
/// it the list has not come.
fn in_limbo(group: &Group, worker: &Worker) {
    let joined = worker.mesh().with_membership(|m| m.is_joined());
    assert_eq!(joined, Some(false), "seed {}", group.seed);
}

/// Worker 1 admits worker 2 and crashes before 2 has its group's list, then
/// starts again through worker 2 alone, set to found, with its directory
/// or with an empty one. Worker 2 admits nobody before it is in the group:
/// once the start that admitted it is gone, it joins again through worker
/// 1's address, and the two end in one group, which the later start of
/// worker 1 resumes with its directory, and founds without. The start
/// without its state passes the one worker 2 knew.
#[test]
fn a_worker_whose_admitter_crashed_before_it_had_the_list_joins_again() {
    let (seeds, _) = seeds();
    for seed in seeds {
        for empty in [false, true] {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            world.run(async move {
                let g = &group;
                let up = move |machine: u64| move || g.worker(machine).is_some();
                start_in(g, 1, (&[], Founding::Wait), |_, _| {});
                group.until("worker 1 is up", up(1)).await;
                let first = group.worker(1).unwrap().mesh().incarnation;
                start_in(g, 2, (&[1], Founding::Wait), |group, worker| {
                    group.crash(1);
                    in_limbo(group, worker);
                });
                group.until("worker 2 is up", up(2)).await;
                if empty {
                    group.world.set_files(1, BTreeMap::new());
                }
                start_in(g, 1, (&[2], Founding::Found), |_, _| {});
                group.until("worker 1 is up again", up(1)).await;
                let both =
                    || (1..=2).all(|m| group.worker(m).is_some_and(|w| w.peers().len() == 2));
                group.until("workers 1 and 2 see each other", both).await;
                let now = group.worker(1).unwrap().mesh().incarnation;
                assert!(
                    crate::incarnation::passes(now, first)
                        && !crate::incarnation::passes(first, now),
                    "seed {seed}: {now} after {first}"
                );
            });
        }
    }
}

/// Worker 1 admits worker 2, and the link between them breaks before 2 has
/// its group's list, for a while. Worker 2 knows of no later start of 1: it
/// goes on asking 1 for the list, also set to found, and once the link is
/// back the two end in one group, each still the start it was.
#[test]
fn a_worker_whose_link_to_its_admitter_breaks_for_a_while_joins_the_same_group() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let g = &group;
            let up = move |machine: u64| move || g.worker(machine).is_some();
            start_in(g, 1, (&[], Founding::Wait), |_, _| {});
            group.until("worker 1 is up", up(1)).await;
            // Set to found, it would start a group of its own if it took
            // its admitter for gone.
            start_in(g, 2, (&[1], Founding::Found), |group, worker| {
                group.world.cut(1, 2);
                in_limbo(group, worker);
            });
            group.until("worker 2 is up", up(2)).await;
            let starts = || (1..=2).map(|m| group.worker(m).unwrap().mesh().incarnation);
            let before: Vec<_> = starts().collect();
            group.world.sleep(millis(3_000)).await;
            group.world.heal(1, 2);
            let both = || (1..=2).all(|m| group.worker(m).is_some_and(|w| w.peers().len() == 2));
            group.until("workers 1 and 2 see each other", both).await;
            assert_eq!(starts().collect::<Vec<_>>(), before, "seed {seed}");
            assert!(group.worker(1).unwrap().admitted().is_none(), "seed {seed}");
        });
    }
}

/// Worker 1 admits worker 2, which joins through member 3 as well, cut
/// from it meanwhile, and crashes for good before 2 has its group's list;
/// once 2 reaches 3 again, worker 4 joins through 2 alone. 3, asked by 2,
/// tells it once it has declared 1 dead: 2 joins again, through 3, and 2
/// and 4 end in the group. Without that word, 2 would wait for 1 for
/// ever, and 4 for 2.
#[test]
fn a_worker_whose_admitter_is_gone_for_good_enters_through_a_member() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let g = &group;
            let up = move |machine: u64| move || g.worker(machine).is_some();
            let sees = move |machines: &[u64]| {
                let n = machines.len();
                (machines.iter()).all(|&m| g.worker(m).is_some_and(|w| w.peers().len() == n))
            };
            start_in(g, 1, (&[], Founding::Wait), |_, _| {});
            group.until("worker 1 is up", up(1)).await;
            start_in(g, 3, (&[1], Founding::Wait), |_, _| {});
            group
                .until("workers 1 and 3 see each other", || sees(&[1, 3]))
                .await;
            group.world.cut(2, 3);
            start_in(g, 2, (&[1, 3], Founding::Wait), |group, worker| {
                in_limbo(group, worker);
                group.crash(1);
            });
            group.until("worker 2 is up", up(2)).await;
            // Past the break of the links between 2 and 3 that the cut
            // brings about.
            group.world.sleep(millis(3_500)).await;
            group.world.heal(2, 3);
            start_in(g, 4, (&[2], Founding::Wait), |_, _| {});
            group
                .until("workers 2, 3 and 4 see each other", || sees(&[2, 3, 4]))
                .await;
        });
    }
}

/// Worker 1 admits worker 2, which joins through 3 as well, not up yet; 1
/// crashes for good before 2 has its group's list. 3 joins through member
/// 5, and crashes once it keeps 2's watch, before it knows that the start
/// of 1 is gone, so that the watch ends without a word. 3 starts again
/// through 5: 2 asks it again on a later round, hears from it that the
/// start of 1 is gone, and enters the group through 3.
#[test]
fn a_worker_in_limbo_whose_watch_ends_without_a_word_asks_again() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let g = &group;
            let up = move |machine: u64| move || g.worker(machine).is_some();
            let sees = move |machines: &[u64]| {
                let n = machines.len();
                (machines.iter()).all(|&m| g.worker(m).is_some_and(|w| w.peers().len() == n))
            };
            start_in(g, 1, (&[], Founding::Wait), |_, _| {});
            group.until("worker 1 is up", up(1)).await;
            start_in(g, 5, (&[1], Founding::Wait), |_, _| {});
            group
                .until("workers 1 and 5 see each other", || sees(&[1, 5]))
                .await;
            start_in(g, 2, (&[1, 3], Founding::Wait), |group, worker| {
                in_limbo(group, worker);
                group.crash(1);
            });
            group.until("worker 2 is up", up(2)).await;
            start_in(g, 3, (&[5], Founding::Wait), |_, _| {});
            let watched = || g.worker(3).is_some_and(|w| w.mesh().watches_kept() == 1);
            group.until("worker 3 keeps the watch of 2", watched).await;
            group.crash(3);
            start_in(g, 3, (&[5], Founding::Wait), |_, _| {});
            group
                .until("workers 2, 3 and 5 see each other", || sees(&[2, 3, 5]))
                .await;
        });
    }
}

/// Starts worker `machine` of `group` as [`start_in`] does, set to fail,
/// and marks it in `failed` once its start fails.
fn start_to_fail(group: &Group, machine: u64, through: &[u64], failed: Arc<Mutex<BTreeSet<u64>>>) {
    let world = &group.world;
    let key = World::key(machine);
    let home = world.home(machine, &key);
    let mut builder = Worker::builder(SERVICE)
        .key(key)
        .admit_any()
        .listen(format!("quic://127.0.0.1:{machine}"))
        .founding(Founding::Fail)
        .data_dir("data")
        .register("marks")
        .driver(home.driver());
    for through in through {
        builder = builder.join(format!("quic://127.0.0.1:{through}"));
    }
    let group = group.clone();
    home.driver().spawn(async move {
        match builder.start().await {
            Ok(worker) => {
                group.up.lock().unwrap().insert(machine, (home, worker));
                std::future::pending::<()>().await;
            }
            Err(_) => {
                group.befell(&format!("the start of machine {machine} fails"));
                failed.lock().unwrap().insert(machine);
            }
        }
    });
}

/// Members 1 and 2 crash and come back without their state, set to fail;
/// 1 admitted worker 3, set to wait, which is in limbo. 2 comes back
/// through 3, and 1 through 2: each waits for the next, and 3 for the
/// start of 1 before. 3 watches that start at 1's address, where the
/// later start of 1, which counts as many starts, learns of it, goes on
/// as the start after it, and says that it is gone: 3 joins again through
/// 1, and the join of each, which nobody can admit, closes. 1 and 2 fail,
/// as they are set to.
#[test]
fn members_that_come_back_without_state_through_a_worker_in_limbo_fail() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let g = &group;
            let up = move |machine: u64| move || g.worker(machine).is_some();
            let sees = move |machines: &[u64]| {
                let n = machines.len();
                (machines.iter()).all(|&m| g.worker(m).is_some_and(|w| w.peers().len() == n))
            };
            start_in(g, 1, (&[], Founding::Wait), |_, _| {});
            group.until("worker 1 is up", up(1)).await;
            start_in(g, 2, (&[1], Founding::Wait), |_, _| {});
            group
                .until("workers 1 and 2 see each other", || sees(&[1, 2]))
                .await;
            group.crash(2);
            group.world.set_files(2, BTreeMap::new());
            start_in(g, 3, (&[1], Founding::Wait), |group, worker| {
                in_limbo(group, worker);
                group.crash(1);
                group.world.set_files(1, BTreeMap::new());
            });
            group.until("worker 3 is up", up(3)).await;
            let failed = Arc::new(Mutex::new(BTreeSet::new()));
            start_to_fail(g, 2, &[3], failed.clone());
            start_to_fail(g, 1, &[2], failed.clone());
            let both = || failed.lock().unwrap().len() == 2;
            group.until("the starts of 1 and 2 fail", both).await;
        });
    }
}

/// Two workers set to found reach each other: the one with the larger id
/// gives way to the other, which crashes for good while an address of its
/// own does not answer, before it founds. The program hears what the
/// founding of the first waits on, forces it, and one group forms, with
/// the worker that waited and a third that joins it.
#[test]
fn a_founding_that_waits_on_a_founder_down_for_good_is_forced() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let id = |machine: u64| crate::serve::worker_id(&World::key(machine).peer_id());
            let (small, large) = if id(1) < id(2) { (1, 2) } else { (2, 1) };
            group.world.darken(3);
            let builder = |machine: u64, through: &[u64]| {
                let key = World::key(machine);
                let home = group.world.home(machine, &key);
                let mut builder = Worker::builder(SERVICE)
                    .key(key)
                    .admit_any()
                    .listen(format!("quic://127.0.0.1:{machine}"))
                    .founding(Founding::Found)
                    .driver(home.driver());
                for through in through {
                    builder = builder.join(format!("quic://127.0.0.1:{through}"));
                }
                (home, builder)
            };
            let (first, smaller) = builder(small, &[large, 3]);
            first.driver().spawn(async move {
                let _ = smaller.start().await;
            });
            let told = Arc::new(Mutex::new(Vec::new()));
            let (home, larger) = builder(large, &[small]);
            let larger = larger.on_event({
                let told = told.clone();
                move |e| told.lock().unwrap().push(e.clone())
            });
            let founder = larger.founder();
            let g = group.clone();
            home.driver().clone().spawn(async move {
                let worker = larger.start().await.expect("a start");
                g.up.lock().unwrap().insert(large, (home, worker));
                std::future::pending::<()>().await;
            });
            let waits = || founder.waits().is_some_and(|(w, _)| w == id(small));
            group.until("the larger waits on the smaller", waits).await;
            group.world.crash(&first);
            founder.force().expect("a founding that waits");
            let up = || group.worker(large).is_some();
            group.until("the larger is up", up).await;
            let worker = group.worker(large).unwrap();
            assert!(worker.admitted().is_none(), "seed {seed}: it founded");
            assert!(founder.force().is_err(), "seed {seed}: it forces once");
            let heard = |e: &Event| matches!(e, Event::FoundingWaits { worker, .. } if *worker == id(small));
            assert!(told.lock().unwrap().iter().any(heard), "seed {seed}");
            start_in(&group, 3, (&[large], Founding::Wait), |_, _| {});
            let both = || group.worker(large).is_some_and(|w| w.peers().len() == 2);
            group.until("a third joins the group", both).await;
            let mut ids = vec![id(large), id(3)];
            ids.sort_unstable();
            assert_eq!(group.worker(large).unwrap().peers(), ids, "seed {seed}");
        });
    }
}

/// The case of protocol.md, section 2.5. Worker 1 founds a group with a
/// seed of its own, and worker 2 joins it; 2 loses its data directory and
/// joins again through 1, set to fail, and 1 crashes once it has admitted
/// it, before 2 has the group's list. 1 starts again with its directory,
/// through 2 alone, set to fail and with no seed: it holds stored
/// membership of the group, and 2 waits for it in limbo, so it resumes the
/// group, with the group's seed. 2 takes no admission of another group:
/// the two end in one group, and neither start fails.
#[test]
fn a_member_with_its_state_whose_only_address_waits_for_it_in_limbo_resumes_the_group() {
    const SEED: &[u8] = b"a seed of its own";
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let g = &group;
            let up = move |machine: u64| move || g.worker(machine).is_some();
            let sees = move |machines: &[u64]| {
                let n = machines.len();
                (machines.iter()).all(|&m| g.worker(m).is_some_and(|w| w.peers().len() == n))
            };
            start_seeded(g, 1, (&[], Founding::Fail, Some(SEED)), |_, _| {});
            group.until("worker 1 is up", up(1)).await;
            start_in(g, 2, (&[1], Founding::Fail), |_, _| {});
            group
                .until("workers 1 and 2 see each other", || sees(&[1, 2]))
                .await;
            let record = std::path::Path::new("data").join(crate::stored::FILE);
            // Each records the group's seed, and the other's address.
            let hex = format!("{}\n", crate::hold::hex(SEED));
            for (m, other) in [(1, 2), (2, 1)] {
                let files = group.world.files(m);
                let text = String::from_utf8(files[&record].clone()).unwrap();
                let held = crate::stored::Record::parse(&text)
                    .map(|r| r.addresses.into_values().collect::<Vec<_>>());
                let addr = format!("quic://127.0.0.1:{other}");
                assert!(
                    text.starts_with(&hex) && held == Some(vec![addr]),
                    "seed {seed}: {text}"
                );
            }
            group.crash(2);
            group.world.set_files(2, BTreeMap::new());
            start_in(g, 2, (&[1], Founding::Fail), |group, worker| {
                group.crash(1);
                in_limbo(group, worker);
            });
            group.until("worker 2 is up", up(2)).await;
            start_in(g, 1, (&[2], Founding::Fail), |_, _| {});
            group.until("worker 1 is up again", up(1)).await;
            group
                .until("workers 1 and 2 see each other again", || sees(&[1, 2]))
                .await;
        });
    }
}

/// As above, with member 3 alive: 1's own address leads only to 2, which
/// waits for it in limbo, and its record holds 3's address. 1 asks 3 once
/// 2 cannot admit it, and enters through 3 rather than resume the group
/// apart from it: the three end in one group.
#[test]
fn a_member_with_its_state_enters_through_a_member_its_record_knows() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let g = &group;
            let up = move |machine: u64| move || g.worker(machine).is_some();
            let sees = move |machines: &[u64]| {
                let n = machines.len();
                (machines.iter()).all(|&m| g.worker(m).is_some_and(|w| w.peers().len() == n))
            };
            start_in(g, 1, (&[], Founding::Fail), |_, _| {});
            group.until("worker 1 is up", up(1)).await;
            start_in(g, 3, (&[1], Founding::Fail), |_, _| {});
            start_in(g, 2, (&[1], Founding::Fail), |_, _| {});
            group
                .until("workers 1, 2 and 3 see each other", || sees(&[1, 2, 3]))
                .await;
            group.crash(2);
            group.world.set_files(2, BTreeMap::new());
            start_in(g, 2, (&[1], Founding::Fail), |group, worker| {
                group.crash(1);
                in_limbo(group, worker);
            });
            group.until("worker 2 is up", up(2)).await;
            start_in(g, 1, (&[2], Founding::Fail), |_, _| {});
            group
                .until("workers 1, 2 and 3 see each other again", || {
                    sees(&[1, 2, 3])
                })
                .await;
        });
    }
}
