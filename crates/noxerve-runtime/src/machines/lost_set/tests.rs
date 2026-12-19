//! What the searches and the walks are to show.

use super::search::{Found, search, walks};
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

#[test]
#[ignore = "millions of states"]
fn no_loss_during_a_join_misses_a_write_if_worker_1_ranks_last() {
    every_state(AT_ONCE, RANKS[0]);
}

#[test]
#[ignore = "millions of states"]
fn no_loss_during_a_join_misses_a_write_if_worker_3_ranks_last() {
    every_state(AT_ONCE, RANKS[1]);
}

#[test]
#[ignore = "millions of states"]
fn no_loss_misses_a_write_while_another_worker_is_down() {
    every_state(SILENT, RANKS[0]);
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
