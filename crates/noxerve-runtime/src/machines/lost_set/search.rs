//! The searches over [`World`]: every state, or random walks.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use noxerve_placement::WorkerId;

use super::super::sim::Rng;
use super::{Rules, Step, World};

#[derive(Debug, Default)]
pub(super) struct Found {
    pub(super) states: usize,
    /// The steps to a wrong world.
    pub(super) wrong: Option<Vec<Step>>,
    /// In how many worlds everything ended.
    pub(super) ended: usize,
    /// The search stopped at its limit.
    pub(super) cut: bool,
}

/// The steps that led to a world, the last one first.
struct Way(Option<(Step, Rc<Way>)>);

impl Way {
    fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut at = self;
        while let Some((step, before)) = &at.0 {
            steps.push(step.clone());
            at = before;
        }
        steps.reverse();
        steps
    }
}

fn print(w: &World) -> u64 {
    let mut h = DefaultHasher::new();
    w.hash(&mut h);
    h.finish()
}

/// Every world, deep first, up to `limit` of them.
pub(super) fn search(rank: &[WorkerId], rules: Rules, limit: usize) -> Found {
    let first = World::new(rules);
    let mut seen = BTreeSet::from([print(&first)]);
    let mut left = vec![(first, Rc::new(Way(None)))];
    let mut found = Found::default();
    while let Some((w, way)) = left.pop() {
        found.states += 1;
        if found.states % 5_000_000 == 0 {
            eprintln!("{} states, {} to go on from", found.states, left.len());
        }
        if w.is_wrong() {
            found.wrong = Some(way.steps());
            return found;
        }
        if found.states >= limit {
            found.cut = true;
            return found;
        }
        found.ended += usize::from(w.ended(rules));
        for step in w.steps(rank, rules) {
            let next = w.take_step(&step, rank, rules).reduced();
            if seen.insert(print(&next)) {
                left.push((next, Rc::new(Way(Some((step, way.clone()))))));
            }
        }
    }
    found
}

/// Random walks of at most `length` steps, until they have seen `states`
/// states or found a wrong one. One `seed` gives one set of walks.
pub(super) fn walks(
    rank: &[WorkerId],
    rules: Rules,
    seed: u64,
    length: usize,
    states: usize,
) -> Found {
    let mut rng = Rng(seed);
    let mut found = Found::default();
    while found.states < states {
        let mut w = World::new(rules);
        let mut way = Vec::new();
        for _ in 0..length {
            found.states += 1;
            if w.is_wrong() {
                found.wrong = Some(way);
                return found;
            }
            if w.ended(rules) {
                found.ended += 1;
                break;
            }
            let mut steps = w.steps(rank, rules);
            if steps.is_empty() {
                break;
            }
            let step = steps.swap_remove(rng.below(steps.len() as u64) as usize);
            w = w.take_step(&step, rank, rules).reduced();
            way.push(step);
        }
    }
    found
}
