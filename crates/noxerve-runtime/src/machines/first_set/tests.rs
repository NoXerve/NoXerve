//! What the searches and the walks are to show.
//!
//! The searches of every state run with the nightly protocol checks, each
//! as a test of its own: they take up to tens of millions of states.

use super::search::{Found, search, search_deep_from, search_from, walks, walks_past};
use super::*;

/// How many states the walks of one rule and one placement see.
const STATES: usize = 20_000;

/// The most that they may take to find a planted bug or a gap: several
/// times what they need.
const FINDS: usize = 600_000;

/// Whom placement ranks first, second and third. Workers 2 and 3 do the
/// same steps, so their places are not exchanged.
const RANKS: [&[WorkerId]; 3] = [&[1, 2, 3], &[2, 1, 3], &[2, 3, 1]];

/// The same of four workers, the fourth of which joins a group of three.
/// The set placed over three workers is all of them, and over four it
/// leaves out the last one, so orders with the same worker last give the
/// same steps. With worker 4 last, both sets are the same one; and workers
/// 2 and 3 do the same steps, so either stands for both.
const RANKS_OF_FOUR: [&[WorkerId]; 2] = [&[4, 2, 3, 1], &[4, 1, 2, 3]];

/// The same of four workers that all join in any order: worker 1 ranks
/// first, second, third or last. Workers 2, 3 and 4 do the same steps, so
/// their places are not exchanged. The set placed over four leaves one
/// out, so a worker may first use the object on a set that leaves out one
/// that catches up.
const RANKS_ALL_OF_FOUR: [&[WorkerId]; 4] =
    [&[1, 2, 3, 4], &[2, 1, 3, 4], &[2, 3, 1, 4], &[2, 3, 4, 1]];

/// None joins before every other worker is up, caught up, and in the view
/// of every other one, as protocol item 26 asks of an operator. Workers go
/// down at any step, also while another catches up.
const IN_TURN: Rules = Rules {
    downs: 2,
    back: true,
    one_at_a_time: true,
    all_in_view: true,
    ..ANY
};

/// Links are cut, and every worker had every other one in view as the
/// fourth joined.
const CUT: Rules = Rules {
    cut: true,
    all_in_view: true,
    ..ANY
};

/// The seed of the nightly walks, and how many states each sees.
fn long_walks() -> (u64, usize) {
    let number = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|n| n.parse().expect("a number"))
    };
    let states = number("NOXERVE_WALK_STATES").unwrap_or(1_000_000);
    (number("NOXERVE_SIM_FIRST").unwrap_or(1), states as usize)
}

/// Whatever the order of joins and first uses, the three workers use the
/// object on one set.
fn one_set_in_every_order(rank: &'static [WorkerId]) {
    let found = search(rank, ANY);
    eprintln!("{rank:?}: {} states", found.states);
    assert!(found.split.is_none(), "two sets: {:#?}", found.split);
    assert!(found.stuck.is_none(), "stuck: {:#?}", found.stuck);
    assert!(found.all_used && found.states > 100_000, "{}", found.states);
}

#[test]
#[ignore = "hundreds of thousands of states"]
fn one_set_in_every_order_if_the_founder_ranks_first() {
    one_set_in_every_order(RANKS[0]);
}

#[test]
#[ignore = "hundreds of thousands of states"]
fn one_set_in_every_order_if_the_founder_ranks_second() {
    one_set_in_every_order(RANKS[1]);
}

#[test]
#[ignore = "hundreds of thousands of states"]
fn one_set_in_every_order_if_the_founder_ranks_last() {
    one_set_in_every_order(RANKS[2]);
}

/// The same on walks, and under each of the rules below.
#[test]
fn walks_use_one_set() {
    let three = [(ANY, World::new()), (IN_TURN, World::new())];
    for (rules, first) in &three {
        for (rank, seed) in RANKS.into_iter().zip(1..) {
            let found = walks(first, rank, *rules, seed, STATES);
            assert!(found.split.is_none(), "{rank:?}: {:#?}", found.split);
            assert!(found.all_used, "{rank:?}");
            assert!(
                rules.downs > 0 || found.stuck.is_none(),
                "{rank:?}: {:#?}",
                found.stuck
            );
        }
    }
    let first = World::group_of_three(Links::Whole);
    for (rank, seed) in RANKS_OF_FOUR.into_iter().zip(4..) {
        let found = walks(&first, rank, CUT, seed, STATES);
        assert!(found.split.is_none(), "{rank:?}: {:#?}", found.split);
        assert!(found.all_used, "{rank:?}");
    }
    let found = walks(&World::pinner_down(), &[2, 3, 4, 1], LEARN, 6, STATES);
    assert!(found.split.is_none(), "{:#?}", found.split);
    assert!(found.all_used);
}

/// Whatever the order in which four workers join, each through any member,
/// and first use the object, walks find them using it on one set.
#[test]
fn four_workers_walk_to_one_set() {
    for (rank, seed) in RANKS_ALL_OF_FOUR.into_iter().zip(11..) {
        let found = walks(&World::of(4), rank, ANY, seed, STATES);
        eprintln!("{rank:?}: {} states", found.states);
        assert!(found.split.is_none(), "{rank:?}: {:#?}", found.split);
        assert!(found.stuck.is_none(), "{rank:?}: {:#?}", found.stuck);
        assert!(found.all_used, "{rank:?}");
    }
}

/// The same walks, as far as the nightly run takes them, from a seed of
/// that night.
#[test]
#[ignore = "millions of states"]
fn four_workers_walk_far_to_one_set() {
    let (first, states) = long_walks();
    for (rank, seed) in RANKS_ALL_OF_FOUR.into_iter().zip(first..) {
        let found = walks(&World::of(4), rank, ANY, seed, states);
        eprintln!("{rank:?}, seed {seed}: {} states", found.states);
        assert!(found.split.is_none(), "{rank:?}: {:#?}", found.split);
        assert!(found.stuck.is_none(), "{rank:?}: {:#?}", found.stuck);
    }
}

/// Four workers that join one after another, each once every other one
/// caught up and has every other in view, through any member, in any
/// order, and first use the object at any step: a search of every state,
/// depth first. Joins at once as well take more states than a runner
/// holds, so the walks above take those.
const FOUR_IN_TURN: Rules = Rules {
    all_in_view: true,
    ..ANY
};

/// Every order in which four workers join one after another and first use
/// the object, with worker 1 ranked `rank`: one set, and every worker uses
/// it in some world.
fn four_use_one_set_in_every_order(rank: &'static [WorkerId]) {
    let found = search_deep_from(&World::of(4), rank, FOUR_IN_TURN);
    eprintln!("four workers, {rank:?}: {} states", found.states);
    assert!(found.split.is_none(), "two sets: {:#?}", found.split);
    assert!(found.stuck.is_none(), "stuck: {:#?}", found.stuck);
    assert!(found.all_used, "{}", found.states);
}

#[test]
#[ignore = "millions of states"]
fn four_use_one_set_in_every_order_if_the_founder_ranks_first() {
    four_use_one_set_in_every_order(RANKS_ALL_OF_FOUR[0]);
}

#[test]
#[ignore = "millions of states"]
fn four_use_one_set_in_every_order_if_the_founder_ranks_second() {
    four_use_one_set_in_every_order(RANKS_ALL_OF_FOUR[1]);
}

#[test]
#[ignore = "millions of states"]
fn four_use_one_set_in_every_order_if_the_founder_ranks_third() {
    four_use_one_set_in_every_order(RANKS_ALL_OF_FOUR[2]);
}

#[test]
#[ignore = "millions of states"]
fn four_use_one_set_in_every_order_if_the_founder_ranks_last() {
    four_use_one_set_in_every_order(RANKS_ALL_OF_FOUR[3]);
}

/// A planted bug, or a gap: the steps that lead to two sets.
fn finds(first: World, rank: &'static [WorkerId], rules: Rules) -> Vec<Step> {
    let found = walks(&first, rank, rules, 7, FINDS);
    eprintln!("{} states", found.states);
    found.split.expect("two sets")
}

/// One order of steps: of those that `turn` gives a place, always the first.
/// It ends with the world in which none is left.
fn in_order(
    first: World,
    rank: &'static [WorkerId],
    rules: Rules,
    turn: impl Fn(&Step) -> Option<u8>,
) -> World {
    let mut w = first;
    for _ in 0..100 {
        let next = (w.steps(rank, rules).into_iter())
            .filter_map(|s| turn(&s).map(|t| (t, s)))
            .min_by_key(|(t, _)| *t);
        let Some((_, step)) = next else {
            return w;
        };
        w = w.take(step, rank, rules);
    }
    panic!("it does not end: {w:#?}");
}

/// A planted bug: a worker that answers without adding the asker to its
/// universe.
#[test]
fn a_worker_that_forgets_its_asker_is_found() {
    let rules = Rules {
        forget_asker: true,
        ..ANY
    };
    finds(World::new(), &[2, 1, 3], rules);
}

/// Every world from [`World::one_pinned`], with one worker down at any
/// step: the fewest workers and steps with the shape of the growth run's
/// seed 208127638. Worker 1 asks the set of 3 alone, which 3 used and may
/// refuse for its epoch, or may not answer at all, being down; 2 joins,
/// and placement over three gives all three.
const ONE_PINNED: Rules = Rules {
    downs: 1,
    history: true,
    ..ANY
};

/// Every world from [`World::one_pinned`] under `rules`, counting the
/// splits of item 26, case 1, apart, and going on with the other worlds.
fn from_one_pinned(rules: Rules) -> Found {
    let found = search_from(&World::one_pinned(), &[3, 1, 2], rules, World::item_26_away);
    eprintln!(
        "{} states, {} past the epochs searched, {} of item 26, the first: {:?}",
        found.states, found.past_epochs, found.known, found.first_known
    );
    found
}

/// A planted bug: a worker takes a member's refusal of its epoch, which
/// shows the member pinned to the set asked, as no sign of that pin. Worker
/// 1 asks the set of 3 alone, which 3 promised and used already, and 3
/// refuses it; 3 goes down, 2 joins, and 1 places all three, which 1 and 2
/// grant beside the set of 3. Without the bug, the refusal names the set,
/// and 1 asks it again; the search finds that split, which is not item
/// 26's, as 1 had been shown the set of 3.
#[test]
fn a_worker_that_takes_a_refusal_of_its_epoch_as_no_pin_is_found() {
    let found = from_one_pinned(Rules {
        ignore_promised: true,
        ..ONE_PINNED
    });
    let way = found.split.expect("two sets");
    let refused = way
        .iter()
        .position(|s| matches!(s, Step::Grant { to: 1, member: 3 }));
    let down = way.iter().position(|s| matches!(s, Step::Down(3)));
    assert!(refused < down && refused.is_some(), "{way:#?}");
}

/// Without that bug, a worker splits from the set of 3 alone only as item
/// 26, case 1, has it: 3, the only worker pinned to it, was down, or not
/// listed, as the one that admitted the other set's grantor started, and
/// no member ever showed the set to a worker that used the other one.
/// That holds for a voter that never answers (it is down from the first
/// request on), for one that refuses, and with workers that give an
/// attempt up and place again, as the runtime's do once membership
/// declares the members gone: a worker gives up only an attempt that no
/// member granted or refused, which leaves it as before it placed. The
/// split itself is reached, so the search does not pass by missing it.
#[test]
fn a_set_one_voter_pinned_is_left_only_as_item_26_has_it() {
    let give_up = Rules {
        give_up: true,
        ..ONE_PINNED
    };
    for rules in [ONE_PINNED, give_up] {
        only_item_26(from_one_pinned(rules));
    }
}

/// The same with the worker that goes down starting again, its pin and
/// promise kept: millions of states.
#[test]
#[ignore = "millions of states"]
fn a_set_one_voter_pinned_is_left_only_as_item_26_has_it_with_a_restart() {
    only_item_26(from_one_pinned(Rules {
        give_up: true,
        back: true,
        ..ONE_PINNED
    }));
}

fn only_item_26(found: Found) {
    assert!(found.split.is_none(), "two sets: {:#?}", found.split);
    assert!(found.known > 0, "item 26 is not reached");
}

/// A planted bug: a start that has not caught up asks only whom its own
/// admission lists. As the night's walk of seed 20807 went: worker 1 admits
/// 2 and 3, 2 goes down before it is in 1's view and before it asked 1, 1
/// goes down, and both come back through 3. Walks on from there find two
/// sets with the bug, and none without it: 2 asks 1 again, as its first
/// admission listed 1, and waits for it.
#[test]
fn a_start_that_forgets_whom_an_earlier_one_asked_is_found() {
    use Step::*;
    let way = [
        Join { id: 2, by: 1 },
        Join { id: 3, by: 1 },
        Down(2),
        Enter { at: 1, who: 3 },
        Down(1),
        Leave { at: 3, who: 1 },
        Complete(3),
        Back { id: 1, by: 3 },
        Back { id: 2, by: 3 },
    ];
    let from = |rules| scripted(&way, RANKS[0], rules);
    let planted = Rules {
        forget_asking: true,
        ..IN_TURN
    };
    assert!(from(IN_TURN).up[&2].pins.asks(1));
    finds(from(planted), RANKS[0], planted);
    let found = walks(&from(IN_TURN), RANKS[0], IN_TURN, 7, FINDS);
    assert!(found.split.is_none(), "{:#?}", found.split);
}

/// The world after the steps of `way`, each of which the rules let a
/// worker take, also a join while another catches up.
fn scripted(way: &[Step], rank: &'static [WorkerId], rules: Rules) -> World {
    let mut w = World::new();
    let any_turn = Rules {
        all_in_view: false,
        ..rules
    };
    for step in way.iter().cloned() {
        let same = |s: &Step| format!("{s:?}") == format!("{step:?}");
        assert!(w.steps(rank, any_turn).iter().any(same), "{step:?}: {w:#?}");
        w = w.take(step, rank, rules).reduced(rules);
    }
    w
}

/// A planted bug: a member that is not pinned grants a first set by
/// placement, also once it used another. The way the night's walk of seed
/// 20808 went, with worker 1 last, as 2 joins while 3 still catches up,
/// which protocol item 26 asks an operator not to do: 1 picks a set of 3
/// alone; 3 goes down as 2 catches up from 1, which does not wait for it;
/// 3 comes back, grants the set of itself over a universe without 2, and 1
/// uses it. 2 places all three, 2 grants it, and 1 does too with the bug,
/// as placement gives it; without, 1 names the set it used.
#[test]
fn a_member_that_grants_after_it_used_another_set_is_found() {
    let way = [
        "Join { id: 3, by: 1 }",
        "Ask { from: 3, to: 1 }",
        "Pick(1)",
        "Join { id: 2, by: 1 }",
        "Ask { from: 2, to: 1 }",
        "Deliver(1, 3, Pins|complete: true",
        "Enter { at: 1, who: 2 }",
        "Enter { at: 2, who: 1 }",
        "Enter { at: 1, who: 3 }",
        "Down(3)",
        "Back { id: 3, by: 1 }",
        "Enter { at: 3, who: 1 }",
        "Down(3)",
        "Deliver(1, 2, Pins|complete: false",
        "Leave { at: 1, who: 3 }",
        "Complete(2)",
        "Ask { from: 2, to: 1 }",
        "Back { id: 3, by: 1 }",
        "Deliver(1, 2, Pins|complete: true",
        "AskWorkers { from: 2, to: 1 }",
        "Deliver(1, 2, Workers",
        "Enter { at: 1, who: 3 }",
        "Grant { to: 1, member: 3 }",
        "Enter { at: 3, who: 1 }",
        "Enter { at: 3, who: 2 }",
        "Enter { at: 2, who: 3 }",
        "Pick(2)",
        "Complete(3)",
        "Pick(3)",
        "Grant { to: 2, member: 2 }",
        "Grant { to: 3, member: 3 }",
        "Grant { to: 2, member: 1 }",
    ];
    let planted = Rules {
        grant_after_use: true,
        ..IN_TURN
    };
    assert!(played(&way, RANKS[2], planted).split(planted));
    let w = played(&way, RANKS[2], IN_TURN);
    assert!(!w.split(IN_TURN));
    assert_eq!(w.up[&2].named, Some(vec![3]));
}

/// The world after the steps that `way` gives by the start of their text,
/// and what else it holds after a `|`: each the first such that the rules
/// let a worker take, also a join while another catches up.
fn played(way: &[&str], rank: &'static [WorkerId], rules: Rules) -> World {
    let mut w = World::new();
    let any_turn = Rules {
        all_in_view: false,
        ..rules
    };
    for text in way {
        let mut parts = text.split('|');
        let start = parts.next().expect("a step");
        let rest: Vec<&str> = parts.collect();
        let step = (w.steps(rank, any_turn).into_iter()).find(|s| {
            let s = format!("{s:?}");
            s.starts_with(start) && rest.iter().all(|r| s.contains(r))
        });
        let step = step.unwrap_or_else(|| panic!("{text}: {w:#?}"));
        w = w.take(step, rank, rules).reduced(rules);
    }
    w
}

/// A planted bug: joiners that do not hear of each other.
#[test]
fn joiners_that_do_not_hear_of_each_other_are_found() {
    let rules = Rules {
        name_nobody: true,
        ..ANY
    };
    finds(World::new(), &[2, 1, 3], rules);
}

const LEARN: Rules = Rules { learn: true, ..ANY };

/// Workers that join learn a set from a worker outside it, if the only one
/// in it is down: that one names it, since its answer gives nobody who
/// does.
#[test]
#[ignore = "millions of states"]
fn a_set_whose_workers_are_down_is_named_by_another() {
    let (seed, states) = long_walks();
    let found = walks(&World::pinner_down(), &[2, 3, 4, 1], LEARN, seed, states);
    assert!(found.split.is_none(), "seed {seed}: {:#?}", found.split);
    assert!(found.all_used);
}

/// A planted bug: worker 2 leaves the set out all the same.
#[test]
fn a_worker_that_leaves_out_what_nobody_else_names_is_found() {
    let rules = Rules {
        leave_out: true,
        ..LEARN
    };
    finds(World::pinner_down(), &[2, 3, 4, 1], rules);
}

/// One order of it: worker 3 joins through 2, and 4 through 3, and
/// then both use the object, with each other's grants alone. With
/// three workers one of any two knows of the set, so it takes four to show.
#[test]
fn a_worker_that_leaves_out_what_nobody_else_names_splits_a_set() {
    let run = |leave_out| {
        let rules = Rules { leave_out, ..ANY };
        in_order(
            World::pinner_down(),
            &[2, 3, 4, 1],
            rules,
            |step| match step {
                Step::Leave { .. } => Some(0),
                Step::Join { id: 3, by: 2 } => Some(1),
                Step::Ask { .. } | Step::AskWorkers { .. } | Step::Deliver(..) => Some(2),
                Step::Enter { .. } | Step::Complete(_) => Some(3),
                Step::Join { id: 4, by: 3 } => Some(4),
                Step::Pick(3 | 4) | Step::Grant { member: 3 | 4, .. } => Some(5),
                _ => None,
            },
        )
    };
    let right = run(false);
    for id in [3, 4] {
        assert_eq!(right.up[&id].pinned, Some(vec![1]), "worker {id}");
    }
    assert!(!right.split(ANY));
    assert!(run(true).split(ANY));
}

/// What stays open (protocol.md, section 13, item 26): a worker uses the
/// object on itself alone and goes down before any other worker used it;
/// one joins then, hears of no set, and uses another.
#[test]
fn a_worker_that_joins_while_the_only_pinner_is_down_is_the_gap_left() {
    let rules = Rules { downs: 1, ..ANY };
    let w = in_order(World::new(), &[2, 1, 3], rules, |step| match step {
        Step::Join { id: 2, .. } => Some(0),
        Step::Ask { .. } | Step::AskWorkers { .. } | Step::Deliver(..) => Some(1),
        Step::Enter { .. } | Step::Complete(_) => Some(2),
        Step::Pick(2) | Step::Grant { to: 2, .. } => Some(3),
        Step::Down(2) => Some(4),
        Step::Leave { .. } => Some(5),
        Step::Join { id: 3, .. } => Some(6),
        Step::Pick(3) | Step::Grant { to: 3, .. } => Some(7),
        _ => None,
    });
    assert_eq!(w.up[&2].used, Some(vec![2]));
    assert_eq!(w.up[&3].used, Some(vec![1, 2, 3]));
}

/// The same gap, with a worker that went down and is up again: until it is
/// back in the view of the member that admits another, that one is not told
/// of it. So the rule asks for more than that every other worker is up. The
/// other one joins, or comes back while it still catches up, which is a
/// join as well.
#[test]
fn a_worker_that_joins_before_another_is_back_in_view_is_not_told_of_it() {
    let rules = Rules {
        all_in_view: false,
        ..IN_TURN
    };
    // Seed 16: the steps the model has for epochs, refusals and promises
    // send seed 7, which found it before, on other walks that do not.
    let way = walks(&World::new(), &[2, 1, 3], rules, 16, FINDS)
        .split
        .expect("two sets");
    // A worker joins through a member before one that came back is in
    // that member's view.
    let early = (0..way.len()).any(|i| {
        let Step::Back { id: a, .. } = way[i] else {
            return false;
        };
        let mut later = way[i + 1..]
            .iter()
            .take_while(|s| !matches!(s, Step::Enter { who, .. } if *who == a));
        later.any(|s| matches!(s, Step::Join { id, .. } | Step::Back { id, .. } if *id != a))
    });
    assert!(early, "{way:#?}");
}

/// The most walks of every ten million states that may end in the gap
/// of item 26, in each order: a sudden rise fails.
const ITEM_26_PER_10M: usize = 10;

/// The gap needs the join: if none joins before every other worker is up,
/// caught up, and in the view of every other one, no two sets are used,
/// whoever goes down, at any step, the newcomer included, for good or not,
/// as often as `NOXERVE_FIRST_SET_DOWNS` says (twice by default), but in
/// the gap that protocol item 26 leaves and the agreed stem set closes
/// (the night of seed 20808 found it with worker 1 second, when a
/// worker could still join while another caught up): a worker places a set
/// of one over a universe without a worker admitted by then, and goes down,
/// or is out of view, as another worker places a larger set. The walks
/// count that gap, up to [`ITEM_26_PER_10M`]. A sample: walks of
/// `NOXERVE_WALK_STATES` states from the night's seed, as the search of
/// every order passes 80 million states per rank without ending.
fn no_worker_down_splits_a_set_if_none_joins_meanwhile(rank: &'static [WorkerId]) {
    let downs = std::env::var("NOXERVE_FIRST_SET_DOWNS");
    let rules = Rules {
        downs: downs.map_or(IN_TURN.downs, |n| n.parse().expect("a number")),
        ..IN_TURN
    };
    let (seed, states) = long_walks();
    let found = walks_past(&World::new(), rank, rules, seed, states, World::item_26);
    let steps = |way: Vec<Step>| way.into_iter().filter(|s| !matches!(s, Step::Deliver(..)));
    let first: Option<Vec<Step>> = found.first_known.map(|way| steps(way).collect());
    eprintln!(
        "{rank:?}: {} states, {} walks in item 26, the first: {first:?}",
        found.states, found.known
    );
    let split = found.split;
    assert!(split.is_none(), "{rank:?}, seed {seed}: {split:#?}");
    let most = (states * ITEM_26_PER_10M).div_ceil(10_000_000);
    assert!(
        found.known <= most,
        "{rank:?}, seed {seed}: {} in item 26",
        found.known
    );
}

#[test]
#[ignore = "millions of states"]
fn no_worker_down_splits_a_set_if_the_founder_ranks_first() {
    no_worker_down_splits_a_set_if_none_joins_meanwhile(RANKS[0]);
}

#[test]
#[ignore = "millions of states"]
fn no_worker_down_splits_a_set_if_the_founder_ranks_second() {
    no_worker_down_splits_a_set_if_none_joins_meanwhile(RANKS[1]);
}

#[test]
#[ignore = "millions of states"]
fn no_worker_down_splits_a_set_if_the_founder_ranks_last() {
    no_worker_down_splits_a_set_if_none_joins_meanwhile(RANKS[2]);
}

/// Three workers do not close the gap. Workers 2 and 3 are cut off, and
/// worker 4 joins through worker 1, which no longer has them in view: 1
/// and 4 are a quorum of the set placed over all four, and 2 and 3 one of
/// the set placed over the three they know of.
#[test]
fn a_worker_that_joins_the_smaller_side_of_a_cut_splits_a_set() {
    let first = World::group_of_three(Links::Cut);
    let w = in_order(first, &[1, 4, 2, 3], ANY, |step| match step {
        Step::Leave { at: 1, .. } => Some(0),
        Step::Join { id: 4, by: 1 } => Some(1),
        Step::Ask { .. } | Step::AskWorkers { .. } | Step::Deliver(..) => Some(2),
        Step::Enter { .. } | Step::Complete(_) => Some(3),
        Step::Pick(2 | 4) | Step::Grant { to: 2 | 4, .. } => Some(4),
        _ => None,
    });
    assert_eq!(w.up[&4].used, Some(vec![1, 2, 4]));
    assert_eq!(w.up[&2].used, Some(vec![1, 2, 3]));
}

/// The rule closes it: if every worker had every other one in view as the
/// fourth joined, all use one set, wherever placement ranks whom, also when
/// the links are cut at any step, for good or until any later step.
///
/// The walks start cuts at the join: before it, the three only change their
/// views, and at the join the views are whole. With worker 1 last, 2 and 3
/// do the same steps. A search of every order does not end within an hour.
#[test]
#[ignore = "millions of states"]
fn a_cut_splits_no_set() {
    let (seed, states) = long_walks();
    let ways = [(0, 1), (0, 2), (1, 1), (1, 2), (1, 3)];
    for (rank, through) in ways.map(|(r, through)| (RANKS_OF_FOUR[r], through)) {
        let rules = Rules {
            through: Some(through),
            ..CUT
        };
        let first = World::group_of_three(Links::Whole);
        let found = walks(&first, rank, rules, seed, states);
        eprintln!("{rank:?} through {through}: {} states", found.states);
        let split = found.split;
        assert!(split.is_none(), "{rank:?}, seed {seed}: {split:#?}");
        assert!(found.all_used, "{rank:?}");
    }
}
