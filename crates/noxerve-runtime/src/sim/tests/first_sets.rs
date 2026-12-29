//! A key with two first sets: a replica that missed the key's first
//! requests is pinned alone to another, wider set once a worker has joined.
//! A worker of both sets that lost its state must recover on the one whose
//! quorum holds the value.

use super::*;
use crate::{Health, HoldError};

/// The replicas of a key, if the group has as many workers.
const REPLICAS: usize = 5;

impl Group {
    /// Starts the worker of `machine`, which joins through the others.
    async fn start_wide(&self, machine: u64) -> Worker {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .replicas(REPLICAS)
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

    async fn two_first_sets(self) {
        let world = &self.world;
        let marks = |w: &Worker| w.register("marks").unwrap();
        let set = |w: &Worker| {
            let replica = w.mesh().state.replica_of("marks", b"k");
            replica.map_or_else(Vec::new, |r| r.set().to_vec())
        };
        for machine in 1..=3 {
            self.start_wide(machine).await;
        }
        self.see(&[1, 2, 3], 3).await;
        self.know_the_pins(&[1, 2, 3]).await;
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap());

        // Workers 1 and 3 hold the value, which worker 2 misses.
        world.cut(1, 2);
        world.cut(2, 3);
        marks(&one)
            .put(b"k", &Value::Int(1), vec![])
            .await
            .expect("a majority of three");
        let first = set(&one);
        assert_eq!(first.len(), 3);

        // Worker 2 sees worker 4, and takes the key to the four of them.
        self.start_wide(4).await;
        self.until("worker 2 sees worker 4", || two.peers().len() == 4)
            .await;
        world.cut(2, 4);
        let _ = marks(&two).get(b"k").await;
        assert_eq!(set(&two).len(), 4, "seed {}", self.seed);

        self.crash(3);
        world.set_files(3, BTreeMap::new());
        world.heal(1, 2);
        world.heal(2, 3);
        world.heal(2, 4);
        let third = self.start_wide(3).await;
        self.see(&[1, 2, 3, 4], 4).await;
        self.know_the_pins(&[1, 2, 3, 4]).await;
        third.restored().await;
        assert_eq!(set(&third), first, "seed {}", self.seed);
        for machine in [1, 3, 4, 2] {
            let read = marks(&self.worker(machine).unwrap()).get(b"k").await;
            let read = read.expect("a read").map(|r| r.value);
            let of = format!("seed {}: machine {machine}", self.seed);
            assert_eq!(read, Some(Value::Int(1)), "{of}");
        }
    }

    /// Worker 2 cannot store that it has seen worker 3, as the key is first
    /// used on the three of them. It says it is degraded while the store
    /// fails. Once its disk works again, it stores it on its next round of
    /// membership, answers the catch-up of 3 that it held back, and says it
    /// serves again.
    async fn a_full_disk(self) {
        let world = &self.world;
        let pinned = |m| {
            let replica = self
                .worker(m)
                .unwrap()
                .mesh()
                .state
                .replica_of("marks", b"k");
            replica.map_or(0, |r| r.set().len())
        };
        self.start_wide(1).await;
        self.start_wide(2).await;
        self.see(&[1, 2], 2).await;
        self.know_the_pins(&[1, 2]).await;
        // The universe is kept in a first file and files of what it grew
        // by since, `universe-1` and on: writes to any of them fail.
        let universe = |file: &std::path::Path| {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name == "universe" || name.starts_with("universe-")
        };
        world.fail_writes(move |machine, file| machine == 2 && universe(file));
        self.start_wide(3).await;
        self.see(&[1, 2, 3], 3).await;
        let marks = |m| self.worker(m).unwrap().register("marks").unwrap();
        let _ = marks(2).put(b"k", &Value::Int(1), vec![]).await;
        assert_eq!(pinned(2), 0, "seed {}: it would forget worker 3", self.seed);
        let health = || self.worker(2).unwrap().health();
        self.until("worker 2 says it is degraded", || {
            health() == Health::Degraded
        })
        .await;
        world.fail_writes(|_, _| false);
        self.know_the_pins(&[1, 2, 3]).await;
        self.until("worker 2 serves again", || health() == Health::Serving)
            .await;
        marks(2).put(b"k", &Value::Int(2), vec![]).await.unwrap();
        assert_eq!(pinned(2), 3, "seed {}", self.seed);
    }

    /// Worker 3 catches up while worker 1 holds its answers back, and
    /// cannot store whom it asks once worker 4 starts: it holds its
    /// question to worker 4 back and says it is degraded. Once its disk
    /// works again, it stores whom it asks on its next round of membership,
    /// asks worker 4, and catches up.
    async fn a_full_disk_while_asking(self) {
        let world = &self.world;
        self.start_wide(1).await;
        self.start_wide(2).await;
        self.see(&[1, 2], 2).await;
        self.know_the_pins(&[1, 2]).await;
        let slow = self.worker(1).unwrap().mesh().state.slow_answers.clone();
        slow.send_replace(true);
        let three = self.start_wide(3).await;
        let asking = |file: &std::path::Path| {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.starts_with("catching-up")
        };
        world.fail_writes(move |machine, file| machine == 3 && asking(file));
        self.start_wide(4).await;
        self.see(&[1, 2, 3, 4], 4).await;
        assert!(three.is_catching_up(), "seed {}", self.seed);
        self.until("worker 3 says it is degraded", || {
            three.health() == Health::Degraded
        })
        .await;
        world.fail_writes(|_, _| false);
        slow.send_replace(false);
        self.know_the_pins(&[1, 2, 3, 4]).await;
        self.until("worker 3 serves again", || {
            three.health() == Health::Serving
        })
        .await;
    }

    /// Waits until each of `machines` has caught up.
    async fn know_the_pins(&self, machines: &[u64]) {
        let knows = |m: &u64| self.worker(*m).is_some_and(|w| !w.is_catching_up());
        self.until("they have caught up", || machines.iter().all(knows))
            .await;
    }
}

#[test]
fn a_worker_that_cannot_store_whom_it_knows_accepts_no_first_set() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.a_full_disk());
    }
}

#[test]
fn a_worker_that_cannot_store_whom_it_asks_asks_once_it_can() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.a_full_disk_while_asking());
    }
}

#[test]
fn a_worker_that_lost_its_state_recovers_on_the_first_set_in_use() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.two_first_sets());
    }
}

/// Four workers, the voter of hold `lead` of each pinned at epoch 7 to the
/// workers but the one after it in the order of their ids: no set has a
/// majority of its voters pinned to it. The first worker gets the hold,
/// and its voters drop or keep their pins by rule 7; then each other
/// worker gets it in turn on the same set. A worker shown the holder's
/// certificate takes it as one of its own voter set only if the holder
/// names that set (docs/protocol.md, voter set, rule 4): a quorum of the
/// holder's set is one of the next worker's set too, and taken as
/// certified, that set would be a second first set in use, which the
/// next worker's program would be told while its voter still pins it.
///
/// A candidate's set changes while it asks, here again and again: each
/// round it asks names one set and one request, so that no voter, its own
/// included, takes a round it saw for another; and no epoch has the votes
/// of a majority of each of two sets.
#[test]
fn a_hold_none_of_whose_sets_has_a_majority_ends_on_one_set() {
    let pinned = SHOWN_ANOTHER_SET.iter().chain(SET_CHANGED_MID_ROUND);
    for seed in seeds().0.chain(pinned.copied()) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let mut ids: Vec<(WorkerId, u64)> = (1..=4)
            .map(|m| (crate::serve::worker_id(&World::key(m).peer_id()), m))
            .collect();
        ids.sort_unstable();
        for (i, &(me, machine)) in ids.iter().enumerate() {
            let home = world.home(machine, &World::key(machine));
            let data = crate::storage::StoragePath::new(Arc::new(home), "data");
            crate::replicas::Replicas::store_caught_up(&data, me, &["sum", "marks"]);
            let next = ids[(i + 1) % ids.len()].0;
            let voters: Vec<WorkerId> = (ids.iter())
                .map(|&(w, _)| w)
                .filter(|&w| w != next)
                .collect();
            crate::hold::store_voter(&data, "lead", me, &voters, 7);
        }
        let watched = watch(&world);
        world.run(async move {
            for machine in 1..=4 {
                group.start(machine).await;
            }
            group.whole().await;
            group.know_the_pins(&[1, 2, 3, 4]).await;
            let hold = |i: usize| group.worker(ids[i].1).unwrap().hold("lead").unwrap();
            match hold(0).acquire().await {
                Ok(token) => {
                    assert!(token.epoch > 7, "seed {seed}: {token:?}");
                    let set = hold(0).voters().unwrap();
                    hold(0).release().await.unwrap();
                    for i in 1..ids.len() {
                        let got = hold(i).acquire().await;
                        let first_sets = hold(i).first_sets();
                        let token = got.unwrap_or_else(|e| {
                            panic!("seed {seed}, worker {i}: {e:?}, {first_sets:?}")
                        });
                        assert!(token.epoch > 7, "seed {seed}: {token:?}");
                        assert_eq!(hold(i).voters().as_ref(), Some(&set), "seed {seed}");
                        hold(i).release().await.unwrap();
                    }
                }
                Err(HoldError::FirstSets) => {
                    // Most of the voters of the set it asks never pin it.
                    let (asked, _) = hold(0).first_sets().unwrap();
                    let voters = (0..ids.len()).filter(|&i| asked.contains(&ids[i].0));
                    let away = voters.filter(|&i| hold(i).voter_pin().as_ref() != Some(&asked));
                    assert!(away.count() > asked.len() / 2, "seed {seed}: {asked:?}");
                }
                Err(e) => panic!("seed {seed}: {e:?}"),
            }
        });
        let broken = watched.lock().expect("watched lock").broken();
        assert!(broken.is_empty(), "seed {seed}: {broken:?}");
    }
}

/// Two voters of a set pinned to it, so that it is in use, and the voter
/// of another of its members pinned to a set of its own, which the others
/// refuse. That voter drops its pin on their answers, and its worker's
/// candidate may then ask a set another voter named, or the one its own
/// placement gives. Once it knows the set in use, it asks that set,
/// whatever set brought it elsewhere, and gets the hold there
/// (docs/protocol.md, voter set, rule 3).
#[test]
fn a_worker_whose_voter_dropped_its_pin_asks_the_set_in_use() {
    for &seed in DROPPED_ITS_PIN {
        let got = dropped_its_pin(seed);
        assert!(got.is_empty(), "seed {seed}: {got:?}");
    }
}

/// Seeds in which the worker gets the hold on the set in use, and does not
/// if it takes that set only in place of its own voter's pin, searched
/// December 2026 over the first 3,000. In each of the 3,000 it got the hold
/// on the set in use on its first call, as the probe below counts, which
/// takes a call that ends without the hold, or with it on another set, for
/// wrong.
const DROPPED_ITS_PIN: &[u64] = &[0, 2, 3, 4, 5, 6];

/// The world of [`a_worker_whose_voter_dropped_its_pin_asks_the_set_in_use`]
/// on `seed`, and what went wrong in it, if anything.
fn dropped_its_pin(seed: u64) -> Vec<String> {
    let world = World::new(seed);
    let group = Group::new(seed, &world);
    let (ids, in_use) = second_majority_world(&world, Fourth::Pinned);
    let watched = watch(&world);
    let w2 = world.clone();
    let mut got = world.run(async move {
        for machine in 1..=4 {
            group.start(machine).await;
        }
        group.whole().await;
        let hold = group.worker(ids[1].1).unwrap().hold("lead").unwrap();
        acquired(&w2, &hold, &in_use)
            .await
            .into_iter()
            .collect::<Vec<_>>()
    });
    got.extend(watched.lock().expect("watched lock").broken());
    got
}

/// Two voters of a set pinned to it, the voter of a third member of it
/// pinned to a set with the fourth worker, and the fourth pinned to a set
/// of its own, which the others refuse, none certified. The fourth drops
/// its pin on their answers. Were its voter to grant the set the third
/// asks at once, that set would have a majority beside the set in use, and
/// the two sets two holders. Its worker hears the others first, learns the
/// set in use, and its voter stands on it; so both contenders hold on that
/// set, one after the other, each on its first call, and neither is told
/// it cannot get the hold before it heard the others (docs/protocol.md,
/// voter set, rule 7).
#[test]
fn a_voter_that_dropped_its_pin_makes_no_second_majority() {
    for &seed in SECOND_MAJORITY.iter().chain(TOLD_TOO_SOON) {
        let got = second_majority(seed, Fourth::Pinned);
        assert!(got.is_empty(), "seed {seed}: {got:?}");
    }
}

/// Seeds of that world in which the third worker held on the set the
/// fourth's voter granted at once after its drop, beside the set in use:
/// searched December 2026.
const SECOND_MAJORITY: &[u64] = &[44, 103, 153];

/// Seeds of that world in which the third worker, whose voter dropped its
/// pin, was told it cannot get the hold before it heard the others again,
/// one of which named the set in use, searched December 2026.
const TOLD_TOO_SOON: &[u64] = &[716];

/// The same world, with the fourth worker's voter stopped after it stored
/// the drop of its pin, before its worker heard anyone again. Its stored
/// state says that it dropped, so at the start it hears every worker
/// again, as at the drop.
#[test]
fn a_voter_that_dropped_its_pin_and_stopped_hears_the_others_at_its_start() {
    for &seed in DROPPED_AND_STOPPED {
        let got = second_majority(seed, Fourth::Dropped);
        assert!(got.is_empty(), "seed {seed}: {got:?}");
    }
}

/// Seeds of that world in which a voter that started without hearing the
/// others again granted a set beside the one in use, searched December
/// 2026. It did in 1,991 of the first 2,000, and with this rule in none.
const DROPPED_AND_STOPPED: &[u64] = &[0, 1, 2];

/// How the fourth worker of the second-majority world starts.
#[derive(Clone, Copy, Debug)]
enum Fourth {
    /// Its voter pinned to its own set.
    Pinned,
    /// Its voter dropped that pin, and stopped before it heard anyone.
    Dropped,
}

/// Leaves the second-majority world in the machines' data directories, and
/// returns the workers sorted, with their machines, and the set in use.
fn second_majority_world(world: &World, fourth: Fourth) -> (Vec<(WorkerId, u64)>, Vec<WorkerId>) {
    let mut ids: Vec<(WorkerId, u64)> = (1..=4)
        .map(|m| (crate::serve::worker_id(&World::key(m).peer_id()), m))
        .collect();
    ids.sort_unstable();
    let w = |i: usize| ids[i].0;
    let in_use = vec![w(0), w(1), w(2)];
    let own = vec![w(0), w(1), w(3)];
    let dropped = vec![w(1), w(2), w(3)];
    let pins = [&in_use, &own, &in_use, &dropped];
    for (i, &(me, machine)) in ids.iter().enumerate() {
        let home = world.home(machine, &World::key(machine));
        let data = crate::storage::StoragePath::new(Arc::new(home), "data");
        crate::replicas::Replicas::store_caught_up(&data, me, &["sum", "marks"]);
        match fourth {
            Fourth::Dropped if i == 3 => {
                crate::hold::store_dropped_voter(&data, "lead", me, pins[i], 7);
            }
            _ => crate::hold::store_voter(&data, "lead", me, pins[i], 7),
        }
    }
    (ids, in_use)
}

/// The second-majority world on `seed`, its second and first workers
/// contending at once, and what went wrong in it, if anything. That is what breaks
/// the hold's safety, and a contender that does not get the hold on its
/// first call, or not on the set in use.
fn second_majority(seed: u64, fourth: Fourth) -> Vec<String> {
    let world = World::new(seed);
    let group = Group::new(seed, &world);
    let (ids, in_use) = second_majority_world(&world, fourth);
    let watched = watch(&world);
    let w2 = world.clone();
    let mut got = world.run(async move {
        for machine in 1..=4 {
            group.start(machine).await;
        }
        group.whole().await;
        let contend = |i: usize| {
            let hold = group.worker(ids[i].1).unwrap().hold("lead").unwrap();
            let (w2, in_use) = (w2.clone(), &in_use);
            async move {
                let got = acquired(&w2, &hold, in_use).await;
                got.map(|e| format!("worker {i}: {e}"))
            }
        };
        let (second, first) = tokio::join!(contend(1), contend(0));
        [second, first].into_iter().flatten().collect::<Vec<_>>()
    });
    got.extend(watched.lock().expect("watched lock").broken());
    got
}

/// Acquires `hold`, as far as ten minutes of the world, and releases it,
/// and says what went wrong if it did not get the hold on `in_use`.
async fn acquired(world: &World, hold: &crate::Hold, in_use: &[WorkerId]) -> Option<String> {
    let got = tokio::select! {
        got = hold.acquire() => got,
        () = world.sleep(Duration::from_secs(600)) => return Some("stuck".into()),
    };
    if let Err(e) = got {
        return Some(format!("{e:?}, {:?}", hold.first_sets()));
    }
    let voters = hold.voters();
    hold.release().await.expect("a holder releases");
    (voters.as_deref() != Some(in_use)).then(|| format!("held on {voters:?}"))
}

/// Probe of the dropped-pin worlds over many seeds, `NOXERVE_PROBE` naming
/// the one, `asks`, or the second-majority world's fourth worker,
/// `pinned` or `dropped`. Prints each seed that went wrong, by
/// what did.
#[test]
#[ignore = "probe"]
fn probe_dropped_pins() {
    let probe = std::env::var("NOXERVE_PROBE").unwrap_or_default();
    let fourth = match probe.as_str() {
        "dropped" => Fourth::Dropped,
        _ => Fourth::Pinned,
    };
    let (seeds, _) = seeds();
    let mut wrong = BTreeMap::<String, Vec<u64>>::new();
    let ran = seeds.clone().count();
    for seed in seeds {
        let run = || match probe.as_str() {
            "asks" => dropped_its_pin(seed),
            _ => second_majority(seed, fourth),
        };
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
            .unwrap_or_else(|_| vec!["the run panicked".into()]);
        for what in got {
            wrong.entry(what).or_default().push(seed);
        }
    }
    let bad: BTreeSet<u64> = wrong.values().flatten().copied().collect();
    for (what, seeds) in &wrong {
        let first: Vec<_> = seeds.iter().take(12).collect();
        eprintln!("PROBE {what}: {} seeds, first {first:?}", seeds.len());
    }
    eprintln!(
        "PROBE {probe} {fourth:?}: {} of {ran} seeds went wrong",
        bad.len()
    );
}

/// What [`watch`] saw of the hold's requests and votes.
#[derive(Default)]
struct Watched {
    /// Each round asked again with another set or request.
    reused: Vec<String>,
    /// The set each round of a machine asked.
    asked: BTreeMap<(u64, u64, u64), (Vec<WorkerId>, String)>,
    /// For each epoch, the machines that voted for it, by the set the
    /// round asked, or that signed a holder's certificate of that set, as a
    /// worker's own voter votes for its candidate without a frame.
    votes: BTreeMap<u64, BTreeMap<Vec<WorkerId>, BTreeSet<u64>>>,
    /// For each epoch, the sets whose voters a holder told that a quorum
    /// of them granted it, with its certificate.
    held: BTreeMap<u64, BTreeSet<Vec<WorkerId>>>,
    /// The first set that each set a move made grew from, as certificates
    /// show. Epochs go on from one set of a lineage to the next, so the
    /// checks are of lineages.
    moved: BTreeMap<Vec<WorkerId>, Vec<WorkerId>>,
}

impl Watched {
    /// What breaks the hold's safety: a round asked again with another set
    /// or request, or the votes of one epoch from a majority of each of
    /// two sets, which need not share a voter, or holders of one epoch
    /// on two sets.
    fn broken(&self) -> Vec<String> {
        let mut broken = self.reused.clone();
        let lineage = |set: &Vec<WorkerId>| self.moved.get(set).unwrap_or(set).clone();
        for (epoch, sets) in &self.votes {
            let mut quorate = sets.iter().filter(|(set, by)| by.len() > set.len() / 2);
            let one = quorate.next();
            let two = one.and_then(|(a, _)| quorate.find(|(b, _)| lineage(a) != lineage(b)));
            if let (Some(one), Some(two)) = (one, two) {
                broken.push(format!("epoch {epoch}: {one:?} and {two:?}"));
            }
        }
        for (epoch, sets) in &self.held {
            let lineages: BTreeSet<_> = sets.iter().map(lineage).collect();
            if lineages.len() > 1 {
                broken.push(format!("epoch {epoch} held on {sets:?}"));
            }
        }
        broken
    }
}

/// Watches the pre-votes, grants and confirms each machine sends, and the
/// votes that answer them.
fn watch(world: &World) -> Arc<Mutex<Watched>> {
    use crate::wire::{Frame, HoldMessage, HoldReply, HoldRequest};
    let watched = Arc::new(Mutex::new(Watched::default()));
    let w = watched.clone();
    // The machines by their voters' keys, which seal the votes.
    let machines: BTreeMap<Vec<u8>, u64> = (1..=16)
        .map(|m| (World::key(m).public_key().to_vec(), m))
        .collect();
    world.hold(move |from, to, frame| {
        let Frame::Hold(hold) = frame else {
            return false;
        };
        let mut w = w.lock().expect("watched lock");
        match &hold.message {
            HoldMessage::Request { voters, request } => {
                let (round, what) = match request {
                    HoldRequest::PreVote { round, probe, .. } => {
                        (round, format!("pre-vote {probe}"))
                    }
                    HoldRequest::Grant { round, token, .. } => (round, format!("grant {token:?}")),
                    HoldRequest::Confirm { round, token, .. } => {
                        (round, format!("confirm {token:?}"))
                    }
                    _ => return false,
                };
                let asks = (voters.clone(), what);
                let key = (from, round.incarnation, round.seq);
                let first = w.asked.entry(key).or_insert_with(|| asks.clone()).clone();
                if first != asks {
                    let text = format!("machine {from} round {round:?}: {first:?} then {asks:?}");
                    w.reused.push(text);
                }
            }
            HoldMessage::Holder {
                token,
                certificate: Some(certificate),
                voters: Some(voters),
                ..
            } => {
                if let Some(first) = certificate.moves.first() {
                    for m in &certificate.moves {
                        w.moved.insert(m.to.clone(), first.from.clone());
                    }
                }
                let sets = w.held.entry(token.epoch).or_default();
                sets.insert(voters.clone());
                let signers = certificate
                    .votes
                    .iter()
                    .filter_map(|v| machines.get(&v.key));
                let by = w.votes.entry(token.epoch).or_default();
                by.entry(voters.clone()).or_default().extend(signers);
            }
            HoldMessage::Reply {
                reply: HoldReply::Granted { round, token, .. },
                ..
            } => {
                let key = (to, round.incarnation, round.seq);
                if let Some((set, _)) = w.asked.get(&key).cloned() {
                    let by = w.votes.entry(token.epoch).or_default();
                    by.entry(set).or_default().insert(from);
                }
            }
            _ => {}
        }
        false
    });
    watched
}

/// Seeds in which a later worker is shown the holder's certificate while
/// it asks its own voter's set: 7 of the first 100, searched December
/// 2026, with the worker that takes it as one of its own set told it
/// cannot get the hold.
const SHOWN_ANOTHER_SET: &[u64] = &[6, 28, 49];

/// Seeds in which the first worker's candidate changes its set while it
/// asks, searched December 2026. In seed 403, 1 of the first 1,500, a
/// candidate made for the new set started its round before it continued
/// from the old one, under a round id its own voter had seen, and that
/// voter never answered. In seed 10647, one of 3 in the first 40,000, a
/// voter's late answer to the set asked before, that it is pinned to none,
/// came while the candidate asked another set. Taken as that voter
/// abstaining from the new set, it left the round short of the quorum the
/// voter then gave.
const SET_CHANGED_MID_ROUND: &[u64] = &[403, 10647];
