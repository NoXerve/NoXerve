//! Members that crash at the same moment, in groups of 2 to 9, and the
//! group that splits instead: what the members that are left can decide.

use noxerve_membership::sim::{NetConfig, Sim};
use noxerve_membership::{Config, Event, Status};
use noxerve_placement::WorkerId;
use std::time::Duration;

const SEEDS: std::ops::Range<u64> = 0..10;

/// A converged group of `n` members, 60 rounds after it started.
fn group(seed: u64, n: u64) -> Sim {
    let mut sim = Sim::new(seed, NetConfig::default());
    for id in 0..n {
        sim.add(id, Config::default());
    }
    sim.start(0, vec![]);
    for id in 1..n {
        sim.start(id, vec![Sim::addr(0)]);
    }
    sim.run_for(sim.round() * 60);
    assert!(sim.converged(), "{n} members, seed {seed}");
    sim
}

/// Whether `alive` of `n` members that still hear each other declare the
/// others dead. They cannot know whether the others crashed or are cut off
/// from them, so a minority of a small group decides nothing. From 8
/// members on, any four do. In a group of two there is nobody to ask.
fn decide(alive: u64, n: u64) -> bool {
    n == 2 || 2 * alive > n || alive >= 4
}

/// The rounds in which a verdict on every crashed member is due.
const LIMIT: u32 = 60;

#[test]
fn a_live_majority_declares_every_crashed_member_dead() {
    let mut wrong = Vec::new();
    for n in 2..=9 {
        for crashed in 1..n {
            let alive = n - crashed;
            let (mut decided, mut slowest, mut false_verdicts) = (0, 0.0_f64, 0);
            for seed in SEEDS {
                let mut sim = group(seed, n);
                for id in alive..n {
                    sim.crash(id);
                }
                let gone = |s: &Sim| (alive..n).all(|id| s.all_dropped(id));
                let limit = sim.round() * LIMIT;
                let step = sim.round() / 10;
                if let Some(took) = sim.run_until_true(limit, step, gone) {
                    decided += 1;
                    slowest = slowest.max(sim.rounds(took));
                }
                sim.run_for(sim.round() * 60);
                false_verdicts += sim.stats().false_deaths;
            }
            eprintln!(
                "{crashed} of {n} crash, {alive} live: {decided} of 10 decided, slowest {slowest:.1} rounds, {false_verdicts} false verdicts"
            );
            let expected = if decide(alive, n) { 10 } else { 0 };
            if decided != expected || false_verdicts != 0 {
                wrong.push((n, crashed, decided, expected, false_verdicts));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "(members, crashed, decided, expected, false verdicts): {wrong:?}"
    );
}

#[test]
fn a_group_of_five_that_splits_is_decided_by_the_three() {
    let (pair, three): ([WorkerId; 2], [WorkerId; 3]) = ([0, 3], [1, 2, 4]);
    for seed in SEEDS {
        let mut sim = group(seed, 5);
        sim.partition(&[&pair, &three]);
        sim.run_for(sim.round() * 120);
        for id in three {
            let m = sim.member(id);
            assert_eq!(m.len(), 3, "seed {seed}: the three go on as three");
            assert!(pair.iter().all(|&p| m.status(p) == Some(Status::Dead)));
        }
        for id in pair {
            assert_eq!(sim.member(id).len(), 5, "seed {seed}: the pair waits");
        }
        assert!(
            !sim.records()
                .iter()
                .any(|r| pair.contains(&r.observer) && matches!(r.event, Event::Died(_))),
            "seed {seed}: the pair declares nobody dead"
        );
        sim.heal();
        let whole = |s: &Sim| (0..5).all(|id| s.member(id).len() == 5) && s.converged();
        let took = sim
            .run_until_true(sim.round() * 60, Duration::from_millis(100), whole)
            .unwrap_or_else(|| panic!("seed {seed}: not one view after the split"));
        eprintln!(
            "seed {seed}: one view of five {:.1} rounds after the split healed",
            sim.rounds(took)
        );
    }
}

#[test]
fn a_member_cut_off_declares_nobody_dead() {
    for n in 3..=9 {
        for seed in SEEDS {
            let mut sim = group(seed, n);
            sim.isolate(0, true);
            sim.run_for(sim.round() * 200);
            assert_eq!(sim.member(0).len() as u64, n, "{n} members, seed {seed}");
        }
    }
}
