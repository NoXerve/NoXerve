//! When a member says that it is cut off: once its own probes go
//! unanswered, and not because it hears little from the few that are left.

use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Event};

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

/// The member-rounds that the `alive` members of a group of `n` spend
/// degraded in the `span` rounds after all others crashed at once, summed
/// over ten seeds, and the longest spell.
fn degraded(n: u64, alive: u64, span: u32) -> (u64, u64) {
    let (mut sum, mut longest) = (0, 0);
    for seed in 0..10 {
        let mut sim = group(seed, n);
        for id in alive..n {
            sim.crash(id);
        }
        let mut spell = vec![0; alive as usize];
        for _ in 0..span {
            sim.run_for(sim.round());
            for id in 0..alive {
                let spell = &mut spell[id as usize];
                *spell = if sim.member(id).is_degraded() {
                    *spell + 1
                } else {
                    0
                };
                sum += u64::from(*spell > 0);
                longest = longest.max(*spell);
            }
        }
    }
    eprintln!(
        "{alive} of {n} alive: degraded in {sum} of {} member-rounds, at most {longest} in a row",
        alive * u64::from(span) * 10
    );
    (sum, longest)
}

#[test]
fn a_member_with_live_peers_is_not_degraded() {
    for (n, alive, span) in [
        (3, 2, 300),
        (4, 2, 300),
        (5, 2, 300),
        (5, 3, 300),
        (6, 3, 300),
        (7, 3, 300),
        (9, 4, 300),
        (30, 5, 100),
        (30, 15, 100),
        (100, 50, 100),
    ] {
        let (sum, _) = degraded(n, alive, span);
        assert_eq!(sum, 0, "{alive} of {n} alive");
    }
    // With nine of ten gone, a few find nobody that answers, for a while.
    let (sum, _) = degraded(100, 10, 100);
    assert!(sum <= 100, "{sum} of 10000 member-rounds");
}

#[test]
fn a_member_with_loss_or_slow_peers_is_not_degraded() {
    for (n, loss, slow) in [
        (3, 0.1, false),
        (30, 0.1, false),
        (3, 0.05, true),
        (30, 0.05, true),
    ] {
        for seed in 0..5 {
            let mut sim = group(seed, n);
            sim.set_loss(loss);
            let round = sim.round();
            for id in (0..n).filter(|id| slow && id % 8 == 2) {
                sim.slow_down(
                    id,
                    Slowness {
                        factor: 8.0,
                        stall_every: round * 10,
                        stall_min: round / 2,
                        stall_max: round * 5 / 2,
                    },
                );
            }
            for _ in 0..300 {
                sim.run_for(round);
                let cut_off = (0..n).find(|&id| sim.member(id).is_degraded());
                assert_eq!(cut_off, None, "{n} members, loss {loss}, seed {seed}");
            }
        }
    }
}

#[test]
fn a_member_cut_off_is_degraded_after_its_first_unanswered_probes() {
    for (n, bound) in [(2, 5.0), (3, 16.0), (5, 8.0), (30, 8.0), (100, 8.0)] {
        let mut slowest = 0.0_f64;
        for seed in 0..10 {
            let mut sim = group(seed, n);
            sim.isolate(0, true);
            let limit = sim.round() * 60;
            let step = sim.round() / 10;
            let took = sim
                .run_until_true(limit, step, |s| s.member(0).is_degraded())
                .unwrap_or_else(|| panic!("{n} members, seed {seed}: never degraded"));
            slowest = slowest.max(sim.rounds(took));
            // It stays so, accuses nobody, and is not degraded any more
            // once it hears the others.
            for _ in 0..30 {
                sim.run_for(sim.round());
                assert!(sim.member(0).is_degraded() || n == 2);
            }
            assert!(
                n == 2
                    || !sim
                        .records()
                        .iter()
                        .any(|r| r.observer == 0 && matches!(r.event, Event::Suspected(_))),
                "{n} members, seed {seed}"
            );
            sim.isolate(0, false);
            sim.run_until_true(limit, step, |s| !s.member(0).is_degraded() && s.converged())
                .unwrap_or_else(|| panic!("{n} members, seed {seed}: still degraded"));
        }
        eprintln!("{n} members: the one cut off is degraded within {slowest:.1} rounds");
        assert!(slowest <= bound, "{n} members: {slowest} rounds");
    }
}
