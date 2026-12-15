//! Whole clusters on the deterministic simulated network.
//!
//! Each test runs several seeds. Times are virtual; one protocol period is
//! the default 1 s.

use noxerve_membership::sim::{NetConfig, Sim};
use noxerve_membership::{Config, Event, Status};
use noxerve_placement::WorkerId;
use std::time::Duration;

const N: u64 = 50;
const SEEDS: [u64; 4] = [1, 2, 3, 4];

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

fn period() -> Duration {
    Config::default().probe_interval
}

/// Starts `n` workers. Worker 0 starts the cluster; every other one joins
/// through a random worker that is already running, one every 100 ms.
/// Returns how long the views took to converge after the last join.
fn grow(seed: u64, n: u64, loss: f64) -> (Sim, Duration) {
    let mut sim = Sim::new(
        seed,
        NetConfig {
            loss,
            ..NetConfig::default()
        },
    );
    for id in 0..n {
        sim.add(id, Config::default());
    }
    sim.start(0, vec![]);
    let mut pick = noxerve_membership::Rng::new(seed);
    for id in 1..n {
        sim.run_for(secs(0.1));
        let contact = pick.below(id);
        sim.start(id, vec![Sim::addr(contact)]);
    }
    let took = sim
        .run_until_true(secs(120.0), secs(0.1), Sim::converged)
        .unwrap_or_else(|| panic!("seed {seed}: no convergence within 120 s"));
    (sim, took)
}

#[test]
fn fifty_members_converge_from_joins_through_random_members() {
    for seed in SEEDS {
        let (sim, took) = grow(seed, N, 0.0);
        eprintln!("seed {seed}: converged {took:?} after the last join");
        assert!(took <= secs(20.0), "seed {seed}: took {took:?}");
        assert_eq!(sim.stats().false_deaths, 0);
        // Every view is the same placement input.
        let view = sim.member(0).view();
        for id in 1..N {
            assert_eq!(sim.member(id).view().members(), view.members());
        }
    }
}

/// The detection bound the tests hold the protocol to: two periods to the
/// first failed probe, the shortest suspicion timeout (a crashed member is
/// soon confirmed by many), then `4 × ceil(log10 n)` periods for the
/// verdict to reach everyone.
fn detection_bound(n: usize) -> Duration {
    let spread = 4 * (n as f64).log10().ceil() as u32;
    Config::default().suspicion_timeout(n) + period() * (2 + spread)
}

#[test]
fn a_crashed_member_is_detected_by_all_within_the_bound() {
    for seed in SEEDS {
        let (mut sim, _) = grow(seed, N, 0.0);
        let victim: WorkerId = seed * 7 % N;
        let epochs: Vec<u64> = (0..N).map(|id| sim.member(id).epoch()).collect();
        sim.crash(victim);
        let bound = detection_bound(N as usize);
        let took = sim
            .run_until_true(bound, secs(0.1), |s| s.all_dropped(victim))
            .unwrap_or_else(|| panic!("seed {seed}: not detected within {bound:?}"));
        eprintln!("seed {seed}: crash detected by all in {took:?} (bound {bound:?})");
        for id in (0..N).filter(|&id| id != victim) {
            let m = sim.member(id);
            assert_eq!(m.status(victim), Some(Status::Dead));
            assert!(m.epoch() > epochs[id as usize], "epoch moves on");
        }
        assert_eq!(sim.stats().false_deaths, 0);
        assert!(sim.converged());
    }
}

#[test]
fn no_false_deaths_at_ten_percent_loss() {
    for seed in SEEDS {
        let (mut sim, took) = grow(seed, N, 0.10);
        let before = sim.stats().clone();
        sim.run_for(period() * 300);
        let after = sim.stats();
        eprintln!(
            "seed {seed}: converged in {took:?}; in 300 periods: {} false suspicions, {} false deaths",
            after.false_suspicions - before.false_suspicions,
            after.false_deaths - before.false_deaths
        );
        assert_eq!(after.false_deaths, 0, "seed {seed}");
        assert!(
            after.false_suspicions > before.false_suspicions,
            "seed {seed}: loss should cause some suspicions, or this test tests nothing"
        );
        assert!(sim.converged());
    }
}

#[test]
fn a_suspicion_is_refuted() {
    for seed in SEEDS {
        let (mut sim, _) = grow(seed, N, 0.0);
        let x: WorkerId = 1 + seed % (N - 1);
        // Cut x off until someone suspects it (a few periods), then
        // reconnect it, well before the suspicion can time out.
        sim.isolate(x, true);
        sim.run_until_true(period() * 10, secs(0.1), |s| {
            s.records().iter().any(|r| r.event == Event::Suspected(x))
        })
        .expect("x is probed within 10 periods");
        sim.isolate(x, false);
        sim.run_for(period() * 20);
        let suspected = sim
            .records()
            .iter()
            .filter(|r| r.event == Event::Suspected(x))
            .count();
        let refuted = sim
            .records()
            .iter()
            .any(|r| r.observer == x && matches!(r.event, Event::Refuted { .. }));
        let recovered = sim
            .records()
            .iter()
            .filter(|r| r.event == Event::Recovered(x))
            .count();
        eprintln!("seed {seed}: {suspected} suspected {x}, {recovered} saw it recover");
        assert!(suspected > 0, "seed {seed}: nobody suspected {x}");
        assert!(refuted, "seed {seed}: {x} did not refute");
        assert!(recovered > 0);
        assert!(sim.member(x).incarnation() > 0);
        assert_eq!(sim.stats().false_deaths, 0);
        assert!(sim.converged());
        for id in 0..N {
            assert_eq!(sim.member(id).status(x), Some(Status::Alive));
        }
    }
}

#[test]
fn a_graceful_leave_is_seen_by_all_without_a_death() {
    for seed in SEEDS {
        let (mut sim, _) = grow(seed, N, 0.0);
        let x: WorkerId = seed * 11 % N;
        sim.leave(x);
        let took = sim
            .run_until_true(period() * 10, secs(0.1), |s| s.all_dropped(x))
            .unwrap_or_else(|| panic!("seed {seed}: the leave did not spread"));
        eprintln!("seed {seed}: leave seen by all in {took:?}");
        for id in (0..N).filter(|&id| id != x) {
            assert_eq!(sim.member(id).status(x), Some(Status::Left));
        }
        assert!(!sim.records().iter().any(|r| r.event == Event::Died(x)));
        assert!(sim.converged());
    }
}

/// Messages each member sends per period, in a converged cluster of `n`.
fn load(seed: u64, n: u64) -> (f64, f64) {
    let (mut sim, _) = grow(seed, n, 0.0);
    let before: Vec<u64> = (0..n).map(|id| sim.sent_by(id)).collect();
    let periods = 200;
    sim.run_for(period() * periods);
    let sent: Vec<f64> = (0..n)
        .map(|id| (sim.sent_by(id) - before[id as usize]) as f64 / periods as f64)
        .collect();
    let mean = sent.iter().sum::<f64>() / n as f64;
    let max = sent.iter().copied().fold(0.0, f64::max);
    (mean, max)
}

#[test]
fn message_load_per_member_and_period_is_constant() {
    let mut means = Vec::new();
    for n in [10, 50, 150] {
        let (mean, max) = load(5, n);
        eprintln!("{n} members: {mean:.2} messages per member per period, busiest {max:.2}");
        // One ping and, on average, one ack; the full-list exchange adds a
        // little.
        assert!(mean <= 2.5, "{n} members: mean {mean}");
        assert!(max <= 6.0, "{n} members: busiest {max}");
        means.push(mean);
    }
    let spread =
        means.iter().copied().fold(0.0, f64::max) / means.iter().copied().fold(f64::MAX, f64::min);
    assert!(spread < 1.2, "load grows with the cluster: {means:?}");
}

#[test]
fn a_run_is_repeatable() {
    let (a, ta) = grow(9, 20, 0.05);
    let (b, tb) = grow(9, 20, 0.05);
    assert_eq!(ta, tb);
    assert_eq!(a.stats(), b.stats());
}
