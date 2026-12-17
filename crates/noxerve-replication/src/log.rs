//! State kind `log`: one append-only log per writer, folded by readers in
//! one deterministic order, and compacted into a snapshot below a cut.
//!
//! Each writer appends only to its own log, so writers never contend and an
//! append never waits for anyone. An [`Entry`] carries its writer, a
//! sequence number (1, 2, 3... per writer), the writer's Lamport counter
//! ([`lamport`](crate::lamport)) and opaque payload bytes.
//!
//! Replicas exchange entries in two ways:
//!
//! - **Deltas.** An append returns a [`LogMessage::Delta`] holding the new
//!   entry, which the caller sends to the other replicas. A replica that
//!   receives an entry past a gap in a writer's log asks the sender for the
//!   missing ones with a [`LogMessage::Pull`].
//! - **Anti-entropy.** A [`Digest`] holds, per writer, the replica's
//!   high-water mark: the largest sequence number up to which it holds every
//!   entry. Two replicas exchange digests and send each other the entries
//!   above the other's marks.
//!
//! A reader [folds](Log::fold) the logs: it takes each writer's entries up
//! to its high-water mark and merges them by (counter, writer, sequence), the
//! entry's [`Key`]. The order depends only on the entries, never on the
//! order they arrived in, so every replica with the same digest yields the
//! same sequence. A writer's counters grow with its sequence numbers, so the
//! fold keeps each writer's own order; and an entry appended after its
//! writer received another entry has a larger counter, so the fold also
//! keeps that order. No clock takes part.
//!
//! Entries beyond a gap are kept but not folded until the gap is filled, so
//! a reader never sees a writer's entry without the ones before it.
//!
//! # Optimal deltas and the inflation filter
//!
//! The log's join-irreducible parts are single entries, one per (writer,
//! sequence number). The optimal delta [`Log::delta`]`(a, b)` is the set of
//! `a`'s entries that `b` lacks: Δ(a, b) ⊔ b = a ⊔ b, and no smaller delta
//! does that. [`Log::merge`] returns exactly the entries that strictly
//! changed the log, so a duplicate delivery returns nothing. Unlike a map
//! delta, a log delta has a base: an entry is folded only once its writer's
//! earlier entries are held, so entries that arrive before their base wait
//! beyond the gap.
//!
//! A writer must not reuse a sequence number: its own log and its clock must
//! survive a restart, or the writer must come back under a new id. Only
//! members of the replica set append.
//!
//! # Compaction
//!
//! A [`Cut`] is a [`Key`]: every entry whose key is at most the cut's is
//! folded, by a caller-supplied [`Fold`] function, into a [`Snapshot`] (the
//! fold's opaque bytes, plus the cut), and dropped. Entries above the cut
//! stay. The snapshot followed by the remaining entries folds to exactly what
//! the full log folds to, because the cut is a prefix of the fold order that
//! no entry can ever join again:
//!
//! 1. The holder of the log's hold runs a [`Compactor`] under its fencing
//!    token. It asks every replica of the set for an [`Ack`]: the replica's
//!    marks, the last sequence number it appended itself, and its clock's
//!    last counter, its **floor**. Every entry the replica appends later has
//!    a counter above its floor.
//! 2. With an ack from every replica, the holder takes, per writer, the
//!    smallest mark `A` among the acks: every replica holds that writer's
//!    entries `1..=A`. For a replica whose own appends are all within `A`,
//!    the bound is its floor; for any other writer, the counter of its entry
//!    `A`, since its later entries have larger counters. The cut is the
//!    smallest bound ([`Compactor::choose`]). So every entry at or below the
//!    cut, now or later, is already held by every replica.
//! 3. The holder compacts its own log and sends the [`Cut`] (with the
//!    snapshot's BLAKE3 hash) to the others. Each compacts its own log and
//!    checks the hash; one that cannot asks for the snapshot instead.
//!
//! A replica refuses every entry at or below its cut that the snapshot does
//! not hold, and a writer refuses to append below the cut: on learning a cut
//! its clock takes in the cut's counter, so its next entry lands above it. A
//! replica that is behind the cut (it lacks entries the snapshot holds)
//! catches up from a peer with the snapshot plus the entries after it
//! ([`LogMessage::Install`]).

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use crate::lamport::Clock;
use crate::{Error, Stamp};

/// A position in the fold order: (counter, writer, sequence number).
pub type Key = (u64, WorkerId, u64);

/// The largest key with counter `t`: every entry with counter `t` or less is
/// at or below it.
fn ceiling(t: u64) -> Key {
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
    fn beats(&self, other: &Entry) -> bool {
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
    marks: BTreeMap<WorkerId, u64>,
    cut: Option<Key>,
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
    /// [`Compactor`].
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

/// One writer's log as a replica holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WriterLog {
    /// Entries above the cut.
    entries: BTreeMap<u64, Entry>,
    /// Every entry `1..=mark` is held, or in the snapshot.
    mark: u64,
}

impl WriterLog {
    fn insert(&mut self, entry: &Entry) -> bool {
        match self.entries.get_mut(&entry.seq) {
            Some(old) if !entry.beats(old) => return false,
            Some(old) => *old = entry.clone(),
            None => {
                self.entries.insert(entry.seq, entry.clone());
            }
        }
        self.advance();
        true
    }

    fn advance(&mut self) {
        while self.entries.contains_key(&(self.mark + 1)) {
            self.mark += 1;
        }
    }

    /// The first missing range, if entries are held beyond a gap.
    fn gap(&self, writer: WorkerId) -> Option<Range> {
        let (&next, _) = self.entries.range(self.mark + 1..).next()?;
        Some(Range {
            writer,
            from: self.mark + 1,
            to: next - 1,
        })
    }

    /// Checks that the entries agree with a cut that puts `1..=mark` of
    /// this writer in the snapshot: those held are at or below `key`, and
    /// the next held one is above it.
    fn agrees(&self, mark: u64, key: Key) -> bool {
        self.entries.range(..=mark).all(|(_, e)| e.order() <= key)
            && self
                .entries
                .range(mark + 1..)
                .next()
                .is_none_or(|(_, e)| e.order() > key)
    }
}

/// The replicated state of one log: every writer's entries above the cut,
/// and the snapshot below it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Log {
    writers: BTreeMap<WorkerId, WriterLog>,
    snapshot: Option<Snapshot>,
}

impl Log {
    /// An empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Merges entries. Returns those that strictly changed the log: new
    /// positions, or entries that beat the one held (see
    /// [`insert`](Self::insert)). A delivery repeated returns nothing.
    pub fn merge(&mut self, entries: &[Entry]) -> Vec<Entry> {
        entries.iter().filter(|e| self.insert(e)).cloned().collect()
    }

    /// The optimal delta Δ(self, base): the entries `self` holds that
    /// `base` lacks or holds beaten. Inserted into `base`, they give
    /// `self ⊔ base`, and it is the smallest set that does. Entries in a
    /// snapshot are no longer held, so they are not in the delta: a peer
    /// behind the cut needs the snapshot ([`LogMessage::Install`]).
    pub fn delta(&self, base: &Log) -> Vec<Entry> {
        self.writers
            .iter()
            .flat_map(|(&id, w)| {
                let theirs = base.writers.get(&id);
                w.entries.values().filter(move |e| {
                    theirs
                        .and_then(|t| t.entries.get(&e.seq))
                        .is_none_or(|b| e.beats(b))
                        && !base.below_cut(e)
                })
            })
            .cloned()
            .collect()
    }

    /// Merges one entry. Returns whether it changed the log. Sequence
    /// number 0 is not valid and is ignored, and so is an entry at or below
    /// the cut: either the snapshot holds it, or it came too late and is
    /// refused.
    pub fn insert(&mut self, entry: &Entry) -> bool {
        entry.seq != 0
            && !self.below_cut(entry)
            && self.writers.entry(entry.writer).or_default().insert(entry)
    }

    fn below_cut(&self, entry: &Entry) -> bool {
        self.cut()
            .is_some_and(|c| entry.seq <= c.mark(entry.writer) || entry.order() <= c.key)
    }

    /// The high-water mark of `writer`.
    pub fn mark(&self, writer: WorkerId) -> u64 {
        self.writers.get(&writer).map_or(0, |w| w.mark)
    }

    /// The largest sequence number held for `writer`, gaps or not, or in
    /// the snapshot.
    pub fn last(&self, writer: WorkerId) -> u64 {
        self.writers.get(&writer).map_or(0, |w| {
            w.entries
                .keys()
                .next_back()
                .copied()
                .unwrap_or(0)
                .max(w.mark)
        })
    }

    /// The entry of `writer` at `seq`, if held. Entries in the snapshot are
    /// no longer held.
    pub fn entry(&self, writer: WorkerId, seq: u64) -> Option<&Entry> {
        self.writers.get(&writer)?.entries.get(&seq)
    }

    /// Number of entries held, including those beyond a gap, and not
    /// counting those in the snapshot.
    pub fn len(&self) -> usize {
        self.writers.values().map(|w| w.entries.len()).sum()
    }

    /// Whether no entry is held.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The snapshot, once compacted.
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// The cut, once compacted.
    pub fn cut(&self) -> Option<&Cut> {
        self.snapshot.as_ref().map(|s| &s.cut)
    }

    /// This log's digest.
    pub fn digest(&self) -> Digest {
        Digest {
            marks: self
                .writers
                .iter()
                .filter(|(_, w)| w.mark > 0)
                .map(|(&id, w)| (id, w.mark))
                .collect(),
            cut: self.cut().map(|c| c.key),
        }
    }

    /// The entries above `digest`'s marks: what the log `digest` came from
    /// lacks, or holds only beyond a gap.
    pub fn since(&self, digest: &Digest) -> Vec<Entry> {
        self.writers
            .iter()
            .flat_map(|(&id, w)| w.entries.range(digest.mark(id) + 1..).map(|(_, e)| e))
            .cloned()
            .collect()
    }

    /// The entries in `ranges` that this log holds.
    pub fn in_ranges(&self, ranges: &[Range]) -> Vec<Entry> {
        ranges
            .iter()
            .filter(|r| r.from <= r.to)
            .filter_map(|r| Some((r, self.writers.get(&r.writer)?)))
            .flat_map(|(r, w)| w.entries.range(r.from..=r.to).map(|(_, e)| e))
            .cloned()
            .collect()
    }

    /// The first gap of each writer that has entries beyond one.
    pub fn gaps(&self) -> Vec<Range> {
        self.writers
            .iter()
            .filter_map(|(&id, w)| w.gap(id))
            .collect()
    }

    /// Every writer's entries above the cut and up to its high-water mark,
    /// merged by (counter, writer, sequence). Replicas with the same digest
    /// return the same sequence.
    pub fn fold(&self) -> Vec<&Entry> {
        let mut all: Vec<&Entry> = self
            .writers
            .values()
            .flat_map(|w| w.entries.range(..=w.mark).map(|(_, e)| e))
            .collect();
        all.sort_unstable_by_key(|e| e.order());
        all
    }

    /// Folds the merged sequence into a value, as [`fold`](Self::fold)
    /// orders it.
    pub fn fold_with<A>(&self, init: A, f: impl FnMut(A, &Entry) -> A) -> A {
        self.fold().into_iter().fold(init, f)
    }

    /// The log's state: the snapshot's state (empty before the first cut),
    /// followed by every entry of [`fold`](Self::fold). Equals the fold of
    /// the whole log, as if nothing had been compacted.
    pub fn state(&self, fold: Fold) -> Vec<u8> {
        let mut state = self
            .snapshot
            .as_ref()
            .map(|s| s.state.clone())
            .unwrap_or_default();
        for e in self.fold() {
            fold(&mut state, e);
        }
        state
    }

    /// Per writer, the largest sequence number at or below `key`: what the
    /// snapshot of a cut at `key` would hold.
    fn marks_at(&self, key: Key) -> BTreeMap<WorkerId, u64> {
        self.writers
            .iter()
            .map(|(&id, w)| {
                let below = w
                    .entries
                    .range(..=w.mark)
                    .take_while(|(_, e)| e.order() <= key)
                    .last()
                    .map_or(0, |(&s, _)| s);
                (id, below.max(self.cut().map_or(0, |c| c.mark(id))))
            })
            .filter(|&(_, m)| m > 0)
            .collect()
    }

    /// Compacts every entry at or below `key` into the snapshot. `marks`
    /// must be what the cut holds, per writer; `expect`, if given, the hash
    /// the new snapshot must have. Changes nothing on an error.
    fn compact(
        &mut self,
        token: Stamp,
        key: Key,
        marks: BTreeMap<WorkerId, u64>,
        expect: Option<&[u8; 32]>,
        fold: Fold,
    ) -> Result<Cut, Error> {
        if let Some(old) = self.cut()
            && (key <= old.key || old.marks.iter().any(|(&w, &m)| m > marks_of(&marks, w)))
        {
            return Err(Error::CutMismatch);
        }
        for (&writer, &cut) in &marks {
            let mark = self.mark(writer);
            if mark < cut {
                return Err(Error::BehindCut { writer, mark, cut });
            }
        }
        let mut below = Vec::new();
        for (&id, w) in &self.writers {
            let m = marks_of(&marks, id);
            if !w.agrees(m, key) {
                return Err(Error::CutMismatch);
            }
            below.extend(w.entries.range(..=m).map(|(_, e)| e));
        }
        below.sort_unstable_by_key(|e| e.order());
        let mut state = self
            .snapshot
            .as_ref()
            .map(|s| s.state.clone())
            .unwrap_or_default();
        for e in below {
            fold(&mut state, e);
        }
        let hash = *blake3::hash(&state).as_bytes();
        if expect.is_some_and(|h| *h != hash) {
            return Err(Error::SnapshotMismatch);
        }
        for (&id, &m) in &marks {
            if let Some(w) = self.writers.get_mut(&id) {
                w.entries = w.entries.split_off(&(m + 1));
            }
        }
        let cut = Cut {
            token,
            key,
            marks,
            hash,
        };
        self.snapshot = Some(Snapshot {
            cut: cut.clone(),
            state,
        });
        Ok(cut)
    }

    /// Replaces everything at or below the snapshot's cut with the
    /// snapshot. Returns whether it changed the log: a snapshot whose cut is
    /// not newer than the log's changes nothing. Changes nothing on an
    /// error.
    pub fn install(&mut self, snapshot: Snapshot) -> Result<bool, Error> {
        if !snapshot.is_valid() {
            return Err(Error::SnapshotMismatch);
        }
        let new = &snapshot.cut;
        if let Some(old) = self.cut() {
            if new.key <= old.key {
                return Ok(false);
            }
            if old.marks.iter().any(|(&w, &m)| m > new.mark(w)) {
                return Err(Error::CutMismatch);
            }
        }
        // Held entries above the new marks must lie above the new key.
        let late = self.writers.iter().any(|(&id, w)| {
            w.entries
                .range(new.mark(id) + 1..)
                .next()
                .is_some_and(|(_, e)| e.order() <= new.key)
        });
        if late {
            return Err(Error::CutMismatch);
        }
        for (&id, &m) in &new.marks {
            let w = self.writers.entry(id).or_default();
            w.entries = w.entries.split_off(&(m + 1));
            w.mark = w.mark.max(m);
            w.advance();
        }
        self.snapshot = Some(snapshot);
        Ok(true)
    }
}

fn marks_of(marks: &BTreeMap<WorkerId, u64>, writer: WorkerId) -> u64 {
    marks.get(&writer).copied().unwrap_or(0)
}

/// Chooses a compaction cut on the hold's holder: collects an [`Ack`] from
/// every replica of the set, under the holder's epoch, and picks the
/// largest cut that no entry can still join.
///
/// Any ack a replica ever sent stays a valid bound (marks only grow, and a
/// floor is a promise for good), so acks need not be fresh; a newer ack
/// from the same replica replaces an older one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compactor {
    replicas: BTreeSet<WorkerId>,
    token: Stamp,
    acks: BTreeMap<WorkerId, Ack>,
}

impl Compactor {
    /// A compactor over the replica set `replicas`, for the holder of the
    /// hold under epoch `token`. The holder must be one of the replicas.
    pub fn new(replicas: impl IntoIterator<Item = WorkerId>, token: Stamp) -> Result<Self, Error> {
        let replicas: BTreeSet<_> = replicas.into_iter().collect();
        if replicas.is_empty() {
            return Err(Error::NoReplicas);
        }
        Ok(Self {
            replicas,
            token,
            acks: BTreeMap::new(),
        })
    }

    /// The holder's epoch.
    pub fn token(&self) -> Stamp {
        self.token
    }

    /// The query to send to every replica, the holder's own included.
    pub fn query(&self) -> LogMessage {
        LogMessage::Query(self.token)
    }

    /// The replicas that have not acked yet: resend the query to them.
    pub fn missing(&self) -> Vec<WorkerId> {
        self.replicas
            .iter()
            .filter(|r| !self.acks.contains_key(r))
            .copied()
            .collect()
    }

    /// Takes in an ack. Acks from outside the set, or under another token,
    /// are ignored.
    pub fn handle(&mut self, from: WorkerId, ack: Ack) {
        if self.replicas.contains(&from) && ack.token == self.token {
            self.acks.insert(from, ack);
        }
    }

    /// The largest safe cut for `log`, the holder's own log, if it is newer
    /// than `log`'s cut. Needs an ack from every replica.
    ///
    /// Per writer `w`, let `A` be the smallest of the acked marks: every
    /// replica holds `w`'s entries `1..=A`. If `w` is a replica that had
    /// appended nothing above `A` when it acked, its later entries all have
    /// counters above its floor, which bounds the cut. Otherwise its entries
    /// above `A` have counters above that of entry `A`, which bounds the
    /// cut.
    /// The cut is the smallest bound.
    pub fn choose(&self, log: &Log) -> Option<Key> {
        if !self.missing().is_empty() {
            return None;
        }
        let writers: BTreeSet<WorkerId> = self
            .acks
            .values()
            .flat_map(|a| a.digest.marks.keys().copied())
            .chain(self.replicas.iter().copied())
            .chain(log.writers.keys().copied())
            .collect();
        let mut key = ceiling(u64::MAX);
        for w in writers {
            let all = self
                .acks
                .values()
                .map(|a| a.digest.mark(w))
                .min()
                .unwrap_or(0);
            if log.mark(w) < all {
                return None;
            }
            let bound = match self.acks.get(&w) {
                Some(own) if own.appended <= all => ceiling(own.floor),
                _ => ceiling(log.entry(w, all)?.counter),
            };
            key = key.min(bound);
        }
        match log.cut() {
            Some(c) if key <= c.key => None,
            _ => Some(key),
        }
    }
}

/// One worker's replica of a log: a [`Log`] plus the worker's clock and the
/// [`Fold`] that makes snapshots. The worker appends only to its own log. A
/// plain state machine: appends and incoming messages return the messages
/// to send; which peers to send them to is the caller's choice.
#[derive(Clone, Debug)]
pub struct LogReplica {
    id: WorkerId,
    clock: Clock,
    log: Log,
    fold: Fold,
    /// The newest compaction token seen.
    newest: Stamp,
}

impl LogReplica {
    /// An empty replica on worker `id`, making snapshots with `fold`.
    pub fn new(id: WorkerId, fold: Fold) -> Self {
        Self {
            id,
            clock: Clock::new(),
            log: Log::new(),
            fold,
            newest: Stamp::default(),
        }
    }

    /// The worker this replica belongs to.
    pub fn id(&self) -> WorkerId {
        self.id
    }

    /// The replicated state.
    pub fn log(&self) -> &Log {
        &self.log
    }

    /// The log's state: the snapshot followed by the entries above the cut,
    /// folded with this replica's [`Fold`].
    pub fn state(&self) -> Vec<u8> {
        self.log.state(self.fold)
    }

    /// Appends `payload` to this worker's own log, with a counter above
    /// every counter the replica issued or merged.
    /// Returns the delta to send to the other replicas. Never waits for
    /// anyone. Refuses with [`Error::BelowCut`] an entry that would land at
    /// or below the cut; the clock takes in every cut it learns, so that
    /// does not happen to a replica whose clock survived with its log.
    pub fn append(&mut self, payload: Vec<u8>) -> Result<LogMessage, Error> {
        let entry = Entry {
            writer: self.id,
            seq: self.log.last(self.id) + 1,
            counter: self.clock.tick(),
            payload,
        };
        if !self.log.insert(&entry) {
            return Err(Error::BelowCut);
        }
        Ok(LogMessage::Delta(vec![entry]))
    }

    /// Starts anti-entropy with one peer: send this to it.
    pub fn sync(&self) -> LogMessage {
        LogMessage::Digest(self.log.digest())
    }

    /// This replica's ack for a compaction under `token`.
    pub fn ack(&self, token: Stamp) -> Ack {
        Ack {
            token,
            digest: self.log.digest(),
            appended: self.log.last(self.id),
            floor: self.clock.last(),
        }
    }

    /// On the holder of the hold: compacts this replica's log at the cut
    /// `compactor` chooses, if any. Returns the [`Cut`] message to send to
    /// the other replicas. The caller must still have the hold under the
    /// compactor's token. Refuses a token older than one this replica has
    /// seen.
    pub fn compact(&mut self, compactor: &Compactor) -> Result<Option<LogMessage>, Error> {
        let token = compactor.token();
        if token < self.newest {
            return Err(Error::Stale {
                got: token,
                current: self.newest,
            });
        }
        let Some(key) = compactor.choose(&self.log) else {
            return Ok(None);
        };
        let marks = self.log.marks_at(key);
        if marks == self.log.cut().map(|c| c.marks.clone()).unwrap_or_default() {
            return Ok(None);
        }
        let cut = self.log.compact(token, key, marks, None, self.fold)?;
        self.newest = token;
        self.clock.observe(key.0);
        Ok(Some(LogMessage::Cut(cut)))
    }

    /// Merges entries from elsewhere, and takes their counters into the
    /// clock. Returns the entries that strictly changed the log (see
    /// [`Log::merge`]): what is worth passing on.
    pub fn merge(&mut self, entries: &[Entry]) -> Vec<Entry> {
        for e in entries.iter().filter(|e| e.seq != 0) {
            self.clock.observe(e.counter);
        }
        self.log.merge(entries)
    }

    /// Applies a cut chosen elsewhere: compacts locally if this replica
    /// holds everything the snapshot needs and gets the same hash.
    fn apply(&mut self, cut: &Cut) -> Result<(), Error> {
        if self.log.cut().is_some_and(|c| cut.key <= c.key) {
            return Ok(());
        }
        self.log.compact(
            cut.token,
            cut.key,
            cut.marks.clone(),
            Some(&cut.hash),
            self.fold,
        )?;
        self.clock.observe(cut.key.0);
        Ok(())
    }

    /// The snapshot and the entries after it, for a peer behind the cut.
    fn install_for(&self, digest: &Digest) -> Option<LogMessage> {
        let snapshot = self.log.snapshot()?.clone();
        Some(LogMessage::Install {
            snapshot,
            entries: self.log.since(digest),
        })
    }

    /// Whether `digest` is behind this replica's cut.
    fn is_behind(&self, digest: &Digest) -> bool {
        self.log.cut().is_some_and(|c| c.is_ahead_of(digest))
    }

    /// Handles a message from a peer. Returns the reply to send back to that
    /// peer, if any. An [`Ack`](LogMessage::Ack) is for the holder's
    /// [`Compactor`], not for the replica, and is ignored here.
    pub fn handle(&mut self, msg: LogMessage) -> Option<LogMessage> {
        match msg {
            LogMessage::Delta(entries) => {
                self.merge(&entries);
                let gaps: Vec<Range> = self
                    .log
                    .gaps()
                    .into_iter()
                    .filter(|g| entries.iter().any(|e| e.writer == g.writer))
                    .collect();
                (!gaps.is_empty()).then_some(LogMessage::Pull(gaps))
            }
            LogMessage::Pull(ranges) => {
                let entries = self.log.in_ranges(&ranges);
                (!entries.is_empty()).then_some(LogMessage::Delta(entries))
            }
            LogMessage::Digest(digest) => {
                if self.is_behind(&digest) {
                    return self.install_for(&digest);
                }
                let mine = self.log.digest();
                let entries = self.log.since(&digest);
                let cut = self
                    .log
                    .cut()
                    .filter(|c| digest.cut.is_none_or(|k| k < c.key))
                    .cloned();
                (mine != digest || !entries.is_empty()).then_some(LogMessage::Repair {
                    entries,
                    digest: mine,
                    cut,
                })
            }
            LogMessage::Repair {
                entries,
                digest,
                cut,
            } => {
                self.merge(&entries);
                if let Some(cut) = cut
                    && self.apply(&cut).is_err()
                {
                    return Some(LogMessage::Fetch(self.log.digest()));
                }
                if self.is_behind(&digest) {
                    return self.install_for(&digest);
                }
                let back = self.log.since(&digest);
                (!back.is_empty()).then_some(LogMessage::Delta(back))
            }
            LogMessage::Query(token) => {
                if token < self.newest {
                    return None;
                }
                self.newest = token;
                Some(LogMessage::Ack(self.ack(token)))
            }
            LogMessage::Ack(_) => None,
            LogMessage::Cut(cut) => {
                if cut.token < self.newest {
                    return None;
                }
                self.newest = cut.token;
                self.apply(&cut)
                    .is_err()
                    .then(|| LogMessage::Fetch(self.log.digest()))
            }
            LogMessage::Fetch(digest) => self.install_for(&digest).or_else(|| {
                let entries = self.log.since(&digest);
                (!entries.is_empty()).then_some(LogMessage::Delta(entries))
            }),
            LogMessage::Install { snapshot, entries } => {
                let counter = snapshot.cut.key.0;
                if self.log.install(snapshot).is_ok() {
                    self.clock.observe(counter);
                }
                self.merge(&entries);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A fold that keeps every entry in order, so any change of order or
    /// content shows.
    fn concat(state: &mut Vec<u8>, e: &Entry) {
        state.extend(e.writer.to_le_bytes());
        state.extend(e.seq.to_le_bytes());
        state.extend((e.payload.len() as u64).to_le_bytes());
        state.extend(&e.payload);
    }

    /// The same, but in reverse byte order: a fold no replica agrees with.
    fn other(state: &mut Vec<u8>, e: &Entry) {
        state.extend(e.seq.to_be_bytes());
    }

    fn replica(id: WorkerId) -> LogReplica {
        LogReplica::new(id, concat)
    }

    fn token(sequence: u64) -> Stamp {
        Stamp { epoch: 1, sequence }
    }

    fn payloads(log: &Log) -> Vec<(WorkerId, u64)> {
        log.fold().iter().map(|e| (e.writer, e.seq)).collect()
    }

    fn delta(r: &mut LogReplica, payload: &[u8]) -> LogMessage {
        r.append(payload.to_vec()).expect("append")
    }

    /// Exchanges digests between every pair until nothing changes.
    fn settle(rs: &mut [LogReplica]) {
        loop {
            let before: Vec<Digest> = rs.iter().map(|r| r.log().digest()).collect();
            for i in 0..rs.len() {
                for j in (0..rs.len()).filter(|&j| j != i) {
                    let mut flight = vec![(j, i, rs[i].sync())];
                    while let Some((to, from, msg)) = flight.pop() {
                        if let Some(reply) = rs[to].handle(msg) {
                            flight.push((from, to, reply));
                        }
                    }
                }
            }
            if rs.iter().map(|r| r.log().digest()).collect::<Vec<_>>() == before {
                break;
            }
        }
    }

    /// Runs one compaction with `rs[holder]` as the holder, every message
    /// delivered. Returns the cut message, if any.
    fn compact(rs: &mut [LogReplica], holder: usize, t: Stamp) -> Option<LogMessage> {
        let ids: Vec<WorkerId> = rs.iter().map(|r| r.id()).collect();
        let mut c = Compactor::new(ids.clone(), t).unwrap();
        for (i, r) in rs.iter_mut().enumerate() {
            if let Some(LogMessage::Ack(a)) = r.handle(c.query()) {
                c.handle(ids[i], a);
            }
        }
        assert!(c.missing().is_empty());
        let cut = rs[holder].compact(&c).unwrap()?;
        for i in (0..rs.len()).filter(|&i| i != holder) {
            let mut flight = vec![(i, holder, cut.clone())];
            while let Some((to, from, msg)) = flight.pop() {
                if let Some(reply) = rs[to].handle(msg) {
                    flight.push((from, to, reply));
                }
            }
        }
        Some(cut)
    }

    #[test]
    fn writers_append_to_their_own_logs() {
        let mut a = replica(1);
        let mut b = replica(2);
        let LogMessage::Delta(da) = delta(&mut a, b"a1") else {
            panic!()
        };
        let LogMessage::Delta(db) = delta(&mut b, b"b1") else {
            panic!()
        };
        assert_eq!((da[0].writer, da[0].seq), (1, 1));
        assert_eq!((db[0].writer, db[0].seq), (2, 1));
        delta(&mut a, b"a2");
        assert_eq!(a.log().mark(1), 2);
        assert_eq!(a.log().mark(2), 0);
    }

    #[test]
    fn fold_orders_by_counter_writer_and_sequence() {
        let mut a = replica(1);
        let mut b = replica(2);
        let d1 = delta(&mut a, b"x");
        let d2 = delta(&mut b, b"y");
        let d3 = delta(&mut b, b"z");
        for d in [d2.clone(), d3.clone()] {
            assert_eq!(a.handle(d), None);
        }
        assert_eq!(b.handle(d1), None);
        assert_eq!(payloads(a.log()), vec![(1, 1), (2, 1), (2, 2)]);
        assert_eq!(a.log().fold(), b.log().fold());
    }

    #[test]
    fn an_append_after_reading_sorts_after_what_was_read() {
        let mut a = replica(1);
        let mut b = replica(2);
        for _ in 0..9 {
            delta(&mut a, b"earlier");
        }
        let d = delta(&mut a, b"first");
        b.handle(d);
        // b has appended nothing, but it has seen a's entry. Its first
        // entry sorts after it, though a's earlier entries never came.
        let LogMessage::Delta(reply) = delta(&mut b, b"reply") else {
            panic!()
        };
        assert_eq!(reply[0].counter, 11);
        assert_eq!(b.log().len(), 2);
    }

    #[test]
    fn a_gap_is_pulled_and_hides_later_entries() {
        let mut a = replica(1);
        let mut b = replica(2);
        let first = delta(&mut a, b"1");
        let second = delta(&mut a, b"2");
        drop(first); // lost
        let pull = b.handle(second).expect("a pull for the gap");
        assert_eq!(
            pull,
            LogMessage::Pull(vec![Range {
                writer: 1,
                from: 1,
                to: 1
            }])
        );
        assert!(b.log().fold().is_empty(), "entry 2 waits for entry 1");
        assert_eq!(b.log().len(), 1);
        let delta = a.handle(pull).expect("the missing entry");
        assert_eq!(b.handle(delta), None);
        assert_eq!(payloads(b.log()), vec![(1, 1), (1, 2)]);
    }

    #[test]
    fn anti_entropy_exchanges_both_ways() {
        let mut a = replica(1);
        let mut b = replica(2);
        delta(&mut a, b"a");
        delta(&mut b, b"b");
        let repair = b.handle(a.sync()).expect("b has what a lacks");
        let back = a.handle(repair).expect("a has what b lacks");
        assert_eq!(b.handle(back), None);
        assert_eq!(a.log().fold(), b.log().fold());
        assert_eq!(a.log().digest(), b.log().digest());
        assert_eq!(b.handle(a.sync()), None, "nothing left to exchange");
    }

    #[test]
    fn duplicates_change_nothing() {
        let mut a = replica(1);
        let mut b = replica(2);
        let d = delta(&mut a, b"once");
        b.handle(d.clone());
        let before = b.log().clone();
        b.handle(d);
        assert_eq!(b.log(), &before);
        let mut log = Log::new();
        let zero = Entry {
            writer: 1,
            seq: 0,
            counter: 0,
            payload: vec![],
        };
        assert!(!log.insert(&zero), "sequence 0 is not valid");
    }

    #[test]
    fn compaction_keeps_the_state_and_frees_entries() {
        let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
        for i in [0, 1, 2, 0, 1] {
            delta(&mut rs[i], b"x");
        }
        settle(&mut rs);
        let before = rs[0].state();
        assert_eq!(rs[0].log().len(), 5);
        let Some(LogMessage::Cut(cut)) = compact(&mut rs, 1, token(1)) else {
            panic!("a cut")
        };
        assert_eq!(cut.token, token(1));
        assert_eq!(cut.marks, BTreeMap::from([(1, 2), (2, 2), (3, 1)]));
        for r in &rs {
            assert_eq!(r.log().cut(), Some(&cut));
            assert!(r.log().is_empty(), "everything is in the snapshot");
            assert_eq!(r.state(), before);
            assert_eq!(r.log().digest().mark(1), 2, "marks count the snapshot");
        }
        // Appends go on above the cut, and anything at or below it is
        // refused.
        let d = delta(&mut rs[2], b"after");
        let LogMessage::Delta(ref e) = d else {
            panic!()
        };
        assert_eq!(e[0].seq, 2);
        assert!(e[0].order() > cut.key);
        let mut late = e[0].clone();
        late.seq = 3;
        late.counter = cut.key.0;
        assert!(!rs[0].log.insert(&late), "below the cut");
        rs[0].handle(d);
        assert_eq!(rs[0].log().len(), 1);
        // Nothing new acknowledged: nothing to cut.
        assert_eq!(compact(&mut rs, 1, token(2)), None);
    }

    #[test]
    fn an_entry_not_everywhere_holds_the_cut_back() {
        let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
        let d1 = delta(&mut rs[0], b"a");
        rs[1].handle(d1.clone());
        rs[2].handle(d1);
        // Writer 3's entry reaches nobody.
        let lost = delta(&mut rs[2], b"early");
        let d2 = delta(&mut rs[1], b"b");
        rs[0].handle(d2.clone());
        rs[2].handle(d2);
        assert_eq!(compact(&mut rs, 0, token(1)), None, "writer 3 blocks it");
        rs[0].handle(lost.clone());
        // Everyone except replica 2 has it: still blocked.
        assert_eq!(compact(&mut rs, 0, token(2)), None);
        rs[1].handle(lost);
        let Some(LogMessage::Cut(cut)) = compact(&mut rs, 0, token(3)) else {
            panic!("a cut")
        };
        assert_eq!(cut.marks, BTreeMap::from([(1, 1), (2, 1), (3, 1)]));
    }

    #[test]
    fn the_cut_stays_below_entries_not_everywhere() {
        let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
        for i in 0..3 {
            delta(&mut rs[i], b"x");
            settle(&mut rs);
        }
        // Writer 1 appends twice more; only its own replica has them.
        delta(&mut rs[0], b"y");
        delta(&mut rs[0], b"z");
        let Some(LogMessage::Cut(cut)) = compact(&mut rs, 0, token(1)) else {
            panic!("a cut")
        };
        assert_eq!(cut.key.0, 1, "bounded by writer 1's entry 1");
        assert_eq!(cut.marks, BTreeMap::from([(1, 1)]));
        settle(&mut rs);
        let full = rs[0].state();
        for r in &rs {
            assert_eq!(r.state(), full);
        }
    }

    #[test]
    fn a_writer_that_appended_nothing_appends_above_the_cut() {
        let mut rs: Vec<LogReplica> = (1..=2).map(replica).collect();
        for _ in 0..50 {
            delta(&mut rs[0], b"x");
        }
        settle(&mut rs);
        compact(&mut rs, 0, token(1)).expect("a cut");
        let key = rs[1].log().cut().unwrap().key;
        let LogMessage::Delta(e) = delta(&mut rs[1], b"y") else {
            panic!()
        };
        assert!(e[0].order() > key);
    }

    #[test]
    fn a_replica_behind_the_cut_installs_the_snapshot() {
        let mut rs: Vec<LogReplica> = (1..=3).map(replica).collect();
        for i in 0..9 {
            delta(&mut rs[i % 3], &[i as u8]);
        }
        settle(&mut rs);
        compact(&mut rs, 2, token(1)).expect("a cut");
        delta(&mut rs[0], b"after");
        // A new replica outside the set, holding nothing.
        let mut fresh = replica(9);
        let Some(LogMessage::Install { snapshot, entries }) = rs[0].handle(fresh.sync()) else {
            panic!("an install")
        };
        assert_eq!(entries.len(), 1, "the entry after the cut");
        fresh.handle(LogMessage::Install { snapshot, entries });
        assert_eq!(fresh.state(), rs[0].state());
        assert_eq!(fresh.log().digest(), rs[0].log().digest());
        // A pull below the cut cannot be served from entries.
        assert_eq!(
            rs[0].handle(LogMessage::Pull(vec![Range {
                writer: 1,
                from: 1,
                to: 2
            }])),
            None
        );
    }

    #[test]
    fn a_corrupt_snapshot_is_refused() {
        let mut rs: Vec<LogReplica> = (1..=2).map(replica).collect();
        delta(&mut rs[0], b"x");
        settle(&mut rs);
        compact(&mut rs, 0, token(1)).expect("a cut");
        let mut snapshot = rs[0].log().snapshot().unwrap().clone();
        snapshot.state.push(0);
        let mut fresh = Log::new();
        assert_eq!(fresh.install(snapshot), Err(Error::SnapshotMismatch));
        assert_eq!(fresh, Log::new());
    }

    #[test]
    fn a_replica_whose_fold_disagrees_takes_the_snapshot() {
        let mut rs = vec![replica(1), LogReplica::new(2, other)];
        delta(&mut rs[0], b"x");
        delta(&mut rs[1], b"y");
        settle(&mut rs);
        let ids = [1, 2];
        let mut c = Compactor::new(ids, token(1)).unwrap();
        for (i, r) in rs.iter_mut().enumerate() {
            let Some(LogMessage::Ack(a)) = r.handle(c.query()) else {
                panic!()
            };
            c.handle(ids[i], a);
        }
        let cut = rs[0].compact(&c).unwrap().expect("a cut");
        let fetch = rs[1].handle(cut).expect("cannot compact: fetches");
        assert!(matches!(fetch, LogMessage::Fetch(_)));
        let install = rs[0].handle(fetch).expect("install");
        assert_eq!(rs[1].handle(install), None);
        assert_eq!(rs[1].log().snapshot(), rs[0].log().snapshot());
    }

    #[test]
    fn an_older_token_is_fenced() {
        let mut rs: Vec<LogReplica> = (1..=2).map(replica).collect();
        delta(&mut rs[0], b"x");
        settle(&mut rs);
        // Replica 2 has answered a newer holder.
        assert!(rs[1].handle(LogMessage::Query(token(5))).is_some());
        assert_eq!(rs[1].handle(LogMessage::Query(token(4))), None);
        let mut old = Compactor::new([1, 2], token(4)).unwrap();
        old.handle(1, rs[0].ack(token(4)));
        old.handle(2, rs[1].ack(token(4)));
        old.handle(3, rs[1].ack(token(4))); // not a replica: ignored
        let cut = rs[0]
            .compact(&old)
            .unwrap()
            .expect("replica 1 saw no newer token");
        assert_eq!(rs[1].handle(cut), None);
        assert_eq!(rs[1].log().cut(), None, "fenced");
        assert_eq!(
            rs[1].compact(&old),
            Err(Error::Stale {
                got: token(4),
                current: token(5)
            })
        );
        // A compactor needs every replica's ack.
        let mut partial = Compactor::new([1, 2], token(6)).unwrap();
        partial.handle(1, rs[0].ack(token(6)));
        assert_eq!(partial.missing(), vec![2]);
        assert_eq!(partial.choose(rs[0].log()), None);
        assert_eq!(Compactor::new([], token(1)), Err(Error::NoReplicas));
    }

    #[derive(Clone, Debug)]
    enum Step {
        Append { writer: usize },
        Deliver { pick: usize, duplicate: bool },
        Drop { pick: usize },
        Sync { from: usize, to: usize },
        Query { holder: usize },
        Compact { holder: usize },
        Round { holder: usize },
    }

    fn step(replicas: usize) -> impl Strategy<Value = Step> {
        prop_oneof![
            3 => (0..replicas).prop_map(|writer| Step::Append { writer }),
            12 => (any::<usize>(), any::<bool>())
                .prop_map(|(pick, duplicate)| Step::Deliver { pick, duplicate }),
            1 => any::<usize>().prop_map(|pick| Step::Drop { pick }),
            1 => (0..replicas + 1, 0..replicas + 1).prop_map(|(from, to)| Step::Sync { from, to }),
            1 => (0..replicas).prop_map(|holder| Step::Query { holder }),
            3 => (0..replicas).prop_map(|holder| Step::Compact { holder }),
            1 => (0..replicas).prop_map(|holder| Step::Round { holder }),
        ]
    }

    /// The full log, never compacted: every entry ever appended.
    #[derive(Default)]
    struct Oracle {
        entries: BTreeMap<(WorkerId, u64), Entry>,
    }

    impl Oracle {
        /// The fold of the entries `1..=mark` of every writer, as the
        /// uncompacted log with `digest`'s marks folds them.
        fn state(&self, digest: &Digest) -> Vec<u8> {
            let mut held: Vec<&Entry> = self
                .entries
                .values()
                .filter(|e| e.seq <= digest.mark(e.writer))
                .collect();
            held.sort_unstable_by_key(|e| e.order());
            let mut state = Vec::new();
            for e in held {
                concat(&mut state, e);
            }
            state
        }
    }

    struct Run {
        rs: Vec<LogReplica>,
        appended: usize,
        cuts: usize,
    }

    /// Runs random appends, deliveries (in any order, lost or duplicated)
    /// and compactions by changing holders, then reliable anti-entropy
    /// between every pair. Replica `n` is outside the set: it never appends
    /// and is never asked; it only syncs, so it falls behind the cut. After
    /// every step, every replica's state must equal the fold of the full,
    /// uncompacted log up to its marks.
    fn run(n: usize, steps: &[Step]) -> Run {
        let mut rs: Vec<LogReplica> = (0..=n).map(|i| replica(i as u64 + 1)).collect();
        let set: Vec<WorkerId> = (1..=n as u64).collect();
        let mut compactors: BTreeMap<usize, Compactor> = BTreeMap::new();
        let mut oracle = Oracle::default();
        let mut tokens = 0;
        let mut cuts = 0;
        // In flight: (to, from, message).
        let mut net: Vec<(usize, usize, LogMessage)> = Vec::new();
        let mut appended = 0;
        for s in steps {
            match *s {
                Step::Append { writer } => {
                    appended += 1;
                    let d = rs[writer].append(vec![appended as u8]).unwrap();
                    let LogMessage::Delta(ref e) = d else {
                        unreachable!()
                    };
                    oracle.entries.insert((e[0].writer, e[0].seq), e[0].clone());
                    for to in (0..n).filter(|&t| t != writer) {
                        net.push((to, writer, d.clone()));
                    }
                }
                Step::Deliver { pick, duplicate } if !net.is_empty() => {
                    let i = pick % net.len();
                    let (to, from, msg) = if duplicate {
                        net[i].clone()
                    } else {
                        net.swap_remove(i)
                    };
                    if let LogMessage::Ack(a) = msg {
                        if let Some(c) = compactors.get_mut(&to) {
                            c.handle(from as u64 + 1, a);
                        }
                    } else if let Some(reply) = rs[to].handle(msg) {
                        net.push((from, to, reply));
                    }
                }
                Step::Drop { pick } if !net.is_empty() => {
                    net.swap_remove(pick % net.len());
                }
                Step::Sync { from, to } if from != to => {
                    net.push((to, from, rs[from].sync()));
                }
                Step::Query { holder } => {
                    tokens += 1;
                    let c = Compactor::new(set.clone(), token(tokens)).unwrap();
                    for to in 0..n {
                        net.push((to, holder, c.query()));
                    }
                    compactors.insert(holder, c);
                }
                Step::Compact { holder } => {
                    let Some(c) = compactors.get(&holder) else {
                        continue;
                    };
                    // Not every replica has answered: ask them again.
                    let missing = c.missing();
                    if !missing.is_empty() {
                        for to in missing {
                            net.push((to as usize - 1, holder, c.query()));
                        }
                        continue;
                    }
                    match rs[holder].compact(c) {
                        Ok(Some(cut)) => {
                            cuts += 1;
                            for to in (0..n).filter(|&t| t != holder) {
                                net.push((to, holder, cut.clone()));
                            }
                        }
                        Ok(None) | Err(Error::Stale { .. }) => {}
                        Err(e) => panic!("the holder could not compact: {e}"),
                    }
                }
                Step::Round { holder } => {
                    // A round whose queries and acks all get through at
                    // once; the cut goes out over the lossy network.
                    tokens += 1;
                    let mut c = Compactor::new(set.clone(), token(tokens)).unwrap();
                    for (i, r) in rs[..n].iter_mut().enumerate() {
                        if let Some(LogMessage::Ack(a)) = r.handle(c.query()) {
                            c.handle(i as u64 + 1, a);
                        }
                    }
                    match rs[holder].compact(&c) {
                        Ok(Some(cut)) => {
                            cuts += 1;
                            for to in (0..n).filter(|&t| t != holder) {
                                net.push((to, holder, cut.clone()));
                            }
                        }
                        Ok(None) | Err(Error::Stale { .. }) => {}
                        Err(e) => panic!("the holder could not compact: {e}"),
                    }
                }
                _ => {}
            }
            for r in &rs {
                assert_eq!(r.state(), oracle.state(&r.log().digest()));
            }
        }
        // Replicas with the same digest fold the same, even mid-way.
        for a in &rs {
            for b in &rs {
                if a.log().digest() == b.log().digest() {
                    assert_eq!(a.log().fold(), b.log().fold());
                }
            }
        }
        settle(&mut rs);
        let full = oracle.state(&rs[0].log().digest());
        for r in &rs {
            assert_eq!(r.state(), full);
        }
        Run { rs, appended, cuts }
    }

    proptest! {
        #[test]
        fn replicas_converge_to_one_fold(
            n in 2usize..5,
            steps in prop::collection::vec(step(4), 0..200),
        ) {
            let steps: Vec<Step> = steps
                .into_iter()
                .map(|s| match s {
                    Step::Append { writer } => Step::Append { writer: writer % n },
                    Step::Sync { from, to } => Step::Sync { from: from % (n + 1), to: to % (n + 1) },
                    Step::Query { holder } => Step::Query { holder: holder % n },
                    Step::Compact { holder } => Step::Compact { holder: holder % n },
                    Step::Round { holder } => Step::Round { holder: holder % n },
                    s => s,
                })
                .collect();
            let Run { rs, appended, .. } = run(n, &steps);
            // Every entry is in every replica, held or in the snapshot.
            for r in &rs {
                let total: u64 = r.log().digest().marks().map(|(_, m)| m).sum();
                prop_assert_eq!(total, appended as u64);
            }
            let first = rs[0].log().fold();
            for r in &rs[1..] {
                prop_assert_eq!(r.log().fold(), first.clone());
            }
            // The fold is sorted, above the cut, and keeps each writer's
            // own order.
            prop_assert!(first.windows(2).all(|w| w[0].order() < w[1].order()));
            let cut = rs[0].log().cut();
            prop_assert!(first.iter().all(|e| cut.is_none_or(|c| e.order() > c.key)));
            let mut next = BTreeMap::new();
            for e in &first {
                let seq = next.entry(e.writer).or_insert(cut.map_or(0, |c| c.mark(e.writer)) + 1);
                prop_assert_eq!(e.seq, *seq);
                *seq += 1;
            }
        }
    }

    /// The property test above must actually compact: with a fixed mix of
    /// steps, cuts happen and entries are dropped.
    #[test]
    fn the_simulation_compacts() {
        let mut steps = Vec::new();
        for round in 0..20u64 {
            for w in 0..3 {
                steps.push(Step::Append { writer: w });
            }
            for pick in 0..12 {
                steps.push(Step::Deliver {
                    pick,
                    duplicate: false,
                });
            }
            steps.push(Step::Query {
                holder: round as usize % 3,
            });
            for pick in 0..6 {
                steps.push(Step::Deliver {
                    pick,
                    duplicate: false,
                });
            }
            steps.push(Step::Compact {
                holder: round as usize % 3,
            });
            steps.push(Step::Sync { from: 0, to: 3 });
        }
        let run = run(3, &steps);
        assert!(run.cuts > 0, "no cut was made");
        assert!(run.rs[0].log().len() < run.appended);
    }
}
