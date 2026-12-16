//! The seeded simulation bus over the lease and the register.
//!
//! `NOXERVE_SIM_SEEDS=start..end` replaces the fixed seeds, for sweeps, and
//! `NOXERVE_SIM_FAILED=<file>` writes the failing seeds to a file;
//! `NOXERVE_SIM_LOG=<file>` writes the event log of a failing seed.
//!
//! A seed that fails only on an open finding (an error that starts with
//! `known:`) is reported and counted, not failed. The findings are listed
//! in [`KNOWN`]; once one is fixed, its seeds move to [`REGRESSIONS`].

use noxerve_check::Mutant;
use noxerve_check::bus::{self, Bus, Params};

/// Seeds that once failed, each with what it found. They run first, on
/// every change.
const REGRESSIONS: &[(u64, &str)] = &[
    (
        20803154573,
        "a lease acquired at healing ran out while a voter restarted",
    ),
    (
        20803005267,
        "a lease acquired at healing ran out while a voter restarted",
    ),
    (
        20803010930,
        "a lease acquired at healing ran out while a voter restarted",
    ),
];

/// Open findings, each with seeds that show it. Each seed must still fail
/// on its finding: a fix makes [`known_findings_reproduce`] fail, and the
/// seeds then move to [`REGRESSIONS`].
const KNOWN: &[(&str, &[u64])] = &[
    // A holder raises its version during a renewal round and resends; a
    // voter takes the resend first, then refuses the reordered older copy
    // as behind, and the holder stops at once.
    (
        "on a refusal of its own older renewal",
        &[20803142292, 20803154077, 20803124072],
    ),
    // A rival's attempt that cannot win still leaves its newer token at a
    // voter; the holder's next renewal there is refused with it, and the
    // holder stops at once although its majority keeps granting.
    (
        "on a token from a rival that never won",
        &[20803019308, 20803049260, 20803063639],
    ),
    // A writer crashes with a store at a minority, restarts under the same
    // worker id with no memory of it, and picks the same tag for another
    // value; replicas then hold two values under one tag.
    (
        "a restarted writer stored",
        &[20803187659, 20803059406, 20803102875],
    ),
];

/// Seeds on which the planted missed-grant bug fails liveness mode (a
/// tenure that starts after healing is lost on a voter's refusal), and the
/// protocol as it is passes. One seed in seven finds it.
const MISSED_GRANT: &[u64] = &[0, 17, 21];

#[test]
fn seeds_pass() {
    let seeds: Vec<u64> = REGRESSIONS
        .iter()
        .map(|&(s, _)| s)
        .chain(bus::seeds(0..64))
        .collect();
    let (mut held, mut settled, mut ops, mut tenures, mut crashes) = (0.0, 0.0, 0, 0, 0);
    let (mut failed, mut known) = (Vec::new(), Vec::new());
    for &seed in &seeds {
        match bus::run(Params::for_seed(seed), seed) {
            Ok(r) => {
                held += r.held;
                settled += r.held_settled;
                ops += r.ops.0;
                tenures += r.tenures;
                crashes += r.crashes;
            }
            Err(e) if e.starts_with("known:") => known.push(format!("seed {seed}: {e}")),
            Err(e) => failed.push(format!("seed {seed}: {e}")),
        }
    }
    let n = seeds.len() as f64;
    eprintln!(
        "{} seeds: lease held {:.1}% of the time, {:.1}% once settled; \
         {tenures} tenures, {ops} register operations, {crashes} crashes",
        seeds.len(),
        100.0 * held / n,
        100.0 * settled / n,
    );
    if !known.is_empty() {
        eprintln!(
            "{} seeds show open findings:\n{}",
            known.len(),
            known.join("\n")
        );
    }
    if !failed.is_empty()
        && let Ok(path) = std::env::var("NOXERVE_SIM_FAILED")
    {
        std::fs::write(path, failed.join("\n") + "\n").expect("write the failing seeds");
    }
    assert!(failed.is_empty(), "failing seeds:\n{}", failed.join("\n"));
}

#[test]
fn a_seed_gives_the_same_log_every_time() {
    let p = Params {
        faults: 5_000_000,
        settle: 3_000_000,
        ..Params::for_seed(7)
    };
    let a = Bus::new(p, 7, true).run().unwrap().log.unwrap();
    let b = Bus::new(p, 7, true).run().unwrap().log.unwrap();
    assert!(a.len() > 10_000, "a short log: {} bytes", a.len());
    assert!(a == b, "two runs of one seed differ");
    let c = Bus::new(p, 8, true).run().unwrap().log.unwrap();
    assert!(a != c, "two seeds gave the same log");
}

#[test]
fn the_missed_grant_bug_is_found() {
    for &seed in MISSED_GRANT {
        let p = Params::for_seed(seed);
        bus::run(p, seed).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        let planted = Params {
            mutant: Mutant::MissedGrant,
            ..p
        };
        let e = bus::run(planted, seed).expect_err("the planted bug is found");
        assert!(e.starts_with("liveness"), "seed {seed}: {e}");
    }
}

#[test]
fn a_margin_below_the_drift_is_caught() {
    // Clocks 8% off, where the margin covers 2.5%.
    let found = (0..40).any(|seed| {
        let p = Params {
            rho: 80_000,
            settle: 0,
            ..Params::for_seed(seed)
        };
        bus::run(p, seed).is_err_and(|e| e.starts_with("overlap"))
    });
    assert!(found, "no overlap with clocks beyond the bound");
}

#[test]
fn known_findings_reproduce() {
    for &(finding, seeds) in KNOWN {
        for &seed in seeds {
            match bus::run(Params::for_seed(seed), seed) {
                Err(e) if e.starts_with("known:") && e.contains(finding) => {}
                other => panic!(
                    "seed {seed} no longer shows {finding:?}: {other:?}; \
                     if it is fixed, move its seeds to REGRESSIONS"
                ),
            }
        }
    }
}
