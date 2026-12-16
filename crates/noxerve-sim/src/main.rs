//! `noxerve-sim`: scale checks for NoXerve.
//!
//! Simulates a deployment of many nodes in one process and checks the
//! properties the design depends on. Each scenario measures something and
//! compares it with a limit; any failed limit makes the process exit with
//! status 1, so CI catches regressions. Results are printed as Markdown and
//! can be written as JSON.
//!
//! Scenarios cover placement, load-aware call routing and membership, the
//! latter also on heterogeneous nodes and networks. State will add its own
//! as it is built.

mod balance;

use clap::Parser;
use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Rng};
use noxerve_placement::{ClusterSalt, Needs, Profile, View, WorkerId, place, place_on};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(about = "Scale checks for NoXerve placement and membership")]
struct Args {
    /// Number of simulated nodes.
    #[arg(long, default_value_t = 1000)]
    nodes: u64,
    /// Members in the membership scenario, one worker per node [default:
    /// --nodes, at most 1000: every member holds the full list, so the
    /// simulation needs memory and time in proportion to the square].
    #[arg(long)]
    members: Option<u64>,
    /// Seed of the simulated network.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Number of keys to place.
    #[arg(long, default_value_t = 100_000)]
    keys: u32,
    /// Replicas per key.
    #[arg(long, default_value_t = 3)]
    replicas: usize,
    /// Also append the Markdown report to this file (e.g. $GITHUB_STEP_SUMMARY).
    #[arg(long)]
    summary: Option<std::path::PathBuf>,
    /// Write the results as JSON to this file.
    #[arg(long)]
    json: Option<std::path::PathBuf>,
    /// Scale the time limits, for slow machines (2.0 = twice as lenient).
    #[arg(long, default_value_t = 1.0)]
    time_factor: f64,
    /// Workers in the call routing scenarios (one group of one service).
    #[arg(long, default_value_t = 16)]
    workers: usize,
    /// Calls simulated in each call routing scenario.
    #[arg(long, default_value_t = 200_000)]
    calls: usize,
    /// Skip the heterogeneous membership scenario (three distant sites,
    /// slow members, loss), which simulates the members twice.
    #[arg(long)]
    skip_heterogeneous: bool,
}

/// One measured value and its limit.
struct Check {
    scenario: &'static str,
    metric: String,
    value: f64,
    unit: &'static str,
    limit: Limit,
}

#[derive(Clone, Copy)]
enum Limit {
    AtMost(f64),
    AtLeast(f64),
    Report,
}

impl Check {
    fn passed(&self) -> bool {
        match self.limit {
            Limit::AtMost(l) => self.value <= l,
            Limit::AtLeast(l) => self.value >= l,
            Limit::Report => true,
        }
    }
    fn limit_text(&self) -> String {
        match self.limit {
            Limit::AtMost(l) => format!("≤ {}", fmt(l)),
            Limit::AtLeast(l) => format!("≥ {}", fmt(l)),
            Limit::Report => "–".into(),
        }
    }
}

fn fmt(v: f64) -> String {
    if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.4}")
    }
}

struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn add(
        &mut self,
        scenario: &'static str,
        metric: impl Into<String>,
        value: f64,
        unit: &'static str,
        limit: Limit,
    ) {
        self.checks.push(Check {
            scenario,
            metric: metric.into(),
            value,
            unit,
            limit,
        });
    }

    fn markdown(&self, args: &Args) -> String {
        let mut s = format!(
            "### Scale checks: {} nodes, {} keys, {} replicas, {} members\n\n| Scenario | Metric | Value | Limit | |\n|---|---|---|---|---|\n",
            args.nodes,
            args.keys,
            args.replicas,
            args.members()
        );
        for c in &self.checks {
            let mark = match (c.limit, c.passed()) {
                (Limit::Report, _) => "",
                (_, true) => "✅",
                (_, false) => "❌",
            };
            let _ = writeln!(
                s,
                "| {} | {} | {} {} | {} | {} |",
                c.scenario,
                c.metric,
                fmt(c.value),
                c.unit,
                c.limit_text(),
                mark
            );
        }
        s
    }

    fn json(&self, args: &Args) -> String {
        let items: Vec<String> = self
            .checks
            .iter()
            .map(|c| {
                format!(
                    "{{\"scenario\":\"{}\",\"metric\":\"{}\",\"value\":{},\"unit\":\"{}\",\"passed\":{}}}",
                    c.scenario, c.metric, c.value, c.unit, c.passed()
                )
            })
            .collect();
        format!(
            "{{\"nodes\":{},\"keys\":{},\"replicas\":{},\"members\":{},\"checks\":[{}]}}\n",
            args.nodes,
            args.keys,
            args.replicas,
            args.members(),
            items.join(",")
        )
    }
}

impl Args {
    fn members(&self) -> u64 {
        self.members.unwrap_or(self.nodes.min(1000))
    }
}

fn salt() -> ClusterSalt {
    ClusterSalt::derive(b"noxerve-sim")
}

fn key(i: u32) -> [u8; 4] {
    i.to_be_bytes()
}

/// Spread of per-node load: (max / mean, min / mean, coefficient of variation).
fn spread(counts: &[u64]) -> (f64, f64, f64) {
    let n = counts.len() as f64;
    let mean = counts.iter().sum::<u64>() as f64 / n;
    let var = counts
        .iter()
        .map(|&c| (c as f64 - mean).powi(2))
        .sum::<f64>()
        / n;
    let max = *counts.iter().max().unwrap_or(&0) as f64;
    let min = *counts.iter().min().unwrap_or(&0) as f64;
    (max / mean, min / mean, var.sqrt() / mean)
}

fn load_balance(args: &Args, r: &mut Report) {
    let view = View::new(1, 0..args.nodes);
    let mut counts = vec![0u64; args.nodes as usize];
    let start = Instant::now();
    for i in 0..args.keys {
        for w in place(&salt(), &view, b"sim", &key(i), args.replicas) {
            counts[w as usize] += 1;
        }
    }
    let per_call = start.elapsed().as_secs_f64() * 1e6 / args.keys as f64;
    let (max, min, cv) = spread(&counts);
    let per_node = args.keys as f64 * args.replicas as f64 / args.nodes as f64;
    // With per_node keys per node, counts are close to Poisson: the expected
    // coefficient of variation is 1/sqrt(per_node). Allow 25% above that.
    let expected_cv = 1.0 / per_node.sqrt();
    r.add(
        "load balance",
        "keys per node (mean)",
        per_node,
        "",
        Limit::Report,
    );
    r.add(
        "load balance",
        "coefficient of variation",
        cv,
        "",
        Limit::AtMost(expected_cv * 1.25),
    );
    r.add(
        "load balance",
        "busiest node / mean",
        max,
        "×",
        Limit::AtMost(1.0 + 5.0 * expected_cv),
    );
    r.add(
        "load balance",
        "idlest node / mean",
        min,
        "×",
        Limit::AtLeast((1.0 - 5.0 * expected_cv).max(0.0)),
    );
    r.add(
        "speed",
        format!("place {} of {} nodes", args.replicas, args.nodes),
        per_call,
        "µs",
        Limit::AtMost(0.25 * args.nodes as f64 * args.time_factor),
    );
}

fn churn(args: &Args, r: &mut Report) {
    let n = args.nodes;
    let before = View::new(1, 0..n);
    let gone: WorkerId = n / 2;
    let after_leave = View::new(2, (0..n).filter(|&w| w != gone));
    let joined = (n / 100).max(1);
    let after_join = View::new(3, 0..n + joined);

    let (mut moved_leave, mut wrong_leave, mut moved_join, mut wrong_join) =
        (0u64, 0u64, 0u64, 0u64);
    for i in 0..args.keys {
        let k = key(i);
        let old = place(&salt(), &before, b"sim", &k, args.replicas);
        let left = place(&salt(), &after_leave, b"sim", &k, args.replicas);
        if old != left {
            moved_leave += 1;
            if !old.contains(&gone) {
                wrong_leave += 1;
            }
        }
        let old1 = old[0];
        let new1 = place(&salt(), &after_join, b"sim", &k, 1)[0];
        if old1 != new1 {
            moved_join += 1;
            if new1 < n {
                wrong_join += 1;
            }
        }
    }
    let keys = args.keys as f64;
    let ideal_leave = args.replicas as f64 / n as f64;
    let ideal_join = joined as f64 / (n + joined) as f64;
    r.add(
        "churn",
        "one node leaves: keys changed",
        moved_leave as f64 / keys,
        "",
        Limit::AtMost(ideal_leave * 1.5 + 0.001),
    );
    r.add(
        "churn",
        "one node leaves: changes not involving it",
        wrong_leave as f64,
        "keys",
        Limit::AtMost(0.0),
    );
    r.add(
        "churn",
        format!("{joined} nodes join: owners changed"),
        moved_join as f64 / keys,
        "",
        Limit::AtMost(ideal_join * 1.5 + 0.001),
    );
    r.add(
        "churn",
        "nodes join: moves to an old node",
        wrong_join as f64,
        "keys",
        Limit::AtMost(0.0),
    );
}

fn weights_and_needs(args: &Args, r: &mut Report) {
    let n = args.nodes;
    // Every tenth node is a big GPU node with weight 4.
    let big = Profile {
        weight: 4,
        site: Some("a".into()),
        features: ["gpu".to_string()].into(),
        amounts: [("ram-mb".to_string(), 64_000)].into(),
    };
    let small = Profile {
        weight: 1,
        site: Some("b".into()),
        features: BTreeSet::new(),
        amounts: [("ram-mb".to_string(), 4_000)].into(),
    };
    let profile = |w: WorkerId| if w.is_multiple_of(10) { &big } else { &small };
    let nodes: Vec<(WorkerId, &Profile)> = (0..n).map(|w| (w, profile(w))).collect();
    let keys = args.keys.min(50_000);

    let mut big_wins = 0u64;
    let start = Instant::now();
    for i in 0..keys {
        let w = place_on(
            &salt(),
            nodes.iter().copied(),
            &Needs::default(),
            b"sim",
            &key(i),
            1,
        )[0];
        if w.is_multiple_of(10) {
            big_wins += 1;
        }
    }
    let per_call = start.elapsed().as_secs_f64() * 1e6 / keys as f64;
    let big_count = n.div_ceil(10) as f64;
    let expected = big_count * 4.0 / (big_count * 4.0 + (n as f64 - big_count));
    let share = big_wins as f64 / keys as f64;
    r.add(
        "weights",
        "share won by weight-4 nodes",
        share,
        "",
        Limit::Report,
    );
    r.add(
        "weights",
        "error vs. weighted share",
        (share - expected).abs() / expected,
        "",
        Limit::AtMost(0.05),
    );
    r.add(
        "speed",
        format!("place_on 1 of {n} nodes (weighted)"),
        per_call,
        "µs",
        Limit::AtMost(0.5 * n as f64 * args.time_factor),
    );

    let needs = Needs {
        features: ["gpu".to_string()].into(),
        at_least: [("ram-mb".to_string(), 32_000)].into(),
    };
    let mut misplaced = 0u64;
    let mut counts = vec![0u64; n as usize];
    for i in 0..keys {
        for w in place_on(
            &salt(),
            nodes.iter().copied(),
            &needs,
            b"sim",
            &key(i),
            args.replicas,
        ) {
            if !w.is_multiple_of(10) {
                misplaced += 1;
            }
            counts[w as usize] += 1;
        }
    }
    let gpu_counts: Vec<u64> = counts.iter().copied().step_by(10).collect();
    let (max, _, _) = spread(&gpu_counts);
    r.add(
        "needs",
        "work on nodes that lack the needs",
        misplaced as f64,
        "keys",
        Limit::AtMost(0.0),
    );
    r.add(
        "needs",
        "busiest eligible node / mean",
        max,
        "×",
        Limit::AtMost(1.5),
    );
}

/// Load-aware call routing in one group: a hot key, one slow worker, and
/// keys spread evenly. Each runs without and with load (see
/// [`balance`]). Times are virtual: each worker serves one call at a time,
/// with exponential service times of mean 1 ms (10 ms for the slow
/// worker), 0.1 ms per link hop, and Poisson arrivals at half the group's
/// capacity, each at a random worker.
fn balancing(args: &Args, r: &mut Report) {
    use balance::{Routing, Workload, run};
    let n = args.workers.max(2);
    let start = Instant::now();
    let even = Workload {
        workers: n,
        service_ns: vec![1e6; n],
        rate: 0.5 * n as f64 * 1000.0,
        calls: args.calls,
        keyed: true,
        hot_share: 0.0,
        seed: args.seed,
    };
    let hot = Workload {
        hot_share: 0.1,
        ..even.clone()
    };
    let mut slow_service = vec![1e6; n];
    slow_service[0] = 1e7;
    let slow = Workload {
        service_ns: slow_service,
        // Half of what the group can serve: 15 fast workers and one at a
        // tenth of their speed.
        rate: 0.5 * ((n - 1) as f64 + 0.1) * 1000.0,
        keyed: false,
        ..even.clone()
    };
    for (scenario, work) in [
        ("routing: hot key", &hot),
        ("routing: slow worker", &slow),
        ("routing: even keys", &even),
    ] {
        let before = run(work, Routing::WithoutLoad);
        let after = run(work, Routing::WithLoad);
        for (when, o) in [("without load", &before), ("with load", &after)] {
            r.add(
                scenario,
                format!("busiest worker / mean, {when}"),
                o.busiest,
                "×",
                Limit::Report,
            );
            r.add(
                scenario,
                format!("longest queue, {when}"),
                o.longest_queue as f64,
                "calls",
                Limit::Report,
            );
            r.add(
                scenario,
                format!("p50 latency, {when}"),
                o.p50_ms,
                "ms",
                Limit::Report,
            );
            r.add(
                scenario,
                format!("p99 latency, {when}"),
                o.p99_ms,
                "ms",
                Limit::Report,
            );
        }
        if work.keyed {
            r.add(
                scenario,
                "keyed calls off their first rank, with load",
                after.off_first_rank,
                "",
                Limit::Report,
            );
        }
        // Load must help where one worker is overloaded, and cost little
        // where none is.
        let limit = if work.hot_share > 0.0 || work.service_ns[0] > 1e6 {
            Limit::AtMost(before.p99_ms / 2.0)
        } else {
            Limit::AtMost(before.p99_ms * 1.25)
        };
        r.add(
            scenario,
            "p99 latency with load (limit from without)",
            after.p99_ms,
            "ms",
            limit,
        );
    }
    r.add(
        "routing",
        "run time, all runs (wall clock)",
        start.elapsed().as_secs_f64(),
        "s",
        Limit::AtMost(60.0 * args.time_factor * (args.calls as f64 / 200_000.0).max(1.0)),
    );
}

/// The detection bound, in rounds: four rounds to the first missed probe
/// (one for the direct phase, up to three for the helpers' nacks), the
/// progress a confirmed suspicion waits for (a crashed member is soon
/// confirmed by its observers), counted as one fresh heartbeat per round,
/// then 4 × ceil(log10 n) rounds for the verdict to reach everyone.
fn crash_bound(config: &Config, n: u64) -> f64 {
    let spread = 4.0 * (n as f64).log10().ceil();
    4.0 + config.suspicion_heartbeats(n as usize) as f64 + spread
}

/// Membership on a simulated network: every member joins through a random
/// member that is already in, one crashes, one leaves, then 10% of all
/// messages are lost. Each member's driver runs one round of its loop per
/// second of virtual time, and results are given in rounds; only "run
/// time" at the end is wall-clock time.
fn membership(args: &Args, r: &mut Report) {
    const S: &str = "membership";
    let n = args.members();
    let start = Instant::now();
    let config = noxerve_membership::Config::default();
    let period = NetConfig::default().round;
    let rounds = |d: Option<Duration>, limit: f64| {
        d.map_or(limit + 1.0, |d| d.as_secs_f64() / period.as_secs_f64())
    };
    let mut sim = Sim::new(args.seed, NetConfig::default());
    for id in 0..n {
        sim.add(id, config.clone());
    }
    sim.start(0, vec![]);
    let mut rng = Rng::new(args.seed);
    let gap = Duration::from_millis(20);
    for id in 1..n {
        sim.run_for(gap);
        sim.start(id, vec![Sim::addr(rng.below(id))]);
    }
    // Convergence: every member's view lists exactly every member.
    let converged = sim.run_until_true(period * 120, period / 2, Sim::converged);
    r.add(
        S,
        format!(
            "{n} joins, one every {} ms: views converge after the last join",
            gap.as_millis()
        ),
        rounds(converged, 120.0),
        "rounds",
        Limit::AtMost(60.0),
    );

    // Load in a steady cluster.
    let periods = 30;
    let before = sim.stats().clone();
    sim.run_for(period * periods);
    let per_member = |now: u64, then: u64| (now - then) as f64 / (n * periods as u64) as f64;
    r.add(
        S,
        "messages per member per round",
        per_member(sim.stats().messages, before.messages),
        "",
        Limit::AtMost(3.0),
    );
    r.add(
        S,
        "bytes per member per round, right after the joins",
        per_member(sim.stats().bytes, before.bytes),
        "B",
        Limit::Report,
    );

    // One member crashes.
    let victim = rng.below(n);
    sim.crash(victim);
    let bound = crash_bound(&config, n);
    let detected = sim.run_until_true(period.mul_f64(bound), period / 10, |s| {
        s.all_dropped(victim)
    });
    r.add(
        S,
        "a crash: detected by every member after",
        rounds(detected, bound),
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
    let left = sim.run_until_true(period.mul_f64(bound), period / 10, |s| {
        s.all_dropped(leaving)
    });
    r.add(
        S,
        "a member leaves: dropped by every member after",
        rounds(left, bound),
        "rounds",
        Limit::AtMost(bound),
    );

    // 10% of all messages are lost.
    let periods = 60;
    let n = n - 2;
    sim.set_loss(0.10);
    let before = sim.stats().clone();
    sim.run_for(period * periods);
    let after = sim.stats();
    r.add(
        S,
        format!("10% loss, {periods} rounds: members wrongly declared dead"),
        (after.false_deaths - before.false_deaths) as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "10% loss: wrong suspicions per member per round",
        (after.false_suspicions - before.false_suspicions) as f64 / (n * u64::from(periods)) as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "10% loss: messages per member per round",
        (after.messages - before.messages) as f64 / (n * u64::from(periods)) as f64,
        "",
        // A lost ping or ack costs up to 12 more messages (ping-req, the
        // helpers' pings and acks, forwarded acks): about 2 + 0.19 × 12.
        Limit::AtMost(5.0),
    );
    r.add(
        S,
        "run time (wall clock)",
        start.elapsed().as_secs_f64(),
        "s",
        Limit::AtMost(30.0 * (n as f64 / 1000.0).powi(2).max(1.0) * args.time_factor),
    );
}

/// What one run of the heterogeneous scenario measured.
struct Hetero {
    converged: Option<Duration>,
    healthy_suspicions: f64,
    slow_suspicions: f64,
    false_deaths: u64,
    messages: f64,
    cross_site: f64,
    inside: Option<Duration>,
    across: Option<Duration>,
    site_detected: Option<Duration>,
    site_failure: Option<Duration>,
}

/// One run of the heterogeneous scenario with `config`: `n` members in
/// three sites (1 ms inside a site, 80 to 150 ms between sites), one member
/// in eight slow (5 to 10 times the handling time, and a stall of 0.5 to
/// 2.5 rounds about every 10 rounds), 5% of messages lost once the views
/// converged. Then one healthy member crashes, and finally a whole site.
fn hetero_run(args: &Args, config: &Config) -> Hetero {
    const SITES: [&str; 3] = ["a", "b", "c"];
    let n = args.members();
    let period = NetConfig::default().round;
    let net = NetConfig {
        latency_min: Duration::from_millis(1),
        latency_max: Duration::from_millis(1),
        site_latency_min: Duration::from_millis(80),
        site_latency_max: Duration::from_millis(150),
        handling: Duration::from_micros(200),
        // The membership scenario measures bytes; this one skips the
        // encoding, which takes most of the simulation's time.
        encode: false,
        ..NetConfig::default()
    };
    let mut sim = Sim::new(args.seed, net);
    for id in 0..n {
        sim.add_in_site(id, config.clone(), SITES[id as usize % 3]);
    }
    sim.start(0, vec![]);
    let mut rng = Rng::new(args.seed);
    for id in 1..n {
        sim.run_for(Duration::from_millis(20));
        sim.start(id, vec![Sim::addr(rng.below(id))]);
    }
    let converged = sim.run_until_true(period * 120, period / 2, Sim::converged);
    for id in (0..n).filter(|id| id % 8 == 3) {
        sim.slow_down(
            id,
            Slowness {
                factor: 5.0 + 5.0 * rng.unit(),
                stall_every: Duration::from_secs(10),
                stall_min: Duration::from_millis(500),
                stall_max: Duration::from_millis(2500),
            },
        );
    }
    sim.set_loss(0.05);

    let periods = 60;
    let before = sim.stats().clone();
    sim.run_for(period * periods);
    let after = sim.stats().clone();
    let per = |now: u64, then: u64| (now - then) as f64 / (n * u64::from(periods)) as f64;
    let suspicions = per(after.false_suspicions, before.false_suspicions);
    let slow_suspicions = per(
        after.false_suspicions_of_slow,
        before.false_suspicions_of_slow,
    );
    let messages = after.messages - before.messages;

    // A healthy member of site a crashes.
    let victim = loop {
        let id = 3 * rng.below(n / 3);
        if !sim.is_slow(id) {
            break id;
        }
    };
    let since = sim.now();
    sim.crash(victim);
    let limit = period * 120;
    let detected = sim.run_until_true(limit, period / 10, |s| s.all_dropped(victim));
    let (inside, across) = sim.drop_times(victim, since);

    // Then all of site b.
    let site_b: Vec<_> = (0..n).filter(|id| id % 3 == 1).collect();
    for &id in &site_b {
        sim.crash(id);
    }
    let since = sim.now();
    let site_failure = sim.run_until_true(period * 300, period / 2, |s| {
        site_b.iter().all(|&v| s.all_dropped(v))
    });
    // When every member of the site had been declared dead by someone.
    let site_detected = site_failure.and_then(|_| {
        let mut first = std::collections::BTreeMap::new();
        for r in sim.records().iter().filter(|r| r.at >= since) {
            if let noxerve_membership::Event::Died(v) = r.event {
                first.entry(v).or_insert(r.at - since);
            }
        }
        let all = site_b.iter().all(|v| first.contains_key(v));
        all.then(|| first.values().copied().max().unwrap_or_default())
    });
    Hetero {
        converged,
        healthy_suspicions: suspicions - slow_suspicions,
        slow_suspicions,
        false_deaths: sim.stats().false_deaths,
        messages: messages as f64 / (n * u64::from(periods)) as f64,
        cross_site: (after.cross_site_messages - before.cross_site_messages) as f64
            / messages as f64,
        inside: detected.map(|_| inside),
        across: detected.map(|_| across),
        site_detected,
        site_failure,
    }
}

/// Membership on heterogeneous nodes and networks (see `hetero_run`), with
/// the defaults (local health awareness, site-aware probing, learned
/// rounds) and with all three off. The limits apply to the defaults; the
/// run without them is reported for comparison.
fn heterogeneous(args: &Args, r: &mut Report) {
    const ON: &str = "heterogeneous";
    const OFF: &str = "heterogeneous, features off";
    let n = args.members();
    let start = Instant::now();
    let config = Config::default();
    let off = hetero_run(args, &Config::uniform());
    let on = hetero_run(args, &config);
    let period = NetConfig::default().round;
    let secs = |d: Option<Duration>, limit: f64| {
        d.map_or(limit + 1.0, |d| d.as_secs_f64() / period.as_secs_f64())
    };

    // Bounds, in rounds: the single-crash bound of the membership scenario,
    // plus ceil(1 / share) rounds for the verdict to cross sites. For a
    // whole site of l members: (ln l + 5) / share rounds until all of them
    // were probed from outside, plus the single-crash bound, until each of
    // them is declared dead by someone. Every suspect's observers give
    // their verdicts on their own and pass them on, so the last verdicts
    // reach everyone within the spread of a single crash, 4 × ceil(log10 n)
    // rounds, after that.
    let share = config.cross_site_share;
    let crash_bound = crash_bound(&config, n);
    let cross_bound = crash_bound + (1.0 / share).ceil();
    let site_bound = ((n as f64 / 3.0).ln() + 5.0) / share + crash_bound;
    let site_all_bound = site_bound + 4.0 * (n as f64).log10().ceil();

    for (s, h) in [(OFF, &off), (ON, &on)] {
        let limited = |l: Limit| if s == ON { l } else { Limit::Report };
        r.add(
            s,
            "views converge after the last join",
            secs(h.converged, 120.0),
            "rounds",
            limited(Limit::AtMost(90.0)),
        );
        r.add(
            s,
            "wrong suspicions of healthy members per member per round",
            h.healthy_suspicions,
            "",
            limited(Limit::AtMost(0.003)),
        );
        r.add(
            s,
            "wrong suspicions of slow members per member per round",
            h.slow_suspicions,
            "",
            Limit::Report,
        );
        r.add(
            s,
            "members wrongly declared dead",
            h.false_deaths as f64,
            "",
            limited(Limit::AtMost(0.0)),
        );
        r.add(
            s,
            "messages per member per round",
            h.messages,
            "",
            limited(Limit::AtMost(4.0)),
        );
        r.add(
            s,
            "share of messages between sites",
            h.cross_site,
            "",
            limited(Limit::AtMost(share + 0.05)),
        );
        r.add(
            s,
            "a crash: dropped by every member of its site after",
            secs(h.inside, cross_bound),
            "rounds",
            limited(Limit::AtMost(crash_bound)),
        );
        r.add(
            s,
            "a crash: dropped by every member of the other sites after",
            secs(h.across, cross_bound),
            "rounds",
            limited(Limit::AtMost(cross_bound)),
        );
        r.add(
            s,
            "a whole site fails: each of its members declared dead after",
            secs(h.site_detected, 300.0),
            "rounds",
            limited(Limit::AtMost(site_bound)),
        );
        r.add(
            s,
            "a whole site fails: all of it dropped by everyone after",
            secs(h.site_failure, 300.0),
            "rounds",
            limited(Limit::AtMost(site_all_bound)),
        );
    }
    r.add(
        ON,
        "run time, both runs (wall clock)",
        start.elapsed().as_secs_f64(),
        "s",
        Limit::AtMost(120.0 * (n as f64 / 1000.0).powi(2).max(1.0) * args.time_factor),
    );
}

fn main() {
    let args = Args::parse();
    assert!(args.nodes >= 10, "use at least 10 nodes");
    assert!(args.members() >= 10, "use at least 10 members");
    let mut report = Report { checks: Vec::new() };
    let start = Instant::now();
    load_balance(&args, &mut report);
    churn(&args, &mut report);
    weights_and_needs(&args, &mut report);
    balancing(&args, &mut report);
    membership(&args, &mut report);
    if !args.skip_heterogeneous {
        heterogeneous(&args, &mut report);
    }
    report.add(
        "total",
        "run time",
        start.elapsed().as_secs_f64(),
        "s",
        Limit::Report,
    );

    let md = report.markdown(&args);
    print!("{md}");
    if let Some(path) = &args.summary {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open summary file");
        writeln!(f, "{md}").expect("write summary");
    }
    if let Some(path) = &args.json {
        std::fs::write(path, report.json(&args)).expect("write json");
    }
    let failed = report.checks.iter().filter(|c| !c.passed()).count();
    if failed > 0 {
        eprintln!("{failed} check(s) failed");
        std::process::exit(1);
    }
}
