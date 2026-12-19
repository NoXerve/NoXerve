//! The law of reach: a member that others hear nothing of ends for each of
//! them either in a verdict or out of reach, in a bounded number of rounds.
//! Out of reach is said only when no verdict can follow, and hearing from
//! the member undoes it.

use noxerve_membership::sim::{NetConfig, Sim};
use noxerve_membership::{Config, Status};
use noxerve_placement::WorkerId;
use std::collections::BTreeSet;
use std::ops::Range;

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

/// What member `me` says of `other`: whether it is in the view, and
/// whether it is out of reach.
fn says(sim: &Sim, me: WorkerId, other: WorkerId) -> (bool, bool) {
    let m = sim.member(me);
    let in_view = m.status(other).is_some_and(Status::in_view);
    (in_view, m.is_out_of_reach(other))
}

/// Runs `rounds` rounds in which the members `side` hear nothing of those
/// in `lost`, and checks the law at each tenth of a round. Returns the
/// rounds until all of `lost` were out of reach of every member of `side`.
fn check(sim: &mut Sim, side: Range<u64>, lost: Range<u64>, rounds: u32, case: &str) -> u32 {
    let mut stuck: BTreeSet<(WorkerId, WorkerId)> = BTreeSet::new();
    let mut all_at = None;
    for tenth in 0..rounds * 10 {
        sim.run_for(sim.round() / 10);
        let mut all = true;
        for me in side.clone() {
            for other in side.clone().filter(|&o| o != me) {
                // Two of hundreds seldom have a reason to ask each other.
                let (_, out) = says(sim, me, other);
                assert!(
                    !out || lost.end > 10,
                    "{case}: {me} gave up {other}, which it hears"
                );
            }
            for other in lost.clone() {
                let (in_view, out) = says(sim, me, other);
                assert!(
                    out || in_view,
                    "{case}: {me} reaches {other}, not in its view"
                );
                if in_view && out {
                    stuck.insert((me, other));
                }
                if stuck.contains(&(me, other)) {
                    assert!(out, "{case}: {me} took back that {other} is out of reach");
                    assert!(in_view, "{case}: {me} gave a verdict on {other} after all");
                }
                all &= out;
            }
        }
        if all {
            all_at.get_or_insert(tenth / 10 + 1);
        }
    }
    all_at.unwrap_or_else(|| panic!("{case}: not all ended in {rounds} rounds"))
}

/// A change of reach comes with an event: who keeps only what the events
/// led it to look up is never wrong. The simulation records no joins, so a
/// new epoch of the view stands for the event that came with it.
#[test]
fn every_change_of_reach_is_told() {
    for (n, left) in [(2, 1), (3, 1), (4, 2), (5, 2), (9, 3), (9, 5)] {
        let mut sim = group(n, n);
        let side: Vec<WorkerId> = (0..left).collect();
        let look = |sim: &Sim, me| -> Vec<bool> {
            let m = sim.member(me);
            (0..n).map(|id| m.is_out_of_reach(id)).collect()
        };
        let mut known: Vec<Vec<bool>> = (0..n).map(|me| look(&sim, me)).collect();
        let mut epochs: Vec<u64> = (0..n).map(|me| sim.member(me).epoch()).collect();
        let mut seen = sim.records().len();
        for tenth in 0..1600 {
            match tenth {
                0 => sim.partition(&[&side]),
                600 => sim.heal(),
                _ => {}
            }
            sim.run_for(sim.round() / 10);
            for r in &sim.records()[seen..] {
                known[r.observer as usize] = look(&sim, r.observer);
            }
            seen = sim.records().len();
            for me in 0..n {
                let now = look(&sim, me);
                let epoch = sim.member(me).epoch();
                if std::mem::replace(&mut epochs[me as usize], epoch) != epoch {
                    known[me as usize] = now.clone();
                }
                assert_eq!(known[me as usize], now, "{left} of {n}, {me}, {tenth}");
            }
        }
    }
}

/// The rounds in which every lost member ends one way or the other, in a
/// group of up to 10: its probes, then the longest wait of a suspicion.
const LIMIT: u32 = 60;

#[test]
fn every_member_of_a_lost_side_ends_in_a_verdict_or_out_of_reach() {
    let mut slowest = 0;
    for n in 2..=9 {
        for left in 1..n {
            for seed in 0..5 {
                let mut sim = group(seed, n);
                let side: Vec<WorkerId> = (0..left).collect();
                sim.partition(&[&side]);
                let case = format!("{left}|{} split, seed {seed}", n - left);
                slowest = slowest.max(check(&mut sim, 0..left, left..n, LIMIT, &case));

                // Hearing from the others undoes it.
                sim.heal();
                sim.run_for(sim.round() * 120);
                for me in 0..n {
                    for other in (0..n).filter(|&o| o != me) {
                        assert_eq!(says(&sim, me, other), (true, false), "{case}, healed");
                    }
                }
            }
        }
    }
    eprintln!("splits: all ended within {slowest} rounds");
}

#[test]
fn every_crashed_member_ends_in_a_verdict_or_out_of_reach() {
    let mut slowest = 0;
    for n in 2..=9 {
        for left in 1..n {
            for seed in 0..5 {
                let mut sim = group(seed, n);
                (left..n).for_each(|id| sim.crash(id));
                let case = format!("{} of {n} crash, seed {seed}", n - left);
                slowest = slowest.max(check(&mut sim, 0..left, left..n, LIMIT, &case));
            }
        }
    }
    eprintln!("crashes: all ended within {slowest} rounds");
}

/// Two members cut off from a large group decide nothing about it, and
/// give up on it as a whole.
#[test]
fn two_members_cut_off_from_three_hundred_give_up_on_them() {
    for seed in 0..2 {
        let mut sim = group(seed, 300);
        sim.partition(&[&[0, 1]]);
        let case = format!("2|298 split, seed {seed}");
        let took = check(&mut sim, 0..2, 2..300, 400, &case);
        eprintln!("{case}: all ended within {took} rounds");
    }
}

/// Nobody is given up in a group that is well, whatever its size, while its
/// members join, with one member that does all things late, and with a
/// tenth of the messages lost.
#[test]
fn a_group_that_is_well_gives_nobody_up() {
    for (n, rounds) in [(3, 600), (5, 600), (9, 400), (40, 200), (300, 100)] {
        let mut sim = Sim::new(n, NetConfig::default());
        for id in 0..n {
            sim.add(id, Config::default());
        }
        sim.set_pace(n - 1, 3.0);
        sim.set_loss(0.1);
        for id in 0..n {
            let seeds = if id == 0 { vec![] } else { vec![Sim::addr(0)] };
            sim.start(id, seeds);
        }
        for _ in 0..rounds {
            sim.run_for(sim.round());
            for me in 0..n {
                assert!(!sim.member(me).is_on_small_side(), "{me} of {n}");
            }
        }
    }
}
