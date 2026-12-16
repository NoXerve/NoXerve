//! Whole clusters on the deterministic simulated network.
//!
//! Each test runs several seeds. Times are virtual; one protocol period is
//! the default 1 s.

use noxerve_membership::sim::{NetConfig, Sim, Slowness};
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

// Heterogeneous nodes and networks. Each scenario runs with the defaults
// (local health awareness, site awareness, learned timeouts) and with
// `Config::uniform()`, which turns all three off.

const SITES: [&str; 3] = ["a", "b", "c"];

/// Grows a cluster of `n` like `grow`, on network `net`, with every member
/// in one of `sites` (round robin by ID; none if empty), then sets `loss`.
fn grow_with(seed: u64, n: u64, net: NetConfig, config: &Config, sites: &[&str], loss: f64) -> Sim {
    let mut sim = Sim::new(seed, net);
    for id in 0..n {
        if sites.is_empty() {
            sim.add(id, config.clone());
        } else {
            sim.add_in_site(id, config.clone(), sites[id as usize % sites.len()]);
        }
    }
    sim.start(0, vec![]);
    let mut pick = noxerve_membership::Rng::new(seed);
    for id in 1..n {
        sim.run_for(secs(0.1));
        sim.start(id, vec![Sim::addr(pick.below(id))]);
    }
    sim.run_until_true(secs(120.0), secs(0.1), Sim::converged)
        .unwrap_or_else(|| panic!("seed {seed}: no convergence within 120 s"));
    sim.set_loss(loss);
    sim
}

/// Three sites: 1 ms inside a site, 80 to 150 ms between sites.
fn three_sites() -> NetConfig {
    NetConfig {
        latency_min: secs(0.001),
        latency_max: secs(0.001),
        site_latency_min: secs(0.080),
        site_latency_max: secs(0.150),
        ..NetConfig::default()
    }
}

/// Every eighth member is slow: 5 to 10 times the handling time, with a
/// stall of 0.5 to 2.5 s about every 10 s.
fn slow_down_some(sim: &mut Sim, n: u64, seed: u64) -> Vec<WorkerId> {
    let mut rng = noxerve_membership::Rng::new(seed ^ 0x51);
    let slow: Vec<WorkerId> = (0..n).filter(|id| id % 8 == 3).collect();
    for &id in &slow {
        sim.slow_down(
            id,
            Slowness {
                factor: 5.0 + 5.0 * rng.unit(),
                stall_every: secs(10.0),
                stall_min: secs(0.5),
                stall_max: secs(2.5),
            },
        );
    }
    slow
}

/// What a steady run of `periods` periods produced.
#[derive(Debug, Default)]
struct Steady {
    false_suspicions_of_healthy: u64,
    false_suspicions_of_slow: u64,
    false_deaths: u64,
    messages_per_member_period: f64,
    cross_site_share: f64,
}

fn steady(sim: &mut Sim, periods: u32) -> Steady {
    let before = sim.stats().clone();
    sim.run_for(period() * periods);
    let after = sim.stats();
    let messages = after.messages - before.messages;
    let n = sim.running().len() as f64;
    let suspicions = after.false_suspicions - before.false_suspicions;
    let of_slow = after.false_suspicions_of_slow - before.false_suspicions_of_slow;
    Steady {
        false_suspicions_of_healthy: suspicions - of_slow,
        false_suspicions_of_slow: of_slow,
        false_deaths: after.false_deaths - before.false_deaths,
        messages_per_member_period: messages as f64 / n / periods as f64,
        cross_site_share: (after.cross_site_messages - before.cross_site_messages) as f64
            / messages as f64,
    }
}

/// Crashes `victim` and returns how long until every running member of its
/// site, and every running member of the other sites, dropped it.
fn detect(sim: &mut Sim, victim: WorkerId, limit: Duration) -> Option<(Duration, Duration)> {
    let t0 = sim.now();
    sim.crash(victim);
    sim.run_until_true(limit, secs(0.1), |s| s.all_dropped(victim))?;
    Some(sim.drop_times(victim, t0))
}

/// The share of probes that cross sites, by default.
fn share() -> f64 {
    Config::default().cross_site_share
}

/// A crash in one site: the bound above, plus `ceil(1 / share)` periods
/// for the verdict to cross to the other sites (each member of the site
/// sends that share of its probes, which carry gossip, to other sites).
fn site_detection_bound(n: usize) -> Duration {
    detection_bound(n) + period() * (1.0 / share()).ceil() as u32
}

/// A whole site of `l` members fails. Each of them is probed from outside
/// about `share` times per period, so all of them are probed at least once
/// within `(ln l + 5) / share` periods with probability above 99%; then the
/// single-crash bound applies.
fn site_failure_bound(n: usize, l: usize) -> Duration {
    period().mul_f64(((l as f64).ln() + 5.0) / share()) + detection_bound(n)
}

#[test]
fn slow_members_do_not_accuse_healthy_ones() {
    let n = 48;
    let (mut with, mut without) = (0, 0);
    for seed in SEEDS {
        for (lha, config) in [(true, Config::default()), (false, Config::uniform())] {
            let net = NetConfig {
                handling: secs(0.0002),
                ..NetConfig::default()
            };
            let mut sim = grow_with(seed, n, net, &config, &[], 0.0);
            slow_down_some(&mut sim, n, seed);
            let s = steady(&mut sim, 300);
            let victim = seed * 7 % n;
            let bound = detection_bound(n as usize);
            let (took, _) = detect(&mut sim, victim, bound)
                .unwrap_or_else(|| panic!("seed {seed}: crash not detected within {bound:?}"));
            eprintln!(
                "seed {seed}, local health {}: {} false suspicions of healthy members, {} of slow ones, {} false deaths, {:.2} messages per member per period; crash detected in {took:?}",
                if lha { "on" } else { "off" },
                s.false_suspicions_of_healthy,
                s.false_suspicions_of_slow,
                s.false_deaths,
                s.messages_per_member_period
            );
            if lha {
                with += s.false_suspicions_of_healthy;
                assert_eq!(s.false_deaths, 0, "seed {seed}");
            } else {
                without += s.false_suspicions_of_healthy;
            }
        }
    }
    assert!(
        without >= 40,
        "slow members should accuse healthy ones without LHA"
    );
    assert!(with * 10 <= without, "{with} with LHA, {without} without");
}

#[test]
fn three_sites_probe_mostly_inside_and_detect_within_the_bound() {
    let n = 51;
    for seed in SEEDS {
        for (aware, config) in [(true, Config::default()), (false, Config::uniform())] {
            let mut sim = grow_with(seed, n, three_sites(), &config, &SITES, 0.02);
            let s = steady(&mut sim, 300);
            let bound = site_detection_bound(n as usize);
            let (inside, across) = detect(&mut sim, seed * 7 % n, bound)
                .unwrap_or_else(|| panic!("seed {seed}: crash not detected within {bound:?}"));
            eprintln!(
                "seed {seed}, site awareness {}: {:.0}% of messages cross sites, {} false suspicions, {} false deaths, {:.2} messages per member per period; crash detected inside its site in {inside:?}, across sites in {across:?}",
                if aware { "on" } else { "off" },
                s.cross_site_share * 100.0,
                s.false_suspicions_of_healthy,
                s.false_deaths,
                s.messages_per_member_period
            );
            assert_eq!(s.false_deaths, 0, "seed {seed}");
            assert!(s.messages_per_member_period <= 3.0);
            if aware {
                assert!(
                    s.cross_site_share <= 0.3,
                    "seed {seed}: {}",
                    s.cross_site_share
                );
                assert!(s.false_suspicions_of_healthy <= 3, "seed {seed}");
                // Member 0 is in site a: it learned a short timeout there
                // and a longer one for site b.
                let m = sim.member(0);
                let c = Config::default();
                assert_eq!(m.probe_timeout_for(Some("a")), c.probe_timeout_min);
                let far = m.probe_timeout_for(Some("b"));
                assert!(far > secs(0.16) && far <= c.probe_timeout_max, "{far:?}");
            }
        }
    }
}

#[test]
fn a_whole_site_failure_is_detected_within_the_bound() {
    let n = 51;
    let site_b: Vec<WorkerId> = (0..n).filter(|id| id % 3 == 1).collect();
    let bound = site_failure_bound(n as usize, site_b.len());
    for seed in SEEDS {
        for (aware, config) in [(true, Config::default()), (false, Config::uniform())] {
            let mut sim = grow_with(seed, n, three_sites(), &config, &SITES, 0.02);
            for &id in &site_b {
                sim.crash(id);
            }
            let took = sim
                .run_until_true(bound, secs(0.1), |s| {
                    site_b.iter().all(|&v| s.all_dropped(v))
                })
                .unwrap_or_else(|| panic!("seed {seed}: site b not dropped within {bound:?}"));
            eprintln!(
                "seed {seed}, site awareness {}: all of site b dropped by everyone in {took:?} (bound {bound:?})",
                if aware { "on" } else { "off" }
            );
            assert_eq!(sim.stats().false_deaths, 0, "seed {seed}");
            assert!(sim.converged());
        }
    }
}

#[test]
fn slow_members_on_three_lossy_sites() {
    let n = 51;
    let (mut with, mut without) = (0, 0);
    for seed in SEEDS {
        for (on, config) in [(true, Config::default()), (false, Config::uniform())] {
            let net = NetConfig {
                handling: secs(0.0002),
                ..three_sites()
            };
            let mut sim = grow_with(seed, n, net, &config, &SITES, 0.05);
            slow_down_some(&mut sim, n, seed);
            let s = steady(&mut sim, 300);
            let bound = site_detection_bound(n as usize);
            let (inside, across) = detect(&mut sim, seed * 7 % n, bound)
                .unwrap_or_else(|| panic!("seed {seed}: crash not detected within {bound:?}"));
            eprintln!(
                "seed {seed}, features {}: {} false suspicions of healthy members, {} of slow ones, {} false deaths, {:.2} messages per member per period, {:.0}% across sites; crash detected inside its site in {inside:?}, across sites in {across:?}",
                if on { "on" } else { "off" },
                s.false_suspicions_of_healthy,
                s.false_suspicions_of_slow,
                s.false_deaths,
                s.messages_per_member_period,
                s.cross_site_share * 100.0,
            );
            assert_eq!(s.false_deaths, 0, "seed {seed}");
            if on {
                with += s.false_suspicions_of_healthy;
            } else {
                without += s.false_suspicions_of_healthy;
            }
        }
    }
    assert!(
        with * 4 <= without,
        "{with} with the features, {without} without"
    );
}
