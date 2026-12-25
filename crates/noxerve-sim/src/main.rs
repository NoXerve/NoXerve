//! `noxerve-sim`: scale checks for NoXerve.
//!
//! Simulates a deployment of many nodes, and a group of many members, in
//! one process and checks the properties the design depends on. Each
//! scenario measures something and compares it with a limit; any failed
//! limit makes the process exit with status 1, so CI catches regressions.
//! Results are printed as Markdown and can be written as JSON.
//!
//! **Deterministic.** Every scenario is a pure function of the arguments
//! and the seed: the same seed gives the same report, byte for byte. Time
//! inside the simulations is virtual, and every result counts protocol
//! periods, rounds, hops, messages or keys, never seconds of the machine
//! that runs it. How fast the code runs is the benchmarks' job
//! (`noxerve-bench`).
//!
//! Scenario groups, chosen with `--only`:
//!
//! | Group | What it checks |
//! |---|---|
//! | `placement` | key spread, churn and rebalance movement, weights and needs, over `--nodes` |
//! | `routing` | load-aware call routing in one group of `--workers` |
//! | `balance` | bounded loads and two choices over `--members` |
//! | `fanout` | broadcast tree depth and spread, and delivery under loss and crashes |
//! | `relays` | the choice of relays for members others cannot reach |
//! | `membership` | joins, a crash and loss, over `--members` |
//! | `partition` | two halves, and one worker alone, cut off until declared dead, then healed into one view |
//! | `joins` | workers that join while another one is suspected: rounds to the verdict, and wrong verdicts, with 3 to `--members` |
//! | `crashes` | one member, a tenth and almost half that crash at once: rounds to the verdicts, wrong verdicts, and members that call themselves cut off, with 3 to `--members` |
//! | `heterogeneous` | slow members, three distant clusters, a whole cluster failing |
//! | `stress-starved`, `stress-lossy`, `stress-slowed` | the failure detector under starved observers, lossy and flapping links, and a uniformly slowed cluster (`stress` runs all three) |

mod balance;
mod choices;
mod crashes;
mod fanout;
mod joins;
mod membership;
mod placement;
mod relays;
mod report;
mod routing;
mod stress;

use clap::Parser;
use noxerve_placement::GroupSalt;
use report::{Report, text};
use std::collections::BTreeSet;
use std::time::Instant;
use stress::Stress;

/// Every scenario group, in the order they run. `joins-starved` runs only
/// when named: it repeats the starved runs of `joins` with nobody joining,
/// once, at the size asked for.
const GROUPS: [&str; 14] = [
    "placement",
    "routing",
    "balance",
    "fanout",
    "relays",
    "membership",
    "partition",
    "crashes",
    "joins",
    "joins-starved",
    "heterogeneous",
    "stress-starved",
    "stress-lossy",
    "stress-slowed",
];

#[derive(Parser, Clone)]
#[command(
    about = "Scale checks for NoXerve: placement, balance, fan-out, membership and partitions"
)]
pub(crate) struct Args {
    /// Number of simulated nodes, for placement.
    #[arg(long, default_value_t = 1000)]
    nodes: u64,
    /// Members of the simulated group, for balance, fan-out, relays and
    /// membership [default: --nodes, at most 1000: every member holds the
    /// full list, so membership needs memory and time in proportion to the
    /// square].
    #[arg(long)]
    members: Option<u64>,
    /// Seed of every scenario.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Number of keys to place.
    #[arg(long, default_value_t = 100_000)]
    keys: u32,
    /// Replicas per key.
    #[arg(long, default_value_t = 3)]
    replicas: usize,
    /// Workers in the call routing scenarios (one group of one service).
    #[arg(long, default_value_t = 16)]
    workers: usize,
    /// Calls simulated in each call routing scenario.
    #[arg(long, default_value_t = 200_000)]
    calls: usize,
    /// Run only these scenario groups, separated by commas (`stress` is the
    /// three stress groups) [default: all].
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// Leave out the heterogeneous membership scenario, which simulates the
    /// members twice.
    #[arg(long)]
    skip_heterogeneous: bool,
    /// Report every result, but exit with status 0 even if some exceed
    /// their limits: for sizes at which the limits are known not to hold
    /// yet, so the run records a baseline.
    #[arg(long)]
    report_only: bool,
    /// Also append the Markdown report to this file (e.g. $GITHUB_STEP_SUMMARY).
    #[arg(long)]
    summary: Option<std::path::PathBuf>,
    /// Write the results as JSON to this file.
    #[arg(long)]
    json: Option<std::path::PathBuf>,
}

impl Args {
    pub(crate) fn members(&self) -> u64 {
        self.members.unwrap_or(self.nodes.min(1000))
    }

    /// The groups to run.
    fn groups(&self) -> BTreeSet<&'static str> {
        let mut groups: BTreeSet<&'static str> = if self.only.is_empty() {
            GROUPS
                .into_iter()
                .filter(|&g| g != "joins-starved")
                .collect()
        } else {
            let mut set = BTreeSet::new();
            for name in &self.only {
                match name.as_str() {
                    "all" => set.extend(GROUPS.iter().filter(|&&g| g != "joins-starved")),
                    "stress" => set.extend(GROUPS.iter().filter(|g| g.starts_with("stress-"))),
                    other => match GROUPS.iter().find(|&&g| g == other) {
                        Some(g) => {
                            set.insert(*g);
                        }
                        None => panic!("unknown scenario group {other:?}; groups: {GROUPS:?}"),
                    },
                }
            }
            set
        };
        if self.skip_heterogeneous {
            groups.remove("heterogeneous");
        }
        groups
    }

    fn title(&self) -> String {
        format!(
            "Scale checks: {} nodes, {} keys, {} replicas, {} workers, seed {}",
            self.nodes,
            self.keys,
            self.replicas,
            self.members(),
            self.seed
        )
    }

    fn json_header(&self) -> String {
        let groups: Vec<String> = self.groups().iter().map(|g| text(g)).collect();
        format!(
            "\"nodes\":{},\"workers\":{},\"keys\":{},\"replicas\":{},\"seed\":{},\"groups\":[{}]",
            self.nodes,
            self.members(),
            self.keys,
            self.replicas,
            self.seed,
            groups.join(",")
        )
    }
}

pub(crate) fn salt() -> GroupSalt {
    GroupSalt::derive(b"noxerve-sim")
}

pub(crate) fn key(i: u32) -> [u8; 4] {
    i.to_be_bytes()
}

/// Spread of per-node load: (max / mean, min / mean, coefficient of variation).
pub(crate) fn spread(counts: &[u64]) -> (f64, f64, f64) {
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

/// Runs the chosen groups. Each prints how long it took to standard error;
/// that is the only reading of a clock, and it is not part of the report.
fn run(args: &Args) -> Report {
    let mut report = Report::default();
    for group in args.groups() {
        let start = Instant::now();
        let r = &mut report;
        match group {
            "placement" => placement::run(args, r),
            "routing" => routing::run(args, r),
            "balance" => choices::run(args, r),
            "fanout" => fanout::run(args, r),
            "relays" => relays::run(args, r),
            "membership" => membership::membership(args, r),
            "partition" => membership::partition(args, r),
            "crashes" => crashes::run(args, r),
            "joins" => joins::run(args, r),
            "joins-starved" => joins::starved(args, r),
            "heterogeneous" => membership::heterogeneous(args, r),
            "stress-starved" => stress::run(args, r, Stress::Starved),
            "stress-lossy" => stress::run(args, r, Stress::Lossy),
            "stress-slowed" => {
                stress::run(args, r, Stress::Slowed(10));
                stress::run(args, r, Stress::Slowed(100));
            }
            _ => unreachable!("groups() returns known groups"),
        }
        eprintln!("{group}: {:.1} s", start.elapsed().as_secs_f64());
    }
    report
}

fn main() {
    let args = Args::parse();
    assert!(args.nodes >= 10, "use at least 10 nodes");
    assert!(args.members() >= 10, "use at least 10 workers");
    let report = run(&args);

    let md = report.markdown(&args.title());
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
        std::fs::write(path, report.json(&args.json_header())).expect("write json");
    }
    let failed = report.failed();
    if failed > 0 && args.report_only {
        eprintln!("{failed} check(s) beyond their limits, reported only");
    } else if failed > 0 {
        eprintln!("{failed} check(s) failed");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small(seed: u64) -> Args {
        Args::parse_from([
            "noxerve-sim",
            "--nodes",
            "100",
            "--members",
            "24",
            "--keys",
            "2000",
            "--workers",
            "4",
            "--calls",
            "2000",
            "--seed",
            &seed.to_string(),
        ])
    }

    #[test]
    fn the_same_seed_gives_the_same_report() {
        let args = small(7);
        let a = run(&args).json(&args.json_header());
        let b = run(&args).json(&args.json_header());
        assert_eq!(a, b);
        // A different seed changes the outcome.
        let mut one = small(7);
        one.only = vec!["routing".into()];
        let mut other = small(8);
        other.only = one.only.clone();
        assert_ne!(
            run(&one).json(&one.json_header()),
            run(&other).json(&other.json_header())
        );
    }

    #[test]
    fn groups_select_scenarios() {
        let mut args = small(1);
        args.only = vec!["stress".into(), "placement".into()];
        let groups = args.groups();
        assert_eq!(groups.len(), 4);
        assert!(groups.contains("stress-lossy"));
        args.skip_heterogeneous = true;
        args.only.clear();
        assert!(!args.groups().contains("heterogeneous"));
    }
}
