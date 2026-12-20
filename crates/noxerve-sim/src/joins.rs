//! Members that join while another one is suspected, such as the workers
//! that replace a lost one before its group declared it dead.
//!
//! What a verdict needs must not grow with them, and they must not bring
//! wrong verdicts. The scenario runs groups of 3, 5, 30, 300 and `--members`
//! members, each with one newcomer and with many, under four settings:
//!
//! - **calm**: no loss;
//! - **lossy**: 10% of all messages are lost;
//! - **slow**: 5% of all messages are lost, and one member in eight, at
//!   least one, is slow as in the heterogeneous scenario;
//! - **starved**: one member in eight, at least one, is starved as in the
//!   stress scenario, so that it is sometimes declared dead while it runs.
//!
//! It measures two things. After a **crash**, the newcomers join as soon as
//! somebody suspects the crashed member: the rounds from there until a
//! member declares it dead, and until every member that was there dropped
//! it. With **nobody
//! crashed**, newcomers join at every wrong suspicion and leave 20 rounds
//! later: the members that keep running and are declared dead all the same.

use crate::Args;
use crate::membership::{convergence_bound, join_all, round, rounds, slowest_bound};
use crate::report::{Limit, Report};
use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Event, Rng, Status};
use noxerve_placement::WorkerId;
use std::ops::Range;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
pub enum Setting {
    Calm,
    Lossy,
    Slow,
    Starved,
}

impl Setting {
    const ALL: [Setting; 4] = [
        Setting::Calm,
        Setting::Lossy,
        Setting::Slow,
        Setting::Starved,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Setting::Calm => "calm",
            Setting::Lossy => "lossy",
            Setting::Slow => "slow",
            Setting::Starved => "starved",
        }
    }
}

/// The sizes of the groups: 3, 5, 30 and 300 members as far as they are
/// smaller than the largest, and the largest.
pub fn sizes(args: &Args) -> Vec<u64> {
    let most = args.members();
    let mut sizes = vec![3, 5, 30, 300];
    sizes.retain(|&n| n < most);
    sizes.push(most);
    sizes
}

/// How many runs, with seeds of their own, a group of `n` members gets when
/// the largest has `members`: about as many members in all whatever their
/// size.
pub fn runs(n: u64, members: u64) -> u64 {
    (members / n).clamp(1, 200)
}

/// How long newcomers stay when nobody crashed, in rounds.
const STAY: u32 = 20;
/// How long a group is watched when nobody crashed, in rounds.
const WATCHED: u32 = 200;
/// The longest wait for a verdict, in rounds.
const LIMIT: u32 = 300;

/// A converged group of `n` members under `setting`.
pub fn group(seed: u64, n: u64, setting: Setting) -> Sim {
    let net = NetConfig {
        handling: Duration::from_micros(200),
        encode: false,
        ..NetConfig::default()
    };
    let config = Config::default();
    let (mut sim, converged) = join_all(seed, n, &config, net, |_| None, convergence_bound(n) * 3);
    assert!(converged.is_some(), "{n} members converge");
    let mut rng = Rng::new(seed ^ 0x510e);
    let slowness = match setting {
        Setting::Calm => None,
        Setting::Lossy => {
            sim.set_loss(0.10);
            None
        }
        Setting::Slow => {
            sim.set_loss(0.05);
            Some(Slowness {
                factor: 5.0 + 5.0 * rng.unit(),
                stall_every: round() * 10,
                stall_min: round() / 2,
                stall_max: round() * 5 / 2,
            })
        }
        Setting::Starved => Some(Slowness {
            factor: 50.0,
            stall_every: round() * 5,
            stall_min: round() * 2,
            stall_max: round() * 6,
        }),
    };
    if let Some(slowness) = slowness {
        for id in (0..n).filter(|id| id % 8 == 2) {
            sim.slow_down(id, slowness.clone());
        }
    }
    sim
}

/// `count` newcomers with ids from `next` join, one every 5 ms, each
/// through one of the first `n` members that runs.
fn join(sim: &mut Sim, rng: &mut Rng, n: u64, next: &mut WorkerId, count: u64) {
    let running: Vec<WorkerId> = sim.running().into_iter().filter(|&id| id < n).collect();
    for _ in 0..count {
        let through = running[rng.below(running.len() as u64) as usize];
        sim.add(*next, Config::default());
        sim.start(*next, vec![Sim::addr(through)]);
        *next += 1;
        sim.run_for(Duration::from_millis(5));
    }
}

fn suspected(sim: &Sim, seen: &mut usize, id: Option<WorkerId>) -> bool {
    let new = &sim.records()[*seen..];
    let found = new
        .iter()
        .any(|r| matches!(r.event, Event::Suspected(s) if id.is_none_or(|id| id == s)));
    *seen = sim.records().len();
    found
}

/// The rounds from the first suspicion of a crashed member to the first
/// verdict, and until every member that was there dropped it, when `count`
/// newcomers join at that suspicion.
fn crash(seed: u64, n: u64, setting: Setting, count: u64) -> (f64, f64) {
    let mut sim = group(seed, n, setting);
    let mut rng = Rng::new(seed ^ 0x101);
    let mut seen = sim.records().len();
    // Not the slow ones: what is measured is how their peers decide.
    let victim = loop {
        let id = rng.below(n);
        if !sim.is_slow(id) {
            break id;
        }
    };
    sim.crash(victim);
    let limit = sim.now() + round() * LIMIT;
    while !suspected(&sim, &mut seen, Some(victim)) && sim.now() < limit {
        sim.run_for(round() / 10);
    }
    let since = sim.now();
    join(&mut sim, &mut rng, n, &mut n.clone(), count);
    let dropped = |s: &Sim| {
        (0..n)
            .filter(|&id| id != victim)
            .all(|id| !s.member(id).status(victim).is_some_and(Status::in_view))
    };
    while !dropped(&sim) && sim.now() < limit {
        sim.run_for(round() / 10);
    }
    let first = sim
        .records()
        .iter()
        .find(|r| r.event == Event::Died(victim))
        .map_or(limit, |r| r.at);
    (rounds(first - since), rounds(sim.now() - since))
}

/// The members that others declared dead while they ran, healthy and slow
/// ones, when `count` newcomers join at every wrong suspicion and leave
/// [`STAY`] rounds later; and the suspicions. A member counts once, however
/// many others declared it dead.
fn nobody_crashes(seed: u64, n: u64, setting: Setting, count: u64) -> [u64; 3] {
    let mut sim = group(seed, n, setting);
    let mut rng = Rng::new(seed ^ 0x202);
    let before = sim.stats().clone();
    let mut seen = sim.records().len();
    let mut next = n;
    let mut guests: Option<(Range<WorkerId>, Duration)> = None;
    let end = sim.now() + round() * WATCHED;
    while sim.now() < end {
        sim.run_for(round() / 10);
        let anyone = suspected(&sim, &mut seen, None);
        match &guests {
            Some((ids, until)) if sim.now() >= *until => {
                for id in ids.clone() {
                    sim.leave(id);
                }
                guests = None;
            }
            None if anyone => {
                let first = next;
                join(&mut sim, &mut rng, n, &mut next, count);
                guests = Some((first..next, sim.now() + round() * STAY));
            }
            _ => {}
        }
    }
    let after = sim.stats();
    let mut dead = [0; 2];
    for (id, deaths) in &after.false_deaths_of {
        if before.false_deaths_of.get(id) != Some(deaths) {
            dead[usize::from(sim.is_slow(*id))] += 1;
        }
    }
    let suspicions = after.false_suspicions - before.false_suspicions;
    [dead[0], dead[1], suspicions]
}

pub fn run(args: &Args, r: &mut Report) {
    for n in sizes(args) {
        for setting in Setting::ALL {
            let first = args.seed * 1_000;
            let seeds = first..first + runs(n, args.members());
            let many = n.clamp(10, 300);
            for count in [1, many] {
                after_a_crash(r, n, setting, count, seeds.clone());
            }
            if setting != Setting::Calm {
                for count in [0, 1, many] {
                    wrong_verdicts(r, n, setting, count, seeds.clone());
                }
            }
        }
    }
}

const S: &str = "joins during a suspicion";

/// Reports how long the verdict on a crashed member takes.
fn after_a_crash(r: &mut Report, n: u64, setting: Setting, count: u64, seeds: Range<u64>) {
    let (mut first, mut all): (Vec<f64>, Vec<f64>) =
        seeds.map(|seed| crash(seed, n, setting, count)).unzip();
    first.sort_by(f64::total_cmp);
    all.sort_by(f64::total_cmp);
    let middle = |v: &[f64]| v[v.len() / 2];
    let last = |v: &[f64]| v[v.len() - 1];
    let what = format!("{n} members, {count} join, {}", setting.name());
    // The bound of a crash with nobody joining, for the slowest run. A lost
    // message or a stall may cost a suspicion its confirmations.
    let bound = match setting {
        Setting::Calm => Limit::AtMost(slowest_bound(&Config::default(), n)),
        _ => Limit::Report,
    };
    for (metric, value, limit) in [
        ("first verdict, median", middle(&first), Limit::Report),
        ("first verdict, slowest", last(&first), Limit::Report),
        ("dropped by all, median", middle(&all), Limit::Report),
        ("dropped by all, slowest", last(&all), bound),
    ] {
        r.add(S, format!("{what}: {metric}"), value, "rounds", limit);
    }
}

/// Reports the members that were declared dead while they ran.
fn wrong_verdicts(r: &mut Report, n: u64, setting: Setting, count: u64, seeds: Range<u64>) {
    let mut sum = [0; 3];
    let watched = n * (seeds.end - seeds.start);
    for seed in seeds {
        let run = nobody_crashes(seed, n, setting, count);
        for (s, x) in sum.iter_mut().zip(run) {
            *s += x;
        }
    }
    let what = format!("{n} members, {count} join, {}", setting.name());
    for (metric, value) in ["healthy declared dead", "slow declared dead", "suspicions"]
        .into_iter()
        .zip(sum)
    {
        let limit = match metric {
            "healthy declared dead" => Limit::AtMost(0.0),
            // Starved members are not told from crashed ones for sure. A
            // few of the members watched are declared dead in 200 rounds;
            // more in a larger group, where a member hears of a refutation
            // later.
            // Above 1,000 members with nobody joining it is not met yet:
            // 58.6 ± 1.6 of 3,000 in 200 rounds, measured over 16 runs
            // (#158, #147). Reported until then, so that nobody takes it
            // for met.
            "slow declared dead" if setting == Setting::Starved && n > 1_000 && count == 0 => {
                Limit::Report
            }
            "slow declared dead" if setting == Setting::Starved => {
                let one_in = if n <= 1_000 { 100 } else { 50 };
                Limit::AtMost((watched / one_in) as f64)
            }
            "slow declared dead" => Limit::AtMost(0.0),
            _ => Limit::Report,
        };
        let metric = format!("{what}, nobody crashed: {metric}");
        r.add(S, metric, value as f64, "", limit);
    }
}
