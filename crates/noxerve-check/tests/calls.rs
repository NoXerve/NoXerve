//! The seeded simulation bus of calls with effect keys.
//!
//! `NOXERVE_SIM_SEEDS=start..end` replaces the fixed seeds, for sweeps.

use noxerve_check::bus::seeds;
use noxerve_check::calls::{self, CallsMutant, Params, Report};

/// Seeds `0..200` pass: an order runs once while its record is kept,
/// every answer is a run's outcome, retries draw what their first try
/// drew for the same attempt, and every root call ends. Over the seeds,
/// orders run, replay, refuse, retry and redraw.
#[test]
fn seeds_pass() {
    let mut total = Report::default();
    let mut failed = Vec::new();
    for seed in seeds(0..200) {
        match calls::run(Params::default(), seed) {
            Ok(r) => {
                total.roots += r.roots;
                total.charged += r.charged;
                total.runs += r.runs;
                total.replays += r.replays;
                total.refused += r.refused;
                total.uncertain += r.uncertain;
                total.retries += r.retries;
                total.redraws += r.redraws;
                total.crashes += r.crashes;
            }
            Err(e) => failed.push(format!("seed {seed}: {}", first_line(&e))),
        }
    }
    eprintln!(
        "calls bus: {} roots, {} charged, {} runs, {} replays, {} refused, {} uncertain, \
         {} retries, {} redraws, {} crashes",
        total.roots,
        total.charged,
        total.runs,
        total.replays,
        total.refused,
        total.uncertain,
        total.retries,
        total.redraws,
        total.crashes
    );
    assert!(failed.is_empty(), "failing seeds:\n{}", failed.join("\n"));
    assert!(total.replays > 0, "no call was replayed");
    assert!(total.refused > 0, "no call was refused");
    assert!(total.retries > 0, "no call was retried");
    assert!(total.redraws > 0, "no retry drew again");
    assert!(total.crashes > 0, "nothing crashed");
}

/// One seed gives one event log; another seed another.
#[test]
fn a_seed_gives_the_same_log_every_time() {
    let a = calls::run(Params::default(), 7).unwrap().log;
    let b = calls::run(Params::default(), 7).unwrap().log;
    assert!(a.len() > 100, "a short log: {} events", a.len());
    assert!(a == b, "two runs of one seed differ");
    let c = calls::run(Params::default(), 8).unwrap().log;
    assert!(a != c, "two seeds gave the same log");
}

/// A call layer that runs `pay.charge` without its record runs an order
/// twice for one root.
#[test]
fn running_without_records_is_found() {
    finds(CallsMutant::NoRecords, "ran again");
}

/// Draws that count a worker's own choices, instead of naming the
/// attempt, draw other workers for a retried call.
#[test]
fn draws_by_count_are_found() {
    finds(CallsMutant::DrawByCount, "drew");
}

fn finds(mutant: CallsMutant, what: &str) {
    let p = Params {
        mutant,
        ..Params::default()
    };
    let found = (0..200).find_map(|seed| calls::run(p, seed).err().map(|e| (seed, e)));
    let (seed, e) = found.expect("the bus finds the planted bug");
    let line = first_line(&e);
    eprintln!("{mutant:?}, seed {seed}: {line}");
    assert!(line.contains(what), "another failure: {line}");
}

fn first_line(e: &str) -> &str {
    e.lines().next().unwrap_or_default()
}
