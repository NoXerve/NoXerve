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

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use crate::{Error, Stamp};

mod compactor;
mod messages;
mod replica;

pub use compactor::Compactor;
pub use messages::{Ack, Cut, Digest, Entry, Fold, Key, LogMessage, Range, Snapshot};
pub use replica::LogReplica;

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

#[cfg(test)]
mod tests;
