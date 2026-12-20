//! Model checks of candidates that wait for a hold, with Stateright, over
//! the real candidate and voter.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use noxerve_check::waits_model::{WaitsModel, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

const HOLDER: &str = "once the holder is dead, a candidate that reaches a quorum leads to a holder";
const BOUNDED: &str = "the messages stay within the bound";
const ONE: &str = "no two candidates hold at once";
const NAMING: &str = "a voter names nobody while another member holds there";
const ASKED: &str = "a voter names only a candidate that asked to wait";
const NEWEST: &str = "a voter keeps the newest pre-vote of each candidate";
const LATE: &str = "an older pre-vote comes late";
const REOPENED: &str = "a link opens again";
const DELAYED: &str = "a grant comes late";

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// 20 and 30 reach voters 1 and 2; 10 reaches none, and never asks.
const TWO_MAKE_WAY: u16 = 0b0_1101_1000;

/// The stall of the planted bug: 10 reaches voter 1, 20 voter 2, and 30
/// voters 2 and 3.
fn stall() -> WaitsModel {
    WaitsModel::new(&[(10, &[1]), (20, &[2]), (30, &[2, 3])])
}

/// The most of each count over the states seen, one candidate at a time:
/// rounds and requests by kind (pre-vote, grant, confirm, release),
/// withdrawals, messages to members, and second answers.
#[derive(Debug, Default)]
struct Most {
    rounds: [u8; 4],
    requests: [u8; 4],
    withdraws: u8,
    peers: u8,
    second: u8,
}

impl Most {
    fn take(&mut self, w: &World) {
        for (c, by) in w.by.iter().enumerate() {
            for k in 0..4 {
                self.rounds[k] = self.rounds[k].max(by.rounds[k]);
                self.requests[k] = self.requests[k].max(by.requests[k]);
            }
            self.withdraws = self.withdraws.max(by.withdraws);
            self.peers = self.peers.max(by.peers);
            self.second = self.second.max(w.second[c]);
        }
    }
}

/// Checks `m` to the end: no counterexample, and an example of each of
/// `sometimes`. Returns the most messages a run sent.
fn holds(m: &WaitsModel, sometimes: &[&'static str]) -> u32 {
    let start = Instant::now();
    let most = Arc::new(AtomicU32::new(0));
    let seen = most.clone();
    let longest = Arc::new(std::sync::Mutex::new(None));
    let keep = longest.clone();
    let counts = Arc::new(std::sync::Mutex::new(Most::default()));
    let count = counts.clone();
    let c = (m.clone().checker().threads(threads()))
        .visitor(move |p: Path<World, _>| {
            count.lock().unwrap().take(p.last_state());
            let sent = p.last_state().sent;
            if seen.fetch_max(sent, Ordering::Relaxed) < sent {
                *keep.lock().unwrap() = Some(p);
            }
        })
        .finish_when(HasDiscoveries::AnyFailures)
        // Depth first: it keeps the path it is on, not a whole level of
        // states, and stays within a runner's memory.
        .spawn_dfs()
        .join();
    let most = most.load(Ordering::Relaxed);
    if std::env::var("WAITS_MOST").is_ok()
        && let Some(p) = longest.lock().unwrap().take()
    {
        for (state, action) in p.into_vec() {
            eprintln!("{}ACTION {action:?}", state.in_flight());
        }
    }
    eprintln!(
        "{:?}: {} states ({} unique), at most {most} messages, {:.1?}; per candidate {:?}",
        m.reach,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed(),
        counts.lock().unwrap(),
    );
    for name in [HOLDER, BOUNDED, ONE, NAMING, ASKED, NEWEST] {
        if let Some(path) = c.discovery(name) {
            if std::env::var("WAITS_TRACE").is_ok() {
                for (state, action) in path.clone().into_vec() {
                    eprintln!("STATE {state:?}\nACTION {action:?}");
                }
            }
            panic!("{name}: {:?} {:#?}", m.reach, path.into_actions());
        }
    }
    for name in sometimes {
        assert!(c.discovery(name).is_some(), "never: {name}");
    }
    most
}

/// Candidates that reach too few voters to win make way for one that can:
/// the stall of the planted bug resolves.
#[test]
fn candidates_that_cannot_win_make_way() {
    holds(&stall(), &[]);
}

/// A candidate probes the voters for their keys at any moment, also while
/// its attempt waits: no voter keeps a probe waiting or names its
/// candidate by it, and a probe takes the place of no waiting pre-vote.
#[test]
fn a_probe_waits_for_nothing() {
    holds(&probing(), &[]);
}

/// The stall's reach, and one probe: 10 and 20, which reach one voter
/// each and never ask, know no voter's key, and 30 knows none until its
/// answers come.
fn probing() -> WaitsModel {
    let mut m = stall();
    m.probes = 1;
    m
}

/// A copy of an older pre-vote comes to a voter after the newer one: the
/// voter keeps the newer one, waiting or named, and a candidate holds.
/// 10 reaches voters 1 and 2, and 20 voters 2 and 3: when both win a
/// voter's yes and race for the grant, the one that loses asks again.
#[test]
fn a_late_pre_vote_takes_no_newer_ones_place() {
    holds(&late(), &[LATE]);
}

/// The model of [`a_late_pre_vote_takes_no_newer_ones_place`].
fn late() -> WaitsModel {
    let mut m = WaitsModel::pattern(0b0_0011_0011);
    m.lates = 1;
    m
}

/// A link to a voter that a request reached closes and opens again, and
/// the report that no way took that request comes after the voter is back:
/// the candidate keeps the voter in reach, and holds. 10 alone asks, and
/// reaches voters 1 and 2.
#[test]
fn a_late_no_way_report_keeps_the_voter_in_reach() {
    holds(&reopened(), &[REOPENED]);
}

/// The model of [`a_late_no_way_report_keeps_the_voter_in_reach`].
fn reopened() -> WaitsModel {
    let mut m = WaitsModel::pattern(0b0_0000_0011);
    m.reopens = 1;
    m
}

/// A grant of a candidate comes to a voter after the links reported that
/// no way took it, as one that a closed link held back: the voter keeps an
/// epoch for a candidate whose attempt failed, which a better-ranked one
/// may have told already of an older epoch. 10 and 20 reach every voter;
/// 30 none, and never asks.
#[test]
fn a_late_grant_leaves_no_stall() {
    holds(&delayed(), &[DELAYED]);
}

/// The model of [`a_late_grant_leaves_no_stall`].
fn delayed() -> WaitsModel {
    let mut m = WaitsModel::pattern(0b0_0011_1111);
    m.delays = 1;
    m
}

/// A waiting candidate that voters name holder of an epoch kept for it
/// makes way for a better-ranked claim, and the members still send no more
/// than the bound. 20 and 30 reach voters 1 and 2; 10 reaches none and
/// never asks. As views change, their ranks may turn around once: each
/// may then make way for the other, once per turn, and never more. With
/// `NOXERVE_WAITS=all` (the nightly run).
#[test]
fn waiting_candidates_make_way_within_the_bound() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    const ONCE: &str = "a waiting candidate makes way for a better-ranked claim";
    const BOTH: &str = "20 and 30 make way for each other";
    for (reranks, sometimes) in [(0, ONCE), (1, BOTH)] {
        let mut m = WaitsModel::pattern(TWO_MAKE_WAY);
        m.reranks = reranks;
        let start = Instant::now();
        let most = Arc::new(AtomicU32::new(0));
        let seen = most.clone();
        let counts = Arc::new(std::sync::Mutex::new(Most::default()));
        let count = counts.clone();
        let c = (m.clone().checker().threads(threads()))
            .visitor(move |p: Path<World, _>| {
                count.lock().unwrap().take(p.last_state());
                seen.fetch_max(p.last_state().sent, Ordering::Relaxed);
            })
            .finish_when(HasDiscoveries::AnyFailures)
            .spawn_dfs()
            .join();
        eprintln!(
            "{:?}, {reranks} turns of rank: {} states, at most {} messages, {:.1?}; per candidate {:?}",
            m.reach,
            c.unique_state_count(),
            most.load(Ordering::Relaxed),
            start.elapsed(),
            counts.lock().unwrap(),
        );
        for name in [HOLDER, BOUNDED, ONE, NAMING, ASKED, NEWEST] {
            if let Some(path) = c.discovery(name) {
                for (state, action) in path.clone().into_vec() {
                    eprintln!("{}ACTION {action:?}", state.in_flight());
                }
                panic!("{name}: {:?}, {reranks} turns", m.reach);
            }
        }
        let path = c
            .discovery(sometimes)
            .unwrap_or_else(|| panic!("never: {sometimes}"));
        eprintln!("{sometimes}: {:#?}", path.into_actions());
    }
}

/// One pattern, by `NOXERVE_WAITS_BITS`.
#[test]
fn one_pattern() {
    if let Ok(bits) = std::env::var("NOXERVE_WAITS_BITS") {
        holds(&WaitsModel::pattern(bits.parse().expect("bits")), &[]);
    }
}

/// Every reach pattern of three candidates and three voters, every link up
/// among them, with `NOXERVE_WAITS=all` (the nightly run).
#[test]
fn every_reach_pattern() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    // Voters are alike: one pattern of each set that a renaming of the
    // voters turns into one another.
    let most = (0..1u16 << 9)
        .filter(|&bits| bits == least_renaming(bits))
        .map(|bits| holds(&WaitsModel::pattern(bits), &[]))
        .max();
    eprintln!("at most {most:?} messages in any pattern");
}

/// The least of the patterns that renaming the voters of `bits` gives.
fn least_renaming(bits: u16) -> u16 {
    const ORDERS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let rename = |order: &[usize; 3]| {
        (0..9)
            .filter(|i| bits & (1 << i) != 0)
            .map(|i| 1u16 << (i / 3 * 3 + order[i % 3]))
            .sum::<u16>()
    };
    ORDERS.iter().map(rename).min().expect("orders")
}

/// 10 reaches voters 2 and 3, 20 voters 1 and 2, and 30 every voter; a
/// voter may miss one release. If 30 got an epoch from voter 2 alone and
/// released it while voter 2 was down, voter 2 keeps it, and names 30
/// alone, while 20 and 10 have voters 1 and 3: each of the three has one
/// voter. 30 makes way for the better-ranked claims on that epoch,
/// releases it again, and a candidate holds. With `NOXERVE_WAITS=all`
/// (the nightly run).
#[test]
fn a_missed_release_is_released_again() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    holds(&missed(), &[]);
}

/// The model of [`a_missed_release_is_released_again`].
fn missed() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[2, 3]), (20, &[1, 2]), (30, &[1, 2, 3])]);
    m.misses = 1;
    m
}

/// The planted bug that `NOXERVE_PLANTED` names, found:
/// - `keeps-waiting`: without withdrawals, the voters keep naming
///   candidates that cannot win, and nobody gets the hold;
/// - `names-past-a-grant`: a voter keeps naming a member after another
///   came to hold there;
/// - `makes-way-only-for-fresh`: a voter that missed a release keeps the
///   epoch for good, and nobody gets the hold;
/// - `probe-kept-waiting`: a voter keeps a probe waiting, and names the
///   candidate that only asked for its key;
/// - `older-pre-vote-replaces`: an older pre-vote that comes late takes
///   the place of the newer one at the voter;
/// - `late-no-way-counts`: a late report that no way took a request puts
///   a voter out of reach for good, and nobody gets the hold;
/// - `withdrawn-pre-vote-waits`: a late pre-vote of a round that the
///   candidate withdrew waits at the voter all the same;
/// - `answers-no-later-claim`: a candidate that told a member of an epoch
///   kept for it does not answer that member's own claim, and the member
///   keeps a newer epoch that a grant held back gave it.
#[test]
#[ignore = "for a planted bug: NOXERVE_PLANTED=<name>"]
fn a_planted_bug_is_found() {
    let bug = std::env::var("NOXERVE_PLANTED").expect("NOXERVE_PLANTED names a bug");
    let (m, property) = match bug.as_str() {
        "keeps-waiting" => (stall(), HOLDER),
        "names-past-a-grant" => (WaitsModel::pattern(0b1_1111_1111), NAMING),
        "makes-way-only-for-fresh" => (missed(), HOLDER),
        "probe-kept-waiting" => (probing(), ASKED),
        "older-pre-vote-replaces" => (late(), NEWEST),
        "late-no-way-counts" => (reopened(), HOLDER),
        "answers-no-later-claim" => (delayed(), HOLDER),
        "withdrawn-pre-vote-waits" => (late(), NEWEST),
        other => panic!("no model finds {other}"),
    };
    // Depth first: a search breadth first keeps every state of a level,
    // more than a runner's memory before the stall of `missed` is reached.
    let finish = HasDiscoveries::AnyOf([property].into());
    let c = (m.checker().threads(threads()))
        .finish_when(finish)
        .spawn_dfs()
        .join();
    let path = c.discovery(property).expect("the bug is found");
    eprintln!("{property}: {:#?}", path.into_actions());
}
