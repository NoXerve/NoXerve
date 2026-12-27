//! Model checks of a move of a hold's voter set with Stateright, over the
//! real voter, candidate, mover and fence.
//!
//! The bounds: a hold used by one voter, held by one candidate while
//! another contends, two movers to sets of three, and a run of rounds
//! enough for both to move and the hold to change holders on the new set;
//! and the same for a hold used by three voters, which moves to five.
//! The fault budget is 1, and none in the two largest runs;
//! `NOXERVE_MODEL_FAULTS` sets it for all (1 in the nightly run). The
//! random walks of the worlds where workers join take 400 seeds each;
//! `NOXERVE_MOVE_SEEDS` sets how many (100,000 in the nightly run).

use std::time::Instant;

use noxerve_check::Mutant;
use noxerve_check::move_model::{Action, Envelope, MoveModel, Msg, World};
use noxerve_replication::Stamp;
use noxerve_replication::hold::{HoldRequest, Holder, MoveRequest};
use stateright::{Checker, HasDiscoveries, Model, Path};

const HORIZON: u64 = 9;

/// The fault budget: `usual`, unless the nightly run asks for more.
fn faults(usual: u8) -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(usual)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &MoveModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

/// A random walk of `m` by `seed`, which takes a fault of any kind now and
/// then, until its run ends or a rule of [`SAFETY`] breaks: that one.
fn walk(m: &MoveModel, seed: u64) -> (World, Option<&'static str>) {
    let mut draws = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = |n: usize| {
        draws ^= draws << 13;
        draws ^= draws >> 7;
        draws ^= draws << 17;
        (draws % n as u64) as usize
    };
    let mut w = m.init_states().remove(0);
    loop {
        let mut actions = Vec::new();
        m.actions(&w, &mut actions);
        if actions.is_empty() {
            return (w, None);
        }
        // What comes by itself is offered first, but for a release. Between
        // rounds more is left to chance than while messages arrive.
        let between = actions.contains(&Action::Round);
        let next = match below(if between { 2 } else { 12 }) > 0 {
            true => (actions.iter())
                .position(|a| !matches!(a, Action::Release(_)))
                .expect("a round or a message"),
            false => below(actions.len()),
        };
        w = m
            .next_state(&w, actions.swap_remove(next))
            .expect("an action that was offered");
        for p in m.properties() {
            if SAFETY.contains(&p.name) && !(p.condition)(m, &w) {
                return (w, Some(p.name));
            }
        }
    }
}

/// Walks `m` from each of `seeds`, to horizons of several lengths, and from
/// where each walk ends runs on without faults: whichever candidate wants the hold has
/// to get it. Returns the first rule that broke.
fn walks(
    m: &MoveModel,
    seeds: impl IntoIterator<Item = u64>,
) -> Option<(u64, &'static str, String)> {
    for seed in seeds {
        let m = MoveModel {
            horizon: 2 + seed % m.horizon,
            ..m.clone()
        };
        let (w, broken) = walk(&m, seed);
        if let Some(broken) = broken {
            return Some((seed, broken, m.describe(&w)));
        }
        for wants in m.candidates.clone() {
            let (settled, end) = m.settles(&w, wants);
            if !settled {
                let at = format!("{}\n{}", m.describe(&w), m.describe(&end));
                return Some((seed, "a candidate that wants the hold gets it", at));
            }
        }
    }
    None
}

const SAFETY: [&str; 12] = [
    "each epoch has one holder",
    "a voter that can vote keeps no request",
    "a holder that runs keeps its epoch",
    "no voter signs two votes in one epoch within one incarnation",
    "a voter whose vote is counted signs no other in that epoch later",
    "a holder has the moves to show",
    "a frozen voter votes on nothing",
    "a set moves to one set",
    "a set freezes for one that can vote",
    "the sink never takes an older epoch",
    "the sink takes one holder per epoch",
    "the sink takes a new set's certificate only after the moves",
];

/// Searches `m` until it finds a counterexample.
fn finding(m: &MoveModel, law: &'static str) -> impl Checker<MoveModel> {
    let start = Instant::now();
    let any = HasDiscoveries::AnyOf([law].into());
    let search = m.clone().checker().threads(threads()).finish_when(any);
    let c = search.spawn_dfs().join();
    let (states, took) = (c.state_count(), start.elapsed());
    eprintln!("{:?}: {states} states, {took:.1?}", m.mutant);
    c
}

fn check(m: &MoveModel, reached: &[&'static str]) {
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "move model, {} faults: {} states ({} unique), depth {}, {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    let failed: Vec<_> = SAFETY
        .into_iter()
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    let missed: Vec<_> = reached
        .iter()
        .filter(|name| c.discovery(name).is_none())
        .collect();
    assert!(missed.is_empty(), "never reached: {missed:?}");
}

/// Two movers move the hold from one voter to the same three, under
/// competing ballots, while its holder holds it and another candidate
/// contends: no epoch is held twice; the voter in both sets, frozen on the
/// old one, is installed on the new one; the holder's confirm during the
/// freeze is refused with `Moving`; the holder confirms its epoch on the
/// new set.
#[test]
fn a_hold_moves_from_one_voter_to_three_with_one_holder_per_epoch() {
    let m = MoveModel::new(&[1, 2, 3], HORIZON, faults(1));
    check(
        &m,
        &[
            "the hold moved",
            "a voter frozen on the old set is installed on the new one",
            "a mover is outbid",
            "a confirm is refused with Moving",
            "the holder confirms on the new set",
            "a new epoch on the new set",
        ],
    );
}

/// As above, with the two faults it takes for the sink, pinned to the old
/// voter, to refuse a certificate of the new set until it took the moves:
/// the certificate must reach the sink before the moves, so one message
/// is postponed and another lost, and a lost message closes its link, so
/// one fault no longer reaches it. The run with two faults (protocol.yml)
/// searches it, with the safety rules, in about 100 s and 6 GB; with fewer
/// it cannot be there, and the search is left out.
#[test]
fn the_sink_refuses_a_new_sets_certificate_until_it_took_the_moves() {
    let faults = faults(1);
    if faults < 2 {
        eprintln!("the sink's refusal takes two faults, not {faults}: left out");
        return;
    }
    let m = MoveModel::new(&[1, 2, 3], HORIZON, faults);
    check(
        &m,
        &["the sink refuses a new set's certificate, then takes one"],
    );
}

/// Two movers move the hold from one voter to two different sets of
/// three, under competing ballots: the set moves to one of them alone,
/// and no epoch is held twice.
#[test]
fn two_movers_with_different_sets_move_the_hold_to_one() {
    let m = MoveModel::new(&[1, 2, 4], HORIZON, faults(1));
    check(&m, &["the hold moved", "a mover is outbid"]);
}

/// The set that moves has three voters, and a majority of them decides: one
/// may miss the freeze or the seal, and two movers with different sets may
/// each reach some of them first. The hold moves to one set alone, and no
/// epoch is held twice.
///
/// It runs in the run with one fault (protocol.yml), and not in the run
/// with two: with two faults it took 563 s and 15.8 GB, more than the
/// runner's 16 GB leave room for.
#[test]
fn a_hold_moves_from_three_voters_to_one_set_of_more() {
    let m = MoveModel::of_three(&[1, 2, 3, 4], HORIZON, faults(0));
    let mut reached = vec![
        "the hold moved",
        "a voter frozen on the old set is installed on the new one",
        "the holder confirms on the new set",
        "a new epoch on the new set",
    ];
    if m.faults > 0 {
        reached.push("a mover is outbid");
    }
    check(&m, &reached);
}

/// With two faults a move of three voters stands still between its freeze
/// and its seal: the holder's confirm is refused with `Moving`.
#[test]
fn a_confirm_is_refused_while_a_set_of_three_moves() {
    let mut m = MoveModel::of_three(&[1, 2, 3, 4], 5, 2);
    m.movers.truncate(1);
    m.candidates.truncate(1);
    check(&m, &["a confirm is refused with Moving"]);
}

/// The voters that join the set come back without their state, told of the
/// old set only, and each has to recover before it votes: the hold moves
/// all the same, and not before a quorum of the new set can vote.
#[test]
fn a_hold_moves_to_voters_that_lost_their_state() {
    let m = MoveModel {
        joiners_lost: true,
        ..MoveModel::new(&[1, 2, 3], HORIZON, faults(0))
    };
    let reached = [
        "the hold moved",
        "a voter recovered",
        "the holder confirms on the new set",
        "a new epoch on the new set",
    ];
    check(&m, &reached);
}

/// Voters lose their state at any point of a move, one after another, and
/// hear of the old set only: each finds the set it belongs to, and no epoch
/// is held twice.
#[test]
fn voters_that_lose_their_state_around_a_move_find_their_set() {
    let m = MoveModel {
        losses: 2,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 0)
    };
    check(
        &m,
        &[
            "the hold moved",
            "a voter recovered",
            "a new epoch on the new set",
        ],
    );
}

/// A planted bug: a voter that has not recovered says that it can vote.
/// The old set is frozen for a new one that has no quorum.
#[test]
fn a_move_to_voters_that_cannot_vote_is_found() {
    let m = MoveModel {
        mutant: Mutant::UnreadyMove,
        joiners_lost: true,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 1)
    };
    let c = finding(&m, "a set freezes for one that can vote");
    let path = c
        .discovery("a set freezes for one that can vote")
        .expect("a freeze for a set that cannot vote is found");
    eprintln!("{}", trace(&m, path));
}

/// The order in which a voter that recovers needs the seal that another
/// voter holds: voter 1 alone made the set that moves. It sealed the move,
/// missed its install and stopped, while voters 2 and 3 took it and granted
/// a new epoch on the new set. Then voter 2, cut off from voter 3, loses
/// its state, voter 1 is back, candidate 10 starts again and contends, and
/// voter 3 and the holder are cut off from everyone; the installs to 1 wait
/// until 2 has recovered. Returns whether two candidates acquired one
/// epoch.
fn loses_its_state_next_to_a_seal(mutant: Mutant) -> bool {
    let m = MoveModel {
        mutant,
        losses: 1,
        restarts: 1,
        movers: vec![(20, vec![1, 2, 3])],
        ..MoveModel::new(&[1, 2, 3], 20, u8::MAX)
    };
    let mut w = m.init_states().remove(0);
    let mut between = [
        Action::Start(20),
        Action::Crash(1),
        Action::Release(10),
        Action::Forget(2),
        Action::Restart(1),
        Action::Again(10),
    ]
    .into_iter()
    .peekable();
    let mut cut = false;
    loop {
        eprintln!("{}", m.describe(&w));
        let back = between.peek().is_none();
        // Once 1 is back, 3 and the holder are cut off from everyone: the
        // voter that recovers can count on 1 alone.
        if back && !cut {
            let holder = w.epochs.values().last().map(|h| h.worker);
            for other in [0, 1, 2, 3, 10, 11, 20] {
                for gone in [Some(3), holder].into_iter().flatten() {
                    if gone != other {
                        m.cut(&mut w, gone, other);
                    }
                }
            }
            cut = true;
        }
        let mut actions = Vec::new();
        m.actions(&w, &mut actions);
        // The installs to 1 wait until 2 has recovered: lost, one would
        // close its link, and its sender would send it again at once.
        let recovering = m.describe(&w).contains("v2 recovering");
        let missed = |a: &Action| match a {
            Action::Postpone(e) if !back || recovering => {
                e.to == 1 && matches!(e.msg, Msg::Move(MoveRequest::Install { .. }))
            }
            _ => false,
        };
        let due = between.peek().is_some_and(|a| match a {
            Action::Crash(_) => w.moved,
            Action::Forget(_) => w.epochs.len() == 2,
            _ => true,
        });
        let next = match actions.iter().find(|a| missed(a)) {
            Some(lost) => lost.clone(),
            None if due && actions.contains(between.peek().expect("an action")) => {
                between.next().expect("an action")
            }
            // What comes by itself is offered first, but for a release.
            None => match (actions.into_iter()).find(|a| !matches!(a, Action::Release(_))) {
                Some(next) => next,
                None => break,
            },
        };
        // 2 recovers cut off from 3: it hears of no set from it, and reads
        // only 1.
        if next == Action::Forget(2) {
            m.cut(&mut w, 2, 3);
        }
        eprintln!("  {next:?}");
        w = m.next_state(&w, next).expect("an action that was offered");
    }
    assert!(between.next().is_none(), "the order ran to its end");
    w.shared
}

/// A voter that recovers sees the move that the old set sealed, and so
/// waits for a voter of the new set, where it voted. A planted bug hides the
/// seal: the epoch it granted there is granted again.
#[test]
fn a_recovery_follows_a_sealed_move() {
    assert!(!loses_its_state_next_to_a_seal(Mutant::None));
    assert!(loses_its_state_next_to_a_seal(Mutant::UnreadSeal));
}

/// A planted bug: a voter that promised a move still grants and confirms
/// on its old set. The model finds it.
#[test]
fn a_frozen_voter_that_votes_is_found() {
    let m = MoveModel {
        mutant: Mutant::FrozenVoter,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 1)
    };
    let c = finding(&m, "a frozen voter votes on nothing");
    let path = c
        .discovery("a frozen voter votes on nothing")
        .expect("the frozen voter's vote is found");
    eprintln!("{}", trace(&m, path));
}

/// A planted bug: an install that does not raise the new voters' epochs to
/// the move's floor. A candidate on the new set is granted the epoch the
/// holder holds: the model finds it. It takes two faults, since a lost
/// message closes its link; the safety rules hold unplanted with two
/// (above), and with fewer the search is left out.
#[test]
fn a_move_without_its_floor_is_found() {
    let faults = faults(1);
    if faults < 2 {
        eprintln!("a move without its floor takes two faults, not {faults}: left out");
        return;
    }
    let m = MoveModel {
        mutant: Mutant::MoveWithoutFloor,
        ..MoveModel::new(&[1, 2, 3], HORIZON, faults)
    };
    let c = finding(&m, "each epoch has one holder");
    let path = c
        .discovery("each epoch has one holder")
        .expect("an epoch held twice is found");
    eprintln!("{}", trace(&m, path));
}

/// The hold moves while the workers that join its set catch up, voters and
/// candidates crash and lose their state, and messages are lost. The worlds
/// of the walks below.
fn joining() -> [MoveModel; 3] {
    let of_one = MoveModel {
        newcomers: true,
        restarts: 1,
        losses: 1,
        ..MoveModel::new(&[1, 2, 3], 16, 4)
    };
    let of_two = MoveModel {
        voters: vec![1, 2, 3, 4],
        movers: vec![(20, vec![1, 2, 3]), (21, vec![1, 2, 4])],
        ..of_one.clone()
    };
    let of_three = MoveModel {
        newcomers: true,
        restarts: 1,
        losses: 2,
        ..MoveModel::of_three(&[1, 2, 3, 4], 16, 4)
    };
    [of_one, of_two, of_three]
}

/// The walks of each world: 400, unless the nightly run asks for more.
fn seeds() -> u64 {
    std::env::var("NOXERVE_MOVE_SEEDS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MOVE_SEEDS is a number"))
        .unwrap_or(400)
}

/// A voter that learns the moved set by name waits for the moves, a
/// candidate that starts again has them or asks for them, and from wherever
/// a walk ends, the one that wants the hold gets it.
#[test]
fn a_hold_moves_while_its_workers_join_and_start_again() {
    let seeds = seeds();
    for (i, m) in joining().into_iter().enumerate() {
        let start = Instant::now();
        if let Some((seed, broken, at)) = walks(&m, 1..=seeds) {
            panic!("{:?}, seed {seed}: {broken}\n{at}", m.movers);
        }
        eprintln!("world {i}: {seeds} walks, {:.1?}", start.elapsed());
    }
}

/// Seed 8745 of the world with two movers. A move takes the set of voter 1
/// to 1 to 3, and holder 10 never hears of it. Voter 1 then loses its state,
/// and 10 releases to it alone while its recovery waits for voter 2, which
/// is down: it refuses as `recovering`. Once 2 is back and 1 recovered, the
/// voters of the new set keep 10's epoch and tell contender 11 that 10
/// holds, and no link to voter 1 closed. Voter 1 kept the release, and
/// answers it once it recovered: it names the moves, and the release follows
/// them to the new set. Planted, it keeps nothing, and nobody ever holds.
#[test]
fn a_release_refused_as_recovering_is_answered_once_the_voter_recovered() {
    let [_, of_two, _] = joining();
    for mutant in [Mutant::None, Mutant::ForgetsRefused] {
        let m = MoveModel {
            mutant,
            ..of_two.clone()
        };
        let broken = walks(&m, [8745]).map(|(_, broken, _)| broken);
        let planted = mutant == Mutant::ForgetsRefused;
        let expected = planted.then_some("a candidate that wants the hold gets it");
        assert_eq!(broken, expected, "{mutant:?}");
    }
}

/// Seed 81163 of the world with two movers. Voter 1 votes for 11 in epoch
/// 2, which no quorum takes, then loses its state and recovers below epoch
/// 2 from voters 2 and 3. In its next incarnation it votes for 10 in epoch
/// 2, and so does voter 3: a certificate counts that vote. Voter 1 kept its
/// rules, and no law reads it as a lie, as the vote counted is the later
/// one.
#[test]
fn a_vote_signed_again_after_a_recovery_may_be_counted() {
    let [_, of_two, _] = joining();
    let seed = 81_163;
    if let Some((seed, broken, at)) = walks(&of_two, [seed]) {
        panic!("seed {seed}: {broken}\n{at}");
    }
    let m = MoveModel {
        horizon: 2 + seed % of_two.horizon,
        ..of_two.clone()
    };
    let (w, _) = walk(&m, seed);
    let e2 = Stamp {
        epoch: 2,
        sequence: 0,
    };
    let lives: Vec<_> = (w.signed_for(1, e2).iter())
        .map(|h| (h.worker, h.incarnation))
        .collect();
    assert_eq!(lives, [(11, 1), (10, 2)], "voter 1 signed again");
}

/// The hold on voter 1 moves to 1 to 3. The holder 10 is cut off from 2 and
/// 3, which join, and the mover from 3, and from 2 once it said it is
/// ready: no install reaches the two. Once 1 took the move, 2 and 3 catch
/// up, and learn of the new set by its name; then 11 starts again, and learns of it from them. Then what comes
/// by itself goes on, releases aside, until nothing does or a rule of
/// [`SAFETY`] breaks: that one.
fn catches_up_after_a_move(mutant: Mutant) -> Option<&'static str> {
    let [of_one, ..] = joining();
    let m = MoveModel { mutant, ..of_one };
    let mut w = m.init_states().remove(0);
    for (a, b) in [(10, 2), (10, 3), (20, 3)] {
        m.cut(&mut w, a, b);
    }
    let (mut started, mut ready, mut caught, mut again) = (false, false, 0, false);
    loop {
        let mut actions = Vec::new();
        m.actions(&w, &mut actions);
        let installed = m.describe(&w).contains("v1 [1, 2, 3] ");
        let forced = match () {
            _ if !started => Some(Action::Start(20)),
            _ if installed && caught < 2 => Some(Action::CatchUp(2 + caught)),
            _ if caught == 2 && !again => Some(Action::Again(11)),
            _ => None,
        };
        let next = match forced.filter(|a| actions.contains(a)) {
            Some(a) => a,
            None => match (actions.into_iter()).find(|a| !matches!(a, Action::Release(_))) {
                Some(next) => next,
                None => break,
            },
        };
        started |= next == Action::Start(20);
        caught += u64::from(matches!(next, Action::CatchUp(_)));
        again |= next == Action::Again(11);
        let shown = format!("{next:?}");
        eprintln!("  {next:?}");
        w = m.next_state(&w, next).expect("an action that was offered");
        if !ready && shown.contains("from: 2, to: 20, msg: MoveReply(Ready") {
            ready = true;
            m.cut(&mut w, 20, 2);
        }
        eprintln!("{}", m.describe(&w));
        for p in m.properties() {
            if SAFETY.contains(&p.name) && !(p.condition)(&m, &w) {
                return Some(p.name);
            }
        }
    }
    assert!(
        ready && caught == 2 && again,
        "2 was ready, both caught up, and 11 started again"
    );
    None
}

/// A voter that learns the moved set by name waits for its moves, and so
/// takes the floor and the holder's tenure. A planted bug takes the set
/// for a first one: the voters that join vote there from nothing, and
/// grant a contender the hold while its holder runs.
#[test]
fn a_set_taken_by_name_waits_for_its_moves() {
    assert_eq!(catches_up_after_a_move(Mutant::None), None);
    let broken = catches_up_after_a_move(Mutant::NamedAsFirst);
    let rules = [
        "each epoch has one holder",
        "a holder that runs keeps its epoch",
    ];
    assert!(broken.is_some_and(|b| rules.contains(&b)), "{broken:?}");
}

/// Each planted bug is found by the same walks. A voter that drops the
/// requests it kept, once it can vote, leaves a candidate waiting for an
/// answer that never comes: nothing asks it again.
#[test]
fn a_set_taken_without_its_moves_and_a_tenure_dropped_are_found() {
    for (mutant, rules) in [
        (Mutant::ForgottenMoves, &["a holder has the moves to show"]),
        (
            Mutant::RecoveredAsFree,
            &["a holder that runs keeps its epoch"],
        ),
        (Mutant::OneCarried, &["a holder that runs keeps its epoch"]),
        (
            Mutant::DropsKept,
            &["a candidate that wants the hold gets it"],
        ),
    ] {
        let found = joining().into_iter().find_map(|m| {
            let m = MoveModel { mutant, ..m };
            walks(&m, 1..=20_000)
        });
        let (seed, broken, at) = found.unwrap_or_else(|| panic!("{mutant:?} is not found"));
        eprintln!("{mutant:?}, seed {seed}: {broken}\n{at}");
        assert!(rules.contains(&broken), "{mutant:?}: {broken}\n{at}");
    }
}

/// An action as the recorded walks show it: each signature as `sg`, each
/// seal as `S`.
fn shown(a: &Action) -> String {
    let mut out = format!("{a:?}");
    for (from, to) in [("signed ", ".."), ("MoveSeal(", ")")] {
        let short = if from == "signed " { "sg" } else { "S" };
        while let Some(i) = out.find(from) {
            let end = i + out[i..].find(to).expect("an end") + to.len();
            out.replace_range(i..end, short);
        }
    }
    out
}

/// A walk of the five-voter world, as a random walk found it: 10 starts
/// again and holds epoch 2 by the votes of 2 and 3, while its grant to 1
/// is overtaken by its withdrawal there. 1 then grants epoch 3 to 11,
/// which never has a quorum and keeps it. The set moves to 1 to 4 under
/// the seals of 1 and 3, so the voters of the new set keep both epochs as
/// open tenures, and 10 confirms epoch 2 there. Then 2 loses its state,
/// and recovers from 1, the one installed voter it reads. Replays the
/// recorded actions while each is offered, judging the rules of
/// [`SAFETY`] after each. Returns how many it took, and the rule broken.
fn replays_a_stray_epoch(mutant: Mutant) -> (usize, Option<&'static str>, Vec<Action>) {
    let [.., world] = joining();
    // As the walks set it for seed 56879, which found it.
    let horizon = 2 + 56879 % world.horizon;
    let m = MoveModel {
        mutant,
        horizon,
        ..world
    };
    let mut w = m.init_states().remove(0);
    let path = include_str!("move_model/stray_epoch.txt");
    for (i, line) in path.lines().enumerate() {
        let mut actions = Vec::new();
        m.actions(&w, &mut actions);
        // The log cut its longest lines short: such a line names the one
        // action it begins.
        let exact = actions.iter().find(|a| shown(a) == line);
        let mut begun = actions.iter().filter(|a| shown(a).starts_with(line));
        let only = begun.next().filter(|_| begun.next().is_none());
        let Some(a) = exact.or(only).cloned() else {
            eprintln!(
                "{}\nnot offered: {line}\noffered: {actions:?}",
                m.describe(&w)
            );
            return (i, None, actions);
        };
        w = m.next_state(&w, a).expect("an action that was offered");
        for p in m.properties() {
            if SAFETY.contains(&p.name) && !(p.condition)(&m, &w) {
                return (i + 1, Some(p.name), Vec::new());
            }
        }
    }
    (path.lines().count(), None, Vec::new())
}

/// An epoch that never had a quorum ends no open tenure: the voter that
/// recovers keeps 10's epoch 2 besides 11's epoch 3, and refuses 11 while
/// 10 holds, where the walk as recorded had it vote for 11. A planted bug
/// keeps only the newest: 10 runs on an epoch that no quorum keeps.
#[test]
fn an_epoch_that_never_had_a_quorum_ends_no_tenure() {
    let (taken, broken, offered) = replays_a_stray_epoch(Mutant::None);
    assert_eq!(broken, None);
    let path: Vec<&str> = include_str!("move_model/stray_epoch.txt").lines().collect();
    let forget = path.iter().position(|&l| l == "Forget(2)");
    assert!(taken > forget.expect("2 loses its state"), "past the loss");
    let answer = "Deliver(Envelope { from: 2, to: 11, msg: Reply(PreVote";
    assert!(
        path[taken].starts_with(answer),
        "stops at 2's answer: {taken}"
    );
    let refused = |a: &Action| {
        let a = format!("{a:?}");
        a.starts_with(answer) && a.contains("refusal: Some(Held { holder: 10 })")
    };
    assert!(offered.iter().any(refused), "2 refuses 11 while 10 holds");
    let (_, broken, _) = replays_a_stray_epoch(Mutant::CappedTenures);
    assert_eq!(broken, Some("a holder that runs keeps its epoch"));
}

/// Seed 3844's walk of the three-voter world, by script. Voter 2 grants
/// epoch 2 to candidate 11, which is cut off from 1 and 3 as its grants
/// go out. 2 comes back without its state and recovers from 1 and 3,
/// which never voted in epoch 2; then 11 starts again, the cut heals, and
/// 2 grants epoch 2 again, to 11's new lifetime. Returns whether that reads as a
/// lie, with the lifetimes that 2 signed a vote in epoch 2 for.
fn votes_again_in_a_forgotten_epoch(mutant: Mutant) -> (bool, Vec<Holder>) {
    let m = MoveModel {
        mutant,
        restarts: 1,
        losses: 1,
        ..MoveModel::of_three(&[1, 2, 3, 4], 16, 4)
    };
    let e2 = Stamp {
        epoch: 2,
        sequence: 0,
    };
    let mut w = m.init_states().remove(0);
    let mut between = [Action::Release(10), Action::Forget(2), Action::Again(11)]
        .into_iter()
        .peekable();
    let mut cut = false;
    loop {
        let mut actions = Vec::new();
        m.actions(&w, &mut actions);
        let grants = |a: &Action| match a {
            Action::Deliver(Envelope {
                from: 11,
                to,
                msg: Msg::Request(_, HoldRequest::Grant { round, .. }),
            }) => *to != 2 && round.incarnation == 1,
            _ => false,
        };
        if !cut && actions.iter().any(grants) {
            m.cut(&mut w, 11, 1);
            m.cut(&mut w, 11, 3);
            cut = true;
            continue;
        }
        let due = match between.peek() {
            Some(Action::Forget(_)) => w.signed_for(2, e2).len() == 1,
            Some(Action::Again(_)) => !m.describe(&w).contains("v2 recovering"),
            _ => true,
        };
        let next = match between.peek() {
            Some(a) if due && actions.contains(a) => between.next().expect("an action"),
            // What comes by itself is offered first, but for a release.
            _ => match (actions.into_iter()).find(|a| !matches!(a, Action::Release(_))) {
                Some(next) => next,
                None => break,
            },
        };
        eprintln!("  {next:?}");
        let again = next == Action::Again(11);
        w = m.next_state(&w, next).expect("an action that was offered");
        if again {
            m.heal(&mut w, 11, 1);
            m.heal(&mut w, 11, 3);
        }
    }
    eprintln!("{}", m.describe(&w));
    assert!(between.next().is_none(), "the order ran to its end");
    // Neither law reads it as a lie: the two votes are of two
    // incarnations, and no certificate counts the earlier.
    (w.lied || w.against_counted, w.signed_for(2, e2))
}

/// A voter that lost its state may vote again in an epoch whose only vote
/// it forgot: that vote decided nothing. Signed in its new incarnation,
/// the two votes prove no lie. A planted bug signs every vote without the
/// incarnation: the two then read as a proof that the voter lied.
#[test]
fn votes_signed_without_the_voters_incarnation_are_found() {
    let holder = |life| Holder {
        worker: 11,
        incarnation: life,
    };
    let (lied, signed) = votes_again_in_a_forgotten_epoch(Mutant::None);
    assert!(!lied);
    assert_eq!(signed, [holder(1), holder(2)], "it voted again");
    assert!(votes_again_in_a_forgotten_epoch(Mutant::UnsignedIncarnation).0);
}
