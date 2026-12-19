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
    completes: false,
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

/// A worker joins, loses its state or goes down while another does.
const AT_ONCE: Rules = Rules {
    downs: 1,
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
        AT_ONCE,
        Rules {
            group: 2,
            ..AT_ONCE
        },
    ] {
        for (rank, seed) in RANKS.into_iter().zip(1..) {
            shows(&walks(rank, rules, seed, LENGTH, 20_000));
        }
    }
}

/// A worker that lost its state completes a set that the others dropped.
#[test]
fn a_search_that_completes_a_set_is_found() {
    let rules = Rules {
        completes: true,
        ..JOIN
    };
    for rank in RANKS {
        let found = walks(rank, rules, 7, LENGTH, 400_000);
        eprintln!("{} states", found.states);
        let way = found.wrong.expect("a write that is missed");
        eprintln!("{way:?}");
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
fn no_growth_and_loss_miss_a_write() {
    every_state(GROWTH, RANKS[0]);
}
