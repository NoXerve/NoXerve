//! The seeded simulation bus of calls with effect keys.
//!
//! `NOXERVE_SIM_SEEDS=start..end` replaces the fixed seeds, for sweeps.

use noxerve_check::bus::seeds;
use noxerve_check::calls::{self, CallsMutant, Params, Report};

/// Seeds `0..200` pass. An order runs once while its record is kept,
/// every answer is a run's outcome, retries draw what their first try
/// drew for the same pick, a call that ends refused was claimed and run
/// nowhere, a note runs once at most, and every root call ends. Over the
/// seeds, orders run, replay, end by their record, retry and redraw, and
/// servers at their limit refuse.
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
                total.settled += r.settled;
                total.busy += r.busy;
                total.notes += r.notes;
                total.uncertain += r.uncertain;
                total.retries += r.retries;
                total.redraws += r.redraws;
                total.crashes += r.crashes;
            }
            Err(e) => failed.push(format!("seed {seed}: {}", first_line(&e))),
        }
    }
    eprintln!(
        "calls bus: {} roots, {} charged, {} notes, {} runs, {} replays, {} settled, \
         {} busy, {} uncertain, {} retries, {} redraws, {} crashes",
        total.roots,
        total.charged,
        total.notes,
        total.runs,
        total.replays,
        total.settled,
        total.busy,
        total.uncertain,
        total.retries,
        total.redraws,
        total.crashes
    );
    assert!(failed.is_empty(), "failing seeds:\n{}", failed.join("\n"));
    assert!(total.replays > 0, "no call was replayed");
    assert!(total.settled > 0, "no call was ended by its record");
    assert!(total.busy > 0, "no server refused a call at its limit");
    assert!(total.notes > 0, "no note was sent");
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
/// pick, draw other workers for a retried call.
#[test]
fn draws_by_count_are_found() {
    finds(CallsMutant::DrawByCount, "drew");
}

/// A call that ends refused after an attempt that may have run hides an
/// outcome not known. Servers at their limit often, so that calls end so.
#[test]
fn a_refusal_that_hides_an_unknown_outcome_is_found() {
    let p = Params {
        busy: 500,
        ..Params::default()
    };
    finds_in(p, CallsMutant::RefusalHidesUnknown, "ended refused");
}

/// A server that claims an order's key before it admits the call refuses
/// it, at its limit, after the claim, so the refusal would hide a claim.
#[test]
fn a_claim_before_admission_is_found() {
    finds(CallsMutant::ClaimsBeforeAdmission, "after it claimed");
}

fn finds(mutant: CallsMutant, what: &str) {
    finds_in(Params::default(), mutant, what);
}

fn finds_in(p: Params, mutant: CallsMutant, what: &str) {
    let p = Params { mutant, ..p };
    let found = (0..200).find_map(|seed| calls::run(p, seed).err().map(|e| (seed, e)));
    let (seed, e) = found.expect("the bus finds the planted bug");
    let line = first_line(&e);
    eprintln!("{mutant:?}, seed {seed}: {line}");
    assert!(line.contains(what), "another failure: {line}");
}

fn first_line(e: &str) -> &str {
    e.lines().next().unwrap_or_default()
}
