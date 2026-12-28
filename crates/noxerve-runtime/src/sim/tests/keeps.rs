//! Keeping a hold: what it costs, what a holder hears when something
//! happened, and that it ends by an event.

use std::sync::atomic::{AtomicBool, Ordering};

use noxerve_replication::hold::succession;

use super::*;
use crate::hold::{Hold, HoldError, HoldEvent, LostReason};
use crate::sim::meter::Of;
use crate::wire::{Frame, PinsMessage};

impl Group {
    /// `size` workers that all see each other and have caught up, and their
    /// holds in the order in which they succeed each other.
    async fn ranked(&self, size: u64) -> Vec<(u64, Hold)> {
        let holds = self.ranked_early(size).await;
        self.caught_up().await;
        holds
    }

    /// As [`ranked`](Self::ranked), as soon as they all see each other,
    /// whether or not they have caught up.
    async fn ranked_early(&self, size: u64) -> Vec<(u64, Hold)> {
        for machine in 1..=size {
            self.start(machine).await;
        }
        self.whole().await;
        let workers: Vec<Worker> = (1..=size).map(|m| self.worker(m).unwrap()).collect();
        let order = succession(workers[0].mesh().salt(), &workers[0].view(), b"lead");
        let at = |id| workers.iter().position(|w| w.id() == id).unwrap();
        let hold = |i: usize| (i as u64 + 1, workers[i].hold("lead").unwrap());
        order.into_iter().map(|id| hold(at(id))).collect()
    }
}

/// Nothing happens for ten minutes: the hold costs not one frame, in a
/// group of 3 workers as in one of 30.
#[test]
fn an_idle_hold_costs_no_frame() {
    for size in [3, 30] {
        let world = World::new(1);
        let group = Group::new(1, &world);
        world.run(async move {
            let holds = group.ranked(size).await;
            let token = holds[0].1.acquire().await.unwrap();
            group.world.sleep(millis(5_000)).await;
            const HOLDS: Of = Of {
                kinds: &["hold."],
                files: &[],
            };
            group.world.count(HOLDS);
            group.world.sleep(millis(600_000)).await;
            let sent = group.world.counted().total().frames;
            assert_eq!(sent, 0, "{size} workers");
            assert_eq!(holds[0].1.held(), Some(token));
        });
    }
}

/// The links to both voters break again and again while the holder asks:
/// each question is answered, as a request or an answer that was lost with
/// its link is asked for again over the next one.
#[test]
fn a_question_is_answered_though_its_links_break() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let holds = group.ranked(3).await;
            let (holder, hold) = holds[0].clone();
            let token = hold.acquire().await.unwrap();
            let others = [holds[1].0, holds[2].0];
            let faults = group.world.clone();
            group.world.spawn(async move {
                for _ in 0..200 {
                    let other = others[faults.draw(2) as usize];
                    let ends = [(holder, other), (other, holder)][faults.draw(2) as usize];
                    faults.break_way(ends.0, ends.1);
                    faults
                        .sleep(Duration::from_micros(faults.draw(20_000)))
                        .await;
                }
            });
            for question in 0..50 {
                let answer = hold.confirm().await;
                assert_eq!(answer, Ok(token), "seed {seed}, question {question}");
            }
        });
    }
}

/// A worker that was handed the hold asks at once whether it has it, and
/// again and again, while disks are slow, links break, and the last-ranked
/// worker keeps asking for the hold: no question is refused, and none is
/// left without an answer.
#[test]
fn a_successors_questions_are_all_answered() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let holds = group.ranked(3).await;
            group.world.slow_disks(millis(300));
            let last = holds[2].1.clone();
            let (world, over) = (group.world.clone(), Arc::new(AtomicBool::new(false)));
            let stop = over.clone();
            group.world.spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    let _ = last.try_acquire().await;
                    world.sleep(millis(50)).await;
                }
            });
            // The two that rank first hand the hold to each other.
            holds[1].1.acquire().await.unwrap();
            for round in 0..6 {
                let (from, to) = (&holds[1 - round % 2].1, &holds[round % 2]);
                let wish = to.1.clone();
                let waits = Arc::new(Mutex::new(None));
                let got = waits.clone();
                group.world.spawn(async move {
                    let token = wish.acquire().await.unwrap();
                    *got.lock().unwrap() = Some(token);
                });
                group.world.sleep(millis(400)).await;
                if from.held().is_some() {
                    from.release().await.unwrap();
                }
                let has = || waits.lock().unwrap().is_some();
                group.until("the successor has the hold", has).await;
                let token = waits.lock().unwrap().unwrap();
                for question in 0..10 {
                    if question % 3 == 1 {
                        let other = holds[2].0;
                        group.world.break_way(to.0, other);
                    }
                    let answer = to.1.confirm().await;
                    assert_eq!(
                        answer,
                        Ok(token),
                        "seed {seed}, handover {round}, question {question}"
                    );
                }
            }
            over.store(true, Ordering::Relaxed);
        });
    }
}

/// The holder is cut off from all others before the worker ranked next has
/// caught up, as when it crashes in its first stable round. A first run of
/// the seed finds which workers rank first and second; in a second run the
/// holder's answers to the next worker's catch-up wait on their way, so
/// that catch-up still waits for the holder when the cut comes, whatever
/// the seed. That catch-up waits for it while it is down, as it may be the
/// only one that knows the hold's voters (docs/protocol.md, section 9.5,
/// catching up), so the next worker cannot get the hold and says so,
/// naming the holder. Once the holder is back, the next worker catches up,
/// and the holder, ranked first, gets the hold back under a newer epoch.
#[test]
fn a_holder_cut_off_before_the_next_caught_up_holds_succession_up_until_it_is_back() {
    let (seed, size) = (6, 5);
    let ranks = {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let holds = group.ranked_early(size).await;
            (holds[0].0, holds[1].0)
        })
    };
    let world = World::new(seed);
    let group = Group::new(seed, &world);
    world.run(async move {
        let (first, second) = ranks;
        group.world.hold(move |from, to, frame| {
            let answer = matches!(frame, Frame::Pins(PinsMessage::Answer { .. }));
            from == first && to == second && answer
        });
        let holds = group.ranked_early(size).await;
        let (holder, hold) = holds[0].clone();
        let (next_machine, next) = holds[1].clone();
        assert_eq!((holder, next_machine), ranks, "seed {seed} ranks otherwise");
        let token = hold.acquire().await.unwrap();
        let holder_id = group.worker(holder).unwrap().id();
        let next_worker = group.worker(next_machine).unwrap();
        assert!(next_worker.is_catching_up(), "seed {seed}");
        for machine in (1..=size).filter(|&m| m != holder) {
            group.world.cut(holder, machine);
        }
        let others: Vec<Worker> = (1..=size)
            .filter(|&m| m != holder)
            .map(|m| group.worker(m).unwrap())
            .collect();
        let dead = || others.iter().all(|w| !w.view().contains(holder_id));
        group.until("the holder is out of every view", dead).await;
        assert!(next_worker.is_catching_up(), "seed {seed}");
        let tried = next.try_acquire().await;
        assert!(
            matches!(tried, Err(HoldError::CatchingUp)),
            "seed {seed}: {tried:?}"
        );
        assert_eq!(next.waits_for(), vec![holder_id], "seed {seed}");
        group.world.hold(|_, _, _| false);
        group.world.pass(holder, next_machine);
        for machine in (1..=size).filter(|&m| m != holder) {
            group.world.heal(holder, machine);
        }
        let caught_up = || !next_worker.is_catching_up();
        group
            .until("the next worker has caught up", caught_up)
            .await;
        // The first-ranked worker, which still wants the hold, gets it back.
        let back = || hold.held().is_some_and(|t| t > token);
        group.until("the holder has it back", back).await;
        assert_eq!(next.held(), None, "seed {seed}");
    });
}

/// A holder that is cut off from all others stops, by what membership says
/// and by no count of its own, and another worker has the hold under a
/// newer epoch. Once the links are back, the first-ranked worker, which
/// still wants the hold, gets it back under a newer epoch still.
#[test]
fn a_holder_that_is_cut_off_stops() {
    for (size, seeds) in [(3, seeds().0), (5, seeds().0), (30, 0..1)] {
        for seed in seeds {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            world.run(async move {
                let holds = group.ranked(size).await;
                let (holder, hold) = holds[0].clone();
                let token = hold.acquire().await.unwrap();
                let mut news = hold.watch();
                let since = group.world.now();
                for machine in (1..=size).filter(|&m| m != holder) {
                    group.world.cut(holder, machine);
                }
                let next = holds[1].1.clone();
                let newer = next.acquire().await.unwrap();
                let taken = group.world.now() - since;
                assert!(newer > token);
                group
                    .until("the holder stops", || hold.held().is_none())
                    .await;
                let stopped = group.world.now() - since;
                // Rounds of membership in which both believed that they held.
                let both = stopped.saturating_sub(taken).as_secs_f64();
                println!(
                    "KEEPS {size} workers, seed {seed}: taken after {:.1} rounds, stopped after {:.1}, both {both:.1}",
                    taken.as_secs_f64(),
                    stopped.as_secs_f64()
                );
                let mut said = Vec::new();
                while let Ok(event) = news.try_recv() {
                    said.push(event);
                }
                assert!(
                    said.contains(&HoldEvent::Lost(token, LostReason::OutOfReach)),
                    "{size} workers, seed {seed}: {said:?}"
                );
                for machine in (1..=size).filter(|&m| m != holder) {
                    group.world.heal(holder, machine);
                }
                group.whole().await;
                let back = || hold.held().is_some_and(|t| t > newer);
                group
                    .until("the first-ranked worker has it back", back)
                    .await;
                let back = hold.held().unwrap();
                assert_eq!(hold.confirm().await, Ok(back));
                assert_eq!(next.held(), None, "{size} workers, seed {seed}");
            });
        }
    }
}
