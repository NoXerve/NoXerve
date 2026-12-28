//! The searches over [`World`]: every state, or random walks.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;

use super::super::sim::Rng;
use super::{Node, Rules, Step, World};

/// What a search of every state found.
#[derive(Debug, Default)]
pub(super) struct Found {
    pub(super) states: usize,
    /// The steps to a world in which two workers used two sets.
    pub(super) split: Option<Vec<Step>>,
    /// The steps to a world from which none lead to every worker having
    /// used the object.
    pub(super) stuck: Option<Vec<Step>>,
    /// Every worker used it, or learned of it, in some world.
    pub(super) all_used: bool,
    /// The walks that ended in a split that the walker knew of, and the
    /// steps of the first.
    pub(super) known: usize,
    pub(super) first_known: Option<Vec<Step>>,
    /// The worlds with an epoch past [`EPOCHS`], from which the search
    /// goes no further.
    pub(super) past_epochs: usize,
}

/// The latest epoch a search follows: a candidate refused for an epoch
/// asks again past it, so two that ask one set can raise them for ever.
///
/// The runtime's candidates duel so too, and what ends it there is their
/// succession rank, which this model has no rounds for: after a failed
/// attempt a candidate waits `retry + rank × step` rounds of its hold
/// (`HoldCandidate::after_failure` in noxerve-replication), so the best
/// ranked one asks alone for `step` rounds, and wins once its voters answer
/// within them. Two candidates of one rank wait alike and can duel in step;
/// ranks come from the succession order over the view, and differ between
/// any two workers whose views agree, so the view change that makes them
/// agree ends that duel (`two_candidates_of_one_rank_duel_until_a_view_ranks_them`
/// there). Past this epoch the model stands in for that: each world it does
/// not follow has an order in which one candidate asks alone and wins.
const EPOCHS: u8 = 4;

/// Every world seen, by its fingerprint: how it was first reached, and
/// from which worlds. Worlds are told apart by a 64-bit hash alone, as
/// Stateright does, not compared in full: two that share a hash are taken
/// for one, which a search of 100 million worlds does about once in 3,000
/// shares. That chance is accepted, not ruled out.
struct Seen {
    by: BTreeMap<u64, u32>,
    /// The world before, and which of its steps led here.
    first: Vec<(u32, u32)>,
    /// Every world before, if the test asks which worlds are stuck.
    before: Vec<Vec<u32>>,
    rank: &'static [WorkerId],
    rules: Rules,
    start: World,
}

impl Seen {
    /// The steps that first led to world `at`.
    fn way(&self, at: u32) -> Vec<Step> {
        let mut picks = Vec::new();
        let mut i = at;
        while i != 0 {
            let (before, pick) = self.first[i as usize];
            picks.push(pick);
            i = before;
        }
        let mut world = self.start.clone();
        let mut way = Vec::new();
        for pick in picks.into_iter().rev() {
            let step = world
                .steps(self.rank, self.rules)
                .swap_remove(pick as usize);
            world = world
                .take(step.clone(), self.rank, self.rules)
                .reduced(self.rules);
            way.push(step);
        }
        way
    }
}

/// Every world from the first, breadth first: the shortest way to a split,
/// and whether a world is stuck. It keeps every world that it has still to
/// visit.
pub(super) fn search(rank: &'static [WorkerId], rules: Rules) -> Found {
    search_from(&World::new(), rank, rules, |_| false)
}

/// Every world from `first`, as [`search`] visits them, which counts a
/// split that `known` knows of, goes on from it no further, and goes on
/// with the other worlds: the first one is kept.
pub(super) fn search_from(
    first: &World,
    rank: &'static [WorkerId],
    rules: Rules,
    known: impl Fn(&World) -> bool,
) -> Found {
    search_in(first, rank, rules, known, false)
}

/// Every world from `first`, as [`search_from`] visits them, but depth
/// first. Both keep a print of every world seen, and go on from each one
/// once, so both visit the same worlds and end once none is new: the epochs
/// a world may reach are bounded, and so the worlds are. Only the worlds
/// still to go on from differ: breadth first holds a whole frontier, which
/// for four workers is more than a runner holds, and depth first holds
/// those along the way it is on and beside it. Whether a world is stuck is
/// found from the steps between worlds, in either order. A split it finds
/// is on some way, not the shortest.
pub(super) fn search_deep_from(first: &World, rank: &'static [WorkerId], rules: Rules) -> Found {
    search_in(first, rank, rules, |_| false, true)
}

fn search_in(
    first: &World,
    rank: &'static [WorkerId],
    rules: Rules,
    known: impl Fn(&World) -> bool,
    deep: bool,
) -> Found {
    let first = first.clone();
    let print = |w: &World| {
        let mut h = DefaultHasher::new();
        w.hash(&mut h);
        h.finish()
    };
    let mut seen = Seen {
        by: BTreeMap::from([(print(&first), 0)]),
        first: vec![(0, 0)],
        before: vec![Vec::new()],
        rank,
        rules,
        start: first.clone(),
    };
    let mut queue = VecDeque::from([(0, first)]);
    let mut done: Vec<u32> = Vec::new();
    let mut found = Found::default();
    let pop = |queue: &mut VecDeque<(u32, World)>| match deep {
        true => queue.pop_back(),
        false => queue.pop_front(),
    };
    while let Some((at, w)) = pop(&mut queue) {
        found.states += 1;
        if found.states % 10_000_000 == 0 {
            eprintln!(
                "{rank:?}: {} states, {} to go on from",
                found.states,
                queue.len()
            );
        }
        if w.split(rules) && known(&w) {
            found.known += 1;
            found.first_known.get_or_insert_with(|| seen.way(at));
            done.push(at);
            continue;
        }
        if w.split(rules) {
            found.split = Some(seen.way(at));
            return found;
        }
        if w.ended(rules) {
            found.all_used = true;
            done.push(at);
        }
        // Past the epochs searched, two candidates of one set refuse each
        // other's attempts in turn: the search goes no further, and takes
        // the world for one that ends, as it does once either asks
        // without the other.
        if w.epochs() > EPOCHS {
            found.past_epochs += 1;
            done.push(at);
            continue;
        }
        for (pick, step) in (0..).zip(w.steps(rank, rules)) {
            let next = w.take(step, rank, rules).reduced(rules);
            let to = match seen.by.entry(print(&next)) {
                Entry::Occupied(e) => *e.get(),
                Entry::Vacant(e) => {
                    let to = seen.first.len() as u32;
                    e.insert(to);
                    seen.first.push((at, pick));
                    seen.before.push(Vec::new());
                    queue.push_back((to, next));
                    to
                }
            };
            seen.before[to as usize].push(at);
        }
    }
    let mut ends = vec![false; seen.first.len()];
    while let Some(w) = done.pop() {
        if !std::mem::replace(&mut ends[w as usize], true) {
            done.extend(&seen.before[w as usize]);
        }
    }
    found.stuck = (0..)
        .zip(&ends)
        .find(|(_, e)| !**e)
        .map(|(i, _)| seen.way(i));
    found
}

/// The most steps of one walk: many times more than any needs.
const LONGEST: usize = 2_000;

/// The most worlds [`way_out`] looks at.
const AROUND: usize = 200_000;

/// Where the worlds that can follow `w` lead.
enum Out {
    /// To the end, where every worker used the object.
    End,
    /// To a split, by these steps.
    Split(Vec<Step>),
    /// Nowhere: they go round, and none ends.
    Round,
    /// More than [`AROUND`] of them.
    Many,
}

/// Every world that can follow `w`, until one ends or splits.
fn way_out(w: &World, rank: &'static [WorkerId], rules: Rules) -> Out {
    let print = |w: &World| {
        let mut h = DefaultHasher::new();
        w.hash(&mut h);
        h.finish()
    };
    let mut by = BTreeMap::from([(print(w), 0usize)]);
    let mut before: Vec<Option<(usize, Step)>> = vec![None];
    let mut queue = VecDeque::from([(0, w.clone())]);
    while let Some((at, w)) = queue.pop_front() {
        if w.split(rules) {
            let mut way = Vec::new();
            let mut i = at;
            while let Some((b, step)) = &before[i] {
                way.push(step.clone());
                i = *b;
            }
            way.reverse();
            return Out::Split(way);
        }
        if w.ended(rules) {
            return Out::End;
        }
        if by.len() > AROUND {
            return Out::Many;
        }
        for step in w.steps(rank, rules) {
            let next = w.take(step.clone(), rank, rules).reduced(rules);
            if let Entry::Vacant(e) = by.entry(print(&next)) {
                e.insert(before.len());
                queue.push_back((before.len(), next));
                before.push(Some((at, step)));
            }
        }
    }
    Out::Round
}

/// Random walks from `first`, each until all is done or no step is left,
/// until they have seen `states` states or found a split. One `seed` gives
/// one set of walks.
///
/// A walk [`LONGEST`] steps long is looked at whole: if no world that can
/// follow ends, its workers go round for ever, and it is stuck as one with
/// no step left; if one splits, that is the split. Else it fails, with its
/// last steps.
pub(super) fn walks(
    first: &World,
    rank: &'static [WorkerId],
    rules: Rules,
    seed: u64,
    states: usize,
) -> Found {
    walks_past(first, rank, rules, seed, states, |_| false)
}

/// The same walks, which count a split that `known` knows of, and go on
/// with the next walk.
pub(super) fn walks_past(
    first: &World,
    rank: &'static [WorkerId],
    rules: Rules,
    seed: u64,
    states: usize,
    known: impl Fn(&World) -> bool,
) -> Found {
    let mut rng = Rng(seed);
    let mut found = Found::default();
    while found.states < states {
        let mut w = first.clone();
        let mut way = Vec::new();
        loop {
            found.states += 1;
            if w.split(rules) && known(&w) {
                found.known += 1;
                found.first_known.get_or_insert(way);
                break;
            }
            if w.split(rules) {
                found.split = Some(way);
                return found;
            }
            if w.ended(rules) {
                found.all_used = true;
                break;
            }
            if way.len() == LONGEST {
                match way_out(&w, rank, rules) {
                    Out::Round => {
                        // Only the stall a program is told of: workers
                        // that catch up ask again for ever, while each one
                        // they wait for is down, out of their view, or
                        // cannot answer them now.
                        let ups = || w.up.values().filter(|n| !n.down);
                        let told = |n: &&Node| {
                            let cannot = n.pins.cannot_answer();
                            let stuck = |a: &WorkerId| {
                                w.up[a].down || !n.pins.sees(*a) || cannot.contains(a)
                            };
                            let awaited = n.pins.awaited();
                            !awaited.is_empty() && awaited.iter().all(stuck)
                        };
                        let catching_up = || ups().filter(|n| n.pins.is_catching_up());
                        assert!(
                            catching_up().count() > 0 && catching_up().all(|n| told(&n)),
                            "seed {seed}: workers go round, and no program is told why: {w:#?}"
                        );
                        found.stuck.get_or_insert(way);
                        break;
                    }
                    Out::Split(rest) => {
                        way.extend(rest);
                        found.split = Some(way);
                        return found;
                    }
                    out @ (Out::End | Out::Many) => {
                        let ends = matches!(out, Out::End);
                        let tail = &way[LONGEST - 80..];
                        panic!(
                            "seed {seed}: a walk does not end after {LONGEST} steps, while an \
                             end follows ({ends}, or too many worlds to tell); its last \
                             steps: {tail:#?}, the world: {w:#?}"
                        );
                    }
                }
            }
            let mut steps = w.steps(rank, rules);
            if steps.is_empty() {
                found.stuck.get_or_insert(way);
                break;
            }
            let step = steps.swap_remove(rng.below(steps.len() as u64) as usize);
            w = w.take(step.clone(), rank, rules).reduced(rules);
            way.push(step);
        }
    }
    found
}
