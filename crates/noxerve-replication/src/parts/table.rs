//! What the deciders of a part know of its names.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::{Ballot, Name};

/// A vote for a name's first set.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Vote {
    /// The ballot it was given under.
    pub ballot: Ballot,
    /// The set, sorted.
    pub set: Vec<WorkerId>,
}

/// The set that a name's own replicas or voters moved to last, as one of
/// them reported it: a hint for those that look the name up.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Newest {
    /// How many moves away from the first set it is. The larger wins.
    pub moves: u64,
    /// The set, sorted.
    pub set: Vec<WorkerId>,
}

/// What a decider holds of one name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Entry {
    /// The largest ballot promised.
    pub promised: Ballot,
    /// The last vote, or the decision.
    pub vote: Option<Vote>,
    /// Whether `vote` is known to be decided.
    pub decided: bool,
    /// The newest set reported, unless it is the first.
    pub newest: Option<Newest>,
}

impl Entry {
    /// The first set, if the entry knows it decided.
    pub fn first(&self) -> Option<&[WorkerId]> {
        match &self.vote {
            Some(v) if self.decided => Some(&v.set),
            _ => None,
        }
    }

    /// Takes in what another decider of the same number holds: a decision,
    /// else the vote under the larger ballot; the larger promise; and the
    /// newer report.
    pub fn join(&mut self, other: &Entry) {
        let newer = match (self.decided, other.decided) {
            (true, _) => false,
            (false, true) => true,
            (false, false) => other.vote > self.vote,
        };
        if newer {
            self.vote.clone_from(&other.vote);
            self.decided = other.decided;
        }
        self.promised = self.promised.max(other.promised);
        if other.newest > self.newest {
            self.newest.clone_from(&other.newest);
        }
    }

    /// Takes in that `first` is decided.
    pub(super) fn decide(&mut self, first: Vec<WorkerId>) {
        let ballot = self.vote.as_ref().map_or(self.promised, |v| v.ballot);
        if !self.decided {
            self.vote = Some(Vote { ballot, set: first });
            self.decided = true;
        }
    }
}

/// What a decider holds of every name of its part that was used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Table(pub BTreeMap<Name, Entry>);

impl Table {
    /// Takes in another decider's table, name by name.
    pub fn join(&mut self, other: &Table) {
        for (name, entry) in &other.0 {
            self.0.entry(name.clone()).or_default().join(entry);
        }
    }

    /// The table that a move hands over: every vote, also one that a single
    /// decider holds, and no promise.
    pub(super) fn handed_over(mut self) -> Self {
        self.0.retain(|_, e| e.vote.is_some());
        for entry in self.0.values_mut() {
            entry.promised = Ballot::default();
        }
        self
    }

    /// The table of a decider installed by a decided move: that move
    /// decided every entry it carried.
    pub(super) fn installed(mut self) -> Self {
        for entry in self.0.values_mut() {
            entry.decided = true;
        }
        self
    }
}
