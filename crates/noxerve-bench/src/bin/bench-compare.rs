//! Compares the instruction counts of a benchmark run with the committed
//! baseline, and fails on a regression beyond the threshold.
//!
//! ```text
//! cargo run -p noxerve-bench --bin bench-compare -- \
//!     --summaries target/gungraun --baseline crates/noxerve-bench/baseline.json \
//!     [--threshold 5] [--markdown $GITHUB_STEP_SUMMARY] [--write new-baseline.json --rust 1.100.1]
//! ```
//!
//! Exits with status 1 if a benchmark executes more than `--threshold`
//! percent more instructions than its baseline. Benchmarks that got faster
//! beyond the threshold, new ones and missing ones are reported but do not
//! fail. `--write` saves this run's counts as a new baseline file.

use noxerve_bench::compare::{
    Verdict, baseline_json, compare, markdown, read_baseline, read_counts,
};
use std::path::PathBuf;

fn main() {
    let mut summaries = PathBuf::from("target/gungraun");
    let mut baseline = PathBuf::from("crates/noxerve-bench/baseline.json");
    let mut threshold = 5.0;
    let mut markdown_to = None;
    let mut write = None;
    let mut rust = String::from("unknown");
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .unwrap_or_else(|| fail(&format!("{flag} needs a value")))
        };
        match flag.as_str() {
            "--summaries" => summaries = value().into(),
            "--baseline" => baseline = value().into(),
            "--threshold" => {
                threshold = value()
                    .parse()
                    .unwrap_or_else(|_| fail("--threshold takes a percentage"))
            }
            "--markdown" => markdown_to = Some(PathBuf::from(value())),
            "--write" => write = Some(PathBuf::from(value())),
            "--rust" => rust = value(),
            other => fail(&format!("unknown argument {other}")),
        }
    }

    let now = read_counts(&summaries).unwrap_or_else(|e| fail(&e));
    if now.is_empty() {
        fail(&format!("no summary.json under {}", summaries.display()));
    }
    if let Some(path) = &write {
        std::fs::write(path, baseline_json(&now, &rust)).unwrap_or_else(|e| fail(&e.to_string()));
    }
    let base = match std::fs::read_to_string(&baseline) {
        Ok(text) => read_baseline(&text).unwrap_or_else(|e| fail(&e)),
        Err(e) => {
            eprintln!("no baseline at {}: {e}", baseline.display());
            Default::default()
        }
    };
    let rows = compare(&base, &now, threshold);
    let table = markdown(&rows, threshold);
    print!("{table}");
    if let Some(path) = &markdown_to {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap_or_else(|e| fail(&e.to_string()));
        writeln!(f, "{table}").unwrap_or_else(|e| fail(&e.to_string()));
    }
    let regressed = rows
        .iter()
        .filter(|r| r.verdict == Verdict::Regressed)
        .count();
    if regressed > 0 {
        eprintln!("{regressed} benchmark(s) regressed beyond {threshold}%");
        std::process::exit(1);
    }
}

fn fail(message: &str) -> ! {
    eprintln!("bench-compare: {message}");
    std::process::exit(2);
}
