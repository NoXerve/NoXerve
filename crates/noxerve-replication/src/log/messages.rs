//! The entries of a log, and what replicas send each other about them:
//! digests, ranges, cuts, snapshots and acknowledgements.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use crate::Stamp;

/// A position in the fold order: (counter, writer, sequence number).
pub type Key = (u64, WorkerId, u64);

/// The largest key with counter `t`: every entry with counter `t` or less is
/// at or below it.
pub(super) fn ceiling(t: u64) -> Key {
    (t, WorkerId::MAX, u64::MAX)
}

/// One entry of one writer's log. Entries are ordered field by field, so
/// that a set of entries is a value of its own (a query reads a log's
/// entries as a [`Set`](crate::lattice::Set)); the fold orders them by
/// [`order`](Self::order) instead.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entry {
    /// The writer.
    pub writer: WorkerId,
    /// The entry's position in its writer's log, from 1.
    pub seq: u64,
    /// The writer's Lamport counter when it appended the entry.
    pub counter: u64,
    /// The payload.
    pub payload: Vec<u8>,
}

impl Entry {
    /// The key the fold orders entries by.
    pub fn order(&self) -> Key {
        (self.counter, self.writer, self.seq)
    }

    /// Whether `self` replaces `other`, an entry at the same position. Only
    /// a writer that reused a sequence number produces two; the larger counter,
    /// then the larger payload, wins, so merging stays deterministic.
    pub(super) fn beats(&self, other: &Entry) -> bool {
        (self.counter, &self.payload) > (other.counter, &other.payload)
    }
}

/// Folds one entry into a snapshot's state. Starting from the empty byte
/// string, the entries of a log in fold order give the log's state. It must
/// be a pure function of its inputs: every replica computes the same
/// snapshot from the same entries, and checks it against the cut's hash.
pub type Fold = fn(&mut Vec<u8>, &Entry);

/// A replica's high-water marks: per writer, the largest sequence number up
/// to which it holds every entry, or has it in its snapshot. Writers it has
/// no entry of are left out. Also names the replica's cut, if any.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Digest {
    pub(super) marks: BTreeMap<WorkerId, u64>,
    pub(super) cut: Option<Key>,
}

impl Digest {
    /// A digest from its marks and cut, as a peer or a watcher kept them.
    /// Marks of 0 are left out.
    pub fn from_parts(marks: BTreeMap<WorkerId, u64>, cut: Option<Key>) -> Self {
        Self {
            marks: marks.into_iter().filter(|&(_, m)| m > 0).collect(),
            cut,
        }
    }

    /// The high-water mark for `writer`; 0 if none.
    pub fn mark(&self, writer: WorkerId) -> u64 {
        self.marks.get(&writer).copied().unwrap_or(0)
    }

    /// The marks, ordered by writer.
    pub fn marks(&self) -> impl Iterator<Item = (WorkerId, u64)> + '_ {
        self.marks.iter().map(|(&w, &m)| (w, m))
    }

    /// The key of the replica's cut, if it has compacted.
    pub fn cut(&self) -> Option<Key> {
        self.cut
    }
}

/// The entries `from..=to` of one writer's log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Range {
    /// The writer.
    pub writer: WorkerId,
    /// First sequence number wanted.
    pub from: u64,
    /// Last sequence number wanted.
    pub to: u64,
}

/// A compaction point: the snapshot holds exactly the entries whose key is
/// at most `key`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cut {
    /// The epoch of the holder of the hold that chose it.
    pub token: Stamp,
    /// The largest key in the snapshot, or above every key it holds.
    pub key: Key,
    /// Per writer, the largest sequence number in the snapshot; writers
    /// with none are left out. Counts every cut so far, not only this one.
    pub marks: BTreeMap<WorkerId, u64>,
    /// BLAKE3 hash of the snapshot's state.
    pub hash: [u8; 32],
}

impl Cut {
    /// The largest sequence number of `writer` in the snapshot; 0 if none.
    pub fn mark(&self, writer: WorkerId) -> u64 {
        self.marks.get(&writer).copied().unwrap_or(0)
    }

    /// Whether `digest` lacks entries this cut's snapshot holds.
    pub fn is_ahead_of(&self, digest: &Digest) -> bool {
        self.marks.iter().any(|(&w, &m)| digest.mark(w) < m)
    }
}

/// The state of every entry at or below a cut, folded.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Snapshot {
    /// The cut.
    pub cut: Cut,
    /// What the [`Fold`] made of the entries, starting from the empty byte
    /// string. Opaque to replication.
    pub state: Vec<u8>,
}

impl Snapshot {
    /// Whether `state` matches the cut's hash.
    pub fn is_valid(&self) -> bool {
        *blake3::hash(&self.state).as_bytes() == self.cut.hash
    }
}

/// A replica's answer to a compaction [`Query`](LogMessage::Query).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ack {
    /// The token of the query.
    pub token: Stamp,
    /// The replica's marks.
    pub digest: Digest,
    /// The largest sequence number the replica appended itself.
    pub appended: u64,
    /// The replica's clock's last counter: everything it appends from now
    /// on has a larger counter.
    pub floor: u64,
}

/// Messages between log replicas. Provisional: the wire format is defined
/// by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogMessage {
    /// Entries to merge. Answered with a [`Pull`](Self::Pull) if they leave
    /// a gap.
    Delta(Vec<Entry>),
    /// "Send me these entries." Answered with a [`Delta`](Self::Delta) of
    /// those the answerer holds.
    Pull(Vec<Range>),
    /// Starts anti-entropy: "these are my marks; send me what I lack".
    /// Answered with [`Repair`](Self::Repair), or with
    /// [`Install`](Self::Install) if the asker is behind the answerer's cut.
    Digest(Digest),
    /// The answer to a [`Digest`](Self::Digest): the entries above the
    /// asker's marks, and the answerer's own digest, so the asker can send
    /// back what the answerer lacks; and the answerer's cut if the asker's
    /// is older, so the asker can compact too.
    Repair {
        /// Entries the asker lacks.
        entries: Vec<Entry>,
        /// The answerer's digest.
        digest: Digest,
        /// The answerer's cut, if newer than the asker's.
        cut: Option<Cut>,
    },
    /// From the compacting holder: "send me your [`Ack`]".
    Query(Stamp),
    /// The answer to a [`Query`](Self::Query), for the holder's
    /// [`Compactor`](super::Compactor).
    Ack(Ack),
    /// From the compacting holder: "compact below this cut".
    /// Answered with [`Fetch`](Self::Fetch) by a replica that cannot.
    Cut(Cut),
    /// "Send me your snapshot and the entries after it." Carries the
    /// asker's digest. Answered with [`Install`](Self::Install).
    Fetch(Digest),
    /// A snapshot and the entries above the asker's marks.
    Install {
        /// The snapshot.
        snapshot: Snapshot,
        /// Entries above the cut that the asker lacks.
        entries: Vec<Entry>,
    },
}
