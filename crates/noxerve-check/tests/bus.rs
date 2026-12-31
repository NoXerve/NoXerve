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
/// `plants.py`, what it was, the start of the failure it must cause (empty
/// for any), seeds that found it, and how many seeds from [`PLANTED_FROM`]
/// on must find it. CI plants each bug and requires one
/// of that range to find it ([`a_planted_bug_is_found`]): a change that
/// moves the runs cannot make a bug blind unseen, and one rarer than its
/// range fails the job. The stored seeds are evidence only, and run on
/// every change unplanted, where they have to pass.
const ONCE: &[(&str, &str, &str, &[u64], u64)] = &[
    (
        "ignores-claims",
        "an epoch counter operation starved while others kept starting new ones",
        "",
        &[100016, 100025, 100043, 100052],
        1_000,
    ),
    (
        "ballot-without-operation",
        "two operations of one worker stored two epochs under one ballot",
        "",
        &[100000, 100012, 100024, 100029],
        1_000,
    ),
    (
        "largest-epoch-for-value",
        "an epoch round took its own epoch for the value when a larger ballot had passed it",
        "",
        &[100370, 100797, 101190, 101323],
        5_000,
    ),
    (
        "keeps-an-asked-epoch",
        "an attempt that failed never released the epoch it asked for, and voters kept it for a member that no longer asked",
        "",
        &[101044, 114002],
        20_000,
    ),
    (
        "asks-past-a-kept-epoch",
        "a successor behind the version of its lost handover never asked for the epoch the voters kept for it",
        "",
        &[100299, 101303, 102358, 103658],
        10_000,
    ),
    (
        "drops-any-pre-vote-on-a-close",
        "the close of an older link dropped a pre-vote that came on the next one, unanswered",
        "waiting",
        &[],
        20_000,
    ),
    (
        "lets-a-replaced-naming-go",
        "a member named that a better one took the place of asked again, and its pre-vote was dropped as answered while the voter told it to wait",
        "waiting",
        &[],
        20_000,
    ),
    (
        "tells-a-holder-to-the-best-alone",
        "a voter told only its best-ranked waiter that a member holds there, not the others that rank before that member",
        "told",
        &[],
        20_000,
    ),
    (
        "names-past-a-holder-alive-again",
        "a voter that took its holder for dead by mistake kept naming a waiter once the holder was alive again, and told the waiters ranking before it nothing",
        "told",
        &[20808155509],
        20_000,
    ),
    (
        "answers-a-pre-vote-on-release",
        "a voter counted the pre-vote that its holder sent before releasing as answered by the release, and kept no later copy of it",
        "waiting",
        &[20808003208],
        20_000,
    ),
    (
        "tells-a-holder-once",
        "a voter told a waiter of a holder once, and not again when that member came to hold there under a newer epoch",
        "told",
        &[],
        20_000,
    ),
    (
        "tells-waiters-no-holder",
        "a voter told no waiter that a member holds there",
        "told",
        &[],
        20_000,
    ),
];

/// The seeds among which the planted missed-grant bug must fail liveness
/// mode (a tenure that starts after healing is lost on a voter's refusal)
/// on at least [`MISSED_GRANT_FOUND`] of them, while the protocol as it is
/// passes on every one. The bug shows on a few seeds in a hundred, and
/// which ones moves with any change of the hold's messages: a voter
/// refuses the confirm of a lifetime it takes for dead with `dead`, as it
/// refuses its grant, and on seeds where the candidate's lifetime was
/// taken for dead the confirm no longer reaches the missed grant. So the
/// test counts over a range, and pins no seed.
const MISSED_GRANT: std::ops::Range<u64> = 0..200;

/// How many seeds of [`MISSED_GRANT`] at least find the missed grant.
const MISSED_GRANT_FOUND: usize = 2;

/// Seeds on which nobody held after a heal: a voter, free again, kept
/// naming the holder's own pre-vote while a better-ranked member that it
/// refused while that holder held waited there.
const NAMED_PAST_A_WAITER: &[u64] = &[20811180355, 20811186095];

/// A seed on which a candidate waited at a voter that kept nothing of it:
/// the voter told it that a handover made it the holder, and then took a
/// copy of that pre-vote, sent again over the next link, as one that came
/// late, while it refused it `named`.
const ASKED_AGAIN_AFTER_AN_ANSWER: &[u64] = &[20811063437];

/// A seed on which a voter took a lifetime for dead by a verdict on an
/// older one of the same member: it said yes to a candidate while it held
/// a live holder's grant, and then kept nothing of that yes, as it took the
/// candidate's new lifetime for dead too. Seeds 101044 and 103658, kept in
/// [`ONCE`] with their plants and so run here too, failed alike: a voter
/// said yes to a lifetime it took for dead, and dropped it in the same
/// step; it now refuses such a pre-vote with `dead`.
const A_VERDICT_ON_AN_OLDER_LIFETIME: &[u64] = &[20808155509];

/// A seed on which nobody held after a heal. A voter refused a candidate
/// as another member held, and said yes once that member released; the
/// link brought the refusal after the yes, and the candidate took it for
/// that yes taken back, while the voter named it and granted nobody else.
const A_LATE_HELD: &[u64] = &[20815014540];

/// A seed on which nobody held after a heal. Two voters told a member
/// they kept an epoch for it, by a handover whose take-over was lost, and
/// a third refused the member's grant of that epoch naming another. The
/// member released the epoch past that voter, as one that kept nothing of
/// it, and then the voter took the handover too and kept the epoch for it
/// for good. A release of an epoch that a voter says it keeps for the
/// member now goes past no voter, as one handed over by a take-over.
const A_HANDOVER_AFTER_A_NAMING: &[u64] = &[20818172706];

#[test]
fn seeds_pass() {
    let seeds: Vec<u64> = (ONCE.iter())
        .flat_map(|&(_, _, _, seeds, _)| seeds.iter().copied())
        .chain(NAMED_PAST_A_WAITER.iter().copied())
        .chain(ASKED_AGAIN_AFTER_AN_ANSWER.iter().copied())
        .chain(A_VERDICT_ON_AN_OLDER_LIFETIME.iter().copied())
        .chain(A_LATE_HELD.iter().copied())
        .chain(A_HANDOVER_AFTER_A_NAMING.iter().copied())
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

/// Runs the seeds of `NOXERVE_SIM_SEEDS` alone, each with its result: with
/// `NOXERVE_SIM_LOG`, the event log of a failing one, to replay it.
#[test]
#[ignore = "for one seed: NOXERVE_SIM_SEEDS=start..end"]
fn the_seeds_asked_for_run() {
    for seed in bus::seeds(0..0) {
        match bus::run(Params::for_seed(seed), seed) {
            Ok(r) => eprintln!("seed {seed}: passes, {} tenures", r.tenures),
            Err(e) => eprintln!("seed {seed}: {e}"),
        }
    }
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

/// The first seed of the range in which each planted bug must be found.
const PLANTED_FROM: u64 = 100_000;

/// With the bugs of `plants.py` in the code, and the one that
/// `NOXERVE_PLANTED` names turned on: some seed of its range fails with
/// it, and passes without it, run again in a process of its own where no
/// bug is on (the switch is read once a process). A seed that fails
/// without the bug too finds a fault of the code, not the bug: the test
/// names it and fails. It names the first seed that finds the bug, and
/// which stored seeds still do.
#[test]
#[ignore = "needs the bugs of plants.py in the code"]
fn a_planted_bug_is_found() {
    let name = std::env::var("NOXERVE_PLANTED").expect("NOXERVE_PLANTED names a bug");
    let bug = ONCE.iter().find(|(n, ..)| *n == name);
    let &(_, what, law, stored, within) = bug.expect("a bug with seeds in ONCE");
    let finds = |seed| {
        bus::run(Params::for_seed(seed), seed)
            .err()
            .filter(|e| e.starts_with(law))
    };
    let range = PLANTED_FROM..PLANTED_FROM + within;
    let next = AtomicU64::new(range.start);
    let found = Mutex::new(None);
    let faults = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
            s.spawn(|| {
                while found.lock().unwrap().is_none() {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= range.end {
                        break;
                    }
                    let Some(e) = finds(seed) else { continue };
                    match passes_unplanted(seed) {
                        true => _ = found.lock().unwrap().get_or_insert((seed, e)),
                        false => faults.lock().unwrap().push((seed, e)),
                    }
                }
            });
        }
    });
    let still: Vec<u64> = (stored.iter().copied())
        .filter(|&s| finds(s).is_some() && passes_unplanted(s))
        .collect();
    eprintln!("{name}: of the stored seeds {stored:?}, these still find it: {still:?}");
    let faults = faults.into_inner().unwrap();
    assert!(
        faults.is_empty(),
        "{name}: these seeds fail without the bug too, a fault of the code: {faults:#?}"
    );
    match found.into_inner().unwrap() {
        Some((seed, e)) => eprintln!("{name} ({what}): seed {seed} finds it: {e}"),
        None => panic!(
            "{name} ({what}): no seed of {range:?} finds it: the bug went blind, or is rarer \
             than its range"
        ),
    }
}

/// Whether `seed` passes with no planted bug on: run in a process of its
/// own, as the switch of the bugs is read once a process.
fn passes_unplanted(seed: u64) -> bool {
    let out = std::process::Command::new(std::env::current_exe().expect("this test"))
        .args([
            "--ignored",
            "--exact",
            "the_seeds_asked_for_run",
            "--nocapture",
        ])
        .env_remove("NOXERVE_PLANTED")
        .env("NOXERVE_SIM_SEEDS", format!("{seed}..{}", seed + 1))
        .output()
        .expect("run the seed");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        text.contains(&format!("seed {seed}: ")),
        "the seed did not run: {text}"
    );
    text.contains(&format!("seed {seed}: passes"))
}

/// Every seed of [`MISSED_GRANT`] passes, and at least
/// [`MISSED_GRANT_FOUND`] of them find the planted bug.
#[test]
fn the_missed_grant_bug_is_found() {
    let mut found = Vec::new();
    for seed in MISSED_GRANT {
        let p = Params::for_seed(seed);
        if let Err(e) = bus::run(p, seed) {
            panic!("seed {seed}: {e}");
        }
        let planted = Params {
            mutant: Mutant::MissedGrant,
            ..p
        };
        if bus::run(planted, seed).is_err_and(|e| e.starts_with("liveness")) {
            found.push(seed);
        }
    }
    assert!(
        found.len() >= MISSED_GRANT_FOUND,
        "only seeds {found:?} of {MISSED_GRANT:?} find the missed grant"
    );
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
