//! When a hold moves from worker to worker, and when it must not.

use noxerve_replication::hold::{HoldRequest, PeerMessage, RoundId, next_token, succession};

use super::*;
use crate::hold::{
    Hold, HoldError, HoldEvent, LostReason, Refusal, Token, peer_to_wire, request_to_wire,
};
use crate::wire::{HoldFrame, HoldMessage};

/// Once every contender has what it asked for, only the program moves the
/// hold: a worker that it was handed to keeps it, however slow the disks.
#[test]
fn a_worker_that_was_handed_the_hold_hands_it_to_nobody() {
    for disk in [millis(300), millis(700)] {
        for seed in seeds().0 {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            let lost = world.run(group.hand_to_and_fro(disk));
            assert_eq!(lost, [], "seed {seed}, disks of {disk:?}");
        }
    }
}

impl Group {
    /// The two workers that rank first contend, and then hand the hold to
    /// each other. Returns who handed over which epoch though its program
    /// did not say so.
    async fn hand_to_and_fro(self, disk: Duration) -> Vec<(usize, Token)> {
        for machine in 1..=MACHINES {
            self.start(machine).await;
        }
        self.whole().await;
        let workers: Vec<Worker> = (1..=MACHINES).map(|m| self.worker(m).unwrap()).collect();
        let order = succession(workers[0].mesh().salt(), &workers[0].view(), b"lead");
        let at = |rank: usize| workers.iter().position(|w| w.id() == order[rank]).unwrap();
        let (first, second) = (at(0), at(1));
        let holds: Vec<Hold> = workers.iter().map(|w| w.hold("lead").unwrap()).collect();

        self.world.slow_disks(disk);
        let moves = Arc::new(Mutex::new(Vec::new()));
        // The second-ranked worker has the hold first, and gives way to the
        // first-ranked one. Meanwhile its links fail for a while.
        for (i, gives_way) in [(second, false), (first, true)] {
            let hold = holds[i].clone();
            let (mut news, moves) = (hold.watch(), moves.clone());
            self.world.spawn(async move {
                while let Ok(event) = news.recv().await {
                    if let HoldEvent::Lost(token, LostReason::HandedOver) = event {
                        moves.lock().unwrap().push((i, token));
                    }
                }
            });
            self.world.spawn(async move {
                let _ = hold.acquire().await;
            });
            let what = "the second-ranked worker has the hold, then gives way";
            let ready = || holds[second].held().is_some() != gives_way;
            self.until(what, ready).await;
        }
        self.world.sleep(millis(self.world.draw(200))).await;
        let links: Vec<(u64, u64)> = (0..workers.len())
            .filter(|&o| o != second)
            .map(|o| (second as u64 + 1, o as u64 + 1))
            .collect();
        for &(a, b) in &links {
            self.world.cut(a, b);
        }
        let (world, back) = (self.world.clone(), self.world.draw(3_000));
        self.world.spawn(async move {
            world.sleep(millis(back)).await;
            for (a, b) in links {
                world.heal(a, b);
            }
        });
        let mut asked = Vec::new();
        let mut to = first;
        for _ in 0..4 {
            for _ in 0..2_000 {
                if holds[to].held().is_some() {
                    break;
                }
                self.world.sleep(millis(5)).await;
            }
            // Handed on at once, or a little later.
            let wait = self.world.draw(2) * self.world.draw(400);
            self.world.sleep(millis(wait)).await;
            let Some(token) = holds[to].held() else {
                break;
            };
            let from = to;
            to = first + second - from;
            asked.push((from, token));
            let _ = holds[from].handover(workers[to].id()).await;
        }
        self.world.sleep(Duration::from_secs(8)).await;
        let moves = moves.lock().unwrap().clone();
        let from = asked.first().map_or(Token::default(), |a| a.1);
        moves
            .into_iter()
            .filter(|m| m.1 > from && !asked.contains(m))
            .collect()
    }
}

/// The workers of a group, in the order they rank for the hold `lead`.
struct Ranked {
    seed: u64,
    group: Group,
    workers: Vec<Worker>,
}

impl Ranked {
    /// Starts a group for each seed, and runs `test` with it.
    fn each<F: Future<Output = ()> + Send + 'static>(test: impl Fn(Self) -> F) {
        for seed in seeds().0 {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            let (send, ready) = tokio::sync::oneshot::channel();
            let start = async move {
                for machine in 1..=MACHINES {
                    group.start(machine).await;
                }
                group.whole().await;
                group.caught_up().await;
                let mut workers: Vec<Worker> =
                    (1..=MACHINES).map(|m| group.worker(m).unwrap()).collect();
                let order = succession(workers[0].mesh().salt(), &workers[0].view(), b"lead");
                workers.sort_by_key(|w| order.iter().position(|&o| o == w.id()));
                let _ = send.send(Self {
                    seed,
                    group,
                    workers,
                });
            };
            world.run(start);
            let ranked = ready.blocking_recv().expect("the group started");
            world.run(test(ranked));
        }
    }

    fn lead(&self, rank: usize) -> Hold {
        self.workers[rank].hold("lead").unwrap()
    }

    /// The worker of `rank` contends until the test ends.
    async fn contend(&self, rank: usize) {
        let hold = self.lead(rank);
        self.group.world.spawn(async move {
            let _ = hold.acquire().await;
        });
        self.has_it(rank).await;
    }

    async fn has_it(&self, rank: usize) {
        let ready = || self.lead(rank).held().is_some();
        self.group
            .until(&format!("rank {rank} has the hold"), ready)
            .await;
    }

    async fn sleep(&self, wait: Duration) {
        self.group.world.sleep(wait).await;
    }

    /// Sends `message` in the name of the worker of rank `from`.
    fn send(&self, from: usize, to: usize, message: HoldMessage) {
        let frame = HoldFrame {
            name: "lead".into(),
            key: None,
            message,
        };
        let to = self.workers[to].id();
        self.workers[from].mesh().send_hold(to, frame, None);
    }
}

/// The worker that ranks first claims the hold from the one that holds it,
/// which hands it over: the first takes the epoch handed to it, and asks
/// for none of its own meanwhile, which would cost the voters a grant. A
/// voter that names it before the take-over comes is no word to race it.
#[test]
fn a_worker_handed_the_hold_on_its_claim_takes_the_next_epoch() {
    Ranked::each(async |r| {
        let held = r.lead(1).acquire().await.unwrap();
        r.contend(0).await;
        let got = r.lead(0).held();
        assert_eq!(got, Some(next_token(held)), "seed {}", r.seed);
    });
}

/// A worker had the hold and handed it on. The word of an earlier holder
/// that it may ask for the hold arrives only then: it is out of date, and
/// the worker does not ask for the hold it just gave away.
#[test]
fn a_late_word_to_ask_for_the_hold_changes_nothing() {
    Ranked::each(async |r| {
        let (first, second) = (r.workers[0].id(), r.workers[1].id());
        let before = r.lead(1).acquire().await.unwrap();
        // A worker that is no voter learns the other's lifetime by the link
        // that the holder's announcement opens; the runtime library then
        // hands it to the worker of rank 0, the first other one of the
        // succession order.
        let knows = || r.lead(1).knows(first);
        r.group.until("rank 1 knows rank 0", knows).await;
        assert_eq!(r.lead(1).handover_next().await, Ok(()));
        r.has_it(0).await;
        assert_eq!(r.lead(0).handover(second).await, Ok(()));
        r.has_it(1).await;
        let token = r.lead(1).held();

        let late = PeerMessage::TakeOver {
            token: next_token(before),
            certificate: None,
            version: 0,
            back: false,
            failed: true,
        };
        let message = HoldMessage::Peer {
            voters: Vec::new(),
            from: Vec::new(),
            message: peer_to_wire(late),
        };
        r.send(1, 0, message);
        r.sleep(Duration::from_secs(10)).await;
        assert_eq!(r.lead(1).held(), token, "seed {}", r.seed);
    });
}

/// A worker that ranks first asks for the hold, and its program gives up
/// while the request travels. The hold ends with the one that wants it.
#[test]
fn a_worker_whose_program_gave_up_does_not_keep_the_hold() {
    Ranked::each(async |r| {
        r.contend(1).await;
        let (first, world) = (r.lead(0), &r.group.world);
        world.slow_disks(millis(300));
        for _ in 0..4 {
            let after = world.draw(1_000);
            tokio::select! {
                biased;
                _ = first.acquire() => { let _ = first.release().await; }
                _ = world.sleep(millis(after)) => {}
            }
            r.sleep(Duration::from_secs(8)).await;
            let now = (first.held(), r.lead(1).held().is_some());
            let seed = r.seed;
            assert_eq!(now, (None, true), "seed {seed}, given up after {after} ms");
        }
    });
}

/// A program stops waiting for the hold just as its worker gets it, so the
/// program never sees the token: the worker lets the hold go.
#[test]
fn a_hold_that_comes_as_the_program_gives_up_is_let_go() {
    Ranked::each(async |r| {
        let first = r.lead(0);
        let mut news = first.watch();
        {
            let asking = first.acquire();
            tokio::pin!(asking);
            // Polled once, and not again when the grant comes.
            tokio::select! {
                biased;
                got = asking.as_mut() => panic!("had at once: {got:?}"),
                () = std::future::ready(()) => {}
            }
            r.has_it(0).await;
        }
        r.group
            .until("the first let it go", || first.held().is_none())
            .await;
        assert!(matches!(news.recv().await, Ok(HoldEvent::Held(_))));
        r.contend(1).await;
    });
}

/// What ends an epoch before the calls that waited for it hear of it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ends {
    HandedOver,
    Released,
    /// Lost, and not yet won again.
    Lost,
    LostAndWon,
}

/// An `acquire` and a `try_acquire` wait for the hold, and the epoch they
/// get ends before either hears of it. Neither returns an epoch that has
/// ended, and nobody claims back a hold that the program let go.
#[test]
fn a_call_succeeds_only_while_the_worker_has_the_hold() {
    for ends in [
        Ends::HandedOver,
        Ends::Released,
        Ends::Lost,
        Ends::LostAndWon,
    ] {
        Ranked::each(move |r| r.hears_late(ends));
    }
}

impl Ranked {
    async fn hears_late(self, ends: Ends) {
        let what = format!("seed {}, {ends:?}", self.seed);
        let hold = self.lead(0);
        let (asking, trying) = (hold.acquire(), hold.try_acquire());
        tokio::pin!(asking, trying);
        tokio::select! {
            biased;
            got = asking.as_mut() => panic!("had at once: {got:?}"),
            got = trying.as_mut() => panic!("had at once: {got:?}"),
            () = std::future::ready(()) => {}
        }
        self.has_it(0).await;
        let token = hold.held().unwrap();
        assert_eq!(hold.ended(), None);
        let why = match ends {
            Ends::HandedOver => {
                let second = self.workers[1].id();
                assert_eq!(hold.handover(second).await, Ok(()), "{what}");
                LostReason::HandedOver
            }
            Ends::Released => {
                assert_eq!(hold.release().await, Ok(()), "{what}");
                LostReason::Released
            }
            Ends::Lost | Ends::LostAndWon => {
                hold.observe(next_token(token));
                LostReason::Superseded
            }
        };
        if ends == Ends::LostAndWon {
            self.has_it(0).await;
            assert!(hold.held() > Some(token), "{what}");
        } else {
            let told = (hold.held(), hold.certificate(), hold.ended());
            assert_eq!(told, (None, None, Some((token, why))), "{what}");
            assert_eq!(hold.confirm().await, Err(HoldError::NotHeld), "{what}");
        }
        let ended = Err(HoldError::Ended(token, why));
        assert_eq!(trying.await, ended, "{what}");
        let asked = asking.await;
        if matches!(ends, Ends::HandedOver | Ends::Released) {
            assert_eq!(asked, ended, "{what}");
            self.sleep(Duration::from_secs(10)).await;
            assert_eq!(hold.held(), None, "{what}");
            let second = self.lead(1).held().is_some();
            assert_eq!(second, ends == Ends::HandedOver, "{what}");
        } else {
            assert_eq!(asked.ok(), hold.held(), "{what}");
            assert!(asked.is_ok_and(|t| t > token), "{what}: {asked:?}");
        }
    }
}

/// A worker that ranks first tries for a hold that another one has: it is
/// refused, however often, and the holder keeps the hold.
#[test]
fn a_hold_that_is_only_tried_for_does_not_move() {
    Ranked::each(async |r| {
        r.contend(1).await;
        let token = r.lead(1).held();
        for n in 0..100 {
            let tried = r.lead(0).try_acquire().await;
            assert!(tried.is_err(), "seed {}, try {n}: {tried:?}", r.seed);
            r.sleep(millis(r.group.world.draw(150))).await;
        }
        // Two attempts at once are two attempts, and no more.
        let (one, other) = (r.lead(0), r.lead(0));
        let both = tokio::join!(one.try_acquire(), other.try_acquire());
        assert!(both.0.is_err() && both.1.is_err(), "{both:?}");
        r.sleep(Duration::from_secs(5)).await;
        assert_eq!(r.lead(1).held(), token, "seed {}", r.seed);
        // Once it is free, a try gets it, and nobody asked before.
        assert_eq!(r.lead(1).release().await, Ok(()));
        r.sleep(Duration::from_secs(5)).await;
        assert_eq!(r.lead(0).held(), None, "seed {}", r.seed);
        let tried = r.lead(0).try_acquire().await;
        assert!(tried.is_ok(), "seed {}: {tried:?}", r.seed);
    });
}

/// While the same program also waits in `acquire`, it wants the hold, and
/// the holder that ranks later gives way.
#[test]
fn a_program_that_waits_and_tries_gets_the_hold() {
    Ranked::each(async |r| {
        r.contend(1).await;
        let (waits, tries) = (r.lead(0), r.lead(0));
        let (got, _) = tokio::join!(waits.acquire(), tries.try_acquire());
        assert_eq!(got.ok(), r.lead(0).held(), "seed {}", r.seed);
        assert_eq!(r.lead(1).held(), None, "seed {}", r.seed);
    });
}

/// Two voters keep an epoch for a worker that does not know of it. Who
/// tries for the hold is refused, and tells that worker, which releases
/// the epoch: a later try gets the hold, or the try itself, if the release
/// reaches the voters while its pre-vote waits there.
#[test]
fn a_try_clears_an_epoch_kept_for_a_worker_that_does_not_hold() {
    Ranked::each(async |r| {
        let before = r.lead(0).try_acquire().await.unwrap();
        assert_eq!(r.lead(0).release().await, Ok(()));
        // Two voters, among which the worker that tries if it is one.
        let voters = r.lead(0).voters().unwrap();
        let is_voter = |&w: &usize| voters.contains(&r.workers[w].id());
        let keep: Vec<usize> = [0, 1, 3].into_iter().filter(is_voter).take(2).collect();
        let grant = HoldRequest::Grant {
            round: RoundId {
                incarnation: r.workers[2].mesh().incarnation,
                seq: 1 << 40,
            },
            token: next_token(next_token(before)),
            version: 0,
        };
        for &voter in &keep {
            let message = HoldMessage::Request {
                voters: r.lead(0).voters().unwrap(),
                request: request_to_wire(grant.clone()),
            };
            r.send(2, voter, message);
        }
        r.sleep(Duration::from_secs(1)).await;
        let refused = r.lead(0).try_acquire().await;
        // The voters may hear that worker release the epoch before this try
        // ends: its pre-vote, which waits at them, is then answered, and it
        // gets the hold above that epoch.
        let kept = next_token(next_token(before));
        if refused.as_ref().is_ok_and(|&token| token > kept) {
            return;
        }
        let held = Err(HoldError::Refused(Refusal::Held {
            holder: r.workers[2].id(),
        }));
        assert_eq!(refused, held, "seed {}", r.seed);
        r.sleep(Duration::from_secs(1)).await;
        let tried = r.lead(0).try_acquire().await;
        assert!(tried.is_ok(), "seed {}: {tried:?}", r.seed);
    });
}
