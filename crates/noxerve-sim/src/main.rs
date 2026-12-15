//! `noxerve-sim`: scale checks for NoXerve.
//!
//! Simulates a deployment of many nodes in one process and checks the
//! properties the design depends on. Each scenario measures something and
//! compares it with a limit; any failed limit makes the process exit with
//! status 1, so CI catches regressions. Results are printed as Markdown and
//! can be written as JSON.
//!
//! Scenarios so far cover placement. Membership, routing and state will add
//! their own as they are built.

use clap::Parser;
use noxerve_placement::{ClusterSalt, Needs, Profile, View, WorkerId, place, place_on};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::time::Instant;

#[derive(Parser)]
#[command(about = "Scale checks for NoXerve placement")]
struct Args {
    /// Number of simulated nodes.
    #[arg(long, default_value_t = 1000)]
    nodes: u64,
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
            "### Scale checks: {} nodes, {} keys, {} replicas\n\n| Scenario | Metric | Value | Limit | |\n|---|---|---|---|---|\n",
            args.nodes, args.keys, args.replicas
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
            "{{\"nodes\":{},\"keys\":{},\"replicas\":{},\"checks\":[{}]}}\n",
            args.nodes,
            args.keys,
            args.replicas,
            items.join(",")
        )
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

fn main() {
    let args = Args::parse();
    assert!(args.nodes >= 10, "use at least 10 nodes");
    let mut report = Report { checks: Vec::new() };
    let start = Instant::now();
    load_balance(&args, &mut report);
    churn(&args, &mut report);
    weights_and_needs(&args, &mut report);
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
