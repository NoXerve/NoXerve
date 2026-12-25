//! When a member says that it is cut off: once its own probes go
//! unanswered, and not because it hears little from the few that are left.

use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Event, Status};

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

/// Of a group of three, one crashed and the only other left stalls now and
/// then, with some loss. Until the crashed one is declared dead it is
/// suspected, so a probe of the stalled one has no helper to ask: one such
/// direct probe without an answer is no evidence of being cut off.
#[test]
fn a_member_whose_only_peer_left_stalls_is_not_degraded() {
    let mut spells = Vec::new();
    for seed in 0..40 {
        let mut sim = group(seed, 3);
        sim.set_loss(0.05);
        let round = sim.round();
        sim.slow_down(
            2,
            Slowness {
                factor: 7.0,
                stall_every: round * 10,
                stall_min: round / 2,
                stall_max: round * 5 / 2,
            },
        );
        sim.run_for(round * 20);
        sim.crash(1);
        for k in 0..60 {
            sim.run_for(round);
            if let Some(id) = [0, 2].into_iter().find(|&id| sim.member(id).is_degraded()) {
                spells.push(format!(
                    "seed {seed}: {id} degraded {k} rounds after the crash"
                ));
            }
        }
    }
    assert!(spells.is_empty(), "{}", spells.join("\n"));
}

#[test]
fn a_member_cut_off_is_degraded_after_its_first_unanswered_probes() {
    for (n, bound) in [(2, 5.0), (3, 5.0), (5, 5.0), (30, 5.0), (100, 5.0)] {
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
                        .any(|r| r.observer == 0 && matches!(r.event, Event::Suspected(_, _))),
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

/// When member 0 of a converged group of `n`, with a local health score of
/// `health` for a while, is cut off: the rounds until another member first
/// declares it dead, and until it is degraded (looked for until 30 rounds
/// after that verdict).
fn convicted_and_degraded(seed: u64, n: u64, health: u32) -> (f64, f64) {
    let mut sim = group(seed, n);
    // Long enough for its probes to run at the pace of that score.
    for _ in 0..2 * (1 + health) {
        sim.set_health(0, health);
        sim.run_for(sim.round());
    }
    sim.set_health(0, health);
    assert_eq!(sim.member(0).local_health(), health);
    sim.isolate(0, true);
    let (from, start) = (sim.records().len(), sim.now());
    let step = sim.round() / 10;
    let mut degraded = None;
    let mut look = |s: &Sim| {
        if degraded.is_none() && s.member(0).is_degraded() {
            degraded = Some(s.rounds(s.now() - start));
        }
    };
    let convicted = sim
        .run_until_true(sim.round() * 60, step, |s| {
            look(s);
            s.records()[from..]
                .iter()
                .any(|r| r.observer != 0 && r.event == Event::Died(0, None))
        })
        .unwrap_or_else(|| panic!("{n} members, seed {seed}: never declared dead"));
    sim.run_until_true(sim.round() * 30, step, |s| {
        look(s);
        s.member(0).is_degraded()
    });
    (sim.rounds(convicted), degraded.unwrap_or(f64::INFINITY))
}

/// A member cut off knows it no later than the others can declare it dead:
/// it is degraded once it holds the evidence against itself that the
/// others need to suspect it, and their verdict waits longer than that.
/// However unwell it was, by its local health score: the others' verdict
/// does not wait for that score, and neither does the evidence.
#[test]
fn a_member_cut_off_is_degraded_before_the_others_declare_it_dead() {
    let most = Config::default().awareness_max - 1;
    let mut late = Vec::new();
    for health in 0..=most {
        for n in [2, 3, 4, 5, 6, 7, 9, 16, 30] {
            for seed in 0..10 {
                let (convicted, degraded) = convicted_and_degraded(seed, n, health);
                if degraded > convicted {
                    late.push(format!(
                        "{n} members, health {health}, seed {seed}: declared dead after {convicted:.1} rounds, degraded after {degraded:.1}"
                    ));
                }
            }
        }
    }
    assert!(late.is_empty(), "{}", late.join("\n"));
}

/// When the cut comes in a group of three that lost a member.
#[derive(Clone, Copy, Debug)]
enum AfterTheCrash {
    /// At once: the crashed member is in both views, not yet suspected.
    AtOnce,
    /// Three rounds later: it is suspected, not yet declared dead.
    Suspected,
    /// Once both survivors declared it dead: a view of two.
    Dropped,
}

/// Member 1 of a converged group of three crashes, and members 0 and 2,
/// both with a local health score of `health`, are then cut apart. For
/// each survivor: the rounds from the cut until the other declares it dead
/// and until it is degraded, `None` for neither within 60 rounds.
fn survivors_cut_apart(
    seed: u64,
    health: u32,
    when: AfterTheCrash,
) -> Vec<(u64, Option<f64>, Option<f64>)> {
    let mut sim = group(seed, 3);
    for _ in 0..2 * (1 + health) {
        sim.set_health(0, health);
        sim.set_health(2, health);
        sim.run_for(sim.round());
    }
    sim.crash(1);
    match when {
        AfterTheCrash::AtOnce => {}
        AfterTheCrash::Suspected => sim.run_for(sim.round() * 3),
        AfterTheCrash::Dropped => {
            sim.run_until_true(sim.round() * 60, sim.round() / 10, |s| {
                [0, 2]
                    .iter()
                    .all(|&id| !s.member(id).status(1).is_some_and(Status::in_view))
            })
            .unwrap_or_else(|| panic!("seed {seed}: the crashed member is never dropped"));
        }
    }
    for id in [0, 2] {
        sim.set_health(id, health);
    }
    sim.isolate(0, true);
    let (from, start) = (sim.records().len(), sim.now());
    let step = sim.round() / 10;
    let mut degraded = [None, None];
    let mut convicted = [None, None];
    for _ in 0..600 {
        sim.run_for(step);
        let at = sim.rounds(sim.now() - start);
        for (k, id) in [0, 2].into_iter().enumerate() {
            if degraded[k].is_none() && sim.member(id).is_degraded() {
                degraded[k] = Some(at);
            }
            let other = 2 - id;
            if convicted[k].is_none()
                && sim.records()[from..]
                    .iter()
                    .any(|r| r.observer == other && r.event == Event::Died(id, None))
            {
                convicted[k] = Some(at);
            }
        }
    }
    vec![
        (0, convicted[0], degraded[0]),
        (2, convicted[1], degraded[1]),
    ]
}

/// The other side of the rule: of three members one crashed, and the two
/// left are cut apart, whether the crashed one is still in their views or
/// already declared dead. Each is degraded no later than the other declares
/// it dead, whatever its local health score.
#[test]
fn survivors_of_a_crash_cut_apart_are_degraded_before_either_declares_the_other_dead() {
    let most = Config::default().awareness_max - 1;
    let mut late = Vec::new();
    for health in 0..=most {
        for when in [
            AfterTheCrash::AtOnce,
            AfterTheCrash::Suspected,
            AfterTheCrash::Dropped,
        ] {
            for seed in 0..10 {
                for (id, convicted, degraded) in survivors_cut_apart(seed, health, when) {
                    if let Some(convicted) = convicted
                        && degraded.is_none_or(|d| d > convicted)
                    {
                        late.push(format!(
                            "{when:?}, health {health}, seed {seed}: {id} declared dead after {convicted:.1} rounds, degraded after {degraded:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(late.is_empty(), "{}", late.join("\n"));
}
