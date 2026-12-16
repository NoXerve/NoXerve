//! The seeded simulation bus over the lease and the register.
//!
//! `NOXERVE_SIM_SEEDS=start..end` replaces the fixed seeds, for sweeps, and
//! `NOXERVE_SIM_FAILED=<file>` writes the failing seeds to a file;
//! `NOXERVE_SIM_LOG=<file>` writes the event log of a failing seed.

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
    (
        20803142292,
        "a holder stopped on a refusal of its own older renewal",
    ),
    (
        20803154077,
        "a holder stopped on a refusal of its own older renewal",
    ),
    (
        20803124072,
        "a holder stopped on a refusal of its own older renewal",
    ),
    (
        20803019308,
        "a holder stopped on a newer token from a rival that never won",
    ),
    (
        20803049260,
        "a holder stopped on a newer token from a rival that never won",
    ),
    (
        20803063639,
        "a holder stopped on a newer token from a rival that never won",
    ),
    (
        20803187659,
        "a restarted register writer stored a second value under a tag it had used",
    ),
    (
        20803059406,
        "a restarted register writer stored a second value under a tag it had used",
    ),
    (
        20803102875,
        "a restarted register writer stored a second value under a tag it had used",
    ),
    (
        20803163662,
        "a restarted register client took a reply to its earlier lifetime for its own",
    ),
    (
        20803099951,
        "an epoch round took its own epoch for the value when a larger ballot had passed it",
    ),
    (
        20803149977,
        "an epoch round took its own epoch for the value when a larger ballot had passed it",
    ),
];

/// Seeds on which the planted missed-grant bug fails liveness mode (a
/// tenure that starts after healing is lost on a voter's refusal), and the
/// protocol as it is passes. About one seed in four finds it.
const MISSED_GRANT: &[u64] = &[2, 4, 7];

#[test]
fn seeds_pass() {
    let seeds: Vec<u64> = REGRESSIONS
        .iter()
        .map(|&(s, _)| s)
        .chain(bus::seeds(0..64))
        .collect();
    let (mut held, mut settled, mut ops, mut tenures, mut crashes) = (0.0, 0.0, 0, 0, 0);
    let mut failed = Vec::new();
    for &seed in &seeds {
        match bus::run(Params::for_seed(seed), seed) {
            Ok(r) => {
                held += r.held;
                settled += r.held_settled;
                ops += r.ops.0;
                tenures += r.tenures;
                crashes += r.crashes;
            }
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
    // Clocks 8% off, where the margin covers 2.5%: about one seed in fifty
    // finds an overlap.
    let found = (0..200).any(|seed| {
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
fn a_majority_keeps_working_while_a_server_is_cut_off() {
    let (mut ops, mut all) = (0, 0);
    for seed in 0..16 {
        let p = Params {
            servers: if seed % 2 == 0 { 3 } else { 5 },
            ..Params::ISOLATED
        };
        let r = bus::run(p, seed).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        ops += r.ops.0;
        all += r.ops.1;
    }
    eprintln!("{ops} of {all} register operations completed with a server cut off");
    assert!(ops * 10 >= all * 9, "{ops} of {all}");
}
