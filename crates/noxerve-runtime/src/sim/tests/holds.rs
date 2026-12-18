//! What an attempt to acquire a hold says when it fails.

use noxerve_replication::hold::{HoldReply, Instance, RoundId, SignedReply, succession};

use super::*;
use crate::hold::{HoldError, HoldEvent, PeerSigner, Refusal, Token, reply_to_wire};
use crate::serve::worker_id;
use crate::wire::{HoldFrame, HoldMessage, HoldSeal};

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

            // Every voter is slow to store its grant, so the next attempt
            // ends unanswered.
            group.world.slow_disks(Duration::from_secs(1_000_000));
            let late = group.clone();
            group.world.spawn(async move {
                loop {
                    late.refuse_first_round(refusal);
                    late.world.sleep(millis(50)).await;
                }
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
                recovered: Vec::new(),
            },
        };
        two.mesh().send_hold(one.id(), frame);
    }
}
