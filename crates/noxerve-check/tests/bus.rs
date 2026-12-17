//! The seeded simulation bus over the hold and the register.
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
        20804061086,
        "two epoch rounds passed each other's ballots hundreds of times: neither yielded",
    ),
    (
        20805005227,
        "a tenure handed over by a handover begun before healing was taken for one asked after",
    ),
    (
        20804071531,
        "an attempt took a late handover of an epoch older than one granted before it began",
    ),
    (
        20804118198,
        "an attempt took a late handover of an epoch older than one granted before it began",
    ),
    (
        20804168415,
        "a contender released an epoch handed to another at a voter that missed the handover",
    ),
    (
        20804081919,
        "a contender released an epoch handed to another at a voter that missed the handover",
    ),
    (
        20803111432,
        "a holder handed the hold to a successor behind the state version",
    ),
    (
        20804007776,
        "a successor took a handed-over epoch older than one granted meanwhile",
    ),
    (
        20804106868,
        "a successor took a handed-over epoch older than one granted meanwhile",
    ),
    (
        20804181805,
        "a successor behind the former holder's state version took the hold",
    ),
    (
        20804015576,
        "a successor behind the former holder's state version took the hold",
    ),
    (
        20804035065,
        "a former holder released its successor's epoch at a voter that missed the handover",
    ),
    (
        20804129356,
        "a former holder released its successor's epoch at a voter that missed the handover",
    ),
    (
        20804182556,
        "a holder never asked again a voter that had refused its confirm",
    ),
    (
        20804004250,
        "a holder never asked again a voter that had refused its confirm",
    ),
    (
        20803142292,
        "a holder stopped on a refusal of its own older confirm",
    ),
    (
        20803154077,
        "a holder stopped on a refusal of its own older confirm",
    ),
    (
        20803124072,
        "a holder stopped on a refusal of its own older confirm",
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
/// protocol as it is passes. About one seed in thirty finds it.
const MISSED_GRANT: &[u64] = &[39, 59, 90];

#[test]
fn seeds_pass() {
    let seeds: Vec<u64> = REGRESSIONS
        .iter()
        .map(|&(s, _)| s)
        .chain(bus::seeds(0..64))
        .collect();
    let (mut held, mut settled, mut ops, mut tenures, mut crashes) = (0.0, 0.0, 0, 0, 0);
    let (mut overlap, mut fenced, mut handovers) = (0, 0, (0, 0));
    let mut bids = 0;
    let mut failed = Vec::new();
    for &seed in &seeds {
        match bus::run(Params::for_seed(seed), seed) {
            Ok(r) => {
                held += r.held;
                settled += r.held_settled;
                ops += r.ops.0;
                tenures += r.tenures;
                crashes += r.crashes;
                overlap = overlap.max(r.overlap.0);
                fenced += r.fenced;
                handovers.0 += r.handovers.0;
                handovers.1 += r.handovers.1;
                bids = bids.max(r.epoch_bids);
            }
            Err(e) => failed.push(format!("seed {seed}: {e}")),
        }
    }
    let n = seeds.len() as f64;
    eprintln!(
        "{} seeds: hold held {:.1}% of the time, {:.1}% once settled; \
         {tenures} tenures, {ops} register operations, {crashes} crashes; \
         holders overlapped for {overlap} µs at most, the sink fenced {fenced} effects; \
         {} handovers, {} held by their successor; \
         an epoch operation started {bids} rounds at most",
        seeds.len(),
        100.0 * held / n,
        100.0 * settled / n,
        handovers.0,
        handovers.1,
    );
    if !failed.is_empty()
        && let Ok(path) = std::env::var("NOXERVE_SIM_FAILED")
    {
        std::fs::write(path, failed.join("\n") + "\n").expect("write the failing seeds");
    }
    assert!(failed.is_empty(), "failing seeds:\n{}", failed.join("\n"));
    assert!(handovers.1 > 0, "no successor ever held what it was handed");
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

/// A holder that has not learned of a newer epoch may act once the next
/// holder began: the tenures overlap in true time, and the sink's fence
/// refuses that holder's effects. The runs that show it still pass.
#[test]
fn overlapping_holders_are_fenced() {
    let (mut overlap, mut fenced) = (0, 0);
    for seed in 0..16 {
        let r =
            bus::run(Params::for_seed(seed), seed).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        overlap = overlap.max(r.overlap.0);
        fenced += r.fenced;
    }
    assert!(overlap > 0, "no two holders ever overlapped");
    assert!(fenced > 0, "the sink never fenced an effect");
}

/// The last server signs a grant for whoever asks. Two clients then hold
/// one epoch under two valid certificates; the certificates convict the
/// liar alone, the sink refuses the second holder and convicts the liar,
/// and the clients stop counting its answers. (No liveness phase: a liar
/// that is never convicted may keep two holders confirmed.)
#[test]
fn an_equivocating_server_is_convicted() {
    let mut convictions = 0;
    for seed in 0..16 {
        let p = Params {
            liar: true,
            settle: 0,
            ..Params::for_seed(seed)
        };
        let r = bus::run(p, seed).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        convictions += r.convictions;
    }
    eprintln!("the sink convicted the liar {convictions} times");
    assert!(convictions > 0, "the liar was never convicted");
}

/// A process outside the hold sends the sink effects under epochs nobody
/// granted: the sink refuses them all, and the runs pass, liveness
/// included.
#[test]
fn forged_certificates_are_refused() {
    let mut forgeries = 0;
    for seed in 0..8 {
        let p = Params {
            forge_every: 300_000,
            ..Params::for_seed(seed)
        };
        let r = bus::run(p, seed).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        forgeries += r.forgeries;
    }
    assert!(forgeries > 0, "no forgery reached the sink");
}

/// A planted bug: the sink's fence takes any signature, and a forged epoch
/// gets through.
#[test]
fn a_trusting_fence_is_found() {
    let p = Params {
        forge_every: 300_000,
        mutant: Mutant::TrustingFence,
        ..Params::for_seed(0)
    };
    let e = bus::run(p, 0).expect_err("the planted bug is found");
    assert!(e.contains("which no holder acquired"), "{e}");
}

/// A planted bug: the sink checks tokens alone. With a liar, it takes the
/// effects of two holders of one epoch.
#[test]
fn a_sink_without_certificates_is_found() {
    let found = (0..16).find_map(|seed| {
        let p = Params {
            liar: true,
            settle: 0,
            mutant: Mutant::PlainSink,
            ..Params::for_seed(seed)
        };
        bus::run(p, seed).err()
    });
    let e = found.expect("the planted bug is found");
    assert!(e.contains("the sink took effects of"), "{e}");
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
