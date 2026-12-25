//! Which addresses a worker in limbo watches the start that admitted it
//! through (protocol.md, section 9.7): at most [`ASKS`] at once, the others
//! in turn, on the membership rounds. A watch that ends without a word is
//! asked again on a later round; while more addresses wait than are under
//! way, a watch that has had a whole round gives way to the next.

use std::collections::{BTreeMap, VecDeque};

use crate::machines::join::ASKS;

/// The turns of the addresses watched through.
pub(super) struct Turns {
    /// The addresses not under watch, in the order they take their turn.
    waiting: VecDeque<usize>,
    /// The addresses under watch, with the round each was asked in.
    asked: BTreeMap<usize, u64>,
    round: u64,
}

impl Turns {
    /// The turns of `addresses`, none under watch yet.
    pub(super) fn new(addresses: impl IntoIterator<Item = usize>) -> Self {
        Turns {
            waiting: addresses.into_iter().collect(),
            asked: BTreeMap::new(),
            round: 0,
        }
    }

    /// The addresses to watch through now: as many as wait, up to
    /// [`ASKS`] under way.
    pub(super) fn ask(&mut self) -> Vec<usize> {
        let room = ASKS.saturating_sub(self.asked.len());
        let asked: Vec<usize> = (0..room).map_while(|_| self.waiting.pop_front()).collect();
        for &at in &asked {
            self.asked.insert(at, self.round);
        }
        asked
    }

    /// A membership round: while more addresses wait than there is room
    /// for, as many watches asked before the round before give way, the
    /// oldest first, and wait for their turn again. Gives those that gave
    /// way.
    pub(super) fn round(&mut self) -> Vec<usize> {
        self.round += 1;
        let room = ASKS.saturating_sub(self.asked.len());
        let mut done: Vec<(u64, usize)> = (self.asked.iter())
            .filter(|&(_, &asked)| asked + 1 < self.round)
            .map(|(&at, &asked)| (asked, at))
            .collect();
        done.sort_unstable();
        done.truncate(self.waiting.len().saturating_sub(room));
        let over: Vec<usize> = done.into_iter().map(|(_, at)| at).collect();
        for &at in &over {
            self.ended(at);
        }
        over
    }

    /// The watch through `at` ended without a word: it waits for its turn
    /// again, which comes on a later round.
    pub(super) fn ended(&mut self, at: usize) {
        if self.asked.remove(&at).is_some() {
            self.waiting.push_back(at);
        }
    }

    /// The addresses under watch.
    #[cfg(test)]
    pub(super) fn under_way(&self) -> usize {
        self.asked.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With more addresses than [`ASKS`], at most that many are under
    /// watch, every round, and each takes its turn.
    #[test]
    fn a_worker_in_limbo_watches_through_at_most_asks_addresses_and_each_in_turn() {
        let mut turns = Turns::new(0..20);
        let mut watched = std::collections::BTreeSet::new();
        watched.extend(turns.ask());
        for _ in 0..20 {
            assert!(turns.under_way() <= ASKS);
            turns.round();
            watched.extend(turns.ask());
            assert!(turns.under_way() <= ASKS);
        }
        assert_eq!(watched.len(), 20);
    }

    /// A watch that ended without a word is asked again, on the next
    /// round, not before; with as many addresses as [`ASKS`] or fewer, a
    /// watch under way stays.
    #[test]
    fn a_watch_that_ended_without_a_word_is_asked_again_on_the_next_round() {
        let mut turns = Turns::new(0..3);
        assert_eq!(turns.ask(), [0, 1, 2]);
        turns.ended(1);
        assert_eq!(turns.under_way(), 2);
        assert!(turns.round().is_empty());
        assert_eq!(turns.ask(), [1]);
        for _ in 0..5 {
            assert!(turns.round().is_empty());
            assert!(turns.ask().is_empty());
        }
        assert_eq!(turns.under_way(), 3);
    }
}
