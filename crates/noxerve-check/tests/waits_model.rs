//! Model checks of candidates that wait for a hold, with Stateright, over
//! the real candidate and voter.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noxerve_check::waits_model::{Seen, WaitsModel, World};
use stateright::report::{ReportData, ReportDiscovery, Reporter};
use stateright::{Checker, HasDiscoveries, Model, Path, UniformChooser};

/// Prints how far a search got every half minute: a check that runs out
/// of time shows how fast it went, and how deep. It looks often, so that
/// a small search ends as soon as it is done.
struct Progress(Duration, Arc<Seen>);

impl<M: Model> Reporter<M> for Progress {
    fn report_checking(&mut self, data: ReportData) {
        if data.duration >= self.0 {
            self.0 += Duration::from_secs(30);
            eprintln!(
                "{:?}: {} states ({} unique), depth {}",
                data.duration, data.total_states, data.unique_states, data.max_depth
            );
            if let Some(l) = self.1.longest.lock().unwrap().as_ref() {
                eprintln!("  longest so far: {l:?}");
            }
        }
    }

    fn report_discoveries(
        &mut self,
        _: &M,
        _: std::collections::BTreeMap<&'static str, ReportDiscovery<M>>,
    ) {
    }

    fn delay(&self) -> Duration {
        Duration::from_millis(100)
    }
}

const HOLDER: &str = "once the holder is dead, a candidate that reaches a quorum leads to a holder";
const BOUNDED: &str = "the messages stay within the bound";
const ONE: &str = "no two candidates hold at once";
const NAMING: &str = "a voter names nobody while another member holds there";
const ASKED: &str = "a voter names only a candidate that asked to wait";
const NEWEST: &str = "a voter keeps the newest pre-vote of each candidate";
const LATE: &str = "an older pre-vote comes late";
const REOPENED: &str = "a link opens again";
const DELAYED: &str = "a grant comes late";
const WITHDRAWN: &str = "no pre-vote goes out of a round withdrawn at its voter";
const SEEN: &str = "no voter keeps an epoch for a candidate that does not reach it";
const BETTER: &str = "a voter's naming moves from a member that still waits there only to a better-ranked one, within an epoch";
const WAITING: &str =
    "a candidate waits at a voter only while the voter keeps its pre-vote or told it otherwise";
const MADE_WAY: &str = "a candidate waits for the word of a voter where it made way only while the voter keeps its pre-vote or that word is on its way";
const LET_GO: &str = "a candidate that lets go of an epoch sends the release to every voter that keeps it or that a request of it is on the way to";
const TOLD: &str = "a waiter that ranks before a voter's holder heard last that it holds there";
const UNRELEASED: &str =
    "a voter counts out of reach on a report only until the candidate hears from it otherwise";

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// 20 and 30 reach voters 1 and 2; 10 reaches none, and never asks.
const TWO_MAKE_WAY: u16 = 0b0_1101_1000;

/// The stall of the planted bug: 10 links to voter 1, which links to 30,
/// which links to 20, which links to voter 2. Through relays 10 reaches
/// voter 1 alone, and 20 and 30 reach voters 1 and 2: a 10 that asks and
/// never withdraws keeps voter 1 naming it, and 20 and 30 have one voter
/// each.
fn stall() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[1]), (20, &[2]), (30, &[1])]);
    m.links.insert((20, 30));
    m
}

/// Checks `m` to the end: no counterexample, no run past the bound, and an
/// example of each of `sometimes`. Returns the most messages a run sent.
fn holds(m: &WaitsModel, sometimes: &[&'static str]) -> u32 {
    search(m, sometimes, None).expect("a search without a limit ends")
}

/// A check whose search is too large to end on every run: every run
/// samples it by seeded random walks ([`walk`]), which find bugs and end,
/// but pass nothing. With `WAITS_SEARCH_LIMIT=<minutes>` (the nightly run)
/// it is searched in full first, within that limit; a search that ends
/// checks it as [`holds`] does, and one that stops at the limit says
/// "incomplete" with its count of states, and is a sample too.
fn sampled(m: &WaitsModel, sometimes: &[&'static str], seed: u64) -> Option<u32> {
    let limit = std::env::var("WAITS_SEARCH_LIMIT")
        .ok()
        .filter(|v| !v.is_empty());
    if let Some(minutes) = limit {
        let minutes: f64 = minutes.parse().expect("WAITS_SEARCH_LIMIT is minutes");
        let limit = Duration::from_secs_f64(minutes * 60.0);
        if let Some(most) = search(m, sometimes, Some(limit)) {
            return Some(most);
        }
    }
    walk(m, seed);
    None
}

/// How many states the random walks of a sampled check visit:
/// `WAITS_WALK_STATES`, one million by default.
fn walk_states() -> usize {
    std::env::var("WAITS_WALK_STATES")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.parse().expect("WAITS_WALK_STATES is a number"))
        .unwrap_or(1_000_000)
}

/// Explores `m` by random walks from `seed`, up to [`walk_states`] states:
/// a property that must always hold fails on none of them, and none is
/// past the bound. It is a sample: it says nothing of the states it did
/// not visit, and checks no example of what must happen sometimes.
fn walk(m: &WaitsModel, seed: u64) {
    walk_for(m, seed, walk_states());
}

/// [`walk`], up to `states` states.
fn walk_for(m: &WaitsModel, seed: u64, states: usize) {
    let start = Instant::now();
    let mut m = m.clone();
    m.seen = Arc::default();
    // `WAITS_CUT=<n>` lets runs go on past the bound, up to n messages, to
    // measure how far they go; the bound still fails such a run.
    if let Some(cut) = std::env::var("WAITS_CUT").ok().filter(|v| !v.is_empty()) {
        m.cut = cut.parse().expect("WAITS_CUT is a number");
    }
    // A walk that measures keeps the path of its longest run.
    let longest = Arc::new(Mutex::new(None::<Path<World, _>>));
    let mut checker = m.clone().checker().threads(threads());
    if m.cut > 0 {
        let keep = longest.clone();
        checker = checker.visitor(move |p: Path<World, _>| {
            let mut keep = keep.lock().unwrap();
            if keep
                .as_ref()
                .is_none_or(|k| k.last_state().sent < p.last_state().sent)
            {
                *keep = Some(p);
            }
        });
    }
    let c = checker
        .target_state_count(states)
        .target_max_depth(10 * m.cut as usize)
        .finish_when(match m.cut > 0 {
            // Past the bound fails at once: what else fails ends the walk.
            true => HasDiscoveries::AnyOf(
                [
                    HOLDER, ONE, NAMING, ASKED, NEWEST, WITHDRAWN, UNRELEASED, SEEN, BETTER,
                    WAITING, TOLD, MADE_WAY,
                ]
                .into(),
            ),
            false => HasDiscoveries::AnyFailures,
        })
        .spawn_simulation(seed, UniformChooser)
        .report(&mut Progress(Duration::from_secs(30), m.seen.clone()));
    let seen = &m.seen;
    let most = seen.sent.load(Ordering::Relaxed);
    let over = seen.over.load(Ordering::Relaxed);
    let to_holder = seen.to_holder.load(Ordering::Relaxed);
    let per_event = seen.per_event.load(Ordering::Relaxed);
    let attempts = seen.attempts.load(Ordering::Relaxed);
    eprintln!(
        "{:?}: a sample, not a search: random walks from seed {seed} visited {} states, \
         {over} past the bound, at most {most} messages, {to_holder} before a holder, \
         {}.{:02} per event, {}.{:02} attempts per event, {:.1?}",
        m.links,
        c.state_count(),
        per_event / 100,
        per_event % 100,
        attempts / 100,
        attempts % 100,
        start.elapsed(),
    );
    if m.cut > 0 {
        eprintln!("measured only: runs went up to {most} messages");
        if let Some(p) = longest.lock().unwrap().take()
            && std::env::var("WAITS_TRACE").is_ok_and(|v| !v.is_empty())
        {
            eprintln!("LONGEST: {most} messages");
            for (state, action) in p.into_vec() {
                eprintln!(
                    "{}STATE {}\nACTION {action:?}",
                    state.in_flight(),
                    state.summary()
                );
            }
        }
        failures_of(
            &m,
            &c,
            &[
                HOLDER, ONE, NAMING, ASKED, NEWEST, WITHDRAWN, UNRELEASED, SEEN, BETTER, WAITING,
                TOLD, MADE_WAY,
            ],
        );
        return;
    }
    failures(&m, &c);
    assert_eq!(over, 0, "{over} states past their allowance of messages");
}

/// Fails on the counterexample of any property that must always hold.
fn failures(m: &WaitsModel, c: &impl Checker<WaitsModel>) {
    failures_of(
        m,
        c,
        &[
            HOLDER, BOUNDED, ONE, NAMING, ASKED, NEWEST, WITHDRAWN, UNRELEASED, SEEN, BETTER,
            WAITING, TOLD, MADE_WAY, LET_GO,
        ],
    );
}

/// Fails on the counterexample of any of `names`; with `WAITS_TRACE`, it
/// shows each step of it first.
fn failures_of(m: &WaitsModel, c: &impl Checker<WaitsModel>, names: &[&'static str]) {
    for &name in names {
        if let Some(path) = c.discovery(name) {
            if std::env::var("WAITS_TRACE").is_ok_and(|v| !v.is_empty()) {
                for (state, action) in path.clone().into_vec() {
                    eprintln!(
                        "{}STATE {}\nACTION {action:?}",
                        state.in_flight(),
                        state.summary()
                    );
                }
            }
            panic!("{name}: {:?} {:#?}", m.links, path.into_actions());
        }
    }
}

/// Searches `m` depth first, to the end or until `limit`. A search that
/// ends checks every property, and returns the most messages a run sent; one
/// that stops at the limit fails only on a counterexample or a run past the
/// bound that it found, says "incomplete" with its count of states, and
/// returns nothing.
fn search(m: &WaitsModel, sometimes: &[&'static str], limit: Option<Duration>) -> Option<u32> {
    let start = Instant::now();
    let mut m = m.clone();
    if std::env::var("WAITS_COUNTS").as_deref() == Ok("0") {
        m.counts = false;
    }
    let mut checker = m.clone().checker().threads(threads());
    // The path of the run that sent the most, at the cost of a path for
    // every state. `WAITS_MOST=<n>` also prints each longer one past n
    // messages as it is found, for a search that runs out of time.
    let longest = Arc::new(Mutex::new(None::<Path<World, _>>));
    if let Ok(most) = std::env::var("WAITS_MOST")
        && !most.is_empty()
    {
        let past: u32 = most.parse().unwrap_or(u32::MAX);
        let keep = longest.clone();
        checker = checker.visitor(move |p: Path<World, _>| {
            let mut keep = keep.lock().unwrap();
            if keep
                .as_ref()
                .is_none_or(|k| k.last_state().sent < p.last_state().sent)
            {
                if p.last_state().sent > past {
                    eprintln!("LONGER: {} messages", p.last_state().sent);
                    for (state, action) in p.clone().into_vec() {
                        eprintln!("{}ACTION {action:?}", state.in_flight());
                    }
                }
                *keep = Some(p);
            }
        });
    }
    if let Some(limit) = limit {
        checker = checker.timeout(limit);
    }
    let c = (checker.finish_when(HasDiscoveries::AnyFailures))
        // Depth first: it keeps the path it is on, not a whole level of
        // states, and stays within a runner's memory.
        .spawn_dfs()
        .report(&mut Progress(Duration::from_secs(30), m.seen.clone()));
    if let Some(p) = longest.lock().unwrap().take() {
        for (state, action) in p.into_vec() {
            eprintln!("{}ACTION {action:?}", state.in_flight());
        }
    }
    let seen = &m.seen;
    let most = seen.sent.load(Ordering::Relaxed);
    let over = seen.over.load(Ordering::Relaxed);
    eprintln!(
        "{:?}: {} states ({} unique), {over} past the bound, at most {most} messages, {:.1?}; per candidate {seen:?}",
        m.links,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed(),
    );
    failures(&m, &c);
    assert_eq!(
        over, 0,
        "{over} states past their allowance of messages: the search stopped there, and the check is incomplete"
    );
    if limit.is_some_and(|limit| start.elapsed() >= limit) {
        eprintln!(
            "{:?}: incomplete: {} unique states when the search stopped at its limit; a sample, not a pass",
            m.links,
            c.unique_state_count()
        );
        return None;
    }
    for name in sometimes {
        assert!(c.discovery(name).is_some(), "never: {name}");
    }
    Some(most)
}

/// The model forgets a voter's withdrawn round once no pre-vote it
/// concerns can come, which the runtime cannot know. On the models that
/// fit both ways, every property comes out the same with and without
/// forgetting, and no candidate ever sends a pre-vote of a round it
/// withdrew at that voter.
#[test]
fn forgetting_withdrawn_rounds_changes_no_answer() {
    // The models with late pre-votes, late grants and contending
    // candidates are too large to search without forgetting.
    for m in [probing(), reopened()] {
        let names: Vec<&'static str> = m.properties().iter().map(|p| p.name).collect();
        let found = |prune: bool| {
            let m = WaitsModel {
                prune,
                seen: Arc::default(),
                ..m.clone()
            };
            let start = Instant::now();
            let c = m
                .clone()
                .checker()
                .threads(threads())
                .spawn_dfs()
                .report(&mut Progress(Duration::from_secs(30), m.seen.clone()));
            eprintln!(
                "{:?}, forgetting {prune}: {} states ({} unique), {:.1?}",
                m.links,
                c.state_count(),
                c.unique_state_count(),
                start.elapsed()
            );
            (names.iter())
                .copied()
                .filter(|&name| c.discovery(name).is_some())
                .collect::<Vec<_>>()
        };
        let (kept, forgot) = (found(false), found(true));
        assert_eq!(
            kept, forgot,
            "what the search finds changes with forgetting"
        );
        assert!(
            !kept.contains(&WITHDRAWN),
            "a pre-vote of a withdrawn round went out"
        );
    }
}

/// Candidates that reach too few voters to win make way for one that can:
/// the stall of the planted bug resolves. With `NOXERVE_WAITS=all` (the
/// protocol checks).
///
/// Its search is too large to end on every run: every run samples
/// it by seeded random walks, which find bugs but pass nothing, and the
/// nightly run searches it in full within a limit, and says "incomplete"
/// with its count of states when it stops there ([`sampled`]). Until a
/// search ends, this check is a sample, never a pass.
#[test]
fn candidates_that_cannot_win_make_way() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    sampled(&stall(), &[], 7);
}

/// A candidate probes the voters for their keys at any moment, also while
/// its attempt waits: no voter keeps a probe waiting or names its
/// candidate by it, and a probe takes the place of no waiting pre-vote.
#[test]
fn a_probe_waits_for_nothing() {
    holds(&probing(), &[]);
}

/// One probe: 10 links to voter 1 alone, and 30 to voters 2 and 3, with
/// no path between them. 10, which reaches too few voters, never asks,
/// and knows no voter's key; 30 knows none until its answers come.
fn probing() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[1]), (30, &[2, 3])]);
    m.probes = 1;
    m
}

/// A copy of an older pre-vote comes to a voter after the newer one: the
/// voter keeps the newer one, waiting or named, and a candidate holds.
/// 10 reaches voters 1 and 2, and 20 voters 2 and 3: when both win a
/// voter's yes and race for the grant, the one that loses asks again.
///
/// Its search is too large to end on every run: every run samples
/// it by seeded random walks, which find bugs but pass nothing, and the
/// nightly run searches it in full within a limit, and says "incomplete"
/// with its count of states when it stops there ([`sampled`]). Until a
/// search ends, this check is a sample, never a pass.
#[test]
fn a_late_pre_vote_takes_no_newer_ones_place() {
    sampled(&late(), &[LATE], 1);
}

/// The model of [`a_late_pre_vote_takes_no_newer_ones_place`].
fn late() -> WaitsModel {
    let mut m = WaitsModel::pattern(0b0_0011_0011);
    m.lates = 1;
    m
}

/// The plainest case, searched in full on every run: the holder 9 dies,
/// and 10 alone asks, linked to voters 1 and 2. The voters learn of the
/// death one by one, at any moment, so 10's `back` to 9 finds no way, and
/// 10 still holds: a break of the waits that every model shares fails
/// here first.
#[test]
fn a_lone_candidate_holds_once_the_holder_is_dead() {
    holds(&WaitsModel::pattern(0b0_0000_0011), &[]);
}

/// A voter that took the holder 9 for dead hears that it is alive again,
/// as after a false accusation, once in a run: 9 holds there again, the
/// naming ends, and the waiters that rank before 9 hear `held` naming it
/// once more; the voter learns 9 dead again later. 10 and 20 reach voters
/// 1 and 2, and one of them holds, without breaking a law. Its own graph,
/// as no other has the dimension; too large to search on every run, it is
/// a sample there, and searched in full by the nightly run. With
/// `NOXERVE_WAITS=all` (the protocol checks).
#[test]
fn a_holder_alive_again_after_a_false_accusation() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    sampled(&revived(), &[], 7);
}

/// The model of [`a_holder_alive_again_after_a_false_accusation`].
fn revived() -> WaitsModel {
    let mut m = WaitsModel::pattern(0b000_011_011);
    m.revives = 1;
    m
}

/// Voters 4 and 5 are dead from the start, so the quorum, 3 of 5, is every
/// voter that lives. 10 and 30 reach voters 1, 2 and 3. A voter that came
/// free while only 30 waited there names 30, and 10's pre-vote comes after:
/// the voter names 10 instead, which ranks first, or 10 and 30 each wait
/// for a voter that names the other. Its search does not end within half
/// an hour (over 220 million states): every run samples it, and the
/// nightly run searches it for its limit.
#[test]
fn a_better_waiter_is_named_where_the_quorum_is_every_live_voter() {
    sampled(&live_quorum(), &[], 10);
}

fn live_quorum() -> WaitsModel {
    WaitsModel {
        dead_voters: true,
        ..WaitsModel::pattern(0b111_000_111)
    }
}

/// A link to a voter that a request reached closes and opens again, and
/// the report that no way took that request comes after the voter is back:
/// the candidate keeps the voter in reach, and holds. 10 alone asks, and
/// reaches voters 1 and 2.
#[test]
fn a_late_no_way_report_keeps_the_voter_in_reach() {
    holds(&reopened(), &[REOPENED]);
}

/// The graph where a candidate made way at a voter that had answered its
/// pre-vote again during the grant round, so that nothing of it waited
/// there, and it waited for nothing: 10 reaches voter 2, 20 voters 1 and
/// 3, and 30 voters 1 and 2.
fn spoke_again() -> WaitsModel {
    WaitsModel::new(&[(10, &[2]), (20, &[1, 3]), (30, &[1, 2])])
}

/// The graph where a voter took a handover after the release of its epoch
/// came, and the waiter there told the new holder of that epoch only once;
/// and where a waiter that does not make way for a better claim leaves the
/// hold without a holder: 30 reaches voters 1 and 3, 20 voter 2, 10 only
/// 20, and voter 1 voter 2.
fn released_late() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[]), (20, &[2]), (30, &[1, 3])]);
    m.links.extend([(1, 2), (10, 20)]);
    m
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
///
/// Its search is too large to end on every run: every run samples
/// it by seeded random walks, which find bugs but pass nothing, and the
/// nightly run searches it in full within a limit, and says "incomplete"
/// with its count of states when it stops there ([`sampled`]). Until a
/// search ends, this check is a sample, never a pass.
#[test]
fn a_late_grant_leaves_no_stall() {
    sampled(&delayed(), &[DELAYED], 2);
}

/// A candidate that made way waits for a voter's word only while the
/// voter keeps its pre-vote, whatever releases it sends meanwhile: of the
/// epoch it asked for, of one it kept and releases on a `back` it sends,
/// and of one that a `back` it receives names. 10 and 20 reach every
/// voter; 30 none, and never asks.
///
/// A sample, not a search: depth first, up to [`made_way_states`] states,
/// which reach the runs where 20 makes way at voters that name 10, and
/// 10, asking at a voter that keeps 20's epoch still, tells 20 that it
/// claims the hold. Its full search is that of
/// [`a_late_grant_leaves_no_stall`] without delays, too large to end on
/// every run.
#[test]
fn a_candidate_that_made_way_waits_only_where_its_pre_vote_stays() {
    let c = (made_way().checker().threads(threads()))
        .finish_when(HasDiscoveries::AnyFailures)
        .target_state_count(made_way_states())
        .spawn_dfs()
        .join();
    eprintln!(
        "a sample, not a search: {} states depth first",
        c.state_count()
    );
    failures(&made_way(), &c);
}

/// The model of [`a_candidate_that_made_way_waits_only_where_its_pre_vote_stays`].
fn made_way() -> WaitsModel {
    WaitsModel::pattern(0b0_0011_1111)
}

/// How many states [`a_candidate_that_made_way_waits_only_where_its_pre_vote_stays`]
/// visits: `WAITS_MADE_WAY_STATES`, two million by default.
fn made_way_states() -> usize {
    std::env::var("WAITS_MADE_WAY_STATES")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.parse().expect("WAITS_MADE_WAY_STATES is a number"))
        .unwrap_or(2_000_000)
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
/// `NOXERVE_WAITS=all` (the protocol checks).
///
/// Its search is too large to end on every run: every run samples
/// it by seeded random walks, which find bugs but pass nothing, and the
/// nightly run searches it in full within a limit, and says "incomplete"
/// with its count of states when it stops there ([`sampled`]). Until a
/// search ends, this check is a sample, never a pass.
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
        sampled(&m, &[sometimes], 3 + u64::from(reranks));
    }
}

/// One graph of links, by `NOXERVE_WAITS_GRAPH` ([`WaitsModel::graph`]).
#[test]
fn one_pattern() {
    if let Ok(bits) = std::env::var("NOXERVE_WAITS_GRAPH") {
        holds(&WaitsModel::graph(bits.parse().expect("bits")), &[]);
    }
}

/// Every graph of links among three candidates and three voters, with
/// `NOXERVE_WAITS=all` (the protocol checks): one of each set of graphs in
/// which the same members reach the same members, through relays, up to
/// a renaming of the voters. Each is searched in full within a limit:
/// `WAITS_SEARCH_LIMIT` minutes when set (the nightly run), else
/// `WAITS_PATTERN_LIMIT` seconds, 10 by default. A graph whose search
/// stops at the limit, such as 10 and 20 both reaching voters 1 and 2,
/// says "incomplete" with its count of states and is sampled by random
/// walks of `WAITS_PATTERN_WALK` states, 2,000,000 by default: until its
/// search ends, it is a sample, never a pass. `WAITS_PATTERN_BUDGETS`
/// gives every graph budgets of faults, such as `misses=1,delays=1`.
/// `WAITS_PATTERN_SHARD=i/n` checks only every `n`th graph from the `i`th,
/// counted from 0, so that CI checks them in `n` jobs at once. Each graph
/// says on one line whether it was searched to the end or only walked.
#[test]
fn every_reach_pattern() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let limit = match env("WAITS_SEARCH_LIMIT") {
        Some(m) => Duration::from_secs_f64(m.parse::<f64>().expect("minutes") * 60.0),
        None => Duration::from_secs(
            env("WAITS_PATTERN_LIMIT").map_or(10, |v| v.parse().expect("seconds")),
        ),
    };
    let states = env("WAITS_PATTERN_WALK").map_or(2_000_000, |v| v.parse().expect("states"));
    let budgets = env("WAITS_PATTERN_BUDGETS").unwrap_or_default();
    // Two voters more, dead from the start: the quorum is every voter
    // that lives.
    let dead_voters = env("WAITS_DEAD_VOTERS").is_some();
    let with_budgets = |mut m: WaitsModel| {
        m.dead_voters = dead_voters;
        for budget in budgets.split(',').filter(|b| !b.is_empty()) {
            let (name, n) = budget.split_once('=').expect("name=count");
            let n: u8 = n.parse().expect("a count");
            match name {
                "misses" => m.misses = n,
                "delays" => m.delays = n,
                "lates" => m.lates = n,
                "probes" => m.probes = n,
                "reranks" => m.reranks = n,
                "reopens" => m.reopens = n,
                other => panic!("no budget {other}"),
            }
        }
        m
    };
    // One graph of each class, one whose `via` records list every link
    // where the class has one.
    let mut reaches = BTreeMap::<u16, u16>::new();
    for bits in 0..1u16 << 15 {
        let m = WaitsModel::graph(bits);
        let held = reaches.entry(least_renaming(m.reach())).or_insert(bits);
        if WaitsModel::graph(*held).via_chooses() && !m.via_chooses() {
            *held = bits;
        }
    }
    let (shard, shards) = env("WAITS_PATTERN_SHARD").map_or((0, 1), |v| {
        let (i, n) = v.split_once('/').expect("i/n");
        (
            i.parse::<usize>().expect("i"),
            n.parse::<usize>().expect("n"),
        )
    });
    eprintln!(
        "{} graphs that differ in who reaches whom; shard {shard} of {shards}{}",
        reaches.len(),
        match dead_voters {
            true => "; voters 4 and 5 dead from the start",
            false => "",
        }
    );
    let mut most = 0;
    let mut sampled = Vec::new();
    for (i, (&reach, &bits)) in reaches.iter().enumerate() {
        if i % shards != shard {
            continue;
        }
        let m = with_budgets(WaitsModel::graph(bits));
        // A holder is promised only where some candidate reaches a quorum
        // (protocol section 7.5, when a holder comes): elsewhere the law
        // of a holder holds by its premise, and the safety laws are
        // checked alone.
        let condition = match m.some_reaches() {
            true => "in the condition",
            false => "outside the condition, no holder promised",
        };
        let via = match m.via_chooses() {
            true => "; the model chose a via record",
            false => "",
        };
        let start = Instant::now();
        match search(&m, &[], Some(limit)) {
            Some(sent) => {
                most = most.max(sent);
                eprintln!(
                    "GRAPH {i} {:?}, {condition}{via}: searched to the end, at most {sent} messages, {:.1?}",
                    m.links,
                    start.elapsed()
                );
            }
            None => {
                walk_for(&m, u64::from(reach), states);
                sampled.push(bits);
                eprintln!(
                    "GRAPH {i} {:?}, {condition}{via}: walked only, a sample, {:.1?}",
                    m.links,
                    start.elapsed()
                );
            }
        }
    }
    eprintln!(
        "at most {most} messages in any graph searched to the end; sampled only: {sampled:?}"
    );
}

/// The least of the patterns of [`WaitsModel::reach`] that renaming the
/// voters of `bits` gives.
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
            | (bits & !0x1ff)
    };
    ORDERS.iter().map(rename).min().expect("orders")
}

/// 10 links to voters 2 and 3, 20 to voters 1 and 2, and 30 to every
/// voter; through relays, each reaches every voter. A voter may miss one
/// release. If 30 got an epoch from voter 2 alone and
/// released it while voter 2 was down, voter 2 keeps it, and names 30
/// alone, while 20 and 10 have voters 1 and 3: each of the three has one
/// voter. 30 makes way for the better-ranked claims on that epoch,
/// releases it again, and a candidate holds. With `NOXERVE_WAITS=all`
/// (the protocol checks).
///
/// Its search is too large to end on every run: every run samples
/// it by seeded random walks, which find bugs but pass nothing, and the
/// nightly run searches it in full within a limit, and says "incomplete"
/// with its count of states when it stops there ([`sampled`]). Until a
/// search ends, this check is a sample, never a pass.
#[test]
fn a_missed_release_is_released_again() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    sampled(&missed(), &[], 5);
}

/// The model of [`a_missed_release_is_released_again`].
fn missed() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[2, 3]), (20, &[1, 2]), (30, &[1, 2, 3])]);
    m.misses = 1;
    m
}

/// As [`a_missed_release_is_released_again`], but with no path at all
/// from 10 to voter 1 or from 20 to voter 3, relays included: 10 links to
/// voters 2 and 3, 20 to voter 1 and to 30, and 30 to voter 2. 30 reaches
/// voter 1 through 20, and voter 3 through voter 2 and 10.
#[test]
fn a_missed_release_with_no_path() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    let m = missed_without_a_path();
    // 10 reaches voters 2 and 3, 20 voters 1 and 2, 30 every voter, and
    // the candidates one another, both ways.
    assert_eq!(m.reach(), 0b111_111_111_011_110);
    sampled(&m, &[], 6);
}

/// 10 links to voters 1 and 2 and to 20, which reaches those voters only
/// through it; a voter may miss one release. A voter that missed 20's
/// release keeps its epoch while 10 waits: 20's answer to 10's later claim
/// releases it again. Sampled, as [`a_missed_release_is_released_again`].
/// With `NOXERVE_WAITS=all` (the protocol checks).
#[test]
fn a_missed_release_through_a_relay() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    sampled(&missed_through_a_relay(), &[], 8);
}

/// The model of [`a_missed_release_through_a_relay`].
fn missed_through_a_relay() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[1, 2])]);
    m.links.insert((10, 20));
    m.misses = 1;
    m
}

/// 10 links to voters 2 and 3, 20 to voter 1, and voter 1 to voter 2: 10
/// reaches voter 1 through voter 2, and 20 voters 2 and 3 through voters 1
/// and 2. A grant may come late. Sampled, as
/// [`a_late_grant_leaves_no_stall`]. With `NOXERVE_WAITS=all`.
#[test]
fn a_late_grant_through_relays() {
    if std::env::var("NOXERVE_WAITS").as_deref() != Ok("all") {
        return;
    }
    sampled(&delayed_through_relays(), &[], 9);
}

/// The model of [`a_late_grant_through_relays`].
fn delayed_through_relays() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[2, 3]), (20, &[1])]);
    m.links.insert((1, 2));
    m.delays = 1;
    m
}

/// The model of [`a_missed_release_with_no_path`].
fn missed_without_a_path() -> WaitsModel {
    let mut m = WaitsModel::new(&[(10, &[2, 3]), (20, &[1]), (30, &[2])]);
    m.links.insert((20, 30));
    m.misses = 1;
    m
}

/// The planted bug that `NOXERVE_PLANTED` names, found:
/// - `keeps-waiting`: without withdrawals, the voters keep naming
///   candidates that cannot win, and nobody gets the hold;
/// - `names-past-a-grant`: a voter keeps naming a member after another
///   came to hold there;
/// - `waits-for-a-better-claim`: a waiting candidate that voters keep an
///   epoch for goes on waiting when a better-ranked member claims the
///   hold, and nobody gets it;
/// - `probe-kept-waiting`: a voter keeps a probe waiting, and names the
///   candidate that only asked for its key;
/// - `older-pre-vote-replaces`: an older pre-vote that comes late takes
///   the place of the newer one at the voter;
/// - `late-no-way-counts`: a late report that no way took a request puts
///   a voter out of reach for good, and nobody gets the hold;
/// - `withdrawn-pre-vote-waits`: a late pre-vote of a round that the
///   candidate withdrew waits at the voter all the same;
/// - `votes-for-an-unseen-successor`: a voter votes for the successor of
///   a handover that has no path to it, and keeps an epoch for it that its
///   release cannot reach;
/// - `names-past-a-holder-alive-again`: a voter that took the holder for
///   dead and hears that it is alive again keeps naming another member
///   while that holder holds there;
/// - `ignores-members-apart`: a candidate goes on waiting at voters that
///   name a member that membership has out of its reach, which no claim
///   tells to make way, and nobody gets the hold. With releases of kept
///   epochs on, the waits model does not reach this stall within its
///   bound: a gap of the model, on the hardening list. It is searched for
///   with releases off, which the runtime does not run, and its unit test
///   finds the bug;
/// - `keeps-a-voter-unreleased`: a candidate that heard a release found
///   no way to a voter keeps counting that voter out of reach after the
///   voter answered it without naming that member;
/// - `drops-a-newer-pre-vote-on-a-grant`: a grant of an older attempt that
///   comes late drops the newer pre-vote that waits at the voter, and the
///   candidate waits there for nothing;
/// - `drops-any-pre-vote-on-a-close`: the voter takes in the close of a
///   link after a pre-vote that came on the next one, drops that one, and
///   the candidate waits there for nothing;
/// - `releases-kept-where-made-way`: with 10 and 20 linked to every
///   voter, 20 makes way at a voter that names 10, keeps the epoch it
///   asked for as 10 holds elsewhere, and releases it on telling 10 that
///   it is back also at that voter, which ends the pre-vote that waits
///   there for 20's turn;
/// - `releases-where-made-way-on-a-back`: on the same links, 20 makes way
///   at voters that name 10, and 10, asking at a voter that keeps 20's
///   epoch still, tells 20 that it claims the hold; 20 releases that
///   epoch also where it made way, which ends the pre-votes that wait
///   there.
///
/// Two plants of the same kind are for the bus and their unit tests alone:
/// `keeps-a-behind-waiter-silent` needs a voter whose state version moves,
/// and `lets-a-replaced-naming-go` a yes that a closing link loses, and the
/// model has neither.
///
/// The model does not find `answers-no-later-claim` (rule 11: a
/// candidate tells a later-ranked member once more when that member
/// claims the hold), and its unit test alone finds it
/// (`waits::a_later_claim_of_a_named_holder_is_answered_once`). The rule
/// covers a member that took an epoch at the voters after it was first
/// told. That grant changes the voter, and the candidate hears the newer
/// epoch from the voter anyway: a pre-vote that waits there is answered
/// again (voter rule 7), and a grant asked there is refused naming the
/// member with a newer `highest`, which sends it `back` again (rule 9).
/// An answer that a closing link loses is asked for again once the voter
/// is back. So rule 11 tells the member one answer earlier, and no run
/// that the model makes needs it to reach a holder.
///
/// Nor does it find `counts-an-older-back-as-kept` (rule 12b: an older
/// epoch that only a `back` named counts as nothing kept before), which
/// its unit test alone finds
/// (`a_contender_keeps_its_epoch_for_a_handover_after_a_back_of_an_older_one`).
/// Planted, a candidate releases the epoch it asked for though its claim
/// may bring a handover of it, and the handover fails at every voter that
/// the release reached first. Such releases went round for ever only
/// where the successor had no path to a voter. A voter now votes for a
/// successor only if it sees a path from it (voter rule 5), so the
/// handover is a plain release there and the next attempt ends it; the
/// plant then costs messages, not a holder, and every graph of
/// `every_reach_pattern` with one missed release stays within its
/// allowance with it.
#[test]
#[ignore = "for a planted bug: NOXERVE_PLANTED=<name>"]
fn a_planted_bug_is_found() {
    let bug = std::env::var("NOXERVE_PLANTED").expect("NOXERVE_PLANTED names a bug");
    let (m, property) = match bug.as_str() {
        "keeps-waiting" => (stall(), HOLDER),
        "names-past-a-grant" => (WaitsModel::pattern(0b1_1111_1111), NAMING),
        "waits-for-a-better-claim" => (released_late(), HOLDER),
        "drops-any-pre-vote-on-a-close" => (reopened(), WAITING),
        "tells-a-holder-once" => (missed_without_a_path(), TOLD),
        "makes-way-where-withdrawn" => (spoke_again(), HOLDER),
        "tells-waiters-no-holder" => (WaitsModel::pattern(0b1_1111_1111), TOLD),
        "probe-kept-waiting" => (probing(), ASKED),
        "older-pre-vote-replaces" => (late(), NEWEST),
        "late-no-way-counts" => (reopened(), HOLDER),
        "keeps-a-voter-unreleased" => (missed(), UNRELEASED),
        "ignores-members-apart" => (
            WaitsModel {
                releases_kept: false,
                ..missed_without_a_path()
            },
            HOLDER,
        ),
        "names-past-a-holder-alive-again" => (revived(), NAMING),
        "votes-for-an-unseen-successor" => (missed_without_a_path(), SEEN),
        "withdrawn-pre-vote-waits" => (late(), NEWEST),
        "releases-kept-where-made-way" | "releases-where-made-way-on-a-back" => {
            (made_way(), MADE_WAY)
        }
        other => panic!("no model finds {other}"),
    };
    // Depth first, for three minutes or 60 million states: a search
    // breadth first keeps every state of a level, more than a runner's
    // memory before the stall of `missed` is reached, and one depth first
    // keeps every state it saw, past the memory of a runner in three
    // minutes on some models. Then random walks, which reach deep runs of
    // the models too large to search.
    let finish = || HasDiscoveries::AnyOf([property].into());
    let c = (m.clone().checker().threads(threads()))
        .finish_when(finish())
        .timeout(Duration::from_secs(180))
        .target_state_count(60_000_000)
        .spawn_dfs()
        .join();
    let path = c.discovery(property).or_else(|| {
        let c = (m.checker().threads(threads()))
            .finish_when(finish())
            .target_state_count(50_000_000)
            .spawn_simulation(0, UniformChooser)
            .join();
        c.discovery(property)
    });
    let path = path.expect("the bug is found");
    eprintln!("{property}: {:#?}", path.into_actions());
}

#[test]
#[ignore]
fn zz_let_go_probe() {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let num = |k: &str| env(k).map(|v| v.parse::<u8>().unwrap()).unwrap_or(0);
    let bits = u16::from_str_radix(&env("ZZ_BITS").unwrap(), 2).unwrap();
    let mut m = WaitsModel::pattern(bits);
    m.lets_go = env("ZZ_LETS").map(|v| v.parse().unwrap()).unwrap_or(1);
    m.reranks = num("ZZ_RERANKS");
    m.reopens = num("ZZ_REOPENS");
    m.misses = num("ZZ_MISSES");
    m.delays = num("ZZ_DELAYS");
    m.probes = num("ZZ_PROBES");
    let checker = (m.clone().checker().threads(threads()))
        .finish_when(HasDiscoveries::AnyOf(match env("ZZ_STOP") {
            Some(_) => [LET_GO, HOLDER].into(),
            None => [LET_GO, HOLDER].into(),
        }))
        .target_state_count(env("ZZ_DFS").map(|v| v.parse().unwrap()).unwrap_or(3_000_000));
    fn show(m: &WaitsModel, c: &impl Checker<WaitsModel>) {
        eprintln!("{} states", c.state_count());
        for (name, _) in c.discoveries() {
            eprintln!("FOUND {name}");
        }
        if std::env::var("ZZ_LAST").is_ok() {
            for name in [LET_GO, HOLDER] {
                if let Some(p) = c.discovery(name) {
                    eprintln!("LAST {:#?}", p.last_state());
                }
            }
        }
        if std::env::var("WAITS_TRACE").is_ok() {
            failures_of(m, c, &[HOLDER, LET_GO, HOLDER]);
        }
    }
    match env("ZZ_SIM") {
        Some(seed) => show(&m, &checker.spawn_simulation(seed.parse().unwrap(), UniformChooser).join()),
        None => show(&m, &checker.spawn_dfs().join()),
    }
}
