//! Members that join while another one is suspected: what they change about
//! its verdict, and what they must not.

use noxerve_membership::sim::{NetConfig, Sim};
use noxerve_membership::{Config, Event, Status};
use noxerve_placement::WorkerId;

const SEEDS: std::ops::Range<u64> = 0..10;

/// The member whose verdict the tests watch, and the one it suspects.
const ME: WorkerId = 0;
const SUSPECT: WorkerId = 1;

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

/// Worker `id` joins through `contact`.
fn join(sim: &mut Sim, id: WorkerId, contact: WorkerId) {
    sim.add(id, Config::default());
    sim.start(id, vec![Sim::addr(contact)]);
}

/// Runs until `ME` suspects [`SUSPECT`].
fn until_suspected(sim: &mut Sim) {
    let (limit, step) = (sim.round() * 30, sim.round() / 10);
    let suspected = |s: &Sim| s.member(ME).status(SUSPECT) == Some(Status::Suspect);
    sim.run_until_true(limit, step, suspected)
        .expect("a suspicion");
}

/// Every member of a group of `n` but `ME` and the suspect leaves, one
/// every half round, each after its replacement joined through `ME`.
fn replace_the_others(sim: &mut Sim, n: u64) {
    for id in 2..n {
        join(sim, n + id, ME);
        sim.run_for(sim.round() / 4);
        sim.leave(id);
        sim.run_for(sim.round() / 4);
    }
}

/// Whether a member declared `subject` dead.
fn buried(sim: &Sim, by: Option<WorkerId>, subject: WorkerId) -> bool {
    sim.records()
        .iter()
        .any(|r| r.event == Event::Died(subject, None) && by.is_none_or(|by| by == r.observer))
}

/// The bound of a crash in `n` workers (protocol.md, section 9.2), and one
/// probe more: a round for the ack, up to three for the nacks.
fn bound(n: u64) -> f64 {
    let wait = Config::default().suspicion_rounds(n as usize) as f64;
    4.0 + wait + 4.0 * (n as f64).log10().ceil() + 4.0
}

#[test]
fn workers_that_join_during_a_suspicion_cost_one_probe_at_most() {
    for (n, newcomers) in [(3, 1), (3, 10), (5, 1), (30, 30)] {
        let mut slowest = 0.0_f64;
        for seed in SEEDS {
            let mut sim = group(seed, n);
            let since = sim.now();
            sim.crash(SUSPECT);
            until_suspected(&mut sim);
            for id in n..n + newcomers {
                join(&mut sim, id, [ME, 2][id as usize % 2]);
            }
            let dropped = |s: &Sim| {
                (0..n)
                    .filter(|&id| id != SUSPECT)
                    .all(|id| s.member(id).status(SUSPECT) == Some(Status::Dead))
            };
            let (limit, step) = (sim.round() * 60, sim.round() / 10);
            sim.run_until_true(limit, step, dropped)
                .unwrap_or_else(|| panic!("{newcomers} join {n}, seed {seed}: no verdict"));
            slowest = slowest.max(sim.rounds(sim.now() - since));
            assert_eq!(sim.stats().false_deaths, 0);
        }
        eprintln!("{newcomers} join {n}: dropped by all within {slowest:.1} rounds");
        assert!(
            slowest <= bound(n),
            "{newcomers} join {n}: {slowest} rounds"
        );
    }
}

#[test]
fn a_rolling_replacement_does_not_keep_a_dead_suspect() {
    for n in [3, 4, 5, 7, 12] {
        let mut slowest = 0.0_f64;
        for seed in SEEDS {
            let mut sim = group(seed, n);
            let since = sim.now();
            sim.crash(SUSPECT);
            until_suspected(&mut sim);
            replace_the_others(&mut sim, n);
            let (limit, step) = (sim.round() * 60, sim.round() / 10);
            sim.run_until_true(limit, step, |s| s.all_dropped(SUSPECT))
                .unwrap_or_else(|| panic!("{n} members, seed {seed}: no verdict"));
            slowest = slowest.max(sim.rounds(sim.now() - since));
            // The last of the first members goes as well.
            sim.leave(ME);
            sim.run_until_true(limit, step, Sim::converged)
                .expect("the newcomers agree");
            assert_eq!(sim.stats().false_deaths, 0, "{n} members, seed {seed}");
        }
        eprintln!("{n} members, the others replaced: dropped by all within {slowest:.1} rounds");
        assert!(
            slowest <= bound(n) + n as f64 / 2.0,
            "{n}: {slowest} rounds"
        );
    }
}

#[test]
fn a_rolling_replacement_does_not_bury_a_suspect_whose_path_is_cut() {
    for n in [3, 4, 5, 7, 12] {
        for seed in SEEDS {
            let mut sim = group(seed, n);
            // Nobody hears the suspect until it is suspected; from then on,
            // only `ME` does not.
            sim.isolate(SUSPECT, true);
            until_suspected(&mut sim);
            sim.cut(ME, SUSPECT);
            sim.isolate(SUSPECT, false);
            replace_the_others(&mut sim, n);
            sim.run_for(sim.round() * 100);
            assert!(!buried(&sim, None, SUSPECT), "{n} members, seed {seed}");
            assert!(sim.converged(), "{n} members, seed {seed}");
        }
    }
}

#[test]
fn a_worker_cut_off_that_lets_newcomers_in_buries_nobody() {
    // One newcomer, or as many as leave it short of a majority of the view
    // that they join.
    for (n, newcomers) in [(3, 1), (4, 1), (5, 1), (5, 2), (7, 1), (7, 2), (12, 2)] {
        for seed in SEEDS {
            let mut sim = group(seed, n);
            sim.isolate(SUSPECT, true);
            until_suspected(&mut sim);
            sim.isolate(SUSPECT, false);
            let side: Vec<WorkerId> = [ME].into_iter().chain(n..n + newcomers).collect();
            for id in n..n + newcomers {
                sim.add(id, Config::default());
            }
            sim.partition(&[&side]);
            for id in n..n + newcomers {
                sim.start(id, vec![Sim::addr(ME)]);
            }
            sim.run_for(sim.round() * 150);
            for &id in &side {
                for other in 1..n {
                    assert!(
                        !buried(&sim, Some(id), other),
                        "{n} members, {newcomers} newcomers, seed {seed}: {id} buried {other}"
                    );
                }
            }
        }
    }
}
