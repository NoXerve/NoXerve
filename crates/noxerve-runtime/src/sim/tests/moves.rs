//! When a hold moves from worker to worker, and when it must not.

use noxerve_replication::hold::{PeerMessage, next_token, succession};

use super::*;
use crate::hold::{Hold, HoldEvent, LostReason, Token, peer_to_wire};
use crate::wire::{HoldFrame, HoldMessage};

/// Once every contender has what it asked for, only the program moves the
/// hold: a worker that it was handed to keeps it, however slow the disks.
#[test]
fn a_worker_that_was_handed_the_hold_hands_it_to_nobody() {
    for disk in [millis(300), millis(700), millis(1_200)] {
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
        for (i, after) in [(second, 0), (first, 1_500)] {
            let hold = holds[i].clone();
            let (mut news, moves) = (hold.watch(), moves.clone());
            self.world.spawn(async move {
                while let Ok(event) = news.recv().await {
                    if let HoldEvent::Lost(token, LostReason::HandedOver) = event {
                        moves.lock().unwrap().push((i, token));
                    }
                }
            });
            let starts = self.world.sleep(millis(after));
            self.world.spawn(async move {
                starts.await;
                let _ = hold.acquire().await;
            });
        }
        // The second-ranked worker has the hold first, and gives way to the
        // first-ranked one. Meanwhile its links fail for a while.
        for holding in [true, false] {
            while holds[second].held().is_some() != holding {
                self.world.sleep(millis(5)).await;
            }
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

/// A worker had the hold and handed it on. The word of an earlier holder
/// that it may ask for the hold arrives only then: it is out of date, and
/// the worker does not ask for the hold it just gave away.
#[test]
fn a_late_word_to_ask_for_the_hold_changes_nothing() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=MACHINES {
                group.start(machine).await;
            }
            group.whole().await;
            let workers: Vec<Worker> = (1..=MACHINES).map(|m| group.worker(m).unwrap()).collect();
            let order = succession(workers[0].mesh().salt(), &workers[0].view(), b"lead");
            let at = |rank: usize| workers.iter().position(|w| w.id() == order[rank]).unwrap();
            let (first, second) = (&workers[at(0)], &workers[at(1)]);
            let lead = |w: &Worker| w.hold("lead").unwrap();

            let before = lead(second).acquire().await.unwrap();
            assert_eq!(lead(second).handover(first.id()).await, Ok(()));
            group
                .until("the first has it", || lead(first).held().is_some())
                .await;
            assert_eq!(lead(first).handover(second.id()).await, Ok(()));
            group
                .until("the second has it", || lead(second).held().is_some())
                .await;
            let token = lead(second).held();

            let late = PeerMessage::TakeOver {
                token: next_token(before),
                certificate: None,
                version: 0,
            };
            let frame = HoldFrame {
                name: "lead".into(),
                key: None,
                message: HoldMessage::Peer {
                    voters: Vec::new(),
                    message: peer_to_wire(late),
                },
            };
            second.mesh().send_hold(first.id(), frame);
            group.world.sleep(Duration::from_secs(10)).await;
            assert_eq!(lead(second).held(), token, "seed {seed}");
        });
    }
}
