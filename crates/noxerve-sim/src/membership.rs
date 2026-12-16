//! Membership on a simulated network: joins, a crash, loss, and then
//! heterogeneous nodes and networks. Every time is counted in protocol
//! periods (one probe interval of the default configuration).

use crate::Args;
use crate::report::{Limit, Report};
use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Rng};
use std::time::Duration;

/// `d` in protocol periods of `config`.
pub fn periods(d: Duration, config: &Config) -> f64 {
    d.as_secs_f64() / config.probe_interval.as_secs_f64()
}

/// The longest a cluster of `n` members may take to converge after the
/// last join, in periods: 20 per decimal digit of `n`.
pub fn convergence_bound(n: u64) -> u32 {
    (20.0 * (n as f64).log10().max(1.0)).ceil() as u32
}

/// Starts `n` members (ids `0..n`, `site(id)` for the site of each, if
/// any), each joining through a random member already in, one every 20 ms,
/// and runs until every view holds every member. Returns the simulator and
/// how long that took after the last join, `None` past `limit` periods.
pub fn join_all(
    seed: u64,
    n: u64,
    config: &Config,
    net: NetConfig,
    site: impl Fn(u64) -> Option<&'static str>,
    limit: u32,
) -> (Sim, Option<Duration>) {
    let period = config.probe_interval;
    let mut sim = Sim::new(seed, net);
    for id in 0..n {
        match site(id) {
            Some(s) => sim.add_in_site(id, config.clone(), s),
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
/// crashes, then 10% of all messages are lost.
pub fn membership(args: &Args, r: &mut Report) {
    const S: &str = "membership";
    let n = args.members();
    let config = Config::default();
    let period = config.probe_interval;
    let p = |d: Duration| periods(d, &config);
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
        "periods",
        Limit::AtMost(bound as f64),
    );

    // Load in a steady cluster.
    let steady = 30;
    let before = sim.stats().clone();
    sim.run_for(period * steady);
    let per_member = |now: u64, then: u64| (now - then) as f64 / (n * u64::from(steady)) as f64;
    r.add(
        S,
        "messages per member per period",
        per_member(sim.stats().messages, before.messages),
        "",
        Limit::AtMost(3.0),
    );
    r.add(
        S,
        "bytes per member per period, right after the joins",
        per_member(sim.stats().bytes, before.bytes),
        "B",
        Limit::Report,
    );

    // One member crashes.
    let mut rng = Rng::new(args.seed ^ 0xc4a5);
    let victim = rng.below(n);
    sim.crash(victim);
    // Bound: two periods to the first failed probe, the shortest suspicion
    // timeout (a crashed member is soon confirmed by many), then
    // 4 × ceil(log10 n) periods for the verdict to reach everyone.
    let spread = 4 * (n as f64).log10().ceil() as u32;
    let crash_bound = config.suspicion_timeout(n as usize) + period * (2 + spread);
    let detected = sim.run_until_true(crash_bound * 2, period / 10, |s| s.all_dropped(victim));
    r.add(
        S,
        "a crash: dropped by every member after",
        p(detected.unwrap_or(crash_bound * 2 + period)),
        "periods",
        Limit::AtMost(p(crash_bound)),
    );

    // 10% of all messages are lost.
    let lossy = 60;
    sim.set_loss(0.10);
    let before = sim.stats().clone();
    sim.run_for(period * lossy);
    let after = sim.stats();
    r.add(
        S,
        format!("10% loss, {lossy} periods: members wrongly declared dead"),
        (after.false_deaths - before.false_deaths) as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "10% loss: wrong suspicions per member per period",
        (after.false_suspicions - before.false_suspicions) as f64
            / ((n - 1) * u64::from(lossy)) as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "10% loss: messages per member per period",
        (after.messages - before.messages) as f64 / ((n - 1) * u64::from(lossy)) as f64,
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
    cross_site: f64,
    inside: Option<Duration>,
    across: Option<Duration>,
    site_detected: Option<Duration>,
    site_failure: Option<Duration>,
}

/// One run of the heterogeneous scenario with `config`: `n` members in
/// three sites (1 ms inside a site, 80 to 150 ms between sites), one member
/// in eight slow (5 to 10 times the handling time, and a stall of 0.5 to
/// 2.5 periods about every 10 periods), 5% of messages lost once the views
/// converged. Then one healthy member crashes, and finally a whole site.
fn hetero_run(args: &Args, config: &Config) -> Hetero {
    const SITES: [&str; 3] = ["a", "b", "c"];
    let n = args.members();
    let period = config.probe_interval;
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

    // A healthy member of site a crashes.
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
        messages: messages as f64 / (n * u64::from(steady)) as f64,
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
/// timeouts) and with all three off. The limits apply to the defaults; the
/// run without them is reported for comparison.
pub fn heterogeneous(args: &Args, r: &mut Report) {
    const ON: &str = "heterogeneous";
    const OFF: &str = "heterogeneous, features off";
    let n = args.members();
    let config = Config::default();
    let off = hetero_run(args, &Config::uniform());
    let on = hetero_run(args, &config);
    let period = config.probe_interval;
    let p = |d: Option<Duration>, limit: Duration| periods(d.unwrap_or(limit + period), &config);

    // Bounds: the single-crash bound of the membership scenario, plus
    // ceil(1 / share) periods for the verdict to cross sites. For a whole
    // site of l members: (ln l + 5) / share periods until all of them were
    // probed from outside, plus the single-crash bound, until each of them
    // is declared dead by someone. Spreading hundreds of verdicts at once
    // to everyone is limited by the gossip budget (16 updates per message)
    // and the full-list repairs, with site awareness or without: that part
    // is held to the run without it, with a quarter of slack.
    let share = config.cross_site_share;
    let spread = 4 * (n as f64).log10().ceil() as u32;
    let crash_bound = config.suspicion_timeout(n as usize) + period * (2 + spread);
    let cross_bound = crash_bound + period * (1.0 / share).ceil() as u32;
    let site_bound = period.mul_f64(((n as f64 / 3.0).ln() + 5.0) / share) + crash_bound;
    let site_all_bound = p(off.site_failure, period * 300) * 1.25;
    let converge_limit = period * convergence_bound(n) * 2;

    for (s, h) in [(OFF, &off), (ON, &on)] {
        let limited = |l: Limit| if s == ON { l } else { Limit::Report };
        r.add(
            s,
            "views converge after the last join",
            p(h.converged, converge_limit),
            "periods",
            limited(Limit::AtMost(1.5 * convergence_bound(n) as f64)),
        );
        r.add(
            s,
            "wrong suspicions of healthy members per member per period",
            h.healthy_suspicions,
            "",
            limited(Limit::AtMost(off.healthy_suspicions / 4.0)),
        );
        r.add(
            s,
            "wrong suspicions of slow members per member per period",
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
            "messages per member per period",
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
            p(h.inside, cross_bound),
            "periods",
            limited(Limit::AtMost(periods(crash_bound, &config))),
        );
        r.add(
            s,
            "a crash: dropped by every member of the other sites after",
            p(h.across, cross_bound),
            "periods",
            limited(Limit::AtMost(periods(cross_bound, &config))),
        );
        r.add(
            s,
            "a whole site fails: each of its members declared dead after",
            p(h.site_detected, period * 300),
            "periods",
            limited(Limit::AtMost(periods(site_bound, &config))),
        );
        r.add(
            s,
            "a whole site fails: all of it dropped by everyone after",
            p(h.site_failure, period * 300),
            "periods",
            limited(Limit::AtMost(site_all_bound)),
        );
    }
}
