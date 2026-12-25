//! What an attempt to acquire a hold says when it fails.

use std::sync::atomic::{AtomicBool, Ordering};

use noxerve_replication::hold::{HoldReply, Instance, RoundId, SignedReply, succession};

use super::*;
use crate::hold::{HoldError, HoldEvent, PeerSigner, Refusal, Token, reply_to_wire};
use crate::serve::worker_id;
use crate::wire::{Frame, HoldFrame, HoldMessage, HoldSeal};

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

/// Has the worker on machine `machine` hear, by gossip from the one on
/// machine `from`, that start `old` of worker `id` died, at an incarnation
/// above the record it holds of `id`: news of an old start's death that
/// comes late, from a member that held that start at a higher incarnation.
fn hear_a_late_death(group: &Group, machine: u64, from: u64, id: WorkerId, old: u64) {
    use crate::machines::view;
    use noxerve_membership::{Message, START_KEY, Status, Update};
    let mesh = group.worker(machine).unwrap().mesh().clone();
    let late = mesh
        .with_membership(|m| {
            let r = m.member(id).expect("the worker is known");
            let mut meta = r.meta.clone();
            meta.insert(START_KEY.into(), old.to_string());
            Update {
                id,
                incarnation: r.incarnation + 5,
                status: Status::Dead,
                addr: r.addr.to_string(),
                meta,
                accuser: None,
            }
        })
        .expect("a membership");
    mesh.step_view(view::Input::Receive {
        from: group.worker(from).unwrap().id(),
        link: 0,
        message: Message::Gossip {
            heartbeat: 0,
            gossip: vec![late],
        },
    });
}

/// Whether worker `machine` is refused the hold that `holder` has.
async fn refused_for(group: &Group, machine: u64, holder: WorkerId) -> Result<(), String> {
    let refused = group
        .worker(machine)
        .unwrap()
        .hold("lead")
        .unwrap()
        .try_acquire()
        .await;
    match refused {
        Err(HoldError::Refused(Refusal::Held { holder: h } | Refusal::Named { holder: h }))
            if h == holder =>
        {
            Ok(())
        }
        other => Err(format!("{other:?}")),
    }
}

/// A worker that held starts again and holds again, and only then do the
/// other workers hear that its old start died, as they may when the news
/// is slow, by gossip that wins over the new start's record. The voters
/// take that start alone for dead: the one that holds is the new one, and
/// no other worker gets the hold.
#[test]
fn a_late_death_of_an_old_start_leaves_the_next_start_its_hold() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            let old = group.worker(1).unwrap().mesh().incarnation;
            lead(1).acquire().await.unwrap();
            group.crash(1);
            group.start(1).await;
            group.whole().await;
            let held = lead(1).acquire().await.unwrap();
            // Every voter has the new start's grant.
            group.world.sleep(millis(500)).await;
            let id = group.worker(1).unwrap().id();
            assert_ne!(group.worker(1).unwrap().mesh().incarnation, old);
            hear_a_late_death(&group, 2, 3, id, old);
            hear_a_late_death(&group, 3, 2, id, old);
            let refused = refused_for(&group, 2, id).await;
            assert_eq!(refused, Ok(()), "seed {seed}");
            assert_eq!(lead(1).held(), Some(held), "seed {seed}");
        });
    }
}

/// As above, and a voter restarts, cut off from the holder so that the
/// holder's start says no hello to it: it learns of the holder only from
/// its stored grant and membership's record, which the late death of the
/// old start won. That record names the old start, and says nothing of
/// the holder's, so the voter still keeps the hold for it.
#[test]
fn a_restarted_voter_takes_no_late_death_of_an_old_start_for_the_holders() {
    use noxerve_membership::Status;
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            let old = group.worker(1).unwrap().mesh().incarnation;
            lead(1).acquire().await.unwrap();
            group.crash(1);
            group.start(1).await;
            group.whole().await;
            let held = lead(1).acquire().await.unwrap();
            group.world.sleep(millis(500)).await;
            let id = group.worker(1).unwrap().id();
            group.world.cut(1, 3);
            group.world.sleep(millis(500)).await;
            group.crash(3);
            group.start(3).await;
            let knows = || {
                let w = group.worker(3).unwrap();
                w.mesh().with_membership(|m| m.status(id)).flatten() == Some(Status::Alive)
            };
            group
                .until("the restarted voter knows the holder", knows)
                .await;
            hear_a_late_death(&group, 3, 2, id, old);
            hear_a_late_death(&group, 2, 3, id, old);
            let refused = refused_for(&group, 2, id).await;
            assert_eq!(refused, Ok(()), "seed {seed}");
            assert_eq!(lead(1).held(), Some(held), "seed {seed}");
        });
    }
}

/// A worker that holds crashes, and the others hear of its death first by
/// its tombstone, the record a member list keeps of a dead worker, before
/// their own membership declares it, which then has no death left to
/// declare. The tombstone keeps the start it ends, so the voters take that
/// start for dead, and another worker gets the hold.
#[test]
fn a_death_heard_by_its_tombstone_alone_lets_the_hold_move_on() {
    use crate::machines::view;
    use noxerve_membership::{Message, Status, Update, list::Entry};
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
            let id = group.worker(1).unwrap().id();
            let others = [group.worker(2).unwrap(), group.worker(3).unwrap()];
            group.crash(1);
            for (i, w) in others.iter().enumerate() {
                let mesh = w.mesh().clone();
                let tombstone = mesh
                    .with_membership(|m| {
                        let r = m.member(id).expect("worker 1 is known");
                        let dead = Update {
                            id,
                            incarnation: r.incarnation,
                            status: Status::Dead,
                            addr: r.addr.to_string(),
                            meta: r.meta.clone(),
                            accuser: None,
                        };
                        Entry::new(&dead)
                            .forgotten()
                            .expect("a tombstone")
                            .update(id)
                    })
                    .expect("a membership");
                assert!(tombstone.addr.is_empty(), "seed {seed}");
                mesh.step_view(view::Input::Receive {
                    from: others[1 - i].id(),
                    link: 0,
                    message: Message::Gossip {
                        heartbeat: 0,
                        gossip: vec![tombstone],
                    },
                });
            }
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
                let got = lead(1).try_acquire().await;
                assert!(got.is_ok(), "{size} workers, seed {seed}: {got:?}");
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
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            lead(1).acquire().await.unwrap();
            lead(1).release().await.unwrap();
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
                    message: HoldMessage::Voters(other),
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

/// A link takes no more frames, and does not count as closed yet: a request
/// to a voter that comes just then goes over a new link, and only a voter
/// that no link reaches is reported.
#[test]
fn a_request_goes_over_a_new_link_when_its_link_closes() {
    let announcement = || HoldFrame {
        name: "lead".into(),
        key: None,
        message: HoldMessage::Holder {
            token: Default::default(),
            holding: false,
            certificate: None,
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
                // The link hears of it as it sends. Each frame is written or
                // dropped as the link closes; the next is posted once that is
                // known.
                loop {
                    let (sent, written) = tokio::sync::oneshot::channel();
                    let sent = Box::new(move || {
                        let _ = sent.send(());
                    });
                    match link.post_then(&Frame::Hold(announcement()), Some(sent)) {
                        Err(_) if !link.is_closed() => {
                            met += 1;
                            let failed = failed.clone();
                            let told = move || failed.store(true, Ordering::Relaxed);
                            (one.mesh()).send_hold(two, announcement(), Some(Box::new(told)));
                            break;
                        }
                        Err(_) => break,
                        Ok(()) => {
                            let out = written.await.is_ok();
                            assert!(!out, "seed {seed}: a frame went out on a way that broke");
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
        let [one, two] = [1, 2].map(|m| self.worker(m).unwrap());
        let reply = HoldReply::Refused {
            round: RoundId {
                incarnation: one.mesh().incarnation,
                seq: 1,
            },
            refusal,
            highest: Token::default(),
        };
        let instance = Instance::new(SERVICE, "lead", "group", None);
        let key = World::key(2);
        let signed = SignedReply::sign(reply, one.id(), &instance, 0, &PeerSigner(&key));
        let frame = HoldFrame {
            name: "lead".into(),
            key: None,
            message: HoldMessage::Reply {
                reply: reply_to_wire(signed.reply),
                seal: HoldSeal {
                    key: signed.key.to_vec(),
                    trust: signed.trust,
                    signature: signed.signature.to_vec(),
                },
            },
        };
        two.mesh().send_hold(one.id(), frame, None);
    }
}
