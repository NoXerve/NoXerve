//! Members that crash at the same moment: one, a tenth, and as many as
//! leave a majority, in groups of 3, 5, 30, 300 and `--members`.
//!
//! It counts the rounds until every member that is left dropped all that
//! crashed, the members that run and are declared dead all the same, and the
//! rounds that members spend degraded although others are left: calm, and
//! with 5% loss and one member in eight slow.

use crate::Args;
use crate::joins::{Setting, group, runs, sizes};
use crate::membership::{round, rounds, slowest_bound};
use crate::report::{Limit, Report};
use noxerve_machine::Rng;
use noxerve_membership::{Config, Status};

/// The longest wait for the verdicts, in rounds.
const LIMIT: u32 = 400;

struct Run {
    /// The rounds until everyone left dropped everyone who crashed.
    dropped: f64,
    /// Running members declared dead.
    wrong: u64,
    /// Member-rounds spent degraded, and all of them.
    degraded: u64,
    member_rounds: u64,
}

/// `crashed` random members of a group of `n` crash at once.
fn crash(seed: u64, n: u64, setting: Setting, crashed: u64) -> Run {
    let mut sim = group(seed, n, setting);
    let mut ids: Vec<u64> = (0..n).collect();
    Rng::new(seed ^ 0x303).shuffle(&mut ids);
    let (gone, left) = ids.split_at(crashed as usize);
    let wrong = sim.stats().false_deaths;
    for &id in gone {
        sim.crash(id);
    }
    let since = sim.now();
    let (mut dropped, mut degraded, mut member_rounds) = (None, 0, 0);
    // Past the verdicts as well, for wrong ones that come late.
    let mut after = 20;
    while after > 0 && sim.now() < since + round() * LIMIT {
        sim.run_for(round());
        member_rounds += left.len() as u64;
        degraded += left
            .iter()
            .filter(|&&id| sim.member(id).is_degraded())
            .count() as u64;
        if dropped.is_some() {
            after -= 1;
        } else if left.iter().all(|&m| {
            gone.iter()
                .all(|&g| !sim.member(m).status(g).is_some_and(Status::in_view))
        }) {
            dropped = Some(sim.now());
        }
    }
    Run {
        dropped: rounds(dropped.unwrap_or(since + round() * LIMIT) - since),
        wrong: sim.stats().false_deaths - wrong,
        degraded,
        member_rounds,
    }
}

pub fn run(args: &Args, r: &mut Report) {
    const S: &str = "crashes at once";
    let config = Config::default();
    for n in sizes(args) {
        let mut counts = vec![1, n / 10, (n - 1) / 2];
        counts.retain(|&c| c > 0);
        counts.sort_unstable();
        counts.dedup();
        for crashed in counts {
            for setting in [Setting::Calm, Setting::Slow] {
                let all: Vec<Run> = (0..runs(n, args.members()))
                    .map(|i| crash(args.seed * 1_000 + i, n, setting, crashed))
                    .collect();
                let mut dropped: Vec<f64> = all.iter().map(|x| x.dropped).collect();
                dropped.sort_by(f64::total_cmp);
                let sum = |f: fn(&Run) -> u64| all.iter().map(f).sum::<u64>() as f64;
                let what = format!("{n} members, {crashed} crash, {}", setting.name());
                // With many gone, most probes ask helpers that are gone too.
                let bound = match setting {
                    Setting::Calm if crashed == 1 => Limit::AtMost(slowest_bound(&config, n)),
                    _ => Limit::AtMost(f64::from(LIMIT - 1)),
                };
                let share = 100.0 * sum(|x| x.degraded) / sum(|x| x.member_rounds);
                for (metric, value, unit, limit) in [
                    (
                        "dropped by all, median",
                        dropped[dropped.len() / 2],
                        "rounds",
                        Limit::Report,
                    ),
                    (
                        "dropped by all, slowest",
                        dropped[dropped.len() - 1],
                        "rounds",
                        bound,
                    ),
                    (
                        "running members declared dead",
                        sum(|x| x.wrong),
                        "",
                        Limit::AtMost(0.0),
                    ),
                    (
                        "degraded among others",
                        share,
                        "% of member-rounds",
                        Limit::AtMost(0.1),
                    ),
                ] {
                    r.add(S, format!("{what}: {metric}"), value, unit, limit);
                }
            }
        }
    }
}
