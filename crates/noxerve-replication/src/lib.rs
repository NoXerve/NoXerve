//! Replication primitives for worker groups.
//!
//! This is the successor of the Node.js prototype's *Absence Tolerance Record*
//! (ATR) and of the worker-group `Variable`. The old design had an "on-duty"
//! owner per record, version ("iteration") numbers, writes to a majority
//! subset and an "absence challenge" to replace a missing owner. It lacked an
//! epoch (term) on ownership, so an owner wrongly judged absent could keep
//! writing next to its replacement.
//!
//! Here every write carries a [`Stamp`] = (epoch, sequence). Replicas reject
//! anything older than what they have seen, and a new owner must start a new
//! epoch. Quorum sizes are checked so reads always overlap the latest write.
//! The consensus protocol that drives this (a Raft- or VR-style view change)
//! lives in the runtime; this crate holds the rules every replica applies.

#![forbid(unsafe_code)]

use noxerve_placement::WorkerId;

/// Orders writes: first by ownership epoch, then by sequence within it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Stamp {
    /// Bumped every time ownership changes (the old "absence challenge").
    pub epoch: u64,
    /// Bumped by the owner on every write within an epoch.
    pub sequence: u64,
}

/// Quorum configuration for a replica set of `n` workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quorum {
    n: usize,
    write: usize,
    read: usize,
}

/// Why a quorum or write was rejected.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// `read + write` must exceed `n`, or a read can miss the latest write.
    #[error("read ({read}) + write ({write}) quorums must exceed n ({n})")]
    NoOverlap {
        /// Replica count.
        n: usize,
        /// Write quorum.
        write: usize,
        /// Read quorum.
        read: usize,
    },
    /// Two write quorums must overlap, or two owners could both commit.
    #[error("write quorum ({write}) must be a majority of n ({n})")]
    NoMajority {
        /// Replica count.
        n: usize,
        /// Write quorum.
        write: usize,
    },
    /// The write is older than what this replica already holds.
    #[error("stale write {got:?}, replica is at {current:?}")]
    Stale {
        /// The incoming stamp.
        got: Stamp,
        /// The replica's stamp.
        current: Stamp,
    },
}

impl Quorum {
    /// Checks and creates a quorum configuration.
    pub fn new(n: usize, write: usize, read: usize) -> Result<Self, Error> {
        if write * 2 <= n {
            return Err(Error::NoMajority { n, write });
        }
        if read + write <= n {
            return Err(Error::NoOverlap { n, write, read });
        }
        Ok(Self { n, write, read })
    }

    /// The smallest valid configuration: majority writes, majority reads.
    pub fn majority(n: usize) -> Self {
        let m = n / 2 + 1;
        Self {
            n,
            write: m,
            read: m,
        }
    }

    /// Replica count.
    pub fn n(&self) -> usize {
        self.n
    }
    /// Acks needed to commit a write.
    pub fn write(&self) -> usize {
        self.write
    }
    /// Replies needed for a read.
    pub fn read(&self) -> usize {
        self.read
    }
}

/// One replica's copy of a record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replica<V> {
    /// The owner that issued the current value, if any.
    pub owner: Option<WorkerId>,
    /// Stamp of the current value.
    pub stamp: Stamp,
    /// The value.
    pub value: Option<V>,
}

impl<V> Replica<V> {
    /// Applies a write if it is newer than the current one.
    pub fn apply(&mut self, owner: WorkerId, stamp: Stamp, value: V) -> Result<(), Error> {
        if stamp <= self.stamp && self.value.is_some() {
            return Err(Error::Stale {
                got: stamp,
                current: self.stamp,
            });
        }
        self.owner = Some(owner);
        self.stamp = stamp;
        self.value = Some(value);
        Ok(())
    }
}

/// Picks the freshest value out of read-quorum replies.
pub fn freshest<'a, V>(replies: impl IntoIterator<Item = &'a Replica<V>>) -> Option<&'a Replica<V>>
where
    V: 'a,
{
    replies
        .into_iter()
        .filter(|r| r.value.is_some())
        .max_by_key(|r| r.stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quorums_must_overlap() {
        assert!(Quorum::new(5, 3, 3).is_ok());
        assert_eq!(
            Quorum::new(5, 3, 2),
            Err(Error::NoOverlap {
                n: 5,
                write: 3,
                read: 2
            })
        );
        assert_eq!(
            Quorum::new(4, 2, 3),
            Err(Error::NoMajority { n: 4, write: 2 })
        );
        let m = Quorum::majority(4);
        assert_eq!((m.write(), m.read()), (3, 3));
    }

    #[test]
    fn old_owner_is_fenced_by_epoch() {
        let mut r = Replica::default();
        r.apply(
            1,
            Stamp {
                epoch: 1,
                sequence: 9,
            },
            "a",
        )
        .unwrap();
        // Ownership moved to worker 2 in epoch 2.
        r.apply(
            2,
            Stamp {
                epoch: 2,
                sequence: 0,
            },
            "b",
        )
        .unwrap();
        // Worker 1 did not notice and keeps writing with a high sequence.
        let late = r.apply(
            1,
            Stamp {
                epoch: 1,
                sequence: 50,
            },
            "c",
        );
        assert!(matches!(late, Err(Error::Stale { .. })));
        assert_eq!(r.value, Some("b"));
    }

    #[test]
    fn read_picks_latest_stamp() {
        let a = Replica {
            owner: Some(1),
            stamp: Stamp {
                epoch: 1,
                sequence: 4,
            },
            value: Some(1),
        };
        let b = Replica {
            owner: Some(2),
            stamp: Stamp {
                epoch: 2,
                sequence: 0,
            },
            value: Some(2),
        };
        let c = Replica::<i32>::default();
        assert_eq!(freshest([&a, &b, &c]).unwrap().value, Some(2));
    }
}
