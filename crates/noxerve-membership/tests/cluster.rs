//! Whole clusters on the deterministic simulated network.
//!
//! Each test runs several seeds. Times are virtual, and only the simulated
//! drivers see them: each member runs one round of its loop per second of
//! virtual time unless a test changes its pace, so results read as rounds.

use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Event, Status};
use noxerve_placement::WorkerId;
use std::time::Duration;

const N: u64 = 50;
const SEEDS: [u64; 4] = [1, 2, 3, 4];

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

/// `n` rounds of the default pace.
fn rounds(n: f64) -> Duration {
    NetConfig::default().round.mul_f64(n)
}

fn in_rounds(d: Duration) -> f64 {
    d.as_secs_f64() / NetConfig::default().round.as_secs_f64()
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
        .run_until_true(rounds(120.0), secs(0.1), Sim::converged)
        .unwrap_or_else(|| panic!("seed {seed}: no convergence within 120 rounds"));
    (sim, took)
}

#[test]
fn fifty_members_converge_from_joins_through_random_members() {
    for seed in SEEDS {
        let (sim, took) = grow(seed, N, 0.0);
        let took = in_rounds(took);
        eprintln!("seed {seed}: converged {took:.1} rounds after the last join");
        assert!(took <= 20.0, "seed {seed}: took {took} rounds");
        assert_eq!(sim.stats().false_deaths, 0);
        // Every view is the same placement input.
        let view = sim.member(0).view();
        for id in 1..N {
            assert_eq!(sim.member(id).view().members(), view.members());
        }
    }
}

/// The detection bound the tests hold the protocol to, in rounds: four
/// rounds to the first missed probe (one for the direct phase, up to three
/// for the helpers' nacks), the progress a confirmed suspicion waits for
/// (a crashed member is soon confirmed by its observers), in rounds with
/// others' progress, then `4 × ceil(log10 n)` rounds for the
/// verdict to reach everyone.
fn detection_bound(n: usize) -> Duration {
    let spread = 4.0 * (n as f64).log10().ceil();
    let wait = Config::default().suspicion_rounds(n) as f64;
    rounds(4.0 + wait + spread)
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
        eprintln!(
            "seed {seed}: crash detected by all in {:.1} rounds (bound {:.1})",
            in_rounds(took),
            in_rounds(bound)
        );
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
        sim.run_for(rounds(300.0));
        let after = sim.stats();
        eprintln!(
            "seed {seed}: converged in {:.1} rounds; in 300 rounds: {} false suspicions, {} false deaths",
            in_rounds(took),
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
        // Cut x off until someone suspects it (a few rounds), then
        // reconnect it, well before a verdict.
        sim.isolate(x, true);
        sim.run_until_true(rounds(10.0), secs(0.1), |s| {
            s.records()
                .iter()
                .any(|r| r.event == Event::Suspected(x, None))
        })
        .expect("x is probed within 10 rounds");
        sim.isolate(x, false);
        sim.run_for(rounds(20.0));
        let suspected = sim
            .records()
            .iter()
            .filter(|r| r.event == Event::Suspected(x, None))
            .count();
        let refuted = sim
            .records()
            .iter()
            .any(|r| r.observer == x && matches!(r.event, Event::Refuted { .. }));
        let recovered = sim
            .records()
            .iter()
            .filter(|r| r.event == Event::Recovered(x, None))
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
            .run_until_true(rounds(10.0), secs(0.1), |s| s.all_dropped(x))
            .unwrap_or_else(|| panic!("seed {seed}: the leave did not spread"));
        eprintln!(
            "seed {seed}: leave seen by all in {:.1} rounds",
            in_rounds(took)
        );
        for id in (0..N).filter(|&id| id != x) {
            assert_eq!(sim.member(id).status(x), Some(Status::Left));
        }
        assert!(
            !sim.records()
                .iter()
                .any(|r| r.event == Event::Died(x, None))
        );
        assert!(sim.converged());
    }
}

/// Messages each member sends per round, in a converged cluster of `n`.
fn load(seed: u64, n: u64) -> (f64, f64) {
    let (mut sim, _) = grow(seed, n, 0.0);
    let before: Vec<u64> = (0..n).map(|id| sim.sent_by(id)).collect();
    let periods = 200;
    sim.run_for(rounds(periods as f64));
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
        eprintln!("{n} members: {mean:.2} messages per member per round, busiest {max:.2}");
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
// (local health awareness, cluster awareness, learned rounds) and with
// `Config::uniform()`, which turns all three off.

const SITES: [&str; 3] = ["a", "b", "c"];

/// Grows a cluster of `n` like `grow`, on network `net`, with every member
/// in one of `clusters` (round robin by ID; none if empty), then sets `loss`.
fn grow_with(
    seed: u64,
    n: u64,
    net: NetConfig,
    config: &Config,
    clusters: &[&str],
    loss: f64,
) -> Sim {
    let mut sim = Sim::new(seed, net);
    for id in 0..n {
        if clusters.is_empty() {
            sim.add(id, config.clone());
        } else {
            sim.add_in_cluster(id, config.clone(), clusters[id as usize % clusters.len()]);
        }
    }
    sim.start(0, vec![]);
    let mut pick = noxerve_membership::Rng::new(seed);
    for id in 1..n {
        sim.run_for(secs(0.1));
        sim.start(id, vec![Sim::addr(pick.below(id))]);
    }
    sim.run_until_true(rounds(120.0), secs(0.1), Sim::converged)
        .unwrap_or_else(|| panic!("seed {seed}: no convergence within 120 rounds"));
    sim.set_loss(loss);
    sim
}

/// Three clusters: 1 ms inside a cluster, 80 to 150 ms between clusters.
fn three_clusters() -> NetConfig {
    NetConfig {
        latency_min: secs(0.001),
        latency_max: secs(0.001),
        cluster_latency_min: secs(0.080),
        cluster_latency_max: secs(0.150),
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

/// What a steady run of `periods` rounds produced.
#[derive(Debug, Default)]
struct Steady {
    false_suspicions_of_healthy: u64,
    false_suspicions_of_slow: u64,
    false_deaths: u64,
    messages_per_member_period: f64,
    cross_cluster_share: f64,
}

fn steady(sim: &mut Sim, periods: u32) -> Steady {
    let before = sim.stats().clone();
    sim.run_for(rounds(f64::from(periods)));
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
        cross_cluster_share: (after.cross_cluster_messages - before.cross_cluster_messages) as f64
            / messages as f64,
    }
}

/// Crashes `victim` and returns how long until every running member of its
/// cluster, and every running member of the other clusters, dropped it.
fn detect(sim: &mut Sim, victim: WorkerId, limit: Duration) -> Option<(Duration, Duration)> {
    let t0 = sim.now();
    sim.crash(victim);
    sim.run_until_true(limit, secs(0.1), |s| s.all_dropped(victim))?;
    Some(sim.drop_times(victim, t0))
}

/// The share of probes that cross clusters, by default.
fn share() -> f64 {
    Config::default().cross_cluster_share
}

/// A crash in one cluster: the bound above, plus `ceil(1 / share)` rounds
/// for the verdict to cross to the other clusters (each member of the cluster
/// sends that share of its probes, which carry gossip, to other clusters).
fn cluster_detection_bound(n: usize) -> Duration {
    detection_bound(n) + rounds((1.0 / share()).ceil())
}

/// A whole cluster of `l` members fails. Each of them is probed from outside
/// about `share` times per round, so all of them are probed at least once
/// within `(ln l + 5) / share` rounds with probability above 99%; then the
/// single-crash bound applies.
fn cluster_failure_bound(n: usize, l: usize) -> Duration {
    rounds(((l as f64).ln() + 5.0) / share()) + detection_bound(n)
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
                "seed {seed}, local health {}: {} false suspicions of healthy members, {} of slow ones, {} false deaths, {:.2} messages per member per round; crash detected in {:.1} rounds",
                if lha { "on" } else { "off" },
                s.false_suspicions_of_healthy,
                s.false_suspicions_of_slow,
                s.false_deaths,
                s.messages_per_member_period,
                in_rounds(took),
            );
            assert_eq!(s.false_deaths, 0, "seed {seed}");
            if lha {
                with += s.false_suspicions_of_healthy;
            } else {
                without += s.false_suspicions_of_healthy;
            }
        }
    }
    // A slow member's probes miss nobody: it handles the acks that wait
    // in its queue before its next round, and its helpers' nacks rank the
    // target only against members that answered. Local health awareness
    // only slows its probing further.
    assert_eq!(with, 0, "with local health awareness");
    assert_eq!(without, 0, "without local health awareness");
}

#[test]
fn three_clusters_probe_mostly_inside_and_detect_within_the_bound() {
    let n = 51;
    for seed in SEEDS {
        for (aware, config) in [(true, Config::default()), (false, Config::uniform())] {
            let mut sim = grow_with(seed, n, three_clusters(), &config, &SITES, 0.02);
            let s = steady(&mut sim, 300);
            let bound = cluster_detection_bound(n as usize);
            let (inside, across) = detect(&mut sim, seed * 7 % n, bound)
                .unwrap_or_else(|| panic!("seed {seed}: crash not detected within {bound:?}"));
            eprintln!(
                "seed {seed}, cluster awareness {}: {:.0}% of messages cross clusters, {} false suspicions, {} false deaths, {:.2} messages per member per round; crash detected inside its site in {:.1} rounds, across clusters in {:.1} rounds",
                if aware { "on" } else { "off" },
                s.cross_cluster_share * 100.0,
                s.false_suspicions_of_healthy,
                s.false_deaths,
                s.messages_per_member_period,
                in_rounds(inside),
                in_rounds(across),
            );
            assert_eq!(s.false_deaths, 0, "seed {seed}");
            assert!(s.messages_per_member_period <= 3.0);
            if aware {
                assert!(
                    s.cross_cluster_share <= 0.3,
                    "seed {seed}: {}",
                    s.cross_cluster_share
                );
                assert!(s.false_suspicions_of_healthy <= 3, "seed {seed}");
                // Member 0 is in cluster a: acks from every cluster come back
                // within the round, so it waits one round for each.
                let m = sim.member(0);
                let health = m.local_health();
                assert_eq!(m.probe_rounds_for(Some("a")), 1 + health);
                assert_eq!(m.probe_rounds_for(Some("b")), 1 + health);
            }
        }
    }
}

#[test]
fn a_whole_cluster_failure_is_detected_within_the_bound() {
    let n = 51;
    let cluster_b: Vec<WorkerId> = (0..n).filter(|id| id % 3 == 1).collect();
    let bound = cluster_failure_bound(n as usize, cluster_b.len());
    for seed in SEEDS {
        for (aware, config) in [(true, Config::default()), (false, Config::uniform())] {
            let mut sim = grow_with(seed, n, three_clusters(), &config, &SITES, 0.02);
            for &id in &cluster_b {
                sim.crash(id);
            }
            let took = sim
                .run_until_true(bound, secs(0.1), |s| {
                    cluster_b.iter().all(|&v| s.all_dropped(v))
                })
                .unwrap_or_else(|| panic!("seed {seed}: cluster b not dropped within {bound:?}"));
            eprintln!(
                "seed {seed}, cluster awareness {}: all of cluster b dropped by everyone in {:.1} rounds (bound {:.1})",
                if aware { "on" } else { "off" },
                in_rounds(took),
                in_rounds(bound),
            );
            assert_eq!(sim.stats().false_deaths, 0, "seed {seed}");
            assert!(sim.converged());
        }
    }
}

#[test]
fn slow_members_on_three_lossy_clusters() {
    let n = 51;
    let (mut with, mut without) = (0, 0);
    for seed in SEEDS {
        for (on, config) in [(true, Config::default()), (false, Config::uniform())] {
            let net = NetConfig {
                handling: secs(0.0002),
                ..three_clusters()
            };
            let mut sim = grow_with(seed, n, net, &config, &SITES, 0.05);
            slow_down_some(&mut sim, n, seed);
            let s = steady(&mut sim, 300);
            let bound = cluster_detection_bound(n as usize);
            let (inside, across) = detect(&mut sim, seed * 7 % n, bound)
                .unwrap_or_else(|| panic!("seed {seed}: crash not detected within {bound:?}"));
            eprintln!(
                "seed {seed}, features {}: {} false suspicions of healthy members, {} of slow ones, {} false deaths, {:.2} messages per member per round, {:.0}% across clusters; crash detected inside its site in {:.1} rounds, across clusters in {:.1} rounds",
                if on { "on" } else { "off" },
                s.false_suspicions_of_healthy,
                s.false_suspicions_of_slow,
                s.false_deaths,
                s.messages_per_member_period,
                s.cross_cluster_share * 100.0,
                in_rounds(inside),
                in_rounds(across),
            );
            assert_eq!(s.false_deaths, 0, "seed {seed}");
            if on {
                with += s.false_suspicions_of_healthy;
            } else {
                without += s.false_suspicions_of_healthy;
            }
        }
    }
    // Healthy members are suspected only when loss takes an ack and the
    // helpers' pings or acks too: a handful per seed, with or without the
    // features.
    assert!(with <= 40, "{with} with the features");
    assert!(without <= 60, "{without} without");
}

// Pauses, isolation and slow loops. Each member's loop runs at its own
// pace; none of these may make a member accuse a healthy one.

/// Suspicions of members other than `except`, by anyone.
fn suspicions_of_others(sim: &Sim, except: WorkerId) -> usize {
    sim.records()
        .iter()
        .filter(|r| matches!(r.event, Event::Suspected(x, _) if x != except))
        .count()
}

#[test]
fn a_paused_member_accuses_nobody() {
    let n = 30;
    for seed in SEEDS {
        let (mut sim, _) = grow(seed, n, 0.0);
        sim.run_for(rounds(20.0));
        let p: WorkerId = seed * 5 % n;
        let before = sim.records().len();
        // Paused for 20 rounds: its probes, its helpers' nacks and the acks
        // to its probes all wait in its queue. It handles them before its
        // next round, so none of its probes misses.
        sim.pause(p, rounds(20.0));
        sim.run_for(rounds(40.0));
        let accused: Vec<_> = sim.records()[before..]
            .iter()
            .filter(|r| matches!(r.event, Event::Suspected(x, _) if x != p))
            .collect();
        eprintln!(
            "seed {seed}: {p} paused for 20 rounds; {} suspicions of others, {} of {p}",
            accused.len(),
            sim.records()[before..]
                .iter()
                .filter(|r| r.event == Event::Suspected(p, None))
                .count()
        );
        assert!(accused.is_empty(), "seed {seed}: {accused:?}");
        // The others suspected it while it was paused; it refuted on
        // waking, or rejoined after a verdict.
        assert!(sim.member(p).incarnation() > 0, "seed {seed}");
        sim.run_until_true(rounds(40.0), secs(0.1), Sim::converged)
            .unwrap_or_else(|| panic!("seed {seed}: no convergence after the pause"));
    }
}

#[test]
fn an_isolated_member_accuses_nobody_and_marks_itself_degraded() {
    let n = 30;
    for seed in SEEDS {
        let (mut sim, _) = grow(seed, n, 0.0);
        let x: WorkerId = seed * 3 % n;
        assert!(!sim.member(x).is_degraded());
        sim.isolate(x, true);
        sim.run_for(rounds(40.0));
        let own: Vec<_> = sim
            .records()
            .iter()
            .filter(|r| {
                r.observer == x && matches!(r.event, Event::Suspected(_, _) | Event::Died(_, _))
            })
            .collect();
        let m = sim.member(x);
        eprintln!(
            "seed {seed}: {x} isolated for 40 rounds: {} verdicts of its own, degraded {}, view of {}, local health {}",
            own.len(),
            m.is_degraded(),
            m.len(),
            m.local_health()
        );
        assert!(own.is_empty(), "seed {seed}: {own:?}");
        assert_eq!(m.len(), n as usize, "seed {seed}: it dropped nobody");
        assert!(m.is_degraded(), "seed {seed}");
        // The others did drop it. Reconnected, it learns of the verdict,
        // refutes it and is back.
        assert!(sim.all_dropped(x), "seed {seed}");
        assert_eq!(suspicions_of_others(&sim, x), 0, "seed {seed}");
        sim.isolate(x, false);
        let took = sim
            .run_until_true(rounds(60.0), secs(0.1), Sim::converged)
            .unwrap_or_else(|| panic!("seed {seed}: {x} did not come back"));
        eprintln!(
            "seed {seed}: back in the views in {:.1} rounds",
            in_rounds(took)
        );
        assert!(!sim.member(x).is_degraded());
    }
}

/// Slow loops: a member whose rounds last `F` times as long as the others',
/// and which takes 25 ms per message, is never declared dead, on a network
/// that loses 5% of messages.
#[test]
fn a_member_up_to_f_times_slower_is_never_declared_dead() {
    let n = 30;
    for seed in SEEDS {
        for f in [2.0, 4.0, 8.0] {
            let net = NetConfig {
                handling: secs(0.0002),
                ..NetConfig::default()
            };
            let mut sim = grow_with(seed, n, net, &Config::default(), &[], 0.05);
            let slow: Vec<WorkerId> = (0..n).filter(|id| id % 10 == 4).collect();
            for &id in &slow {
                sim.set_pace(id, f);
                sim.slow_down(
                    id,
                    Slowness {
                        factor: 125.0,
                        stall_every: secs(1.0e6),
                        stall_min: Duration::ZERO,
                        stall_max: Duration::ZERO,
                    },
                );
            }
            let s = steady(&mut sim, 300);
            eprintln!(
                "seed {seed}, {f} times slower: {} false suspicions of slow members, {} of healthy ones, {} false deaths",
                s.false_suspicions_of_slow, s.false_suspicions_of_healthy, s.false_deaths
            );
            assert_eq!(s.false_deaths, 0, "seed {seed}, {f} times slower");
            for &id in &slow {
                assert!(!sim.member(id).is_degraded(), "seed {seed}");
            }
            assert!(sim.converged(), "seed {seed}");
        }
    }
}

// Partitions that heal. Each side of a partition long enough declares
// the other side dead; once it heals, the two sides find each other
// through the members they lost, and every member converges to one view.

/// Whether every member on a side of at least two members has dropped
/// every member of the other sides from its view. A member alone on its
/// side accuses nobody, and keeps the others.
fn split_settled(sim: &Sim, sides: &[&[WorkerId]]) -> bool {
    sides.iter().filter(|side| side.len() >= 2).all(|side| {
        side.iter().all(|&m| {
            sides
                .iter()
                .filter(|other| !std::ptr::eq(**other, *side))
                .flat_map(|other| other.iter())
                .all(|&o| !sim.member(m).status(o).is_some_and(Status::in_view))
        })
    })
}

/// The rounds a view takes to merge after a partition heals: the members
/// that lost the other side try it once in `rejoin_rounds`, the answer
/// starts a full-list exchange, and the refutations of the members each
/// side declared dead spread like the joins of the whole other side.
fn merge_bound(n: usize) -> Duration {
    let c = Config::default();
    rounds(f64::from(c.rejoin_rounds) + 20.0 * (n as f64).log10().max(1.0))
}

/// Splits a converged cluster of `n` into `sides` until each side has
/// dropped the others, keeps it split `extra` more rounds, heals it, and
/// returns how long the split and the merge took.
fn split_and_heal(
    seed: u64,
    n: u64,
    sides: &[&[WorkerId]],
    extra: f64,
) -> (Sim, Duration, Duration) {
    let (mut sim, _) = grow(seed, n, 0.0);
    sim.partition(sides);
    let split = sim
        .run_until_true(rounds(200.0), secs(0.5), |s| split_settled(s, sides))
        .unwrap_or_else(|| panic!("seed {seed}: the sides did not drop each other"));
    sim.run_for(rounds(extra));
    sim.heal();
    let bound = merge_bound(n as usize);
    let merged = sim
        .run_until_true(bound, secs(0.1), Sim::converged)
        .unwrap_or_else(|| panic!("seed {seed}: no single view within {bound:?} of the heal"));
    (sim, split, merged)
}

#[test]
fn two_halves_merge_into_one_view_after_a_partition_heals() {
    for seed in SEEDS {
        let a: Vec<WorkerId> = (0..N).filter(|id| id % 2 == 0).collect();
        let b: Vec<WorkerId> = (0..N).filter(|id| id % 2 == 1).collect();
        let (sim, split, merged) = split_and_heal(seed, N, &[&a, &b], 30.0);
        eprintln!(
            "seed {seed}: halves dropped each other in {:.1} rounds; one view {:.1} rounds after the heal (bound {:.1})",
            in_rounds(split),
            in_rounds(merged),
            in_rounds(merge_bound(N as usize))
        );
        // Every member of each side refuted the other side's verdict.
        for id in 0..N {
            assert!(sim.member(id).incarnation() > 0, "seed {seed}: {id}");
            assert_eq!(sim.member(id).lost().count(), 0, "seed {seed}: {id}");
        }
    }
}

#[test]
fn a_member_cut_off_alone_merges_back_after_the_partition_heals() {
    for seed in SEEDS {
        let x: WorkerId = seed * 13 % N;
        let rest: Vec<WorkerId> = (0..N).filter(|&id| id != x).collect();
        let (sim, split, merged) = split_and_heal(seed, N, &[&[x], &rest], 30.0);
        eprintln!(
            "seed {seed}: {x} dropped by the others in {:.1} rounds; one view {:.1} rounds after the heal",
            in_rounds(split),
            in_rounds(merged)
        );
        assert!(sim.member(x).incarnation() > 0, "seed {seed}");
    }
}

/// A partition long enough that each side forgets the other's records:
/// the lost members are remembered longer, and the sides still merge.
#[test]
fn sides_merge_after_a_partition_longer_than_the_tombstones() {
    let n = 20;
    for seed in SEEDS {
        let a: Vec<WorkerId> = (0..n).filter(|id| id % 3 == 0).collect();
        let b: Vec<WorkerId> = (0..n).filter(|id| id % 3 != 0).collect();
        let (sim, _, merged) = split_and_heal(seed, n, &[&a, &b], 400.0);
        eprintln!(
            "seed {seed}: after 400 rounds apart, one view {:.1} rounds after the heal",
            in_rounds(merged)
        );
        let _ = sim;
    }
}

/// Three sides, one of them a single member, merge into one view.
#[test]
fn three_sides_merge_into_one_view() {
    for seed in SEEDS {
        let a: Vec<WorkerId> = (0..N).filter(|id| id % 3 == 0 && *id != 1).collect();
        let b: Vec<WorkerId> = (0..N).filter(|id| id % 3 == 1 && *id != 1).collect();
        let c: Vec<WorkerId> = (0..N).filter(|id| id % 3 == 2).collect();
        let (_, split, merged) = split_and_heal(seed, N, &[&a, &b, &c, &[1]], 20.0);
        eprintln!(
            "seed {seed}: three sides and a lone member split in {:.1} rounds; one view {:.1} rounds after the heal",
            in_rounds(split),
            in_rounds(merged)
        );
    }
}

/// Two runs of one seed give the same event log, member by member and
/// round by round, through joins, a crash and loss: every choice a member
/// makes is a draw by pedigree, a function of the seed, the member, its
/// incarnation, the purpose and its round, so nothing outside the run's
/// inputs enters it.
#[test]
fn one_seed_gives_one_event_log() {
    let run = |seed: u64| {
        let (mut sim, _) = grow(seed, 12, 0.05);
        sim.crash(5);
        sim.run_for(rounds(40.0));
        let log: Vec<String> = sim
            .records()
            .iter()
            .map(|r| format!("{:?} {} {:?}", r.at, r.observer, r.event))
            .collect();
        let views: Vec<Vec<WorkerId>> = sim
            .running()
            .iter()
            .map(|&id| sim.member(id).view().members().to_vec())
            .collect();
        (log, views, sim.stats().clone())
    };
    for seed in SEEDS {
        let (a, b) = (run(seed), run(seed));
        assert!(!a.0.is_empty(), "seed {seed}: nothing was recorded");
        assert_eq!(a.0, b.0, "seed {seed}: the event logs differ");
        assert_eq!(a.1, b.1, "seed {seed}: the views differ");
        assert_eq!(a.2, b.2, "seed {seed}: the counters differ");
    }
}
