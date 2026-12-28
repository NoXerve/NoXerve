//! Replication for state objects, one module per rung of the coordination
//! ladder ([`ladder`]):
//!
//! - [`map`]: coordination-free. A delta-state CRDT map, last writer wins
//!   per key by Lamport clock ([`lamport`]).
//! - [`log`]: coordination-free. One append-only log per writer, folded by
//!   readers in one deterministic order, and compacted into a snapshot below
//!   a cut that the holder of a [`hold`] chooses.
//! - [`blob`]: coordination-free. Large immutable objects addressed by
//!   their BLAKE3 hash, cut into chunks that replicas pull from each other.
//! - [`register`]: leaderless quorum. A multi-writer atomic register (ABD).
//! - [`effect`]: leaderless quorum. The records by which a callee takes
//!   each effect key of a `once` function once: compare-and-sets on a
//!   register, collected by its callers' marks.
//! - [`epoch`]: leaderless quorum. A monotone counter whose increments are
//!   unique and ordered in real time: the epochs that fence registers.
//! - [`hold`]: leaderless quorum. A hold held by a majority of voters,
//!   fenced by epochs, succession by placement and planned handover.
//! - [`reconcile`]: coordination-free. Two copies of any content kept by
//!   name find where they differ, and send only that, in pieces.
//! - [`tree`]: a set of keys with a digest that each key changes in
//!   `O(log n)`, and by which two copies find, range by range, the keys
//!   one lacks.
//! - [`watch`]: read-only replicas of a projection of `map` or `log`
//!   state, fed by optimal deltas from any replica, with portable cursors.
//!
//! The data algebra over that state, pure code:
//!
//! - [`lattice`]: join-semilattices, the carriers of monotone results,
//!   with optimal deltas.
//! - [`zset`]: Z-sets, the abelian group of changes, and the edge that
//!   derives a change of rows from a lattice delta.
//! - [`query`]: queries labelled monotone or linear, their operators and
//!   composition, and derived state kept up to date from changes.
//! - [`partition`]: derived state kept per block of a split and combined,
//!   with stamped contributions for linear blocks.
//!
//! Every replica is a plain state machine that takes messages and returns
//! messages. Nothing here opens a socket, spawns a task or reads a clock;
//! the runtime library carries the messages and owns the timers.
//!
//! The building blocks shared by the quorum rungs live at the top level: a
//! [`Stamp`] (epoch, sequence) orders writes and fences clients working from
//! an older epoch, and a [`Quorum`] checks that quorum sizes overlap.

#![forbid(unsafe_code)]
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub mod blob;
mod contention;
pub mod effect;
pub mod epoch;
pub mod hold;
pub mod ladder;
pub mod lamport;
pub mod lattice;
pub mod links;
pub mod log;
pub mod machine;
pub mod map;
pub mod partition;
pub mod query;
pub mod reconcile;
pub mod register;
pub mod sets;
pub mod spread;
pub mod tree;
pub mod watch;
pub mod zset;

use noxerve_placement::WorkerId;

/// Names one start of a worker's process. Every start takes a new one: with
/// stable storage, one greater than the last, stored before it is used;
/// without, a random 64-bit number. A worker id and an incarnation together
/// name one lifetime of a worker, so whatever a worker numbers within a
/// lifetime (operations, rounds, writes) is told apart from what it numbered
/// in an earlier one, even when it forgot everything.
pub type Incarnation = u64;

/// Whether start `later` of a worker comes after its start `earlier`, as
/// every part of NoXerve orders two starts of one worker: by the value of
/// their incarnations, so that of two starts with the same count the one
/// with the larger draw comes after (protocol.md, section 2.5). A verdict
/// on a start ends that start and every one it comes after, and a record
/// of a start loses to every record of a start that comes after it.
pub fn starts_after(later: Incarnation, earlier: Incarnation) -> bool {
    later > earlier
}

/// Orders writes: first by ownership epoch, then by sequence within it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Stamp {
    /// Bumped every time ownership changes.
    pub epoch: u64,
    /// Bumped by the owner on every write within an epoch.
    pub sequence: u64,
}

/// Quorum configuration for a replica set of `n` workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// A hold needs at least one voter.
    #[error("a hold needs at least one voter")]
    NoVoters,
    /// A replica set with no replicas: a log compaction and a quorum need
    /// at least one.
    #[error("the replica set is empty")]
    NoReplicas,
    /// A quorum larger than the replica set can never be gathered.
    #[error("write ({write}) and read ({read}) quorums must not exceed n ({n})")]
    Unattainable {
        /// Replica count.
        n: usize,
        /// Write quorum.
        write: usize,
        /// Read quorum.
        read: usize,
    },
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
    /// Text that is not a blob id: 64 hexadecimal digits.
    #[error("a blob id is 64 hexadecimal digits")]
    BadBlobId,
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
    /// Checks and creates a quorum configuration: two write quorums must
    /// overlap (`2w > n`), a read quorum must overlap a write quorum
    /// (`r + w > n`), and both must be attainable (`w <= n`, `r <= n`).
    pub fn new(n: usize, write: usize, read: usize) -> Result<Self, Error> {
        if write * 2 <= n {
            return Err(Error::NoMajority { n, write });
        }
        if read + write <= n {
            return Err(Error::NoOverlap { n, write, read });
        }
        if write > n || read > n {
            return Err(Error::Unattainable { n, write, read });
        }
        Ok(Self { n, write, read })
    }

    /// The smallest valid configuration: majority writes, majority reads,
    /// `⌊n / 2⌋ + 1` each. An empty replica set has no quorum and is refused.
    pub fn majority(n: usize) -> Result<Self, Error> {
        if n == 0 {
            return Err(Error::NoReplicas);
        }
        let m = n / 2 + 1;
        Ok(Self {
            n,
            write: m,
            read: m,
        })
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

impl<V: PartialEq> Replica<V> {
    /// Applies a write if it is newer than the current one. The write the
    /// replica holds, repeated (same owner, stamp and value), is accepted
    /// again and changes nothing, so a retry gets the answer the first
    /// attempt got.
    pub fn apply(&mut self, owner: WorkerId, stamp: Stamp, value: V) -> Result<(), Error> {
        if stamp == self.stamp && self.owner == Some(owner) && self.value.as_ref() == Some(&value) {
            return Ok(());
        }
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

/// Picks the freshest value out of read-quorum replies: the newest stamp,
/// then the larger owner, then the larger value. The choice depends only on
/// the replies, never on their order.
pub fn freshest<'a, V>(replies: impl IntoIterator<Item = &'a Replica<V>>) -> Option<&'a Replica<V>>
where
    V: Ord + 'a,
{
    replies
        .into_iter()
        .filter(|r| r.value.is_some())
        .max_by(|a, b| (a.stamp, a.owner, &a.value).cmp(&(b.stamp, b.owner, &b.value)))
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
        let m = Quorum::majority(4).unwrap();
        assert_eq!((m.write(), m.read()), (3, 3));
        assert_eq!(Quorum::majority(0), Err(Error::NoReplicas));
        assert_eq!(
            Quorum::new(3, 5, 5),
            Err(Error::Unattainable {
                n: 3,
                write: 5,
                read: 5
            })
        );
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
