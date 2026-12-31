//! The first sets in use that a worker knows, as the runtime's hold takes
//! them (docs/protocol.md, section 9.5, voter set, rule 3): one it asks
//! before its own pin, and its voter stands on; of two it holds neither.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::super::super::Bus;
use super::super::{HOLD, Plant};
use super::Vote;
use crate::machines::pins::Pins;

impl Bus {
    /// The first sets in use that worker `id` knows, by
    /// [`Pins::firsts_in_use`]: its voter's first pin, the sets voters
    /// answered they stand on, those its catch-up learned, and those
    /// certified, which others advertise or it held on or was shown.
    pub(super) fn in_use(&self, id: WorkerId) -> Vec<Vec<WorkerId>> {
        let w = &self.workers[&id];
        let own = w.chosen.clone().filter(|_| w.vote.from.is_none());
        let own = own.map(|set| (set, id));
        let named = w.vote.named_by.iter();
        let named = named.flat_map(|(set, ws)| ws.iter().map(|&v| (set.clone(), v)));
        let learned = w.pins().hold_pins(HOLD, |_| true);
        let pinned: Vec<_> = learned.into_iter().chain(own).chain(named).collect();
        let advertised = w.pins().view().into_iter().filter_map(|m| {
            let x = &self.workers[&m];
            let first = x.vote.from.is_none() && x.vote.certified == x.chosen;
            x.chosen.clone().filter(|_| m != id && x.up && first)
        });
        let held = w.vote.certified.clone().filter(|_| w.vote.from.is_none());
        // The first sets it knows grew: its pin's, those a voter's answer,
        // its catch-up or an advertisement named a move from.
        let named = w.pins().named(HOLD).iter().map(|(_, p)| p.from.clone());
        let moved = w.pins().view().into_iter().map(|m| &self.workers[&m]);
        let moved = moved.filter_map(|x| x.vote.from.clone().filter(|_| x.up));
        let grown = (w.vote.from.iter().chain(&w.vote.grew).cloned()).chain(named);
        Pins::firsts_in_use(pinned, advertised.chain(held), grown.chain(moved))
    }

    /// Whether worker `id` knows two first sets in use: it then holds
    /// neither, and its program is told (rule 3).
    pub(super) fn two_in_use(&self, id: WorkerId) -> bool {
        let other = !self.workers[&id].vote.lineages.is_empty();
        let two = other || self.in_use(id).len() > 1;
        two && self.plant != Plant::HoldsKnowingTwoSets
    }

    /// The one first set in use that worker `id` knows, if it knows one
    /// alone: its candidate asks it before its own first pin, and its
    /// voter stands on it (rule 3).
    pub(super) fn one_in_use(&self, id: WorkerId) -> Option<Vec<WorkerId>> {
        match &self.in_use(id)[..] {
            [one] if self.plant != Plant::AsksOwnPastOneInUse => Some(one.clone()),
            _ => None,
        }
    }

    /// Notes the first sets in use worker `id` knows now, each with the
    /// answers its voter gave before it knew it.
    pub(super) fn learn_in_use(&mut self, id: WorkerId) {
        let sets = self.in_use(id);
        let v = &mut self.workers.get_mut(&id).expect("a worker").vote;
        for set in sets {
            v.learned.entry(set).or_insert(v.answers);
        }
    }
}

impl Vote {
    /// The first sets in use it knew of and forgets as it starts again,
    /// before its voter answered once since it learned them: a voter that
    /// would have refused another set on them never did (section 13,
    /// item 26, the memory-only case).
    pub(super) fn forgets(&self) -> BTreeSet<Vec<WorkerId>> {
        let unanswered = self.learned.iter().filter(|(_, n)| **n == self.answers);
        let unanswered = unanswered.map(|(set, _)| set.clone());
        self.forgot.iter().cloned().chain(unanswered).collect()
    }
}
