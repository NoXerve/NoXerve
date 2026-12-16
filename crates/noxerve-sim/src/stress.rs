//! Three stress scenarios for failure detection, run against today's
//! detector (SWIM with Lifeguard's local health, timeouts and suspicion
//! confirmations: `Config::default()`). They are the baseline that a
//! detector counting rounds instead of time must match or beat:
//!
//! - **Starved observers.** One member in ten is starved of CPU: it takes
//!   50 times as long to handle each message and stalls for 2 to 6 periods
//!   about every 5 periods; half of the stalls pause the whole process.
//!   Starved members miss answers that did arrive, and accuse healthy
//!   members for it.
//! - **Lossy and flapping links.** One member in a hundred loses 80% of the
//!   messages sent to it; another one in a hundred has a link that goes
//!   down for 2 periods and up for 3, over and over. Both keep running, so
//!   every verdict against them is false.
//! - **A uniformly slowed cluster.** Every link and every member is slower
//!   by the same factor (latency and handling time), while the timers stay
//!   as configured.
//!
//! Each scenario starts a cluster of `--members` members, applies the
//! stress, runs 100 periods, then crashes one healthy member while the
//! stress goes on. It reports the false-positive rate (wrong suspicions per
//! member per period, and members wrongly declared dead), the detection
//! latency in protocol periods (to the first suspicion, the first death
//! verdict, and until every healthy member dropped the crashed one; the
//! impaired members, which hear less, are reported apart), and
//! dissemination (from the first verdict until every healthy member has
//! it, and the messages each member sends per period).

use crate::Args;
use crate::membership::{convergence_bound, join_all, periods};
use crate::report::{Limit, Report};
use noxerve_membership::sim::{NetConfig, Sim, Slowness, Stats};
use noxerve_membership::{Config, Event, Rng};
use noxerve_placement::WorkerId;
use std::collections::BTreeSet;
use std::time::Duration;

/// Periods of stress before the crash.
const STRESSED: u32 = 100;
/// The longest wait for every member to drop the crashed one, in periods.
const DETECT_LIMIT: u32 = 300;

/// Which scenario.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stress {
    Starved,
    Lossy,
    Slowed(u32),
}

impl Stress {
    fn scenario(self) -> &'static str {
        match self {
            Stress::Starved => "stress: starved observers",
            Stress::Lossy => "stress: lossy, flapping links",
            Stress::Slowed(10) => "stress: cluster slowed ×10",
            Stress::Slowed(100) => "stress: cluster slowed ×100",
            Stress::Slowed(_) => "stress: cluster slowed",
        }
    }
}

/// The network every scenario starts from: 1 to 10 ms, 0.2 ms to handle a
/// message, no encoding.
fn base_net() -> NetConfig {
    NetConfig {
        handling: Duration::from_micros(200),
        encode: false,
        ..NetConfig::default()
    }
}

/// A flapping member's link: down for `down` tenths of a period, up for
/// `up`, starting at `phase` into the cycle.
struct Flap {
    id: WorkerId,
    phase: u32,
}

const FLAP_DOWN: u32 = 20;
const FLAP_UP: u32 = 30;

/// Runs `sim` for `steps` tenths of a period, flapping the links in
/// `flaps`, and stops early once `done` holds (checked every tenth).
/// Returns how many tenths passed when `done` first held.
fn step(
    sim: &mut Sim,
    config: &Config,
    flaps: &[Flap],
    tenth: &mut u32,
    steps: u32,
    mut done: impl FnMut(&Sim) -> bool,
) -> Option<u32> {
    let slice = config.probe_interval / 10;
    for i in 0..steps {
        if done(sim) {
            return Some(i);
        }
        for f in flaps {
            let at = (*tenth + f.phase) % (FLAP_DOWN + FLAP_UP);
            sim.isolate(f.id, at < FLAP_DOWN);
        }
        sim.run_for(slice);
        *tenth += 1;
    }
    done(sim).then_some(steps)
}

/// Whether every member of `members` but `subject` dropped `subject` from
/// its view.
fn dropped_by(sim: &Sim, members: &BTreeSet<WorkerId>, subject: WorkerId) -> bool {
    members.iter().all(|&m| {
        m == subject
            || !sim
                .member(m)
                .status(subject)
                .is_some_and(noxerve_membership::Status::in_view)
    })
}

fn sum_of(map: &std::collections::BTreeMap<WorkerId, u64>, set: &BTreeSet<WorkerId>) -> u64 {
    map.iter()
        .filter(|(w, _)| set.contains(w))
        .map(|(_, c)| c)
        .sum()
}

fn distinct(
    after: &std::collections::BTreeMap<WorkerId, u64>,
    before: &std::collections::BTreeMap<WorkerId, u64>,
    set: &BTreeSet<WorkerId>,
) -> u64 {
    set.iter()
        .filter(|w| after.get(w).copied().unwrap_or(0) > before.get(w).copied().unwrap_or(0))
        .count() as u64
}

pub fn run(args: &Args, r: &mut Report, stress: Stress) {
    let s = stress.scenario();
    let n = args.members();
    let config = Config::default();
    let period = config.probe_interval;
    let p = |d: Duration| periods(d, &config);
    let bound = convergence_bound(n);
    let (mut sim, converged) = join_all(args.seed, n, &config, base_net(), |_| None, bound * 2);
    r.add(
        s,
        format!("{n} members: views converge after the last join"),
        p(converged.unwrap_or(period * (bound * 2 + 1))),
        "periods",
        Limit::AtMost(bound as f64),
    );

    // The stress.
    let mut rng = Rng::new(args.seed ^ 0x57e5);
    let mut impaired = BTreeSet::new();
    let mut flaps = Vec::new();
    match stress {
        Stress::Starved => {
            for id in 0..n {
                if rng.chance(0.1) {
                    impaired.insert(id);
                    sim.slow_down(
                        id,
                        Slowness {
                            factor: 50.0,
                            stall_every: period * 5,
                            stall_min: period * 2,
                            stall_max: period * 6,
                        },
                    );
                }
            }
        }
        Stress::Lossy => {
            let count = (n / 100).max(1);
            while impaired.len() < 2 * count as usize {
                let id = rng.below(n);
                if impaired.insert(id) {
                    if impaired.len() <= count as usize {
                        sim.set_ingress_loss(id, 0.8);
                    } else {
                        flaps.push(Flap {
                            id,
                            phase: rng.below(u64::from(FLAP_DOWN + FLAP_UP)) as u32,
                        });
                    }
                }
            }
        }
        Stress::Slowed(factor) => {
            let base = base_net();
            let f = f64::from(factor);
            sim.set_net(NetConfig {
                latency_min: base.latency_min.mul_f64(f),
                latency_max: base.latency_max.mul_f64(f),
                site_latency_min: base.site_latency_min.mul_f64(f),
                site_latency_max: base.site_latency_max.mul_f64(f),
                handling: base.handling.mul_f64(f),
                ..base
            });
        }
    }
    let healthy: BTreeSet<WorkerId> = (0..n).filter(|w| !impaired.contains(w)).collect();

    let before = sim.stats().clone();
    let mut tenth = 0;
    step(&mut sim, &config, &flaps, &mut tenth, STRESSED * 10, |_| {
        false
    });
    let after = sim.stats().clone();
    let member_periods = (n * u64::from(STRESSED)) as f64;
    let rate = |set: &BTreeSet<WorkerId>, a: &Stats, b: &Stats| {
        (sum_of(&a.false_suspicions_of, set) - sum_of(&b.false_suspicions_of, set)) as f64
            / member_periods
    };
    let label = match stress {
        Stress::Starved => "starved",
        Stress::Lossy => "lossy or flapping",
        Stress::Slowed(_) => "",
    };
    r.add(
        s,
        format!("{STRESSED} periods: wrong suspicions of healthy members per member per period"),
        rate(&healthy, &after, &before),
        "",
        Limit::Report,
    );
    r.add(
        s,
        "healthy members wrongly declared dead",
        distinct(&after.false_deaths_of, &before.false_deaths_of, &healthy) as f64,
        "",
        Limit::Report,
    );
    r.add(
        s,
        "wrong death verdicts on healthy members (all observers)",
        (sum_of(&after.false_deaths_of, &healthy) - sum_of(&before.false_deaths_of, &healthy))
            as f64,
        "",
        Limit::Report,
    );
    if !impaired.is_empty() {
        r.add(
            s,
            format!("wrong suspicions of {label} members per member per period"),
            rate(&impaired, &after, &before),
            "",
            Limit::Report,
        );
        r.add(
            s,
            format!(
                "{label} members wrongly declared dead, of {}",
                impaired.len()
            ),
            distinct(&after.false_deaths_of, &before.false_deaths_of, &impaired) as f64,
            "",
            Limit::Report,
        );
    }
    r.add(
        s,
        "messages per member per period",
        (after.messages - before.messages) as f64 / member_periods,
        "",
        Limit::Report,
    );

    // A healthy member crashes while the stress goes on.
    let victim = loop {
        let id = rng.below(n);
        if healthy.contains(&id) {
            break id;
        }
    };
    let since = sim.now();
    sim.crash(victim);
    let mut healthy_done = None;
    let done = step(
        &mut sim,
        &config,
        &flaps,
        &mut tenth,
        DETECT_LIMIT * 10,
        |sim| {
            if healthy_done.is_none() && dropped_by(sim, &healthy, victim) {
                healthy_done = Some(sim.now() - since);
            }
            sim.all_dropped(victim)
        },
    );
    let first = |want: fn(&Event, WorkerId) -> bool| {
        sim.records()
            .iter()
            .filter(|r| r.at >= since && want(&r.event, victim))
            .map(|r| p(r.at - since))
            .next()
    };
    let suspected = first(|e, v| matches!(e, Event::Suspected(s) if *s == v));
    let died = first(|e, v| matches!(e, Event::Died(s) if *s == v));
    let healthy_done = healthy_done.map(p);
    let all = done.map(|t| f64::from(t) / 10.0);
    let missing = f64::from(DETECT_LIMIT + 1);
    r.add(
        s,
        "a crash: first suspected after",
        suspected.unwrap_or(missing),
        "periods",
        Limit::Report,
    );
    r.add(
        s,
        "a crash: first declared dead after",
        died.unwrap_or(missing),
        "periods",
        Limit::Report,
    );
    r.add(
        s,
        "a crash: dropped by every healthy member after",
        healthy_done.unwrap_or(missing),
        "periods",
        // Every scenario must still detect a crash.
        Limit::AtMost(f64::from(DETECT_LIMIT)),
    );
    if !impaired.is_empty() {
        r.add(
            s,
            format!("a crash: dropped by every member, {label} ones included, after"),
            all.unwrap_or(missing),
            "periods",
            Limit::Report,
        );
    }
    r.add(
        s,
        "dissemination: from the first verdict to every healthy member",
        match (healthy_done, died) {
            (Some(a), Some(d)) => (a - d).max(0.0),
            _ => missing,
        },
        "periods",
        Limit::Report,
    );
}
