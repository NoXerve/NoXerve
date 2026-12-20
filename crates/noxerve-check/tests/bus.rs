//! The seeded simulation bus over the hold and the register.
//!
//! `NOXERVE_SIM_SEEDS=start..end` replaces the fixed seeds, for sweeps, and
//! `NOXERVE_SIM_FAILED=<file>` writes the failing seeds to a file;
//! `NOXERVE_SIM_LOG=<file>` writes the event log of a failing seed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use noxerve_check::Mutant;
use noxerve_check::bus::{self, Bus, Params};

/// Bugs that the bus once found and still finds: the name of each in
/// `plants.py`, what it was, and seeds that find it. The seeds run on every
/// change, and have to pass; CI plants each bug and checks that its seeds
/// still fail ([`a_planted_bug_is_found`]).
const ONCE: &[(&str, &str, &[u64])] = &[
    (
        "ignores-claims",
        "an epoch counter operation starved while others kept starting new ones",
        &[100034, 100043, 100052, 100070],
    ),
    (
        "ballot-without-operation",
        "two operations of one worker stored two epochs under one ballot",
        &[100000, 100005, 100013, 100025],
    ),
    (
        "largest-epoch-for-value",
        "an epoch round took its own epoch for the value when a larger ballot had passed it",
        &[100797, 100802, 101146],
    ),
    (
        "older-pre-vote-replaces",
        "a late copy of an older pre-vote took the newer one's place at a voter, and the candidate waited there for nothing",
        &[20807153115, 20807153404, 20807157400],
    ),
    (
        "keeps-a-let-go-epoch-it-is-told-of",
        "a voter that took a handover after its release kept the epoch, and the candidate it named ignored it",
        &[20807100193, 20807108751],
    ),
    (
        "keeps-a-let-go-epoch-named-to-a-later-one",
        "a voter that missed a release named its candidate to a later-ranked one, which it ignored",
        &[20807105169],
    ),
    (
        "tells-a-named-holder-once",
        "a candidate told a holder of an older epoch only, while a voter kept a newer one for it from a handover",
        &[20807068696],
    ),
    (
        "asks-before-making-way",
        "an idle candidate asked again instead of releasing an epoch kept for it that a better-ranked one waited on",
        &[20807071533, 20807086360],
    ),
    (
        "reach-forgets-a-voter-back",
        "a candidate releasing forgot a voter that came back, and found too few in reach afterwards",
        &[20807081353],
    ),
];

/// Seeds on which the planted missed-grant bug fails liveness mode (a
/// tenure that starts after healing is lost on a voter's refusal), and the
/// protocol as it is passes.
const MISSED_GRANT: &[u64] = &[15, 17, 35, 58];

#[test]
fn seeds_pass() {
    let seeds: Vec<u64> = (ONCE.iter())
        .flat_map(|&(_, _, seeds)| seeds.iter().copied())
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

/// With the bugs of `plants.py` in the code, and the one that
/// `NOXERVE_PLANTED` names turned on: each of its seeds finds it. If one
/// does not any more, the test looks for others, names them, and fails.
#[test]
#[ignore = "needs the bugs of plants.py in the code"]
fn a_planted_bug_is_found() {
    let name = std::env::var("NOXERVE_PLANTED").expect("NOXERVE_PLANTED names a bug");
    let finds = |seed| bus::run(Params::for_seed(seed), seed).err();
    let bug = ONCE.iter().find(|(n, ..)| *n == name);
    let (_, what, seeds) = bug.expect("a bug with seeds in ONCE");
    let blind: Vec<u64> = (seeds.iter().copied())
        .filter(|&s| finds(s).is_none())
        .collect();
    if blind.is_empty() {
        return;
    }
    let range = bus::seeds(100_000..120_000);
    let next = AtomicU64::new(range.start);
    let found = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
            s.spawn(|| {
                while found.lock().unwrap().len() < 4 {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= range.end {
                        break;
                    }
                    if let Some(e) = finds(seed) {
                        found.lock().unwrap().push((seed, e));
                    }
                }
            });
        }
    });
    let found = found.into_inner().unwrap();
    let ran = next.into_inner().min(range.end) - range.start;
    panic!(
        "{name} ({what}): seeds {blind:?} do not find it; of {ran} others, these do: {found:#?}"
    );
}

/// Each seed of [`MISSED_GRANT`] passes, and finds the planted bug. If one
/// does not any more, the test looks for others, names them, and fails.
#[test]
fn the_missed_grant_bug_is_found() {
    let finds = |seed| {
        let p = Params::for_seed(seed);
        let planted = Params {
            mutant: Mutant::MissedGrant,
            ..p
        };
        bus::run(p, seed).is_ok()
            && bus::run(planted, seed).is_err_and(|e| e.starts_with("liveness"))
    };
    let blind: Vec<u64> = (MISSED_GRANT.iter().copied())
        .filter(|&s| !finds(s))
        .collect();
    if blind.is_empty() {
        return;
    }
    let found: Vec<u64> = (0..2_000).filter(|&s| finds(s)).take(4).collect();
    panic!("seeds {blind:?} do not find the missed grant; these do: {found:?}");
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
    let errors: Vec<String> = (0..16)
        .filter_map(|seed| {
            let p = Params {
                forge_every: 300_000,
                mutant: Mutant::TrustingFence,
                ..Params::for_seed(seed)
            };
            bus::run(p, seed).err()
        })
        .collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("which no holder acquired")),
        "the planted bug is not found: {errors:#?}"
    );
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
