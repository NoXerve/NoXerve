//! How a random walk picks its steps.

use std::collections::{BTreeMap, BTreeSet};

use stateright::Chooser;

use super::*;

/// Walks on which messages are late: what goes from one to another of the
/// replicas and clients has a random rank, and the next step is the one
/// that ranks first of those enabled. Now and then one rank is drawn anew,
/// or a fault is picked. So a message waits for many steps of everyone
/// else, as it must for most planted bugs, where a walk that picks each
/// step alike delivers it after a few.
#[derive(Clone, Copy, Debug)]
pub struct LateMessages;

/// One walk's draws.
#[derive(Debug)]
pub struct Ranks {
    seed: u64,
    /// The rank of what goes from one to another, and of the steps of one
    /// alone, from and to itself.
    of: BTreeMap<(WorkerId, WorkerId), u64>,
}

/// One step in so many draws a rank anew.
const REDRAW: u64 = 12;

/// One step in so many is a fault, if one is enabled.
const FAULT: u64 = 16;

impl Ranks {
    /// SplitMix64.
    fn next(&mut self) -> u64 {
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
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
        Action::Start(id) | Action::Tick(id) | Action::Copy(id) => Some((*id, *id)),
        Action::Deliver(e) => Some((e.from, e.to)),
        Action::Hear(id, told) => Some((*told, *id)),
        _ => None,
    }
}

/// What a fault does, as a number; steps that are none share one.
fn kind(action: &Action) -> u8 {
    match action {
        Action::Duplicate(_) => 1,
        Action::Lose(_) => 2,
        Action::LoseReply(_) => 3,
        Action::FailStore(_) => 4,
        Action::Restart(_) => 5,
        Action::Forget(..) => 6,
        Action::Kill(_) => 7,
        Action::Start(_) | Action::Tick(_) | Action::Copy(_) => 0,
        Action::Deliver(_) | Action::Hear(..) => 0,
    }
}

impl Chooser<RegisterModel> for LateMessages {
    type State = Ranks;

    fn new_state(&self, seed: u64) -> Ranks {
        Ranks {
            seed,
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
            let some = kinds.into_iter().collect::<Vec<u8>>();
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
        let first = (steps.into_iter()).max_by_key(|&i| way(&actions[i]).map(|w| ranks.rank(w)));
        first.expect("a step that is no fault")
    }
}
