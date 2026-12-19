//! How a random walk of the model picks its steps.

use std::collections::{BTreeMap, BTreeSet};

use stateright::Chooser;

use super::*;

/// Walks on which messages are late: what goes from one to another has a
/// random rank, and the next step is the one that ranks first of those
/// enabled. Now and then a rank is drawn anew, or a fault is picked. So a
/// request waits for many steps of everyone else, as it must for most
/// planted bugs.
#[derive(Clone, Copy, Debug)]
pub struct LateRequests;

/// SplitMix64: numbers drawn from a seed.
#[derive(Clone, Copy, Debug)]
pub struct SplitMix(pub u64);

impl SplitMix {
    /// The next number.
    #[expect(clippy::should_implement_trait, reason = "it never ends")]
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// The next number, below `n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// One walk's draws.
#[derive(Debug)]
pub struct Ranks {
    seed: SplitMix,
    of: BTreeMap<(WorkerId, WorkerId), u64>,
}

/// One step in so many draws a rank anew.
const REDRAW: u64 = 12;

/// One step in so many is a fault, if one is enabled.
const FAULT: u64 = 16;

impl Ranks {
    fn next(&mut self) -> u64 {
        self.seed.next()
    }

    fn below(&mut self, n: usize) -> usize {
        self.seed.below(n)
    }

    fn rank(&mut self, way: (WorkerId, WorkerId)) -> u64 {
        if let Some(&rank) = self.of.get(&way) {
            return rank;
        }
        let rank = self.next();
        self.of.insert(way, rank);
        rank
    }
}

/// Between whom a step is; `None` for a fault.
fn way(action: &Action) -> Option<(WorkerId, WorkerId)> {
    match action {
        Action::Start(i, _) => Some((RUNNERS + *i as WorkerId, 0)),
        Action::Tick(id) => Some((*id, *id)),
        Action::Deliver(e) => Some((e.from, e.to)),
        _ => None,
    }
}

/// What a fault does, as a number.
fn kind(action: &Action) -> u8 {
    match action {
        Action::Duplicate(_) => 1,
        Action::Lose(_) => 2,
        Action::LoseReply(_) => 3,
        Action::Forget(..) => 4,
        Action::Kill(_) => 5,
        // Late news, as a fault: mostly a worker hears of new deciders as it
        // runs, from those it asks.
        Action::Hear(..) => 6,
        Action::Start(..) | Action::Tick(_) | Action::Deliver(_) => 0,
    }
}

impl Chooser<PartsModel> for LateRequests {
    type State = Ranks;

    fn new_state(&self, seed: u64) -> Ranks {
        Ranks {
            seed: SplitMix(seed),
            of: BTreeMap::new(),
        }
    }

    fn choose_initial_state(&self, ranks: &mut Ranks, initial: &[World]) -> usize {
        ranks.below(initial.len())
    }

    fn choose_action(&self, ranks: &mut Ranks, _: &World, actions: &[Action]) -> usize {
        let (steps, faults): (Vec<usize>, Vec<usize>) =
            (0..actions.len()).partition(|&i| way(&actions[i]).is_some());
        if steps.is_empty() || (!faults.is_empty() && ranks.next().is_multiple_of(FAULT)) {
            // Its kind first: there are many more ways to lose a message
            // than to lose a state.
            let kinds: BTreeSet<u8> = faults.iter().map(|&i| kind(&actions[i])).collect();
            let some: Vec<u8> = kinds.into_iter().collect();
            let picked = some[ranks.below(some.len())];
            let of: Vec<usize> = (faults.into_iter())
                .filter(|&i| kind(&actions[i]) == picked)
                .collect();
            return of[ranks.below(of.len())];
        }
        if ranks.next().is_multiple_of(REDRAW) {
            let some = steps[ranks.below(steps.len())];
            let drawn = ranks.next();
            ranks.of.extend(way(&actions[some]).map(|w| (w, drawn)));
        }
        let ranked = steps
            .iter()
            .map(|&i| way(&actions[i]).map(|w| ranks.rank(w)));
        let ranked: Vec<_> = ranked.collect();
        let first = ranked.iter().max().expect("a step that is no fault");
        // Of the same two: any request, and deciders of any number.
        let of: Vec<usize> = (steps.iter().zip(&ranked))
            .filter(|(_, rank)| *rank == first)
            .map(|(&i, _)| i)
            .collect();
        of[ranks.below(of.len())]
    }
}
