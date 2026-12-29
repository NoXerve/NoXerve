//! What an attempt to acquire a hold says when it fails.

use std::sync::atomic::{AtomicBool, Ordering};

use noxerve_replication::hold::{HoldReply, Instance, RoundId, SignedReply, succession};

use super::*;
use crate::hold::{HoldError, HoldEvent, HoldOptions, PeerSigner, Refusal, Token, reply_to_wire};
use crate::serve::worker_id;
use crate::wire::{Frame, HoldFrame, HoldMessage, HoldRequest, HoldSeal};
use noxerve_placement::View;

/// An attempt that no voter refuses fails as one that no majority answered,
/// also when a refusal of an earlier round arrives while it is under way,
/// whatever that one's reason is.
#[test]
fn an_attempt_is_not_told_why_an_earlier_one_was_refused() {
    let holder = worker_id(&World::key(3).peer_id());
    let reasons = [
        Refusal::Recovering,
        Refusal::Behind { version: 0 },
        Refusal::Behind { version: 9 },
        Refusal::Held { holder },
        Refusal::Stale,
        Refusal::Superseded,
    ];
    let mut told = Vec::new();
    for refusal in reasons {
        let world = World::new(1);
        let group = Group::new(1, &world);
        let failed = world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            group.caught_up().await;
            let hold = group.worker(1).unwrap().hold("lead").unwrap();
            hold.acquire().await.unwrap();
            hold.release().await.unwrap();

            // Every voter is slow to store its grant, and two of them crash
            // before they have: the next attempt ends unanswered.
            group.world.slow_disks(Duration::from_secs(1_000_000));
            let late = group.clone();
            group.world.spawn(async move {
                for _ in 0..20 {
                    late.refuse_first_round(refusal);
                    late.world.sleep(millis(50)).await;
                }
                late.crash(2);
                late.crash(3);
            });
            hold.try_acquire().await
        });
        told.push((refusal, failed));
    }
    let silent = |&(r, _): &(Refusal, _)| (r, Err(HoldError::NoMajority));
    let expected: Vec<(Refusal, Result<Token, HoldError>)> = told.iter().map(silent).collect();
    assert_eq!(told, expected);
}

/// A worker crashes while it holds, and starts again. Its own voter, which
/// granted the hold to the start that is over, counts with the others: with
/// one more voter down, another worker still gets the hold.
#[test]
fn a_restarted_voter_knows_that_its_workers_last_start_is_over() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            let before = lead(1).acquire().await.unwrap();
            // Every voter has the grant.
            group.world.sleep(millis(500)).await;
            group.crash(1);
            group.start(1).await;
            group.whole().await;
            group.crash(3);
            let mut told = Vec::new();
            let after = loop {
                match lead(2).try_acquire().await {
                    Ok(token) => break token,
                    Err(e) => told.push(e),
                }
                assert!(told.len() < 100, "seed {seed}: {told:?}");
            };
            assert!(after > before, "seed {seed}");
        });
    }
}

/// An attempt waits for its votes, however long the voters take to store
/// them, and one attempt is enough: in groups of 3, 5 and 30 workers, and
/// with as many voters down as a majority can spare.
#[test]
fn an_attempt_waits_for_slow_voters() {
    let minute = Duration::from_secs(60);
    let runs = [
        (3, seeds().0, minute),
        (5, seeds().0, minute),
        (30, 0..1, minute / 6),
    ];
    for (size, seeds, disk) in runs {
        for (seed, spare) in seeds.flat_map(|s| [(s, false), (s, true)]) {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            world.run(async move {
                for machine in 1..=size {
                    group.start(machine).await;
                }
                group.whole().await;
                group.caught_up().await;
                let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
                // Let the voters be chosen, on quick disks.
                lead(1).acquire().await.unwrap();
                lead(1).release().await.unwrap();
                let voters = lead(1).voters().unwrap();
                assert_eq!(voters.len() as u64, size.min(5));
                group.world.slow_disks(disk);
                if spare {
                    let is_voter = |m: &u64| voters.contains(&group.worker(*m).unwrap().id());
                    let voters: Vec<u64> = (2..=size).filter(is_voter).collect();
                    let spare = (size.min(5) as usize - 1) / 2;
                    for &machine in voters.iter().take(spare) {
                        group.crash(machine);
                    }
                }
                // The caller's own deadline, well past the slowest disk:
                // the attempt has none.
                let one = lead(1);
                let got = tokio::select! {
                    got = one.try_acquire() => Some(got),
                    () = group.world.sleep(10 * disk) => None,
                };
                let ok = matches!(got, Some(Ok(_)));
                assert!(ok, "{size} workers, seed {seed}: {got:?}");
            });
        }
    }
}

/// The links of the first-ranked contender fail for a while, and its
/// attempt ends. Its `acquire` goes on by itself once the links are back, and
/// it has not lost its place: another worker got the hold meanwhile, and
/// hands it over.
#[test]
fn a_contender_whose_links_fail_for_a_while_keeps_its_place() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=MACHINES {
                group.start(machine).await;
            }
            group.whole().await;
            group.caught_up().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            lead(1).acquire().await.unwrap();
            lead(1).release().await.unwrap();
            // The release ends once a majority of the voters stored it; the
            // others store it before the links break, so that none still
            // names worker 1 as the holder.
            let free = || (1..=MACHINES).all(|m| lead(m).voter_free());
            group.until("every voter stored the release", free).await;
            let one = group.worker(1).unwrap();
            let order = succession(one.mesh().salt(), &one.view(), b"lead");
            let is_first = |m: &u64| group.worker(*m).unwrap().id() == order[0];
            let first = (1..=MACHINES).find(is_first).unwrap();
            let others: Vec<u64> = (1..=MACHINES).filter(|&m| m != first).collect();

            for &other in &others {
                group.world.cut(first, other);
            }
            // The links break.
            group.world.sleep(Duration::from_secs(4)).await;
            let acquired = Arc::new(Mutex::new(None));
            let (hold, told) = (lead(first), acquired.clone());
            group.world.spawn(async move {
                let token = hold.acquire().await;
                *told.lock().unwrap() = Some(token);
            });
            // The attempt ends without a majority. A release takes a majority
            // of the voters, so the first-ranked worker, a voter itself, may
            // have been cut off before the release reached it: then its own
            // vote still names the worker that released, and refuses.
            let got = lead(first).try_acquire().await;
            let released = group.worker(1).unwrap().id();
            let ended = match got {
                Err(HoldError::NoMajority) => true,
                Err(HoldError::Refused(Refusal::Held { holder })) => holder == released,
                _ => false,
            };
            assert!(ended, "seed {seed}: {got:?}");
            let other = lead(others[0]).acquire().await.unwrap();
            assert!(acquired.lock().unwrap().is_none());

            for &other in &others {
                group.world.heal(first, other);
            }
            let holds = || lead(first).held().is_some();
            group.until("the first-ranked worker holds", holds).await;
            let token = *acquired.lock().unwrap();
            assert!(
                token
                    .as_ref()
                    .is_some_and(|t| t.as_ref().is_ok_and(|t| *t > other)),
                "seed {seed}: {token:?}"
            );
            assert_eq!(lead(others[0]).held(), None, "seed {seed}");
        });
    }
}

/// Law: `try_acquire` returns, on events alone, also on a worker cut off
/// from every other one, caught up or not: each voter, and each worker its
/// catch-up waits for, answers, or its last link closes, or membership
/// declares it gone. Seed 3 cuts the first-ranked worker off while it still
/// catches up.
#[test]
fn try_acquire_returns_on_a_worker_cut_off() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=MACHINES {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            lead(1).acquire().await.unwrap();
            lead(1).release().await.unwrap();
            // The release returns once a majority took it; the outcome
            // below is the one of a worker that knows the hold is free.
            let free = || (1..=MACHINES).all(|m| lead(m).took_release());
            group.until("every voter took the release", free).await;
            let one = group.worker(1).unwrap();
            let order = succession(one.mesh().salt(), &one.view(), b"lead");
            let is_first = |m: &u64| group.worker(*m).unwrap().id() == order[0];
            let first = (1..=MACHINES).find(is_first).unwrap();
            for other in (1..=MACHINES).filter(|&m| m != first) {
                group.world.cut(first, other);
            }
            let got = Arc::new(Mutex::new(None));
            let (hold, told) = (lead(first), got.clone());
            group.world.spawn(async move {
                let result = hold.try_acquire().await;
                *told.lock().unwrap() = Some(result);
            });
            let returned = || got.lock().unwrap().is_some();
            group.until("try_acquire returns", returned).await;
            let got = got.lock().unwrap().take().unwrap();
            let told = matches!(got, Err(HoldError::NoMajority | HoldError::CatchingUp));
            assert!(told, "seed {seed}: {got:?}");
        });
    }
}

/// The voters named to a candidate change while its attempt is under way.
/// The attempt goes on with the new ones, and back: the voters that are
/// pinned to their set name it, and grant the hold.
#[test]
fn an_attempt_goes_on_with_the_voters_it_is_told() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=MACHINES {
                group.start(machine).await;
            }
            group.whole().await;
            group.caught_up().await;
            let hold = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            hold(1).acquire().await.unwrap();
            hold(1).release().await.unwrap();
            let pinned = hold(1).voters().unwrap();
            let id = |m: u64| group.worker(m).unwrap().id();
            let asks = (1..=MACHINES).find(|&m| !pinned.contains(&id(m))).unwrap();
            // Another set: the candidate in the place of a voter.
            let mut other = pinned.clone();
            let from = (1..=MACHINES).find(|&m| id(m) == pinned[0]).unwrap();
            other[0] = id(asks);
            other.sort_unstable();

            group.world.slow_disks(Duration::from_secs(20));
            let (world, change) = (group.world.clone(), group.clone());
            world.spawn(async move {
                change.world.sleep(Duration::from_secs(1)).await;
                let frame = HoldFrame {
                    name: "lead".into(),
                    key: None,
                    message: HoldMessage::Voters {
                        set: other,
                        asked: Vec::new(),
                        placed: Vec::new(),
                    },
                };
                let to = change.worker(asks).unwrap().id();
                let from = change.worker(from).unwrap();
                from.mesh().send_hold(to, frame, None);
            });
            let got = hold(asks).try_acquire().await;
            assert!(got.is_ok(), "seed {seed}: {got:?}");
            assert_eq!(hold(asks).voters(), Some(pinned), "seed {seed}");
        });
    }
}

/// A worker that is no voter of the first set it places asks it. Refused
/// for good by one of its three voters, a quorum is left: it is not told,
/// and gets the hold on that set once the voters grant it. Refused by two,
/// none is left, by the count a voter uses to drop its pin: its program is
/// told that it cannot get the hold (rule 7). Unless the refusers place
/// over a newcomer it has not heard of: it learns of the newcomer from
/// them, places again, and is not told. And once told, if it learns of
/// such a newcomer later, by another way, the set it was told of is no
/// longer the one it places: it says so no more.
#[test]
fn a_worker_outside_a_dead_first_set_is_told() {
    for seed in seeds().0 {
        let cases = [
            (1, false, false),
            (2, false, false),
            (2, true, false),
            (2, false, true),
        ];
        for (refusers, newcomer, later) in cases {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            world.run(async move {
                for machine in 1..=MACHINES {
                    group.start(machine).await;
                }
                group.whole().await;
                group.caught_up().await;
                let one = group.worker(1).unwrap();
                let order = succession(one.mesh().salt(), &one.view(), b"lead");
                let mut placed = order[..3].to_vec();
                placed.sort_unstable();
                let id = |m: u64| group.worker(m).unwrap().id();
                let machine = |w: WorkerId| (1..=MACHINES).find(|&m| id(m) == w).unwrap();
                let outside = machine(order[3]);
                let hold = |m| group.worker(m).unwrap().hold("lead").unwrap();
                // What the refusers place: in one case, over a newcomer this
                // worker has not heard of, that ranks among the first three.
                let newcomer = (newcomer || later).then(|| {
                    let ranked = |w: WorkerId| {
                        let mut base: BTreeSet<WorkerId> =
                            one.view().members().iter().copied().collect();
                        base.insert(w);
                        let order = succession(
                            one.mesh().salt(),
                            &noxerve_placement::View::new(0, base),
                            b"lead",
                        );
                        let mut set = order[..3].to_vec();
                        set.sort_unstable();
                        set
                    };
                    let key = |m: u64| worker_id(&World::key(m).peer_id());
                    let w = (5..).map(key).find(|&w| ranked(w) != placed).unwrap();
                    (w, ranked(w))
                });
                let (newcomer, met) = match later {
                    true => (None, newcomer),
                    false => (newcomer, None),
                };
                let placing = newcomer
                    .as_ref()
                    .map(|(_, p)| p.clone())
                    .unwrap_or_default();

                // The voters are slow to store their grants; meanwhile, as
                // soon as the attempt asks them, so many answer that they
                // never pin the set.
                group.world.slow_disks(Duration::from_secs(20));
                let to = id(outside);
                let from: Vec<_> = placed[..refusers].iter().map(|&v| machine(v)).collect();
                let (world, refuse, asked) = (group.world.clone(), group.clone(), placed.clone());
                world.spawn(async move {
                    for voter in from {
                        let frame = HoldFrame {
                            name: "lead".into(),
                            key: None,
                            message: HoldMessage::Voters {
                                set: Vec::new(),
                                asked: asked.clone(),
                                placed: placing.clone(),
                            },
                        };
                        refuse
                            .worker(voter)
                            .unwrap()
                            .mesh()
                            .send_hold(to, frame, None);
                    }
                });
                let got = hold(outside).try_acquire().await;
                let told = hold(outside).first_sets().map(|(set, _)| set);
                if let Some((w, _)) = newcomer {
                    // It learns of the newcomer from the refusals, places
                    // again, and asks the set placement gives now.
                    assert_ne!(got, Err(HoldError::FirstSets), "seed {seed}");
                    assert_eq!(told, None, "seed {seed}");
                    let universe = group.worker(outside).unwrap().mesh().pins(|p| p.universe());
                    assert!(universe.contains(&w), "seed {seed}");
                    assert_ne!(hold(outside).voters(), Some(placed), "seed {seed}");
                } else if refusers == 2 {
                    assert_eq!(got, Err(HoldError::FirstSets), "seed {seed}");
                    assert_eq!(told, Some(placed), "seed {seed}");
                    if let Some((w, _)) = met {
                        let mesh = group.worker(outside).unwrap().mesh().clone();
                        mesh.state.learn(&mesh, &[w]);
                        let cleared = || hold(outside).first_sets().is_none();
                        group.until("the dead set is told no more", cleared).await;
                    }
                } else {
                    assert!(got.is_ok(), "seed {seed}: {got:?}");
                    assert_eq!(told, None, "seed {seed}");
                    assert_eq!(hold(outside).voters(), Some(placed), "seed {seed}");
                }
            });
        }
    }
}

/// An attempt that cannot get a majority ends: the links find no way to the
/// voters that crashed.
#[test]
fn an_attempt_ends_without_a_majority() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            group.crash(2);
            group.crash(3);
            let hold = group.worker(1).unwrap().hold("lead").unwrap();
            for _ in 0..3 {
                let got = hold.try_acquire().await;
                assert_eq!(got, Err(HoldError::NoMajority), "seed {seed}");
            }
        });
    }
}

/// A worker that lost its path to every voter but one reaches the others
/// through that one, and gets the hold. Without that path too, its attempt
/// ends.
#[test]
fn an_attempt_reaches_voters_through_another_worker() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=MACHINES {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            // Let the voters be chosen.
            let first = lead(1).acquire().await.unwrap();
            lead(1).release().await.unwrap();
            let voters = lead(1).voters().unwrap();
            let is_voter = |m: &u64| voters.contains(&group.worker(*m).unwrap().id());
            let (voters, others): (Vec<u64>, Vec<u64>) = (1..=MACHINES).partition(is_voter);
            let (&[one, two, three], &[cut]) = (&voters[..], &others[..]) else {
                panic!("seed {seed}: {voters:?} {others:?}");
            };
            group.world.cut(cut, two);
            group.world.cut(cut, three);
            // The links break.
            group.world.sleep(Duration::from_secs(4)).await;
            let token = lead(cut).try_acquire().await;
            assert!(token.is_ok_and(|t| t > first), "seed {seed}: {token:?}");
            lead(cut).release().await.unwrap();
            group.world.cut(cut, one);
            let got = lead(cut).try_acquire().await;
            assert_eq!(got, Err(HoldError::NoMajority), "seed {seed}");
        });
    }
}

/// A link's writer ended, and nothing has found it closed yet. A request
/// to a voter that comes just then finds it so, closes it and goes over a
/// new link, and only a voter that no link reaches is reported.
#[test]
fn a_request_goes_over_a_new_link_when_its_link_closes() {
    let announcement = || HoldFrame {
        name: "lead".into(),
        key: None,
        message: HoldMessage::Holder {
            token: Default::default(),
            holding: false,
            certificate: None,
            voters: None,
        },
    };
    let mut met = 0;
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        met += world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            group.caught_up().await;
            let one = group.worker(1).unwrap();
            let two = group.worker(2).unwrap().id();
            let hold = one.hold("lead").unwrap();
            let failed = Arc::new(AtomicBool::new(false));
            let mut met = 0;
            for _ in 0..20 {
                // The direct link: after the breaks before, the worker may
                // reach two through a relay for a while, and dials an
                // address that did not answer again only from its next
                // membership round.
                let mut rounds = one.mesh().rounds();
                rounds.borrow_and_update();
                rounds.changed().await.unwrap();
                let link = one.mesh().direct_link(two).await.unwrap();
                group.world.break_way(1, 2);
                // The link hears of it as it sends. A frame dropped tells
                // that its writer ended, and the request comes before any
                // other frame finds the link closed.
                let (sent, written) = tokio::sync::oneshot::channel();
                let sent = Box::new(move || {
                    let _ = sent.send(());
                });
                if link
                    .post_then(&Frame::Hold(announcement()), Some(sent))
                    .is_ok()
                {
                    let out = written.await.is_ok();
                    assert!(!out, "seed {seed}: a frame went out on a way that broke");
                    if !link.is_closed() {
                        let failed = failed.clone();
                        let told = move || failed.store(true, Ordering::Relaxed);
                        (one.mesh()).send_hold(two, announcement(), Some(Box::new(told)));
                        // Counted only where the request took the ended
                        // link, the one pooled, and so closed it.
                        if link.is_closed() {
                            met += 1;
                        }
                    }
                }
                let got = hold.try_acquire().await;
                assert!(got.is_ok(), "seed {seed}: {got:?}");
                hold.release().await.unwrap();
                assert!(!failed.load(Ordering::Relaxed), "seed {seed}");
            }
            met
        });
    }
    assert!(met > 0, "no request came while a link was closing");
}

/// Membership declares a voter dead: a request to it ends at once, though
/// other workers could be asked for a way to it.
#[test]
fn no_way_is_looked_for_to_a_worker_that_is_dead() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=MACHINES {
                group.start(machine).await;
            }
            group.whole().await;
            let one = group.worker(1).unwrap();
            let two = group.worker(2).unwrap().id();
            group.crash(2);
            // Tries fail until it is dead, so no direct one is due then.
            while one.view().contains(two) {
                let _ = one.mesh().member_link(two).await;
                group.world.sleep(millis(100)).await;
            }
            let before = group.world.now();
            let why = one.mesh().member_link(two).await.err().map(|f| f.kind);
            assert_eq!(why, Some(FailureKind::NotFound), "seed {seed}");
            assert_eq!(group.world.now(), before, "seed {seed}");
        });
    }
}

/// An attempt without a majority goes on until its program stops waiting:
/// when the voters are back, it gets nobody the hold.
#[test]
fn an_attempt_ends_when_its_program_stops_waiting() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            let first = lead(1).acquire().await.unwrap();
            lead(1).release().await.unwrap();
            let mut news = lead(1).watch();
            let hold = lead(1);
            let gives_up = async {
                while !hold.attempts() {
                    // Nothing arrives, and the links do not break yet: no
                    // voter counts as out of reach.
                    group.world.sleep(millis(1)).await;
                    group.world.cut(1, 2);
                    group.world.cut(1, 3);
                }
                let wait = millis(group.world.draw(500));
                group.world.sleep(wait).await;
            };
            tokio::select! {
                got = hold.acquire() => panic!("seed {seed}: {got:?}"),
                () = gives_up => {}
            }
            group.world.sleep(millis(200)).await;
            assert!(!hold.attempts(), "seed {seed}");
            group.world.heal(1, 2);
            group.world.heal(1, 3);
            group.world.sleep(Duration::from_secs(5)).await;
            while let Ok(e) = news.try_recv() {
                assert!(!matches!(e, HoldEvent::Held(_)), "seed {seed}: {e:?}");
            }
            // Whoever asks next gets it.
            let next = lead(2).try_acquire().await;
            assert!(next.is_ok_and(|t| t > first), "seed {seed}: {next:?}");
        });
    }
}

/// A contender's grant round is refused as behind: it releases the epoch it
/// asked for, and the voters that take the release name it, as it still
/// waits for the hold. Then its program stops waiting. Its next round lets
/// go of the naming, as its wish changed, and a worker that ranks after it,
/// which the naming kept from the hold, gets it.
#[test]
fn a_contender_that_stops_waiting_is_named_no_more() {
    let mut named = 0;
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        named += usize::from(world.run(group.named_then_gone(seed)));
    }
    assert!(named > 0, "on no seed did the voters name the contender");
}

impl Group {
    /// The test above on one seed; returns whether the voters named the
    /// contender, which the seed may not give: it may ask again first.
    async fn named_then_gone(self, seed: u64) -> bool {
        for machine in 1..=3 {
            self.start(machine).await;
        }
        self.whole().await;
        self.caught_up().await;
        let one = self.worker(1).unwrap();
        let order = succession(one.mesh().salt(), &one.view(), b"lead");
        let (first, last) = (self.machine_of(order[0]), self.machine_of(order[2]));
        let others: Vec<u64> = (1..=3).filter(|&m| m != first).collect();
        let lead = |m: u64| self.worker(m).unwrap().hold("lead").unwrap();
        let names = |m: u64| self.worker(m).unwrap().mesh().holds["lead"].voter_names();
        let naming = || (1..=3).filter(|&m| names(m) == Some(order[0])).count();
        lead(first).acquire().await.unwrap();
        lead(first).release().await.unwrap();

        // Its grants to the others wait, and one of them refuses the round.
        let asked = Arc::new(Mutex::new(None));
        let (seen, to) = (asked.clone(), others.clone());
        self.world.hold(move |from, at, frame| {
            let Frame::Hold(HoldFrame {
                message:
                    HoldMessage::Request {
                        request: HoldRequest::Grant { round, .. },
                        ..
                    },
                ..
            }) = frame
            else {
                return false;
            };
            let held = from == first && to.contains(&at);
            if held {
                *seen.lock().unwrap() = Some(*round);
            }
            held
        });
        let (hold, stop) = (lead(first), Arc::new(tokio::sync::Notify::new()));
        let mut news = hold.watch();
        let stops = stop.clone();
        self.world.spawn(async move {
            tokio::select! {
                _ = hold.acquire() => {}
                () = stops.notified() => {}
            }
        });
        self.until("the contender asks for a grant", || {
            asked.lock().unwrap().is_some()
        })
        .await;
        let round = asked.lock().unwrap().unwrap();
        let round = RoundId {
            incarnation: round.incarnation,
            seq: round.seq,
        };
        self.refuse_round(others[0], first, round, Refusal::Behind { version: 9 });
        self.until("the attempt ends", || !lead(first).attempts())
            .await;
        self.world.hold(|_, _, _| false);
        for &m in &others {
            self.world.pass(first, m);
        }
        let mut named = false;
        for _ in 0..4000 {
            named = naming() >= 2;
            if named || lead(first).attempts() {
                break;
            }
            self.world.sleep(millis(1)).await;
        }
        stop.notify_one();
        if !named {
            return false;
        }
        let gone = || naming() == 0;
        self.until("no voter names the contender", gone).await;
        while let Ok(e) = news.try_recv() {
            assert!(!matches!(e, HoldEvent::Held(_)), "seed {seed}: {e:?}");
        }
        let got = lead(last).try_acquire().await;
        assert!(got.is_ok(), "seed {seed}: {got:?}");
        true
    }
}

/// While every worker contends, the hold ends with the one that ranks
/// first, and each epoch has one holder. On quick disks it moves only to
/// workers that rank earlier. On slow ones a handover may find too few
/// votes in time: the holder then releases, and any contender may be next.
#[test]
fn the_hold_ends_with_the_first_ranked_contender() {
    for (disk, orderly) in [(millis(5), true), (millis(1_200), false)] {
        for seed in seeds().0 {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            let (ranks, moves) = world.run(group.contend(disk));
            let epochs: BTreeSet<u64> = moves.iter().map(|(_, t)| t.epoch).collect();
            assert_eq!(epochs.len(), moves.len(), "seed {seed}: {moves:?}");
            let ranks: Vec<usize> = moves.iter().map(|(w, _)| ranks[w]).collect();
            assert_eq!(ranks.last(), Some(&0), "seed {seed}: {ranks:?}");
            let earlier = ranks.windows(2).all(|r| r[1] < r[0]);
            assert!(earlier || !orderly, "seed {seed}: {ranks:?} {moves:?}");
        }
    }
}

impl Group {
    /// Every worker contends for the hold, with disks that take up to
    /// `disk`. Returns each worker's rank, and who held each epoch, in
    /// order, until the first-ranked worker has kept the hold for a while.
    async fn contend(self, disk: Duration) -> (BTreeMap<u64, usize>, Vec<(u64, Token)>) {
        for machine in 1..=MACHINES {
            self.start(machine).await;
        }
        self.whole().await;
        let workers: BTreeMap<u64, Worker> = (1..=MACHINES)
            .map(|m| (m, self.worker(m).unwrap()))
            .collect();
        let order = succession(workers[&1].mesh().salt(), &workers[&1].view(), b"lead");
        let rank = |w: &Worker| order.iter().position(|&o| o == w.id()).unwrap();
        let ranks = workers.iter().map(|(&m, w)| (m, rank(w))).collect();

        self.world.slow_disks(disk);
        let moves = Arc::new(Mutex::new(Vec::new()));
        for (&m, worker) in &workers {
            let hold = worker.hold("lead").unwrap();
            let (mut news, moves) = (hold.watch(), moves.clone());
            self.world.spawn(async move {
                while let Ok(event) = news.recv().await {
                    if let HoldEvent::Held(token) = event {
                        moves.lock().unwrap().push((m, token));
                    }
                }
            });
            // The later its rank, the sooner it starts.
            let before = MACHINES - 1 - rank(worker) as u64;
            let starts = self.world.sleep(millis(before * 700));
            self.world.spawn(async move {
                starts.await;
                let _ = hold.acquire().await;
                std::future::pending::<()>().await;
            });
        }
        self.world.sleep(Duration::from_secs(40)).await;
        let moves = moves.lock().unwrap().clone();
        (ranks, moves)
    }

    /// Worker 2 sends worker 1 a refusal of the first round of its
    /// candidate, as a voter whose answer was held up.
    fn refuse_first_round(&self, refusal: Refusal) {
        let incarnation = self.worker(1).unwrap().mesh().incarnation;
        let round = RoundId {
            incarnation,
            seq: 1,
        };
        self.refuse_round(2, 1, round, refusal);
    }

    /// The voter of `voter` sends the candidate of `to` a refusal of
    /// `round`, signed.
    fn refuse_round(&self, voter: u64, to: u64, round: RoundId, refusal: Refusal) {
        let [one, two] = [to, voter].map(|m| self.worker(m).unwrap());
        let reply = HoldReply::Refused {
            round,
            refusal,
            highest: Token::default(),
        };
        let instance = Instance::new(SERVICE, "lead", "group", None);
        let key = World::key(voter);
        let signed = SignedReply::sign(reply, one.id(), &instance, 0, 1, &PeerSigner(&key));
        let frame = HoldFrame {
            name: "lead".into(),
            key: None,
            message: HoldMessage::Reply {
                reply: reply_to_wire(signed.reply),
                seal: HoldSeal {
                    key: signed.key.to_vec(),
                    trust: signed.trust,
                    incarnation: signed.incarnation,
                    signature: signed.signature.to_vec(),
                },
                recovered: Vec::new(),
            },
        };
        two.mesh().send_hold(one.id(), frame, None);
    }
}

/// A hold of three voters, whatever the size of the group.
const THREE: &str = "three";

impl Group {
    /// Starts the worker of `machine` with the hold [`THREE`], which joins
    /// through the others that are up.
    async fn start_three(&self, machine: u64) {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let three = HoldOptions::default().voters(3);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .hold_with(THREE, three)
            .driver(home.driver());
        let up: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
        for other in up {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("a start");
        self.up.lock().unwrap().insert(machine, (home, worker));
    }

    /// Of workers 1 to 6, voter `a` of the set `S` that placement gives
    /// pins it for its own worker, whose grants to the other two voters `b`
    /// and `c` never arrive: they crash, and leave every view. Worker `d`,
    /// outside `S`, loses its state and catches up: `a` names `S`, and the
    /// two that were not asked may have pinned it, so `d` learns `S` and
    /// its voter pins it. A worker joins that placement ranks among the
    /// first three; `b` and `c` come back with their state, place another
    /// set, and answer `d`'s request for `S` with an empty set: `S` is
    /// dead, and `d`'s voter drops it (rule 7). Gives the token under which
    /// `d` holds, the dead set it was told of, if any, and whether it
    /// learned `S` as it caught up, which not every seed gives.
    async fn learns_a_set_that_dies(self) -> (Option<Token>, Option<Vec<WorkerId>>, bool) {
        for machine in 1..=6 {
            self.start_three(machine).await;
        }
        self.whole().await;
        self.caught_up().await;
        let one = self.worker(1).unwrap();
        let (salt, view) = (one.mesh().salt().clone(), one.view());
        let top = |base: View| {
            let mut set = succession(&salt, &base, THREE.as_bytes())[..3].to_vec();
            set.sort_unstable();
            set
        };
        let order = succession(&salt, &view, THREE.as_bytes());
        let first = top(view.clone());
        let [a, b, c, d] = [first[0], first[1], first[2], order[3]].map(|v| self.machine_of(v));
        let key = |m: u64| worker_id(&World::key(m).peer_id());
        let with = |m: u64| View::new(0, view.members().iter().copied().chain([key(m)]));
        let newcomer = (7..).find(|&m| top(with(m)) != first).unwrap();
        let hold = |m: u64| self.worker(m).unwrap().hold(THREE).unwrap();

        self.world.hold(move |from, to, frame| {
            let grant = matches!(
                frame,
                Frame::Hold(HoldFrame {
                    message: HoldMessage::Request {
                        request: HoldRequest::Grant { .. },
                        ..
                    },
                    ..
                })
            );
            from == a && (to == b || to == c) && grant
        });
        let asks = hold(a);
        self.world.spawn(async move {
            let _ = asks.try_acquire().await;
        });
        let pinned = || hold(a).voter_pin().as_ref() == Some(&first);
        self.until("voter a pins the first set", pinned).await;
        let _ = hold(a).release().await;
        for m in [b, c] {
            self.crash(m);
        }
        self.world.hold(|_, _, _| false);
        self.world.pass(a, b);
        self.world.pass(a, c);
        let apart = || {
            let peers = self.worker(a).unwrap().peers();
            !peers.contains(&first[1]) && !peers.contains(&first[2])
        };
        self.until("b and c are out of every view", apart).await;

        self.crash(d);
        self.world.set_files(d, BTreeMap::new());
        self.start_three(d).await;
        // Unless it asked `b` or `c`, as its admitter still saw them: then
        // its catch-up waits for them alone.
        let learned = || hold(d).voter_pin().as_ref() == Some(&first);
        let waits = || {
            let awaited = self.worker(d).unwrap().mesh().pins(|p| p.awaited());
            !awaited.is_empty() && awaited.iter().all(|w| first[1..].contains(w))
        };
        self.until("worker d learns the set, or waits for b or c", || {
            learned() || waits()
        })
        .await;
        let learned = learned();
        self.start_three(newcomer).await;
        for m in [b, c] {
            self.start_three(m).await;
        }
        self.whole().await;
        let asks = hold(d);
        self.world.spawn(async move {
            let _ = asks.acquire().await;
        });
        let ends = || hold(d).held().is_some() || hold(d).first_sets().is_some();
        self.until("worker d holds, or is told why not", ends).await;
        let told = hold(d).first_sets().map(|(set, _)| set);
        (hold(d).held(), told, learned)
    }
}

/// A set that a worker learned as it caught up, and whose voters refused
/// it for good since, is not taken again, from that catch-up or from a
/// voter that names it: the worker places again, as rule 7 has a free
/// voter do, and gets the hold; its program is not told that a person must
/// act.
#[test]
fn a_set_learned_in_a_catch_up_and_dead_since_is_not_taken_again() {
    let mut dropped = 0;
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let (held, told, learned) = world.run(group.learns_a_set_that_dies());
        assert_eq!(told, None, "seed {seed}");
        assert!(held.is_some(), "seed {seed}");
        dropped += usize::from(learned);
    }
    assert!(dropped > 0, "no worker learned the set");
}
