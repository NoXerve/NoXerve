//! What the searches and the walks are to show.

use super::search::{Found, Share, search, search_share, walks};
use super::*;

/// A group of three that a fourth worker joins, and one loss of state.
const JOIN: Rules = Rules {
    group: 3,
    workers: 4,
    ops: 2,
    losses: 1,
    downs: 0,
    one_at_a_time: true,
    lose_while_down: false,
    completes: false,
    keeps_answers: false,
    takes_any: false,
    leaves_values: false,
};

/// A group of two that a third worker joins: the set grows.
const GROWTH: Rules = Rules {
    group: 2,
    workers: 3,
    ..JOIN
};

/// Whom placement ranks first to last. Worker 4 has a place in the set
/// over all four, instead of worker 1 or of worker 3.
const RANKS: [&[WorkerId]; 2] = [&[4, 2, 3, 1], &[4, 1, 2, 3]];

/// A worker goes down and comes back as well.
const DOWN: Rules = Rules { downs: 1, ..JOIN };

/// A worker loses its state while another is down, which comes back.
const SILENT: Rules = Rules {
    lose_while_down: true,
    ..DOWN
};

/// A worker loses its state while another joins, against the rule for
/// operators. The worker it starts through may not have heard of the
/// newcomer, so it can end its search with an outdated view.
const AT_ONCE: Rules = Rules {
    one_at_a_time: false,
    ..JOIN
};

/// How many steps a walk has at most.
const LENGTH: usize = 80;

fn shows(found: &Found) {
    eprintln!("{} states, {} ended", found.states, found.ended);
    assert!(found.wrong.is_none(), "{:?}", found.wrong);
    assert!(found.ended > 0);
}

#[test]
fn walks_miss_no_write() {
    for rules in [
        JOIN,
        GROWTH,
        DOWN,
        SILENT,
        AT_ONCE,
        Rules {
            one_at_a_time: false,
            ..GROWTH
        },
    ] {
        for (rank, seed) in RANKS.into_iter().zip(1..) {
            shows(&walks(rank, rules, seed, LENGTH, walk_states()));
        }
    }
}

/// A worker that lost its state completes a set that the others dropped.
#[test]
fn a_search_that_completes_a_set_is_found() {
    finds(Rules {
        completes: true,
        ..JOIN
    });
}

/// Worker 4 asked worker 2, which forgot that as it lost its state, and
/// takes a set placed without worker 4.
#[test]
fn an_answer_from_before_a_loss_is_found() {
    finds(Rules {
        keeps_answers: true,
        ..AT_ONCE
    });
}

/// An operation goes over to a set that one replica alone took, as that one
/// names it. It completes there if the others take a set that placement
/// does not give them, while the key is on another.
#[test]
fn an_operation_that_completes_on_a_stray_set_is_found() {
    finds(Rules {
        takes_any: true,
        losses: 0,
        ..JOIN
    });
}

/// Walks from one seed after another, ten at most, find a missed write.
fn finds(rules: Rules) {
    for rank in RANKS {
        let mut found = (1..=10).map(|seed| walks(rank, rules, seed, LENGTH, 200_000));
        let way = found.find_map(|f| f.wrong);
        eprintln!("{:?}", way.expect("a write that is missed"));
    }
}

/// One share of the search of a loss during a join, as `NOXERVE_SHARE`
/// says: the worker ranked last, 1 or 3, then the share and how many there
/// are, as `1 0/2`. Every share passing is the search passing.
#[test]
#[ignore = "millions of states"]
fn no_loss_during_a_join_misses_a_write_in_a_share() {
    let said = std::env::var("NOXERVE_SHARE").expect("a share");
    let (last, share) = said.split_once(' ').expect("a rank and a share");
    let rank = RANKS[usize::from(last != "1")];
    let share = self::share(share);
    assert!(
        matches!(last, "1" | "3"),
        "{said}: the worker ranked last is 1 or 3"
    );
    let found = search_share(rank, AT_ONCE, 100_000_000, share);
    eprintln!("{share:?}: {} states, {} ended", found.states, found.ended);
    assert!(!found.cut, "{} states", found.states);
    assert!(found.wrong.is_none(), "{:?}", found.wrong);
}

fn every_state(rules: Rules, rank: &[WorkerId]) {
    let found = search(rank, rules, 100_000_000);
    assert!(!found.cut, "{} states", found.states);
    shows(&found);
}

#[test]
#[ignore = "millions of states"]
fn no_join_and_loss_miss_a_write_if_worker_1_ranks_last() {
    every_state(JOIN, RANKS[0]);
}

#[test]
#[ignore = "millions of states"]
fn no_join_and_loss_miss_a_write_if_worker_3_ranks_last() {
    every_state(JOIN, RANKS[1]);
}

/// One share of the search of a loss while another worker is down, as
/// `NOXERVE_SHARE` says: the share and how many there are, as `0/4`, and
/// a part of it and how many, as `13/16 0/2` ([`Share`]). Shares that
/// together take every loss passing is the search passing.
#[test]
#[ignore = "millions of states"]
fn no_loss_misses_a_write_while_another_worker_is_down_in_a_share() {
    let said = std::env::var("NOXERVE_SHARE").expect("a share");
    let share = share(&said);
    let found = search_share(RANKS[0], SILENT, 100_000_000, share);
    eprintln!("{share:?}: {} states, {} ended", found.states, found.ended);
    assert!(!found.cut, "{} states", found.states);
    assert!(found.wrong.is_none(), "{:?}", found.wrong);
}

/// A share as `NOXERVE_SHARE` gives it, `index/of`, or a part of one,
/// `index/of part/parts`.
fn share(said: &str) -> Share {
    let number = |s: &str| s.parse::<u8>().expect("a number");
    let fraction = |s: &str| {
        let (index, of) = s.split_once('/').expect("a share of so many");
        (number(index), number(of))
    };
    let (whole, part) = said
        .split_once(' ')
        .map_or((said, None), |(w, p)| (w, Some(p)));
    let (index, of) = fraction(whole);
    let (part, parts) = part.map_or((0, 1), fraction);
    let share = Share {
        index,
        of,
        part,
        parts,
    };
    // A share or part past the last searches nothing, and passes.
    assert!(share.index < share.of, "{said}: no such share");
    assert!(share.part < share.parts, "{said}: no such part");
    share
}

#[test]
#[ignore = "millions of states"]
fn no_growth_and_loss_miss_a_write() {
    every_state(GROWTH, RANKS[0]);
}

/// How many states each walk sees; more if `NOXERVE_WALK_STATES` says so.
fn walk_states() -> usize {
    let states = std::env::var("NOXERVE_WALK_STATES").ok();
    states.map_or(20_000, |s| s.parse().expect("a number"))
}

/// The check that a replica going over holds nothing of its set matters
/// only where a key has two first sets with a quorum each, which the rules
/// for joins exclude: there no replica holds a value of a set that it may
/// leave, and walks with the check left out find nothing. So take such a
/// key, as a group that grew against those rules can have: workers 2 and 3
/// on one set, 1 and 4 on another, and a write that completed on the first.
fn split(leaves_values: bool) -> (World, Rules) {
    let rules = Rules {
        group: 4,
        leaves_values,
        ..JOIN
    };
    let mut w = World::new(rules);
    let (a, b) = (vec![1, 2, 3], vec![1, 3, 4]);
    for (id, set) in [(2, &a), (3, &a), (1, &b), (4, &b)] {
        w.node(id).copy.set.clone_from(set);
    }
    let rank = RANKS[0];
    w = w.take_step(&Step::Begin(a), rank, rules);
    for id in [2, 3, 2, 3] {
        w = w.take_step(&Step::Serve(0, id), rank, rules);
    }
    assert_eq!(w.completed, 1);
    (w, rules)
}

/// Replica 3 stored the write: it stays on its set, which keeps the write
/// on a quorum, and the two sets stay in sight.
#[test]
fn a_replica_that_stored_a_value_stays_on_its_set() {
    let (w, rules) = split(false);
    let over = |s: &Step| matches!(s, Step::Confirm(3, _));
    assert!(!w.steps(RANKS[0], rules).iter().any(over));
    assert!(w.chosen(&[1, 2, 3]) && w.chosen(&[1, 3, 4]));
}

/// A planted bug: replica 3 goes over all the same. Its set keeps the write
/// on one replica, and only the other set has a quorum: the key looks whole,
/// and every operation misses the write. A scripted run, not a search: no
/// walk under the rules for joins reaches two first sets with a quorum
/// each, so this shows what the check guards against, not that a search
/// finds the plant.
#[test]
fn a_replica_that_leaves_a_value_hides_the_split() {
    let (mut w, rules) = split(true);
    let rank = RANKS[0];
    let over = Step::Confirm(3, vec![1, 3, 4]);
    assert!(
        w.steps(rank, rules)
            .iter()
            .any(|s| matches!(s, Step::Confirm(3, _)))
    );
    w = w.take_step(&over, rank, rules);
    assert!(!w.chosen(&[1, 2, 3]) && w.chosen(&[1, 3, 4]));
    w = w.take_step(&Step::Begin(vec![1, 3, 4]), rank, rules);
    for id in [1, 4] {
        w = w.take_step(&Step::Serve(1, id), rank, rules);
    }
    assert!(w.missed);
}

/// Worker 1 stored a write with worker 3 and lost its state while 3 was
/// down. 3 is back, and 1 has not heard it yet: no worker joins, since 1
/// is not restored. A newcomer then would hear 3 alone name the set and
/// 1 name none, and place another set with 2.
#[test]
fn none_joins_while_a_worker_has_not_heard_another() {
    use Step::{Back, Begin, Down, Join, Lose, Serve};
    let (rules, rank) = (SILENT, RANKS[0]);
    let mut w = World::new(rules);
    let way = [
        Begin(vec![1, 2, 3]),
        Serve(0, 3),
        Serve(0, 1),
        Serve(0, 3),
        Serve(0, 1),
        Down(3),
        Lose(1, 2),
        Step::Ask(1, 2),
        Back(3),
    ];
    for step in way {
        w = w.take_step(&step, rank, rules);
    }
    assert_eq!(w.nodes[&1].pins.unheard(), [3]);
    let joins = |w: &World| w.steps(rank, rules).iter().any(|s| matches!(s, Join(_)));
    assert!(!joins(&w));
    w = w.take_step(&Step::Ask(1, 3), rank, rules);
    assert!(w.nodes[&1].pins.unheard().is_empty());
}
