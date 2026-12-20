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
//! Starved groups of 300 or more also run both with nobody joining; with
//! nobody crashed, they measure whether each refutation spreads at least
//! as fast as the suspicion it answers.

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
/// The age, in rounds since each began, at which a refutation's reach is
/// compared with its suspicion's.
const AGE: u32 = 16;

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
/// many others declared it dead. With `reach`, also the refutations
/// that reached at least as many members as the suspicion they answer,
/// [`AGE`] rounds after each began, and the refutations compared.
fn nobody_crashes(seed: u64, n: u64, setting: Setting, count: u64, reach: bool) -> [u64; 5] {
    let mut sim = group(seed, n, setting);
    let mut rng = Rng::new(seed ^ 0x202);
    let before = sim.stats().clone();
    let mut seen = sim.records().len();
    let mut next = n;
    let mut guests: Option<(Range<WorkerId>, Duration)> = None;
    let end = sim.now() + round() * WATCHED;
    let mut race = Race::new(&sim, n, sim.records().len());
    while sim.now() < end {
        sim.run_for(round() / 10);
        if reach {
            race.step(&sim, sim.now() + round() * AGE <= end);
        }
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
    [dead[0], dead[1], suspicions, race.ahead, race.compared]
}

/// When a suspicion was heard, of which incarnation, and by whom.
type Heard = (Duration, u64, WorkerId);

/// Refutations racing the suspicions they answer: for each member of the
/// first `n`, when others suspected it since it last refuted, and at which
/// incarnation; and the refutations not yet [`AGE`] rounds old.
struct Race {
    n: u64,
    seen: usize,
    incarnations: Vec<u64>,
    suspected: Vec<Vec<Heard>>,
    /// (member, incarnation, refuted at, the suspicions heard of it).
    open: Vec<(WorkerId, u64, Duration, Vec<Heard>)>,
    ahead: u64,
    compared: u64,
}

impl Race {
    fn new(sim: &Sim, n: u64, seen: usize) -> Self {
        Race {
            n,
            seen,
            incarnations: (0..n).map(|id| sim.member(id).incarnation()).collect(),
            suspected: vec![Vec::new(); n as usize],
            open: Vec::new(),
            ahead: 0,
            compared: 0,
        }
    }

    /// Takes in what happened since the last step; with `start`, follows
    /// the refutations made since.
    fn step(&mut self, sim: &Sim, start: bool) {
        for r in &sim.records()[self.seen..] {
            if let Event::Suspected(v) = r.event
                && v < self.n
                && !sim.is_slow(r.observer)
            {
                // The incarnation suspected, as the observer holds it now.
                let Some(held) = sim.member(r.observer).member(v) else {
                    continue;
                };
                let heard = (r.at, held.incarnation, r.observer);
                self.suspected[v as usize].push(heard);
                for o in self.open.iter_mut().filter(|o| o.0 == v) {
                    o.3.push(heard);
                }
            }
        }
        self.seen = sim.records().len();
        let now = sim.now();
        for v in sim.running().into_iter().filter(|&v| v < self.n) {
            let incarnation = sim.member(v).incarnation();
            let i = v as usize;
            if incarnation > self.incarnations[i] {
                self.incarnations[i] = incarnation;
                let times = std::mem::take(&mut self.suspected[i]);
                if start && !times.is_empty() {
                    self.open.push((v, incarnation, now, times));
                }
            }
        }
        // Among the members that keep up: a starved one lags behind any
        // news by its own backlog.
        let keeping_up = |id: WorkerId| !sim.is_slow(id);
        let others = sim
            .running()
            .into_iter()
            .filter(|&id| keeping_up(id))
            .count();
        let others = (others as f64).max(1.0);
        let age = round() * AGE;
        let mut open = std::mem::take(&mut self.open);
        open.retain(|(v, incarnation, at, times)| {
            if now < *at + age {
                return true;
            }
            let holds = sim
                .running()
                .into_iter()
                .filter(|&id| id != *v && keeping_up(id))
                .filter(|&id| {
                    sim.member(id)
                        .member(*v)
                        .is_some_and(|m| m.incarnation >= *incarnation)
                })
                .count() as f64;
            // The members that suspected the incarnation it answers, the one
            // below, each once. An older suspicion of a starved member that
            // still spreads was answered by an earlier refutation.
            let answered = times.iter().filter(|h| h.1 + 1 == *incarnation);
            let Some(began) = answered.clone().map(|h| h.0).min() else {
                return false;
            };
            let by = began + age;
            let accused = answered
                .filter(|&&(t, ..)| t <= by)
                .map(|&(.., o)| o)
                .collect::<std::collections::BTreeSet<_>>()
                .len() as f64;
            self.compared += 1;
            self.ahead += u64::from(holds / others >= accused / others);
            false
        });
        self.open = open;
    }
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
            if setting == Setting::Starved && n >= 300 {
                after_a_crash(r, n, setting, 0, seeds.clone());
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
        // Deaths must still get through the refutations of starved members:
        // passing every raise of an incarnation first held a crash up for
        // 73.8 rounds at 1,000 and 259 at 3,000. A known excess: at 3,000
        // the slowest takes 51.2 rounds (#158), more than the calm bound,
        // because each worker passes on only so much per round and a
        // starved suspect's own backlog delays its refutation by about 20
        // rounds. An extra gossip frame a round under any backlog cuts it to
        // 32 rounds, but the frames go out in a calm group too: 92% more
        // bytes there with two. Counted on failure news alone, they leave a
        // calm group as it is but cut the crash only to 43 rounds with two.
        Setting::Starved if count == 0 && n <= 3_000 => {
            Limit::AtMost(1.5 * slowest_bound(&Config::default(), n))
        }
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
    let mut sum = [0; 5];
    let watched = n * (seeds.end - seeds.start);
    let reach = setting == Setting::Starved && count == 0 && n >= 300;
    for seed in seeds {
        let run = nobody_crashes(seed, n, setting, count, reach);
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
            // about 8 of 3,000 in 200 rounds, over seeds 201 to 208 (31
            // before a raise of incarnation went ahead of failure news
            // where an accusation was heard; #158, #147). Reported until
            // then, so that nobody takes it for met.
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
    // A refutation must spread at least as fast as the suspicion it
    // answers, to everyone the suspicion can reach: AGE rounds after a
    // member raises its incarnation to K, at least as many members that
    // keep up hold K as had suspected K - 1 within AGE rounds of its first
    // suspicion. It holds for every refutation at 300 and 1,000 starved
    // members, and for 99.1% to 99.5% at 3,000. The few behind are answers to a suspicion that reached
    // only a few hundred members: the refutation goes ahead of failure news
    // only where an accusation was heard, so most of its relays land on
    // members that pass it on as plain news, and it finds the last
    // accusers by chance. Each one traced was held by every accuser 8
    // rounds later. Above 3,000 it is reported.
    let [.., ahead, compared] = sum;
    if reach && compared > 0 {
        let limit = if (300..=3_000).contains(&n) {
            Limit::AtLeast(0.95)
        } else {
            Limit::Report
        };
        let metric = format!(
            "{what}, nobody crashed: refutations as far as their suspicion {AGE} rounds on"
        );
        r.add(S, metric, ahead as f64 / compared as f64, "", limit);
    }
}
