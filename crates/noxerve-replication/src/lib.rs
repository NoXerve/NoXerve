//! Replication for state objects, one module per rung of the coordination
//! ladder ([`ladder`]):
//!
//! - [`map`]: coordination-free. A delta-state CRDT map, last writer wins
//!   per key by hybrid logical clock ([`hlc`]).
//! - [`log`]: coordination-free. One append-only log per writer, folded by
//!   readers in one deterministic order, and compacted into a snapshot below
//!   a cut that the holder of a [`lease`] chooses.
//! - [`blob`]: coordination-free. Large immutable objects addressed by
//!   their BLAKE3 hash, cut into chunks that replicas pull from each other.
//! - [`register`]: leaderless quorum. A multi-writer atomic register (ABD).
//! - [`lease`]: leaderless quorum. A lease held by a majority of voters,
//!   with fencing tokens, succession by placement and planned handover.
//!
//! Every replica is a plain state machine that takes messages and returns
//! messages. Nothing here opens a socket, spawns a task or reads a clock;
//! the runtime library carries the messages and owns the timers.
//!
//! The building blocks shared by the quorum rungs live at the top level: a
//! [`Stamp`] (epoch, sequence) orders writes and fences clients working from
//! an older epoch, and a [`Quorum`] checks that quorum sizes overlap.

#![forbid(unsafe_code)]

pub mod blob;
pub mod hlc;
pub mod ladder;
pub mod lease;
pub mod log;
pub mod map;
pub mod register;

use noxerve_placement::WorkerId;

/// Orders writes: first by ownership epoch, then by sequence within it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Stamp {
    /// Bumped every time ownership changes.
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
    /// A replica set whose size is not the quorum's `n`.
    #[error("{replicas} replicas, but the quorum is sized for {n}")]
    WrongSize {
        /// Distinct replicas given.
        replicas: usize,
        /// The quorum's replica count.
        n: usize,
    },
    /// A lease needs at least one voter.
    #[error("a lease needs at least one voter")]
    NoVoters,
    /// Lease timing that cannot work: the margin must be positive and
    /// shorter than the lease, and renewal rounds must start more often
    /// than the holder's deadline (`lease − margin`).
    #[error(
        "lease {lease}, margin {margin}, renewal every {renew_every}: need 0 < margin < lease and 0 < renewal < lease − margin"
    )]
    LeaseTiming {
        /// The lease period.
        lease: u64,
        /// The holder's margin.
        margin: u64,
        /// The time between renewal rounds.
        renew_every: u64,
    },
    /// A log compaction needs at least one replica.
    #[error("the replica set is empty")]
    NoReplicas,
    /// An entry at or below a log's compaction cut that the snapshot does
    /// not hold: it is refused, and a writer refuses to append it.
    #[error("entry at or below the compaction cut")]
    BelowCut,
    /// This replica lacks entries that a cut's snapshot holds; it must
    /// fetch the snapshot instead of compacting.
    #[error("writer {writer}: marked up to {mark}, but the cut holds up to {cut}")]
    BehindCut {
        /// The writer.
        writer: WorkerId,
        /// This replica's high-water mark for it.
        mark: u64,
        /// The cut's mark for it.
        cut: u64,
    },
    /// This replica's entries disagree with a cut: an entry it holds above
    /// the cut's marks sorts at or below the cut, or the cut is older than
    /// the replica's own.
    #[error("the entries disagree with the compaction cut")]
    CutMismatch,
    /// A snapshot whose state does not have the cut's hash.
    #[error("the snapshot does not match the cut's hash")]
    SnapshotMismatch,
    /// Bytes that do not decode as a blob manifest.
    #[error("malformed blob manifest")]
    BadManifest,
    /// A manifest that does not hash to the blob id it was given for.
    #[error("the manifest does not match the blob id")]
    ManifestMismatch,
    /// A chunk size of 0 or above the largest allowed.
    #[error("chunk size {size}: need 1 to {max} bytes")]
    ChunkSize {
        /// The size given.
        size: u32,
        /// The largest allowed.
        max: u32,
    },
    /// A chunk whose bytes do not hash to the hash the manifest lists.
    #[error("chunk {index} does not match its hash")]
    CorruptChunk {
        /// The chunk's position in the manifest.
        index: usize,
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
