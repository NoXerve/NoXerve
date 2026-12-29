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
//! nobody crashed, they measure how many of the members that suspected an
//! incarnation hold its refutation 16 rounds after it was made.

use crate::Args;
use crate::membership::{convergence_bound, join_all, round, rounds, slowest_bound};
use crate::report::{Limit, Report};
use noxerve_machine::Rng;
use noxerve_membership::sim::{NetConfig, Sim, Slowness};
use noxerve_membership::{Config, Event, Status};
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
        .any(|r| matches!(r.event, Event::Suspected(s, _) if id.is_none_or(|id| id == s)));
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
        .find(|r| matches!(r.event, Event::Died(v, _) if v == victim))
        .map_or(limit, |r| r.at);
    (rounds(first - since), rounds(sim.now() - since))
}

/// The members that others declared dead while they ran, healthy and slow
/// ones, when `count` newcomers join at every wrong suspicion and leave
/// [`STAY`] rounds later; and the suspicions. A member counts once, however
/// many others declared it dead. With `reach`, also how far the
/// refutations got among the members that suspected what they answer.
fn nobody_crashes(
    seed: u64,
    n: u64,
    setting: Setting,
    count: u64,
    reach: bool,
) -> ([u64; 3], Raced) {
    let mut sim = group(seed, n, setting);
    let mut rng = Rng::new(seed ^ 0x202);
    let before = sim.stats().clone();
    let mut seen = sim.records().len();
    let mut next = n;
    let mut guests: Option<(Range<WorkerId>, Duration)> = None;
    let end = sim.now() + round() * WATCHED;
    let mut race = Race::new(&sim, n);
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
    ([dead[0], dead[1], suspicions], race.raced)
}

/// When a suspicion began, of which incarnation, by whom, and whether that
/// member keeps up.
type Heard = (Duration, u64, WorkerId, bool);

/// What the race of refutations against their suspicions came to.
#[derive(Clone, Copy, Default)]
struct Raced {
    /// Members that keep up and suspected the incarnation a refutation
    /// answers, summed over the refutations, and those of them that held
    /// the refutation [`AGE`] rounds after it was made.
    accusers: u64,
    reached: u64,
    /// The same over every member that suspected it, starved ones too.
    accusers_all: u64,
    reached_all: u64,
    /// The refutations followed, and those no member was seen to accuse
    /// of the incarnation they answer.
    refutations: u64,
    unattributed: u64,
}

/// Refutations racing the suspicions they answer: for each member of the
/// first `n`, the suspicions of it begun since it last refuted; and the
/// refutations not yet [`AGE`] rounds old.
struct Race {
    n: u64,
    seen: usize,
    incarnations: Vec<u64>,
    suspected: Vec<Vec<Heard>>,
    /// (member, incarnation, refuted at, the suspicions begun of it).
    open: Vec<(WorkerId, u64, Duration, Vec<Heard>)>,
    raced: Raced,
}

impl Race {
    fn new(sim: &Sim, n: u64) -> Self {
        Race {
            n,
            seen: sim.suspicions().len(),
            incarnations: (0..n).map(|id| sim.member(id).incarnation()).collect(),
            suspected: vec![Vec::new(); n as usize],
            open: Vec::new(),
            raced: Raced::default(),
        }
    }

    /// Takes in what happened since the last step; with `start`, follows
    /// the refutations made since.
    fn step(&mut self, sim: &Sim, start: bool) {
        for s in &sim.suspicions()[self.seen..] {
            if s.suspect < self.n {
                let heard = (s.at, s.incarnation, s.observer, !sim.is_slow(s.observer));
                self.suspected[s.suspect as usize].push(heard);
                for o in self.open.iter_mut().filter(|o| o.0 == s.suspect) {
                    o.3.push(heard);
                }
            }
        }
        self.seen = sim.suspicions().len();
        let now = sim.now();
        for v in sim.running().into_iter().filter(|&v| v < self.n) {
            let incarnation = sim.member(v).incarnation();
            let i = v as usize;
            if incarnation > self.incarnations[i] {
                self.incarnations[i] = incarnation;
                let times = std::mem::take(&mut self.suspected[i]);
                if start {
                    self.open.push((v, incarnation, now, times));
                }
            }
        }
        let age = round() * AGE;
        let running: std::collections::BTreeSet<WorkerId> = sim.running().into_iter().collect();
        let raced = &mut self.raced;
        self.open.retain(|(v, incarnation, at, times)| {
            if now < *at + age {
                return true;
            }
            raced.refutations += 1;
            // The members that suspected the incarnation it answers, the one
            // below, each once, within AGE rounds of the first of them. An
            // older suspicion of a starved member that still spreads was
            // answered by an earlier refutation.
            let answered = times.iter().filter(|h| h.1 + 1 == *incarnation);
            let Some(began) = answered.clone().map(|h| h.0).min() else {
                raced.unattributed += 1;
                return false;
            };
            let accusers: std::collections::BTreeMap<WorkerId, bool> = answered
                .filter(|h| h.0 <= began + age)
                .map(|h| (h.2, h.3))
                .collect();
            for (&o, &keeps_up) in &accusers {
                let holds = running.contains(&o)
                    && sim
                        .member(o)
                        .member(*v)
                        .is_some_and(|m| m.incarnation >= *incarnation);
                raced.accusers_all += 1;
                raced.reached_all += u64::from(holds);
                if keeps_up {
                    raced.accusers += 1;
                    raced.reached += u64::from(holds);
                }
            }
            false
        });
    }
}

/// The starved runs with nobody joining, once, at `--members` members and
/// the seed asked for: the nightly check at 3,000 members.
pub fn starved(args: &Args, r: &mut Report) {
    let (n, first) = (args.members(), args.seed * 1_000);
    after_a_crash(r, n, Setting::Starved, 0, first..first + 1);
    wrong_verdicts(r, n, Setting::Starved, 0, first..first + 1, true);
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
                    wrong_verdicts(r, n, setting, count, seeds.clone(), false);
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
        // Deaths must still get through the refutations of starved members.
        // The bound is one and a half times the slowest calm bound: a chosen
        // factor, not a measured one. Passing every raise of an incarnation
        // ahead of failure news holds a crash up for 74 to 227 rounds at
        // 1,000 (bound 54) and 230 at 3,000 (bound 63); the rule takes 24 to
        // 27 rounds at 1,000 and 49 at 3,000, and the earlier one, which
        // passes a raise first only where the member was held suspected,
        // 21 to 28 and 53. A known excess at 3,000, over the calm bound:
        // each worker passes on only so much per round, and a starved
        // suspect's own backlog delays its refutation by about 20 rounds.
        // An extra gossip frame a round under any backlog cuts it to 32
        // rounds, but the frames go out in a calm group too: 92% more bytes
        // there with two. Counted on failure news alone, they leave a calm
        // group as it is but cut the crash only to 43 rounds with two.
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

/// Reports the members that were declared dead while they ran; `measured`
/// for the seeds the guard of false deaths at 3,000 members was measured
/// with.
fn wrong_verdicts(
    r: &mut Report,
    n: u64,
    setting: Setting,
    count: u64,
    seeds: Range<u64>,
    measured: bool,
) {
    let mut sum = [0; 3];
    let mut raced = Raced::default();
    let watched = n * (seeds.end - seeds.start);
    let reach = setting == Setting::Starved && count == 0 && n >= 300;
    for seed in seeds {
        let (run, race) = nobody_crashes(seed, n, setting, count, reach);
        for (s, x) in sum.iter_mut().zip(run) {
            *s += x;
        }
        raced.accusers += race.accusers;
        raced.reached += race.reached;
        raced.accusers_all += race.accusers_all;
        raced.reached_all += race.reached_all;
        raced.refutations += race.refutations;
        raced.unattributed += race.unattributed;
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
            // later. Above 1,000 members with nobody joining, see "declared
            // dead" below.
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
    if !reach {
        return;
    }
    // Declared dead while they ran, starved members included: they are
    // the ones accused. A regression guard at 3,000 members, held to one in
    // 200 of the members watched (15 a run): a chosen factor, not a bound
    // derived from a cause. Measured with `--seed` 201 to 208, simulator
    // seeds 201,000 to 208,000: with a raise of incarnation ahead of
    // failure news only where the member was held suspected, 27 to 34 a
    // run (mean 31); since it also goes ahead where an accusation was
    // heard, 2 to 10 (mean 6.5). It holds in `joins-starved`, which the
    // nightly protocol checks run with `--seed 201`: 27
    // before, 2 since. A known excess all the same, for the cause below.
    // At 1,000, both stay at 2 or fewer.
    let dead = sum[0] + sum[1];
    let limit = if measured && n > 1_000 && n <= 3_000 {
        Limit::AtMost((watched / 200) as f64)
    } else {
        Limit::Report
    };
    r.add(
        S,
        format!("{what}, nobody crashed: declared dead"),
        dead as f64,
        "",
        limit,
    );
    // A refutation must reach the members that suspected the incarnation
    // it answers. Of those that keep up, the share that hold it AGE rounds
    // after it was made is a guard at 1,000, which the earlier rule passes
    // too: 98% with a raise ahead of failure news only where the member was
    // held suspected, 99% since (seeds 1,000 to 4,000). With no refutation
    // ahead of failure news at all, 71% to 74%, and 117 to 122 members
    // declared dead a run. At 300 it holds even so, all of them: reported.
    // A known excess at 3,000: 50% before and 70% since, reported.
    // The channel carries less than the starved members' refutations and
    // suspicions ask of it, and a refutation goes ahead of failure news
    // only where an accusation was heard, so its relays to members that
    // heard none pass it on as plain news, and reach the last accusers by
    // chance.
    let share = |a: u64, b: u64| if b == 0 { 1.0 } else { a as f64 / b as f64 };
    let guard = if n > 300 && n <= 1_000 {
        Limit::AtLeast(0.95)
    } else {
        Limit::Report
    };
    for (metric, value, limit) in [
        (
            format!("accusers that keep up and hold the refutation {AGE} rounds on"),
            share(raced.reached, raced.accusers),
            guard,
        ),
        (
            format!("accusers that hold the refutation {AGE} rounds on"),
            share(raced.reached_all, raced.accusers_all),
            Limit::Report,
        ),
        (
            "refutations of an incarnation nobody was seen to suspect".to_string(),
            share(raced.unattributed, raced.refutations),
            Limit::Report,
        ),
    ] {
        let metric = format!("{what}, nobody crashed: {metric}");
        r.add(S, metric, value, "", limit);
    }
}
