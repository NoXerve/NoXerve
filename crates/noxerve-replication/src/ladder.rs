//! The coordination ladder: the four forms of agreement, weakest first, and
//! the form each state kind uses. NoXerve always uses the weakest form that
//! is correct for the job (see docs/zero-center.md).

/// One rung of the coordination ladder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rung {
    /// Every worker computes the answer from inputs it already has
    /// (placement, replica sets). No messages.
    Computed = 1,
    /// Any replica accepts writes at once; replicas merge in the background
    /// (CRDTs).
    CoordinationFree = 2,
    /// Each operation takes one or two round trips to a quorum, with no
    /// leader (ABD).
    LeaderlessQuorum = 3,
    /// Replicas agree on one order of operations, with no required leader.
    LeaderlessConsensus = 4,
}

impl Rung {
    /// The rung's level, 1 to 4.
    pub fn level(self) -> u8 {
        self as u8
    }

    /// Whether operations need a reachable majority of the replica set. Rungs
    /// that do not keep working on any side of a partition.
    pub fn needs_majority(self) -> bool {
        self >= Rung::LeaderlessQuorum
    }

    /// How many of `n` replicas may fail with operations still completing:
    /// all but one for coordination-free state, `⌊(n − 1) / 2⌋` with
    /// majorities. Computed answers need no replica at all.
    pub fn tolerated_failures(self, n: usize) -> usize {
        match self {
            Rung::Computed => n,
            Rung::CoordinationFree => n.saturating_sub(1),
            Rung::LeaderlessQuorum | Rung::LeaderlessConsensus => n.saturating_sub(1) / 2,
        }
    }
}

/// The kind of a state object, as declared with `kind = "..."` in the
/// manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StateKind {
    /// Last writer wins per key ([`crate::map`]).
    Map,
    /// Linearizable reads and writes of one value ([`crate::register`]).
    Register,
    /// At most one holder at a time, fenced by tokens ([`crate::lease`]).
    Lease,
    /// One append-only log per writer, folded in one order
    /// ([`crate::log`]).
    Log,
    /// Large immutable objects addressed by hash ([`crate::blob`]).
    Blob,
    /// Increments that are never lost.
    Counter,
    /// Adds and removes that both survive merging.
    Set,
    /// Mutual exclusion with fencing tokens.
    Lock,
    /// One agreed FIFO order.
    Queue,
}

impl StateKind {
    /// Every kind.
    pub const ALL: [StateKind; 9] = [
        StateKind::Map,
        StateKind::Register,
        StateKind::Lease,
        StateKind::Log,
        StateKind::Blob,
        StateKind::Counter,
        StateKind::Set,
        StateKind::Lock,
        StateKind::Queue,
    ];

    /// The rung this kind uses: the weakest that is correct for it.
    pub fn rung(self) -> Rung {
        match self {
            StateKind::Map
            | StateKind::Log
            | StateKind::Blob
            | StateKind::Counter
            | StateKind::Set => Rung::CoordinationFree,
            StateKind::Register | StateKind::Lease => Rung::LeaderlessQuorum,
            StateKind::Lock | StateKind::Queue => Rung::LeaderlessConsensus,
        }
    }

    /// Whether this crate implements the kind's replication.
    pub fn is_built(self) -> bool {
        matches!(
            self,
            StateKind::Map
                | StateKind::Register
                | StateKind::Lease
                | StateKind::Log
                | StateKind::Blob
        )
    }

    /// The name used in the manifest.
    pub fn name(self) -> &'static str {
        match self {
            StateKind::Map => "map",
            StateKind::Register => "register",
            StateKind::Lease => "lease",
            StateKind::Log => "log",
            StateKind::Blob => "blob",
            StateKind::Counter => "counter",
            StateKind::Set => "set",
            StateKind::Lock => "lock",
            StateKind::Queue => "queue",
        }
    }

    /// The kind with this manifest name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_map_to_rungs() {
        assert_eq!(StateKind::Map.rung(), Rung::CoordinationFree);
        assert_eq!(StateKind::Register.rung(), Rung::LeaderlessQuorum);
        assert_eq!(StateKind::Lock.rung().level(), 4);
        assert_eq!(StateKind::Lease.rung(), Rung::LeaderlessQuorum);
        assert_eq!(StateKind::Log.rung(), Rung::CoordinationFree);
        assert!(StateKind::Lease.is_built() && StateKind::Log.is_built());
        assert_eq!(StateKind::from_name("lease"), Some(StateKind::Lease));
        assert_eq!(StateKind::from_name("log"), Some(StateKind::Log));
        assert_eq!(StateKind::from_name("blob"), Some(StateKind::Blob));
        assert_eq!(StateKind::Blob.rung(), Rung::CoordinationFree);
        assert!(StateKind::Blob.is_built());
        assert!(!StateKind::Map.rung().needs_majority());
        assert!(StateKind::Register.rung().needs_majority());
        for k in StateKind::ALL {
            assert_eq!(StateKind::from_name(k.name()), Some(k));
        }
        assert_eq!(StateKind::from_name("table"), None);
    }

    #[test]
    fn failures_tolerated() {
        assert_eq!(StateKind::Map.rung().tolerated_failures(3), 2);
        assert_eq!(StateKind::Register.rung().tolerated_failures(3), 1);
        assert_eq!(StateKind::Register.rung().tolerated_failures(4), 1);
        assert_eq!(StateKind::Register.rung().tolerated_failures(5), 2);
    }
}
