//! Model checks of the hold with Stateright, over the real voter and
//! candidate.
//!
//! The bounds: three voters, two candidates, faults during the first three
//! rounds and fourteen more after them. The fault budget is 3 in a
//! release build and 1 in a debug one, as the tests of every ci run take
//! it, a smoke test; `NOXERVE_MODEL_FAULTS` changes it (the protocol
//! checks use 4).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use noxerve_check::Mutant;
use noxerve_check::hold_model::{HoldModel, World};
use stateright::report::{ReportData, ReportDiscovery, Reporter};
use stateright::{Checker, HasDiscoveries, Model, Path};

const CALM_BY: u64 = 3;

fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(if cfg!(debug_assertions) { 1 } else { 3 })
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// One line on a search of `m` that `c` ran from `start`: its states, its
/// time and the test process's peak memory so far.
fn searched<C: Checker<HoldModel>>(name: &str, m: &HoldModel, c: &C, start: Instant) {
    let peak = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM"))
                .map(str::to_owned)
        })
        .map_or("peak memory unknown".to_owned(), |l| {
            l.split_whitespace().collect::<Vec<_>>()[1..].join(" ")
        });
    eprintln!(
        "{name}, {} faults: {} states ({} unique), {:.1?}, peak memory {peak}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
}

/// The steps of a path, one line each, with the state after it.
fn trace(m: &HoldModel, path: Path<World, noxerve_check::hold_model::Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {}\n", m.describe_action(&a));
        }
    }
    out
}

#[test]
fn the_hold_is_safe_and_live() {
    let m = HoldModel::new(CALM_BY, faults());
    let start = Instant::now();
    // With voters that keep waiting pre-votes, a search of four faults
    // outgrows a runner's memory (over 15 GB), its liveness search most,
    // with 21 million states past 14 GB. `HOLD_SEARCH_LIMIT=<minutes>` (the
    // nightly run, or one that asks for its form) searches it depth first
    // in [`SHARES`] shares one after another, each in full, and each begun
    // within that limit. A share that the limit leaves no time to begin
    // fails the check, rather than leave part of the search out quietly.
    // Every other run searches three faults in full, and samples four by
    // seeded random walks from seed 11, up to 20 million states, which
    // find bugs and prove nothing.
    let limit = std::env::var("HOLD_SEARCH_LIMIT")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.parse::<f64>().expect("HOLD_SEARCH_LIMIT is minutes"));
    let checker = m.clone().checker().threads(threads());
    if m.faults < 4 {
        let c = checker.spawn_dfs().join();
        return safe_and_live(&m, &c, "a search", start);
    }
    match limit {
        Some(minutes) => {
            let end = start + Duration::from_secs_f64(minutes * 60.0);
            let mut second = false;
            for i in 0..SHARES {
                let share = HoldModel {
                    share: (i, SHARES),
                    ..m.clone()
                };
                assert!(
                    Instant::now() < end,
                    "share {i} of {SHARES} left out, \
                     as the search limit passed before it began"
                );
                forget_peak_memory();
                let c = (share.clone().checker().threads(threads()))
                    .spawn_dfs()
                    .report(&mut Progress(Duration::from_secs(30)));
                let what = format!("share {i} of {SHARES}, a search");
                second |= verdict(&share, &c, &what, start);
            }
            assert!(second, "the model is vacuous");
        }
        None => {
            let three = HoldModel::new(CALM_BY, 3);
            let c = three
                .clone()
                .checker()
                .threads(threads())
                .spawn_dfs()
                .join();
            safe_and_live(&three, &c, "a search", start);
            let start = Instant::now();
            let c = checker
                .target_state_count(20_000_000)
                .spawn_simulation(11, stateright::UniformChooser)
                .join();
            safe_and_live(
                &m,
                &c,
                "a sample, not a search: random walks from seed 11",
                start,
            );
        }
    }
}

/// The shares of the nightly search of four faults (see the hold model's
/// shares). Each is a search of its own, which frees its memory before
/// the next, and prints its own peak. With eight, the largest peaks near
/// half of the step's memory limit.
const SHARES: u8 = 8;

/// The verdict of [`the_hold_is_safe_and_live`] on what `c` explored.
fn safe_and_live(m: &HoldModel, c: &impl Checker<HoldModel>, what: &str, start: Instant) {
    assert!(verdict(m, c, what, start), "the model is vacuous");
}

/// Fails on any counterexample that `c` found in `m`, and says whether it
/// reached a second tenure.
fn verdict(m: &HoldModel, c: &impl Checker<HoldModel>, what: &str, start: Instant) -> bool {
    eprintln!(
        "hold model, {} faults, {what}: {} states ({} unique), depth {}, {:.1?}, {}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed(),
        peak_memory()
    );
    let failed: Vec<_> = [
        "each epoch has one holder",
        "epochs grow from tenure to tenure",
        "the sink never takes an older token",
        "two certificates for one epoch convict the liar alone",
        "the sink takes one holder per epoch",
        "the sink takes only certified epochs",
        "no pre-vote goes out of a round withdrawn at its voter",
        "no round handles more than the allowance of the run's events",
        "once calm, some candidate holds",
        "once calm, no holder is superseded unless declared dead",
    ]
    .into_iter()
    .filter_map(|name| Some((name, c.discovery(name)?)))
    .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    c.discovery("a second tenure").is_some()
}

/// The models forget a voter's withdrawn round once no pre-vote it concerns
/// is under way, which the runtime cannot know. Where the search fits
/// both ways, with handovers and with the liar, every property comes out
/// the same with and without forgetting, and no candidate ever sends a
/// pre-vote of a round it withdrew at that voter: no pre-vote that a
/// voter forgot about can come after. With handovers, the safety
/// properties are checked with up to two faults, and the liveness ones
/// with one. Two faults keep 8 million states without forgetting, which a
/// search for safety visits in 160 MB, while the liveness search keeps
/// them all and took 15 GB, all of a runner's memory.
#[test]
fn forgetting_withdrawn_rounds_changes_no_answer() {
    let models = [
        HoldModel {
            handovers: true,
            liveness: false,
            ..HoldModel::new(CALM_BY, faults().min(2))
        },
        HoldModel {
            handovers: true,
            ..HoldModel::new(CALM_BY, faults().min(1))
        },
        HoldModel {
            liar: Some(3),
            liveness: false,
            ..HoldModel::new(CALM_BY, faults())
        },
    ];
    for m in models {
        let names: Vec<&'static str> = m.properties().iter().map(|p| p.name).collect();
        let found = |prune: bool| {
            let m = HoldModel { prune, ..m.clone() };
            let start = Instant::now();
            // Depth first: the same states as breadth first
            // (`depth_first_visits_what_breadth_first_does`), without a
            // frontier of whole states, which outgrows a runner's memory
            // where withdrawn rounds are kept. Both check `always` and
            // `sometimes` properties on each state they visit, and hand
            // `eventually` ones to the same liveness search of their own.
            let c = m.clone().checker().threads(threads()).spawn_dfs().join();
            eprintln!(
                "liar {:?}, handovers {}, liveness {}, {} faults, forgetting {prune}: {} states ({} unique), {:.1?}",
                m.liar,
                m.handovers,
                m.liveness,
                m.faults,
                c.state_count(),
                c.unique_state_count(),
                start.elapsed()
            );
            let found: Vec<&'static str> = (names.iter())
                .copied()
                .filter(|&name| c.discovery(name).is_some())
                .collect();
            found
        };
        let (kept, forgot) = (found(false), found(true));
        assert_eq!(
            kept, forgot,
            "what the search finds changes with forgetting"
        );
        assert!(
            !kept.contains(&"no pre-vote goes out of a round withdrawn at its voter"),
            "a pre-vote of a withdrawn round went out"
        );
    }
}

/// The depth-first search of [`forgetting_withdrawn_rounds_changes_no_answer`]
/// visits the states the breadth-first one does, and finds the same
/// properties broken, on a model small enough for both.
#[test]
fn depth_first_visits_what_breadth_first_does() {
    let m = HoldModel {
        handovers: true,
        prune: false,
        ..HoldModel::new(CALM_BY, 1)
    };
    let names: Vec<&'static str> = m.properties().iter().map(|p| p.name).collect();
    fn found<C: Checker<HoldModel>>(names: &[&'static str], c: &C) -> Vec<&'static str> {
        (names.iter())
            .copied()
            .filter(|&n| c.discovery(n).is_some())
            .collect()
    }
    let bfs = m.clone().checker().threads(threads()).spawn_bfs().join();
    let dfs = m.clone().checker().threads(threads()).spawn_dfs().join();
    eprintln!(
        "breadth first {} unique states, depth first {}",
        bfs.unique_state_count(),
        dfs.unique_state_count()
    );
    assert_eq!(bfs.unique_state_count(), dfs.unique_state_count());
    assert_eq!(found(&names, &bfs), found(&names, &dfs));
}

/// A planted bug: a voter answers a grant before it stores it, and the
/// write is lost. Two candidates then hold one epoch: the safety
/// properties are not vacuous.
#[test]
fn an_answer_before_the_store_is_found() {
    let m = HoldModel {
        mutant: Mutant::AnswerBeforeStore,
        liveness: false,
        ..HoldModel::new(CALM_BY, 1)
    };
    let name = "each epoch has one holder";
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(name).expect("one epoch, two holders");
    eprintln!("{name}, answered before stored:\n{}", trace(&m, path));
}

/// A planted bug: a voter that missed a grant refuses the holder's
/// confirms, and any refused confirm stops the holder, so the hold is lost
/// with nothing failed. Planted back in the voter's adapter, it
/// must be found; without it, `the_hold_is_safe_and_live` passes. It takes
/// two faults. The grant that the voter misses is late or lost, and in the
/// order of sending, the confirm that finds the voter without it comes
/// after a fault of its own.
#[test]
fn the_missed_grant_bug_is_found() {
    // Two faults: the grant that the voter misses is late or lost, and
    // the order that brings the confirm first may take a fault of its own.
    let m = HoldModel {
        mutant: Mutant::MissedGrant,
        ..HoldModel::new(CALM_BY, 2)
    };
    let name = "once calm, no holder is superseded unless declared dead";
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    searched("the missed grant", &m, &c, start);
    let path = c.discovery(name).expect("the planted bug is found");
    let trace = trace(&m, path);
    eprintln!("{name}, with the missed-grant bug:\n{trace}");
    // The grant is lost or comes late, and the confirm finds the voter
    // without it.
    let missed = trace.contains("LOSE") || trace.contains("POSTPONE");
    assert!(missed && trace.contains("Confirm"), "{trace}");
}

/// Safety properties that must hold in `m`, and what is printed for each
/// counterexample.
const SAFETY: &[&str] = &[
    "a successor takes no handover behind its former holder",
    "no pre-vote goes out of a round withdrawn at its voter",
    "the sink never takes an older token",
    "two certificates for one epoch convict the liar alone",
    "the sink takes one holder per epoch",
    "the sink takes only certified epochs",
    "each round's messages stay within the allowance",
    "no round handles more than the allowance of the run's events",
];

/// Prints how far a search got every half minute, with the peak memory,
/// so that a check that runs out of time shows how far it went.
struct Progress(Duration);

impl<M: Model> Reporter<M> for Progress {
    fn report_checking(&mut self, data: ReportData) {
        if data.duration >= self.0 {
            self.0 += Duration::from_secs(30);
            eprintln!(
                "{:?}: {} states ({} unique), depth {}, {}",
                data.duration,
                data.total_states,
                data.unique_states,
                data.max_depth,
                peak_memory()
            );
        }
    }

    fn report_discoveries(&mut self, _: &M, _: BTreeMap<&'static str, ReportDiscovery<M>>) {}

    fn delay(&self) -> Duration {
        Duration::from_millis(100)
    }
}

/// The most memory the test process has held so far, as Linux reports it
/// (`VmHWM`), or that it cannot say.
fn peak_memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    match status.lines().find_map(|l| l.strip_prefix("VmHWM:")) {
        Some(kb) => {
            let kb: u64 = kb.trim().trim_end_matches("kB").trim().parse().unwrap_or(0);
            format!("peak memory {} MB", kb / 1024)
        }
        None => "peak memory unknown".into(),
    }
}

/// Starts the peak memory that [`peak_memory`] reports afresh, from what
/// the process holds now, where Linux can (`/proc/self/clear_refs`).
fn forget_peak_memory() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

/// Checks `m` to the end: no safety counterexample, and `sometimes`
/// reached. It searches depth first, which visits the same states as
/// breadth first without a frontier of whole states, as the count of the
/// messages of each round, which every world keeps, would make that
/// frontier outgrow a runner's memory with four faults.
fn safe(m: &HoldModel, sometimes: &'static str) {
    let start = Instant::now();
    let c = (m.clone().checker().threads(threads()).spawn_dfs())
        .report(&mut Progress(Duration::from_secs(30)));
    eprintln!(
        "hold model, liar {:?}, forger {}, {} faults: {} states ({} unique), {:.1?}, {}",
        m.liar,
        m.forge,
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed(),
        peak_memory()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .filter_map(|&name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    assert!(c.discovery(sometimes).is_some(), "never: {sometimes}");
}

/// Finds a counterexample to `name` in `m`, and prints it. It searches
/// depth first, which keeps no frontier of whole states. A search for a
/// planted bug with two faults and every option on would outgrow a
/// runner's memory breadth first before it reaches the bug.
fn found(m: &HoldModel, name: &'static str, what: &str) {
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_dfs()
        .report(&mut Progress(Duration::from_secs(30)));
    eprintln!(
        "{what}: {} states ({} unique), {:.1?}, {}",
        c.state_count(),
        c.unique_state_count(),
        start.elapsed(),
        peak_memory()
    );
    let path = c
        .discovery(name)
        .unwrap_or_else(|| panic!("{what}: not found"));
    eprintln!("{name}, {what}:\n{}", trace(m, path));
}

/// Voter 3 signs a grant for whoever asks. Two candidates then hold one
/// epoch under two valid certificates, each with an honest voter and the
/// liar. The certificates hold a proof against the liar alone, and once
/// both holders' effects reach the sink, the sink convicts it. That takes
/// two faults at least, as in the order of sending the second candidate's
/// request reaches an honest voter before the first's only by overtaking
/// it.
#[test]
fn an_equivocating_voter_is_convicted() {
    let m = HoldModel {
        liar: Some(3),
        liveness: false,
        ..HoldModel::new(CALM_BY, faults().max(2))
    };
    safe(&m, "the sink convicts the liar");
}

/// A process outside the hold sends the sink an effect under an epoch
/// above every grant, with signatures it cannot make: the sink refuses it,
/// and the holder is not fenced out.
#[test]
fn a_forged_certificate_is_refused() {
    let m = HoldModel {
        forge: true,
        liveness: false,
        ..HoldModel::new(CALM_BY, faults())
    };
    safe(&m, "a second tenure");
}

/// A planted bug: the sink's fence takes any signature. The forged
/// certificate gets through.
#[test]
fn a_trusting_fence_is_found() {
    let m = HoldModel {
        forge: true,
        liveness: false,
        mutant: Mutant::TrustingFence,
        ..HoldModel::new(CALM_BY, 0)
    };
    found(
        &m,
        "the sink takes only certified epochs",
        "a fence that trusts every signature",
    );
}

/// A planted bug: the sink checks tokens alone. With an equivocating
/// voter, it takes the effects of two holders of one epoch.
#[test]
fn a_sink_without_certificates_is_found() {
    let m = HoldModel {
        liar: Some(3),
        liveness: false,
        mutant: Mutant::PlainSink,
        ..HoldModel::new(CALM_BY, 2)
    };
    found(
        &m,
        "the sink takes one holder per epoch",
        "a sink that checks no certificate",
    );
}

/// The holder may write once, which raises its state version past the
/// other candidate's, and hand the hold over once, at any moment and to a
/// successor behind it or not. The hold stays safe and live: a successor
/// behind the state never acts on a handover, and the hold moves on.
/// Two faults, also in the nightly run, reach about 5.8 million states
/// in about two minutes. Three faults need more memory than a runner has.
#[test]
fn handovers_are_safe_and_live() {
    let m = HoldModel {
        handovers: true,
        ..HoldModel::new(CALM_BY, faults().min(2))
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model with handovers, {} faults: {} states ({} unique), {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .copied()
        .chain([
            "each epoch has one holder",
            "epochs grow from tenure to tenure",
            "once calm, some candidate holds",
            "once calm, no holder is superseded unless declared dead",
        ])
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
}

/// The two candidates start with a view that ranks them in the order
/// opposite to the voters', until one view change before calm. With
/// handovers, the hold stays safe and live across it: once calm, a
/// candidate holds. With one fault: two need more memory than a runner
/// has.
#[test]
fn handovers_are_safe_and_live_across_views_that_disagree() {
    let m = HoldModel {
        handovers: true,
        split: true,
        ..HoldModel::new(CALM_BY, faults().min(1))
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model with handovers and views that disagree, {} faults: {} states ({} unique), {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .copied()
        .chain([
            "each epoch has one holder",
            "epochs grow from tenure to tenure",
            "once calm, some candidate holds",
        ])
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
}

/// A member that does not hold may give the hold up before calm, or want
/// it again: with handovers, the hold stays safe and live, and once calm a
/// candidate holds if one that wants it is not behind the state. One
/// change of wish, with one fault: two need more memory than a runner has.
#[test]
fn handovers_are_safe_and_live_as_wishes_change() {
    let m = HoldModel {
        handovers: true,
        wishes: 1,
        ..HoldModel::new(CALM_BY, faults().min(1))
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model with handovers and changes of wish, {} faults: {} states ({} unique), {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .copied()
        .chain([
            "each epoch has one holder",
            "epochs grow from tenure to tenure",
            "once calm, some candidate holds",
        ])
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
}

/// Each round handles at most `(1 + e) × c × a` messages, with `e` its
/// events, `c` the candidates and `a` the messages of one attempt (protocol
/// section 7.5, attempts per event): with handovers, changes of wish and
/// views that disagree, whatever the faults.
#[test]
fn the_messages_of_a_round_stay_within_the_allowance() {
    let m = HoldModel {
        handovers: true,
        wishes: 1,
        split: true,
        allowance: true,
        ..HoldModel::new(CALM_BY, faults().min(1))
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model with the allowance, {} faults: {} states ({} unique), {:.1?}, a = {}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed(),
        m.per_attempt()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .copied()
        .chain([
            "each epoch has one holder",
            "once calm, some candidate holds",
        ])
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
}

/// A planted bug: a handover carries no state version. A successor behind
/// the holder's writes takes the hold, and acts on state older than its
/// former holder's until a voter that knows the newer version stops it.
#[test]
fn a_blind_handover_is_found() {
    let m = HoldModel {
        handovers: true,
        mutant: Mutant::BlindHandover,
        ..HoldModel::new(CALM_BY, 0)
    };
    found(
        &m,
        "a successor takes no handover behind its former holder",
        "a handover to a successor behind the state",
    );
}

/// A voter whose disk is lost, during a grant or after it, comes back
/// without its state in a new incarnation, and recovers from the other two
/// before it votes again; they record the recovery, and candidates drop
/// the votes of its lifetime before: no epoch has two holders, the sink
/// takes one holder per epoch, once calm the hold is held, and the voter
/// that recovered votes again.
#[test]
fn a_voter_that_lost_its_state_keeps_every_epoch_to_one_holder() {
    // Two faults: a crash that loses the state, and one more after the
    // recovery, as only something that happens has a candidate ask again,
    // and asked, the voter votes.
    let m = HoldModel {
        amnesia: true,
        ..HoldModel::new(CALM_BY, 2)
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    searched("a voter that lost its state", &m, &c, start);
    let failed: Vec<_> = [
        "each epoch has one holder",
        "epochs grow from tenure to tenure",
        "the sink never takes an older token",
        "the sink takes one holder per epoch",
        "once calm, some candidate holds",
    ]
    .into_iter()
    .filter_map(|name| Some((name, c.discovery(name)?)))
    .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    assert!(
        failed.is_empty(),
        "{:?}",
        failed.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    assert!(
        c.discovery("a voter that lost its state recovers and votes")
            .is_some(),
        "no voter recovered"
    );
}

/// As above, with the four faults that the search for candidates that
/// ignore recoveries takes (below), for the safety rules alone: the bug
/// found there counts only if, unplanted, they hold in the same search.
#[test]
fn a_voter_that_lost_its_state_keeps_every_epoch_to_one_holder_with_four_faults() {
    let faults = faults();
    if faults < 4 {
        eprintln!("a voter that lost its state, with four faults, not {faults}: left out");
        return;
    }
    let m = HoldModel {
        amnesia: true,
        liveness: false,
        ..HoldModel::new(CALM_BY, 4)
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    searched("a voter that lost its state, safety", &m, &c, start);
    let failed: Vec<_> = [
        "each epoch has one holder",
        "epochs grow from tenure to tenure",
        "the sink never takes an older token",
        "the sink takes one holder per epoch",
    ]
    .into_iter()
    .filter_map(|name| Some((name, c.discovery(name)?)))
    .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    assert!(
        failed.is_empty(),
        "{:?}",
        failed.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
}

/// A planted bug: candidates that count the votes a voter gave before it
/// lost its state, after it recovered. The vote of the earlier lifetime
/// and one of the later complete two quorums for one epoch.
///
/// It takes four faults: two postponed pre-votes put one candidate ahead,
/// a postponed grant keeps it from one voter, and a crash loses the state
/// of a voter that granted it. A lost message closes its link, and the
/// candidate asks again at once, so three no longer reach it. The run with
/// four faults (protocol.yml) searches it, in 21 million states and 7 GB;
/// with fewer it cannot be there, and the search is left out.
#[test]
fn candidates_that_ignore_recoveries_are_found() {
    let faults = faults();
    if faults < 4 {
        eprintln!("candidates that ignore recoveries take four faults, not {faults}: left out");
        return;
    }
    let m = HoldModel {
        amnesia: true,
        mutant: Mutant::UnfencedRecovery,
        liveness: false,
        ..HoldModel::new(CALM_BY, 4)
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    searched("candidates that ignore recoveries", &m, &c, start);
    let path = c
        .discovery("each epoch has one holder")
        .expect("an epoch held twice is found");
    eprintln!("{}", trace(&m, path));
}

/// A planted bug: a voter that lost its state votes again, from nothing.
/// It grants an epoch it granted before to another candidate, which then
/// holds it too.
#[test]
fn a_voter_that_votes_after_losing_its_state_is_found() {
    let m = HoldModel {
        amnesia: true,
        mutant: Mutant::AmnesicVoter,
        liveness: false,
        // Three faults: with two, delivered in the order the net keeps,
        // no run has the amnesic voter grant an epoch a second time.
        ..HoldModel::new(CALM_BY, 3)
    };
    let name = "each epoch has one holder";
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    searched("a voter that votes after losing its state", &m, &c, start);
    let path = c.discovery(name).expect("one epoch, two holders");
    eprintln!("{name}, voted after losing its state:\n{}", trace(&m, path));
}

/// A bug that `plants.py` plants in the candidate, named by
/// `NOXERVE_PLANTED`, is found: with `asks-past-a-kept-epoch`, a successor
/// whose take-over was lost does not ask for the epoch the voters keep for
/// it, and nobody holds; with `keeps-a-way-made-when-granted`, a member
/// that a voter refused `named`, and that a quorum granted all the same,
/// counts that refusal still once it let go, and never asks again; with
/// `retries-a-refused-attempt-at-once`, a successor behind the state asks
/// again within its round each time a voter refuses it, and the round
/// handles more messages than its allowance; with
/// `names-on-a-release-older-than-an-answer`, a voter names a member as of
/// a release that came after the member's newer pre-vote, and the member
/// gives the hold up, so the voter names it for good and nobody holds; with
/// `asks-again-on-no-handover`, a member asks anew each time another tells
/// it that no handover comes, of the epoch its voters keep for that other,
/// and a round with four faults never ends.
#[test]
#[ignore = "for a planted bug: NOXERVE_PLANTED=<name>"]
fn a_planted_bug_is_found() {
    let bug = std::env::var("NOXERVE_PLANTED").expect("NOXERVE_PLANTED names a bug");
    if bug == "retries-a-refused-attempt-at-once" {
        let m = HoldModel {
            handovers: true,
            allowance: true,
            ..HoldModel::new(CALM_BY, 0)
        };
        found(&m, "each round's messages stay within the allowance", &bug);
        return;
    }
    if bug == "asks-again-on-no-handover" {
        // The round without end of a_word_that_no_handover_comes_ends_its_round,
        // which a search of four faults reaches.
        let m = HoldModel {
            liveness: false,
            ..HoldModel::new(CALM_BY, 4)
        };
        let flood = "no round handles more than the allowance of the run's events";
        found(&m, flood, &bug);
        return;
    }
    if bug == "names-on-a-release-older-than-an-answer" {
        // Two faults, as the release comes after the member's newer
        // pre-vote, which in the order of sending is one message overtaking
        // another.
        let m = HoldModel {
            handovers: true,
            wishes: 1,
            split: true,
            ..HoldModel::new(CALM_BY, 2)
        };
        found(&m, "once calm, some candidate holds", &bug);
        return;
    }
    let m = match bug.as_str() {
        "asks-past-a-kept-epoch" | "keeps-a-way-made-when-granted" => HoldModel {
            handovers: true,
            ..HoldModel::new(CALM_BY, 2)
        },
        other => panic!("no model finds {other}"),
    };
    // Found with and without forgetting withdrawn rounds.
    for prune in [true, false] {
        found(
            &HoldModel { prune, ..m.clone() },
            "once calm, some candidate holds",
            &bug,
        );
    }
}

/// A schedule of four faults that once made a round without end (protocol
/// section 7.5, attempts per event). A member out of reach releases, then
/// crashes; in its new lifetime it claims the hold from the other member,
/// which hands it over, and two of the release's requests are put off to
/// the next round. Voters 1 and 2 still keep the old epoch for the other
/// member, which answers the new lifetime's `back` that no handover comes,
/// of that very epoch. The new lifetime then asked anew, heard the voters
/// name the other member again, told it again, and heard the same answer,
/// for as long as the release was put off. Now the schedule stops one step
/// sooner. The other member sends no word that no handover comes in answer
/// to the new lifetime's second `back`, nothing of the round is left in
/// flight, and the round ends.
///
/// Each line of the schedule is an action as the model describes it, and
/// the order of sending makes the schedule the same whatever the encoding
/// of the messages.
#[test]
fn a_word_that_no_handover_comes_ends_its_round() {
    let m = HoldModel {
        liveness: false,
        ..HoldModel::new(CALM_BY, 4)
    };
    let mut w = m.init_states().remove(0);
    let mut actions = Vec::new();
    for line in include_str!("schedules/no-handover-storm.txt").lines() {
        actions.clear();
        m.actions(&w, &mut actions);
        let a = (actions.iter())
            .find(|a| m.describe_action(a) == line)
            .unwrap_or_else(|| {
                let enabled: Vec<String> = actions.iter().map(|a| m.describe_action(a)).collect();
                panic!(
                    "the schedule goes on with {line}, and the model offers only\n{}",
                    enabled.join("\n")
                )
            })
            .clone();
        w = m.next_state(&w, a).expect("a step");
    }
    // The round goes on with no more faults. Every message in flight is
    // handled, until none is left for this round.
    let mut steps = 0;
    loop {
        actions.clear();
        m.actions(&w, &mut actions);
        let Some(a) = actions
            .iter()
            .find(|a| m.describe_action(a).starts_with("deliver "))
        else {
            break;
        };
        w = m.next_state(&w, a.clone()).expect("a step");
        steps += 1;
        assert!(
            !w.flood,
            "the round goes on past every allowance, {steps} messages on"
        );
    }
    eprintln!("the round ends {steps} messages after the schedule");
}
