//! Membership on a simulated network: joins, a crash, a leave, loss, and
//! then heterogeneous nodes and networks. Each member's driver runs one
//! round of its loop per second of virtual time, and every result is
//! counted in rounds.

use crate::Args;
use crate::report::{Limit, Report};
use noxerve_machine::Rng;
use noxerve_membership::Config;
use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use std::time::Duration;

/// The pace of every member's loop in these scenarios.
pub fn round() -> Duration {
    NetConfig::default().round
}

/// `d` in rounds.
pub fn rounds(d: Duration) -> f64 {
    d.as_secs_f64() / round().as_secs_f64()
}

/// The detection bound, in rounds: four rounds to the first missed probe
/// (one for the direct phase, up to three for the helpers' nacks), the
/// progress a confirmed suspicion waits for (a crashed member is soon
/// confirmed by its observers), in rounds with others' progress, then `4 × ceil(log10 n)` rounds for the verdict to reach everyone.
pub fn crash_bound(config: &Config, n: u64) -> f64 {
    let spread = 4.0 * (n as f64).log10().ceil();
    4.0 + config.suspicion_rounds(n as usize) as f64 + spread
}

/// The bound for the slowest of many runs: two more probes. One or two
/// crashes of a hundred in a group of 4 to 10 take longer than
/// [`crash_bound`], the slowest of 2,000 by 6 rounds.
pub fn slowest_bound(config: &Config, n: u64) -> f64 {
    crash_bound(config, n) + 8.0
}

/// The longest a cluster of `n` members may take to converge after the
/// last join, in rounds: 20 per decimal digit of `n`.
pub fn convergence_bound(n: u64) -> u32 {
    (20.0 * (n as f64).log10().max(1.0)).ceil() as u32
}

/// Starts `n` members (ids `0..n`, `cluster(id)` for the cluster of each, if
/// any), each joining through a random member already in, one every 20 ms,
/// and runs until every view holds every member. Returns the simulator and
/// how long that took after the last join, `None` past `limit` rounds.
pub fn join_all(
    seed: u64,
    n: u64,
    config: &Config,
    net: NetConfig,
    cluster: impl Fn(u64) -> Option<&'static str>,
    limit: u32,
) -> (Sim, Option<Duration>) {
    let period = round();
    let mut sim = Sim::new(seed, net);
    for id in 0..n {
        match cluster(id) {
            Some(s) => sim.add_in_cluster(id, config.clone(), s),
            None => sim.add(id, config.clone()),
        }
    }
    sim.start(0, vec![]);
    let mut rng = Rng::new(seed);
    for id in 1..n {
        sim.run_for(Duration::from_millis(20));
        sim.start(id, vec![Sim::addr(rng.below(id))]);
    }
    let converged = sim.run_until_true(period * limit, period / 2, Sim::converged);
    (sim, converged)
}

/// Every member joins through a random member that is already in, one
/// crashes, one leaves, then 10% of all messages are lost.
pub fn membership(args: &Args, r: &mut Report) {
    const S: &str = "membership";
    let n = args.members();
    let config = Config::default();
    let period = round();
    let p = rounds;
    let bound = convergence_bound(n);
    let (mut sim, converged) = join_all(
        args.seed,
        n,
        &config,
        NetConfig::default(),
        |_| None,
        bound * 2,
    );
    r.add(
        S,
        format!("{n} joins, one every 20 ms: views converge after the last join"),
        p(converged.unwrap_or(period * (bound * 2 + 1))),
        "rounds",
        Limit::AtMost(bound as f64),
    );

    // Load in a steady cluster.
    let steady = 30;
    let before = sim.stats().clone();
    sim.run_for(period * steady);
    let per_member = |now: u64, then: u64| (now - then) as f64 / (n * u64::from(steady)) as f64;
    r.add(
        S,
        "messages per worker per round",
        per_member(sim.stats().messages, before.messages),
        "",
        Limit::AtMost(3.0),
    );
    r.add(
        S,
        "bytes per worker per round, right after the joins",
        per_member(sim.stats().bytes, before.bytes),
        "B",
        Limit::Report,
    );

    // One member crashes.
    let mut rng = Rng::new(args.seed ^ 0xc4a5);
    let victim = rng.below(n);
    sim.crash(victim);
    let bound = crash_bound(&config, n);
    let limit = period.mul_f64(bound * 2.0);
    let detected = sim.run_until_true(limit, period / 10, |s| s.all_dropped(victim));
    r.add(
        S,
        "a crash: dropped by every worker after",
        p(detected.unwrap_or(limit + period)),
        "rounds",
        Limit::AtMost(bound),
    );

    // One member leaves. Its announcement spreads as a rumor: the
    // retransmissions of gossip, 4 × ceil(log10 n) rounds.
    let leaving = loop {
        let id = rng.below(n);
        if id != victim {
            break id;
        }
    };
    sim.leave(leaving);
    let bound = 2.0 + 4.0 * (n as f64).log10().ceil();
    let limit = period.mul_f64(bound * 2.0);
    let left = sim.run_until_true(limit, period / 10, |s| s.all_dropped(leaving));
    r.add(
        S,
        "a worker leaves: dropped by every worker after",
        p(left.unwrap_or(limit + period)),
        "rounds",
        Limit::AtMost(bound),
    );

    // 10% of all messages are lost, among the n - 2 members left.
    let live = n - 2;
    let lossy = 60;
    sim.set_loss(0.10);
    let before = sim.stats().clone();
    sim.run_for(period * lossy);
    let after = sim.stats();
    r.add(
        S,
        format!("10% loss, {lossy} rounds: workers wrongly declared dead"),
        (after.false_deaths - before.false_deaths) as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "10% loss: wrong suspicions per worker per round",
        (after.false_suspicions - before.false_suspicions) as f64
            / (live * u64::from(lossy)) as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "10% loss: messages per worker per round",
        (after.messages - before.messages) as f64 / (live * u64::from(lossy)) as f64,
        "",
        // A lost ping or ack costs up to 12 more messages (ping-req, the
        // helpers' pings and acks, forwarded acks): about 2 + 0.19 × 12.
        Limit::AtMost(5.0),
    );
}

/// What one run of the heterogeneous scenario measured.
struct Hetero {
    converged: Option<Duration>,
    healthy_suspicions: f64,
    slow_suspicions: f64,
    false_deaths: u64,
    messages: f64,
    cross_cluster: f64,
    inside: Option<Duration>,
    across: Option<Duration>,
    cluster_detected: Option<Duration>,
    cluster_failure: Option<Duration>,
}

/// One run of the heterogeneous scenario with `config`: `n` members in
/// three clusters (1 ms inside a cluster, 80 to 150 ms between clusters), one member
/// in eight slow (5 to 10 times the handling time, and a stall of 0.5 to
/// 2.5 rounds about every 10 rounds), 5% of messages lost once the views
/// converged. Then one healthy member crashes, and finally a whole cluster.
fn hetero_run(args: &Args, config: &Config) -> Hetero {
    const SITES: [&str; 3] = ["a", "b", "c"];
    let n = args.members();
    let period = round();
    let net = NetConfig {
        latency_min: Duration::from_millis(1),
        latency_max: Duration::from_millis(1),
        cluster_latency_min: Duration::from_millis(80),
        cluster_latency_max: Duration::from_millis(150),
        handling: Duration::from_micros(200),
        // The membership scenario measures bytes; this one skips the
        // encoding, which takes most of the simulation's time.
        encode: false,
        ..NetConfig::default()
    };
    let (mut sim, converged) = join_all(
        args.seed,
        n,
        config,
        net,
        |id| Some(SITES[id as usize % 3]),
        convergence_bound(n) * 2,
    );
    let mut rng = Rng::new(args.seed ^ 0x5107);
    for id in (0..n).filter(|id| id % 8 == 3) {
        sim.slow_down(
            id,
            Slowness {
                factor: 5.0 + 5.0 * rng.unit(),
                stall_every: period * 10,
                stall_min: period / 2,
                stall_max: period * 5 / 2,
            },
        );
    }
    sim.set_loss(0.05);

    let steady = 60;
    let before = sim.stats().clone();
    sim.run_for(period * steady);
    let after = sim.stats().clone();
    let per = |now: u64, then: u64| (now - then) as f64 / (n * u64::from(steady)) as f64;
    let suspicions = per(after.false_suspicions, before.false_suspicions);
    let slow_suspicions = per(
        after.false_suspicions_of_slow,
        before.false_suspicions_of_slow,
    );
    let messages = after.messages - before.messages;

    // A healthy member of cluster a crashes.
    let victim = loop {
        let id = 3 * rng.below(n / 3);
        if !sim.is_slow(id) {
            break id;
        }
    };
    let since = sim.now();
    sim.crash(victim);
    let detected = sim.run_until_true(period * 120, period / 10, |s| s.all_dropped(victim));
    let (inside, across) = sim.drop_times(victim, since);

    // Then all of cluster b.
    let cluster_b: Vec<_> = (0..n).filter(|id| id % 3 == 1).collect();
    for &id in &cluster_b {
        sim.crash(id);
    }
    let since = sim.now();
    let cluster_failure = sim.run_until_true(period * 300, period / 2, |s| {
        cluster_b.iter().all(|&v| s.all_dropped(v))
    });
    // When every member of the cluster had been declared dead by someone.
    let cluster_detected = cluster_failure.and_then(|_| {
        let mut first = std::collections::BTreeMap::new();
        for r in sim.records().iter().filter(|r| r.at >= since) {
            if let noxerve_membership::Event::Died(v, _) = r.event {
                first.entry(v).or_insert(r.at - since);
            }
        }
        let all = cluster_b.iter().all(|v| first.contains_key(v));
        all.then(|| first.values().copied().max().unwrap_or_default())
    });
    Hetero {
        converged,
        healthy_suspicions: suspicions - slow_suspicions,
        slow_suspicions,
        false_deaths: sim.stats().false_deaths,
        messages: messages as f64 / (n * u64::from(steady)) as f64,
        cross_cluster: (after.cross_cluster_messages - before.cross_cluster_messages) as f64
            / messages as f64,
        inside: detected.map(|_| inside),
        across: detected.map(|_| across),
        cluster_detected,
        cluster_failure,
    }
}

/// Membership on heterogeneous nodes and networks (see `hetero_run`), with
/// the defaults (local health awareness, cluster-aware probing, learned
/// rounds) and with all three off. The limits apply to the defaults; the
/// run without them is reported for comparison.
pub fn heterogeneous(args: &Args, r: &mut Report) {
    const ON: &str = "heterogeneous";
    const OFF: &str = "heterogeneous, features off";
    let n = args.members();
    let config = Config::default();
    let off = hetero_run(args, &Config::uniform());
    let on = hetero_run(args, &config);
    let period = round();
    let p = |d: Option<Duration>, limit: Duration| rounds(d.unwrap_or(limit + period));

    // Bounds, in rounds: the single-crash bound of the membership scenario,
    // plus ceil(1 / share) rounds for the verdict to cross clusters. For a
    // whole cluster of l members: (ln l + 5) / share rounds until all of them
    // were probed from outside, plus the single-crash bound, until each of
    // them is declared dead by someone. Every suspect's observers give
    // their verdicts on their own and pass them on, so the last verdicts
    // reach everyone within the spread of a single crash, 4 × ceil(log10 n)
    // rounds, after that.
    let share = config.cross_cluster_share;
    let crash_bound = crash_bound(&config, n);
    let cross_bound = crash_bound + (1.0 / share).ceil();
    let cluster_bound = ((n as f64 / 3.0).ln() + 5.0) / share + crash_bound;
    let cluster_all_bound = cluster_bound + 4.0 * (n as f64).log10().ceil();
    let converge_limit = period * convergence_bound(n) * 2;
    let in_rounds = |b: f64| period.mul_f64(b);

    for (s, h) in [(OFF, &off), (ON, &on)] {
        let limited = |l: Limit| if s == ON { l } else { Limit::Report };
        r.add(
            s,
            "views converge after the last join",
            p(h.converged, converge_limit),
            "rounds",
            limited(Limit::AtMost(1.5 * convergence_bound(n) as f64)),
        );
        r.add(
            s,
            "wrong suspicions of healthy workers per worker per round",
            h.healthy_suspicions,
            "",
            limited(Limit::AtMost(0.003)),
        );
        r.add(
            s,
            "wrong suspicions of slow workers per worker per round",
            h.slow_suspicions,
            "",
            Limit::Report,
        );
        r.add(
            s,
            "workers wrongly declared dead",
            h.false_deaths as f64,
            "",
            limited(Limit::AtMost(0.0)),
        );
        r.add(
            s,
            "messages per worker per round",
            h.messages,
            "",
            limited(Limit::AtMost(4.0)),
        );
        r.add(
            s,
            "share of messages between clusters",
            h.cross_cluster,
            "",
            limited(Limit::AtMost(share + 0.05)),
        );
        r.add(
            s,
            "a crash: dropped by every worker of its cluster after",
            p(h.inside, in_rounds(cross_bound)),
            "rounds",
            limited(Limit::AtMost(crash_bound)),
        );
        r.add(
            s,
            "a crash: dropped by every worker of the other clusters after",
            p(h.across, in_rounds(cross_bound)),
            "rounds",
            limited(Limit::AtMost(cross_bound)),
        );
        r.add(
            s,
            "a whole cluster fails: each of its workers declared dead after",
            p(h.cluster_detected, period * 300),
            "rounds",
            limited(Limit::AtMost(cluster_bound)),
        );
        r.add(
            s,
            "a whole cluster fails: all of it dropped by everyone after",
            p(h.cluster_failure, period * 300),
            "rounds",
            limited(Limit::AtMost(cluster_all_bound)),
        );
    }
}

/// Whether every member on each side of `sides` with at least two members
/// has dropped every member of the other sides, and only them. A member
/// alone on its side hears nobody and accuses nobody, so it keeps the
/// others.
fn split_settled(sim: &Sim, sides: &[&[u64]]) -> bool {
    sides.iter().filter(|side| side.len() >= 2).all(|side| {
        side.iter().all(|&m| {
            let view = sim.member(m).view();
            view.members().len() == side.len() && side.iter().all(|&o| view.contains(o))
        })
    })
}

/// Death verdicts that members gave about members of their own side,
/// recorded at or after `since`: wrong, since both kept running and could
/// reach each other.
fn verdicts_inside(sim: &Sim, sides: &[&[u64]], since: Duration) -> u64 {
    let side_of = |id: u64| sides.iter().position(|s| s.contains(&id));
    sim.records()
        .iter()
        .filter(|r| r.at >= since)
        .filter(|r| matches!(r.event, noxerve_membership::Event::Died(v, _) if side_of(v) == side_of(r.observer)))
        .count() as u64
}

/// Partitions that heal. A converged group of `--members` splits into two
/// halves until each half has declared the other dead, stays split 30
/// rounds more, and heals; then one member is cut off alone until the
/// others drop it, and reconnected. Each time, the rounds until every
/// member holds one view again.
pub fn partition(args: &Args, r: &mut Report) {
    const S: &str = "partition";
    let n = args.members();
    let config = Config::default();
    let period = round();
    let p = rounds;
    let (mut sim, converged) = join_all(
        args.seed,
        n,
        &config,
        NetConfig::default(),
        |_| None,
        convergence_bound(n) * 2,
    );
    assert!(
        converged.is_some(),
        "the group converged before the partition"
    );
    // Merging is like the joins of the other side, after the first attempt
    // at a lost member: `rejoin_rounds`, then the convergence bound.
    let merge_bound = f64::from(config.rejoin_rounds) + f64::from(convergence_bound(n));
    let split_limit = period * 300;

    // Two halves.
    let a: Vec<u64> = (0..n).filter(|id| id % 2 == 0).collect();
    let b: Vec<u64> = (0..n).filter(|id| id % 2 == 1).collect();
    let sides: [&[u64]; 2] = [&a, &b];
    let since = sim.now();
    sim.partition(&sides);
    let split = sim.run_until_true(split_limit, period / 2, |s| split_settled(s, &sides));
    r.add(
        S,
        format!("{n} members split in halves: each half drops the other after"),
        p(split.unwrap_or(split_limit + period)),
        "rounds",
        Limit::Report,
    );
    let apart = 30;
    let before = sim.stats().clone();
    sim.run_for(period * apart);
    r.add(
        S,
        "halves apart: messages per member per round",
        (sim.stats().messages - before.messages) as f64 / (n * u64::from(apart)) as f64,
        "",
        Limit::AtMost(3.0),
    );
    r.add(
        S,
        "halves apart: members declared dead by their own half",
        verdicts_inside(&sim, &sides, since) as f64,
        "",
        Limit::AtMost(0.0),
    );
    sim.heal();
    let limit = period.mul_f64(merge_bound * 2.0);
    let merged = sim.run_until_true(limit, period / 10, Sim::converged);
    r.add(
        S,
        "halves healed: one view in every member after",
        p(merged.unwrap_or(limit + period)),
        "rounds",
        Limit::AtMost(merge_bound),
    );

    // One member alone.
    let mut rng = Rng::new(args.seed ^ 0x9a27);
    let x = rng.below(n);
    let rest: Vec<u64> = (0..n).filter(|&id| id != x).collect();
    let sides: [&[u64]; 2] = [&[x], &rest];
    sim.partition(&sides);
    let split = sim.run_until_true(split_limit, period / 2, |s| split_settled(s, &sides));
    r.add(
        S,
        "one member cut off: the others drop it after",
        p(split.unwrap_or(split_limit + period)),
        "rounds",
        Limit::Report,
    );
    sim.run_for(period * apart);
    sim.heal();
    let merged = sim.run_until_true(limit, period / 10, Sim::converged);
    r.add(
        S,
        "one member reconnected: one view in every member after",
        p(merged.unwrap_or(limit + period)),
        "rounds",
        Limit::AtMost(merge_bound),
    );
}

#[cfg(test)]
mod tests {
    use noxerve_machine::Rng;

    /// Membership still keeps a copy of the generator. It must draw what the
    /// shared one draws, method by method, so that a seed means the same run
    /// whichever of the two a simulation takes.
    #[test]
    fn membership_draws_what_the_shared_generator_draws() {
        for seed in [0, 1, 7, 1_234_567, u64::MAX] {
            let (mut ours, mut theirs) = (Rng::new(seed), noxerve_membership::Rng::new(seed));
            for n in 1..200u64 {
                assert_eq!(ours.next_u64(), theirs.next_u64());
                assert_eq!(ours.below(n), theirs.below(n));
                assert_eq!(ours.index(n as usize), theirs.index(n as usize));
                assert_eq!(ours.unit().to_bits(), theirs.unit().to_bits());
                let p = n as f64 / 200.0 - 0.1;
                assert_eq!(ours.chance(p), theirs.chance(p));
            }
            let mut a: Vec<u32> = (0..50).collect();
            let mut b = a.clone();
            ours.shuffle(&mut a);
            theirs.shuffle(&mut b);
            assert_eq!(a, b);
        }
    }
}
