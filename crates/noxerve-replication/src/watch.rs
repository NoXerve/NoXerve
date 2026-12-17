//! Watches: read-only replicas of a projection of declared state, fed by
//! optimal deltas.
//!
//! A watcher holds a cursor and asks any replica of the state to serve it.
//! The replica answers with what the watcher lacks above its cursor, then
//! passes on every change that strictly inflates its own state. Delivery is
//! at least once: batches may be lost, repeated or reordered, and the
//! watcher applies them idempotently, reporting only what changed its own
//! view. Any replica can serve a cursor, because a cursor names writes,
//! never a replica's local offsets, so a watcher whose replica is gone
//! resumes from another one without loss.
//!
//! * `map` ([`MapWatch`]): the projection is the entries under a key
//!   prefix. The cursor is the watcher's own copy of the projection; it
//!   resumes by digest reconciliation: it sends the digest of its copy and
//!   the replica answers with the entries of the buckets that differ
//!   ([`serve_map`]). Intermediate values of a key may be coalesced away:
//!   a watcher sees the latest value of each key at each batch, not every
//!   value it ever held. A removal is always reported as
//!   [`MapChange::Removed`], never as silence, because tombstones are kept.
//! * `log` ([`LogWatch`]): the cursor is a [`log::Digest`]: per writer, the
//!   high-water mark of what the watcher has seen. Each writer's entries
//!   are reported in sequence, never past a gap, and nothing coalesces. A
//!   cursor below the serving replica's compaction cut gets a
//!   [`LogChange::Reset`] with the snapshot, then every entry above the
//!   cut ([`serve_log`]).
//!
//! Each batch that answers a cursor is marked `synced`: once it is
//! applied, the watcher holds everything the serving replica held of the
//! projection when the batch was cut. That never means every replica's
//! writes, which no replica can know without asking every other.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use crate::log::{self, Log, Snapshot};
use crate::map::{self, Delta, Map};

/// A change a `map` watch reports.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MapChange {
    /// The key holds this value now: it was absent, removed, or held an
    /// older value.
    Put {
        /// The key.
        key: Vec<u8>,
        /// Its value.
        value: Vec<u8>,
    },
    /// The key held a value, and a removal replaced it.
    Removed {
        /// The key.
        key: Vec<u8>,
    },
}

/// What a replica sends a `map` watcher: entries, tombstones included.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapBatch {
    /// The entries.
    pub delta: Delta,
    /// Whether the batch answers the watcher's digest: once it is applied,
    /// the watcher holds everything the replica held of the projection
    /// when it was cut.
    pub synced: bool,
}

/// What `map` replica `map` sends a watcher of the keys under `prefix`
/// whose copy has `digest`: the entries of every bucket where the
/// projection differs from the watcher's copy.
pub fn serve_map(map: &Map, prefix: &[u8], digest: &map::Digest) -> MapBatch {
    MapBatch {
        delta: map.project(prefix).delta_since(digest),
        synced: true,
    }
}

/// The part of `changed`, what a merge into a replica returned, that a
/// watcher of `prefix` needs: a live batch, not marked synced.
pub fn map_live(changed: &Delta, prefix: &[u8]) -> MapBatch {
    let mut delta = Delta::default();
    for (k, c, e) in changed
        .with_premises()
        .filter(|(k, _, _)| k.starts_with(prefix))
    {
        delta.insert_with(k.to_vec(), c, e.clone());
    }
    MapBatch {
        delta,
        synced: false,
    }
}

/// A watcher of the keys of a `map` under a prefix: a read-only replica of
/// that projection. Its copy is also its cursor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapWatch {
    prefix: Vec<u8>,
    view: Map,
}

impl MapWatch {
    /// A watcher of the keys under `prefix` that has seen nothing.
    pub fn new(prefix: impl Into<Vec<u8>>) -> Self {
        Self {
            prefix: prefix.into(),
            view: Map::new(),
        }
    }

    /// A watcher that resumes with the copy `view` it kept. Entries outside
    /// the prefix are left out.
    pub fn resume(prefix: impl Into<Vec<u8>>, view: &Map) -> Self {
        let prefix = prefix.into();
        Self {
            view: view.project(&prefix),
            prefix,
        }
    }

    /// The prefix watched.
    pub fn prefix(&self) -> &[u8] {
        &self.prefix
    }

    /// The watcher's copy of the projection, tombstones included.
    pub fn view(&self) -> &Map {
        &self.view
    }

    /// The digest of the watcher's copy: what it sends to be served.
    pub fn digest(&self) -> map::Digest {
        self.view.digest()
    }

    /// Applies a batch. Returns the changes to the watcher's copy, in key
    /// order: nothing for entries it already held or that lose to what it
    /// holds, so a batch applied twice reports nothing the second time.
    /// Entries outside the prefix are ignored.
    pub fn apply(&mut self, batch: &MapBatch) -> Vec<MapChange> {
        let mine = map_live(&batch.delta, &self.prefix).delta;
        let had: BTreeMap<Vec<u8>, bool> = mine
            .entries()
            .map(|(k, _)| (k.to_vec(), self.view.get(k).is_some()))
            .collect();
        self.view
            .merge(&mine)
            .entries()
            .filter_map(|(k, e)| match &e.value {
                Some(v) => Some(MapChange::Put {
                    key: k.to_vec(),
                    value: v.clone(),
                }),
                None if had.get(k) == Some(&true) => Some(MapChange::Removed { key: k.to_vec() }),
                None => None,
            })
            .collect()
    }
}

/// A change a `log` watch reports.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogChange {
    /// An entry, after every earlier entry of its writer.
    Appended(log::Entry),
    /// The watcher's cursor was below the serving replica's compaction cut:
    /// the snapshot's state replaces everything seen so far, and every
    /// entry above the cut follows.
    Reset(Snapshot),
}

/// What a replica sends a `log` watcher.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogBatch {
    /// A snapshot that replaces what the watcher has seen, if its cursor
    /// was below the replica's cut.
    pub reset: Option<Snapshot>,
    /// Entries.
    pub entries: Vec<log::Entry>,
    /// Whether the batch answers the watcher's cursor: once it is applied,
    /// the watcher has seen everything the replica held when it was cut.
    pub synced: bool,
    /// Per writer, a sequence number up to which every replica of the set
    /// holds the writer's entries: the marks of the replica's cut, which
    /// the holder of the hold chose from every replica's ack.
    pub stable: Option<BTreeMap<WorkerId, u64>>,
}

/// What `log` replica `log` sends a watcher with cursor `cursor`: the
/// entries above it, or, for a cursor below the replica's cut, the
/// snapshot and every entry above the cut.
///
/// `None` if the cursor is below the cut and also ahead of this replica
/// for some writer: a reset from here would move the watcher's cursor
/// back, so the watcher asks another replica, or this one again once
/// anti-entropy has brought it up.
pub fn serve_log(log: &Log, cursor: &log::Digest) -> Option<LogBatch> {
    let stable = log.cut().map(|c| c.marks.clone());
    match log.snapshot() {
        Some(s) if s.cut.is_ahead_of(cursor) => {
            if cursor.marks().any(|(w, m)| m > log.mark(w)) {
                return None;
            }
            let after = log::Digest::from_parts(s.cut.marks.clone(), Some(s.cut.key));
            Some(LogBatch {
                reset: Some(s.clone()),
                entries: log.since(&after),
                synced: true,
                stable,
            })
        }
        _ => Some(LogBatch {
            reset: None,
            entries: log.since(cursor),
            synced: true,
            stable,
        }),
    }
}

/// The batch a replica passes on to its watchers after a merge returned
/// `changed`: not marked synced.
pub fn log_live(changed: &[log::Entry]) -> LogBatch {
    LogBatch {
        entries: changed.to_vec(),
        ..LogBatch::default()
    }
}

/// A watcher of a `log`: its cursor, and the entries it holds beyond a gap
/// until the gap is filled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogWatch {
    marks: BTreeMap<WorkerId, u64>,
    cut: Option<log::Key>,
    pending: BTreeMap<(WorkerId, u64), log::Entry>,
    stable: BTreeMap<WorkerId, u64>,
}

impl LogWatch {
    /// A watcher that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// A watcher that resumes from a cursor it kept.
    pub fn resume(cursor: &log::Digest) -> Self {
        Self {
            marks: cursor.marks().collect(),
            cut: cursor.cut(),
            ..Self::default()
        }
    }

    /// The cursor: per writer, the largest sequence number up to which the
    /// watcher has seen every entry, and the cut of its last reset.
    pub fn cursor(&self) -> log::Digest {
        log::Digest::from_parts(self.marks.clone(), self.cut)
    }

    /// Per writer, the sequence number up to which every replica of the set
    /// held the writer's entries, as the serving replicas reported it.
    pub fn stable(&self) -> &BTreeMap<WorkerId, u64> {
        &self.stable
    }

    /// Applies a batch. Returns the changes: a reset if the batch carries a
    /// snapshot past the watcher's cursor, then each entry once every
    /// earlier entry of its writer has been seen. Entries already seen are
    /// skipped, so a batch applied twice reports nothing the second time.
    pub fn apply(&mut self, batch: &LogBatch) -> Vec<LogChange> {
        let mut changes = Vec::new();
        if let Some(s) = &batch.reset
            && s.cut.is_ahead_of(&self.cursor())
            && self.cut.is_none_or(|k| k < s.cut.key)
        {
            self.marks = s.cut.marks.clone();
            self.cut = Some(s.cut.key);
            self.pending
                .retain(|&(w, seq), _| seq > s.cut.marks.get(&w).copied().unwrap_or(0));
            changes.push(LogChange::Reset(s.clone()));
        }
        for (&w, &m) in batch.stable.iter().flatten() {
            let s = self.stable.entry(w).or_default();
            *s = (*s).max(m);
        }
        for e in &batch.entries {
            if e.seq > self.mark(e.writer) {
                self.pending.entry((e.writer, e.seq)).or_insert(e.clone());
            }
        }
        let writers: Vec<WorkerId> = batch.entries.iter().map(|e| e.writer).collect();
        for w in writers {
            while let Some(e) = self.pending.remove(&(w, self.mark(w) + 1)) {
                self.marks.insert(w, e.seq);
                changes.push(LogChange::Appended(e));
            }
        }
        changes
    }

    fn mark(&self, writer: WorkerId) -> u64 {
        self.marks.get(&writer).copied().unwrap_or(0)
    }
}

/// What a watcher knows of a member when it keeps or picks the replica
/// that serves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    /// Not in the view: left, dead, or never there.
    Gone,
    /// In the view, and suspected.
    Suspect,
    /// In the view, with the latest heartbeat heard from it, if any.
    Alive(Option<u64>),
}

/// Limits of a [`Follow`], in counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FollowConfig {
    /// Resyncs in a row without an answer before the watcher leaves the
    /// serving replica.
    pub silent_resyncs: u32,
    /// A replica left for silence is avoided until its heartbeat advanced
    /// this much, or the view changed.
    pub shun_beats: u64,
}

impl Default for FollowConfig {
    /// Three silent resyncs, and 30 heartbeats of the replica left.
    fn default() -> Self {
        Self {
            silent_resyncs: 3,
            shun_beats: 30,
        }
    }
}

/// Which replica serves a watch: kept while it is in the view, not
/// suspected and answering, and moved to the next one otherwise. Nothing
/// here reads a clock: the watcher calls [`resync`](Self::resync) at a pace
/// of its choosing, and every wait is a count of resyncs or of the
/// replicas' own heartbeats.
#[derive(Clone, Debug, Default)]
pub struct Follow {
    config: FollowConfig,
    serving: Option<WorkerId>,
    /// Resyncs sent to the serving replica since its last answer.
    unanswered: u32,
    /// Replicas left for silence, with their heartbeat at the time.
    shunned: BTreeMap<WorkerId, Option<u64>>,
}

impl Follow {
    /// A watch not served yet.
    pub fn new(config: FollowConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// The replica that serves the watch, if any.
    pub fn serving(&self) -> Option<WorkerId> {
        self.serving
    }

    /// Whether `replica` is avoided now.
    pub fn is_shunned(&self, replica: WorkerId) -> bool {
        self.shunned.contains_key(&replica)
    }

    /// One resync: keeps the serving replica, or moves to another, and
    /// returns the one to send the cursor to. `local` is the watcher's own
    /// worker when it is in the replica set: it is always preferred, and
    /// never left for silence. `ranked` is the replica set in order of
    /// preference, then the other members. `peer` tells what the watcher
    /// knows of a member.
    pub fn resync(
        &mut self,
        local: Option<WorkerId>,
        ranked: &[WorkerId],
        peer: impl Fn(WorkerId) -> Peer,
    ) -> Option<WorkerId> {
        let beats = self.config.shun_beats;
        // A replica left for silence is asked again once it showed life.
        self.shunned.retain(|&w, at| match peer(w) {
            Peer::Gone => false,
            Peer::Suspect => true,
            Peer::Alive(now) => now.unwrap_or(0) < at.unwrap_or(0).saturating_add(beats),
        });
        if let Some(s) = self.serving {
            let silent = Some(s) != local && self.unanswered >= self.config.silent_resyncs;
            if silent && let Peer::Alive(beat) = peer(s) {
                self.shunned.insert(s, beat);
            }
            if silent || matches!(peer(s), Peer::Gone | Peer::Suspect) {
                self.serving = None;
            }
        }
        if self.serving.is_none() {
            let live = |w: &WorkerId| matches!(peer(*w), Peer::Alive(_));
            self.serving = local
                .or_else(|| {
                    ranked
                        .iter()
                        .copied()
                        .find(|w| live(w) && !self.shunned.contains_key(w))
                })
                .or_else(|| ranked.iter().copied().find(live))
                .or_else(|| ranked.first().copied());
            self.unanswered = 0;
        }
        if self.serving.is_some() {
            self.unanswered += 1;
        }
        self.serving
    }

    /// An answer from `from` arrived. Returns whether it is the serving
    /// replica.
    pub fn answered(&mut self, from: WorkerId) -> bool {
        let serving = self.serving == Some(from);
        if serving {
            self.unanswered = 0;
        }
        serving
    }

    /// The watcher could not reach `replica`: its link closed or failed to
    /// open. If it serves the watch, the next resync moves to another.
    pub fn unreachable(&mut self, replica: WorkerId) {
        if self.serving == Some(replica) {
            self.serving = None;
        }
    }

    /// The view changed: no replica is avoided any longer.
    pub fn view_changed(&mut self) {
        self.shunned.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::MapReplica;

    fn peers(gone: &[WorkerId], suspect: &[WorkerId], beat: u64) -> impl Fn(WorkerId) -> Peer {
        let (gone, suspect) = (gone.to_vec(), suspect.to_vec());
        move |w| {
            if gone.contains(&w) {
                Peer::Gone
            } else if suspect.contains(&w) {
                Peer::Suspect
            } else {
                Peer::Alive(Some(beat))
            }
        }
    }

    #[test]
    fn a_watch_stays_with_an_answering_replica() {
        let mut f = Follow::new(FollowConfig::default());
        for _ in 0..20 {
            assert_eq!(f.resync(None, &[2, 3], peers(&[], &[], 5)), Some(2));
            assert!(f.answered(2));
        }
        assert!(!f.answered(3), "not the serving replica");
    }

    #[test]
    fn a_watch_leaves_a_silent_replica_after_its_resyncs() {
        let mut f = Follow::new(FollowConfig::default());
        for _ in 0..3 {
            assert_eq!(f.resync(None, &[2, 3], peers(&[], &[], 5)), Some(2));
        }
        assert_eq!(f.resync(None, &[2, 3], peers(&[], &[], 5)), Some(3));
        assert!(f.is_shunned(2));
        // Avoided until 2 made progress of its own.
        assert!(f.answered(3));
        assert_eq!(f.resync(None, &[2, 3], peers(&[], &[], 34)), Some(3));
        assert!(f.is_shunned(2));
        assert_eq!(f.resync(None, &[2, 3], peers(&[], &[], 35)), Some(3));
        assert!(!f.is_shunned(2), "its heartbeat advanced");
        // Or until the view changed.
        let mut g = Follow::new(FollowConfig::default());
        for _ in 0..4 {
            g.resync(None, &[2, 3], peers(&[], &[], 5));
        }
        assert!(g.is_shunned(2));
        g.view_changed();
        assert!(!g.is_shunned(2));
    }

    #[test]
    fn a_watch_moves_at_once_from_a_suspected_gone_or_unreachable_replica() {
        let mut f = Follow::new(FollowConfig::default());
        assert_eq!(f.resync(None, &[2, 3, 4], peers(&[], &[], 1)), Some(2));
        assert_eq!(f.resync(None, &[2, 3, 4], peers(&[], &[2], 1)), Some(3));
        assert!(!f.is_shunned(2), "suspicion is membership's to judge");
        assert_eq!(f.resync(None, &[2, 3, 4], peers(&[3], &[2], 1)), Some(4));
        f.unreachable(4);
        assert_eq!(f.resync(None, &[2, 3, 4], peers(&[3], &[], 1)), Some(2));
    }

    #[test]
    fn a_local_replica_is_preferred_and_never_left_for_silence() {
        let mut f = Follow::new(FollowConfig::default());
        for _ in 0..10 {
            assert_eq!(f.resync(Some(1), &[2, 3], peers(&[], &[], 1)), Some(1));
        }
        // With every replica shunned or suspected, it still picks one.
        let mut g = Follow::new(FollowConfig::default());
        for _ in 0..4 {
            g.resync(None, &[2], peers(&[], &[], 1));
        }
        assert!(g.is_shunned(2));
        assert_eq!(g.resync(None, &[2], peers(&[], &[], 1)), Some(2));
    }

    #[test]
    fn a_map_watch_reports_puts_overwrites_and_removals_once() {
        let mut r = MapReplica::new(1, 1);
        r.put(b"room/1".to_vec(), b"a".to_vec());
        r.put(b"other".to_vec(), b"x".to_vec());
        let mut w = MapWatch::new(b"room/".to_vec());
        let first = serve_map(r.map(), w.prefix(), &w.digest());
        assert!(first.synced);
        assert_eq!(
            w.apply(&first),
            vec![MapChange::Put {
                key: b"room/1".to_vec(),
                value: b"a".to_vec()
            }]
        );
        assert_eq!(w.apply(&first), vec![], "a repeated batch reports nothing");

        let map::MapMessage::Delta(put) = r.put(b"room/1".to_vec(), b"b".to_vec()) else {
            panic!()
        };
        let map::MapMessage::Delta(rm) = r.remove(b"room/1".to_vec()) else {
            panic!()
        };
        // The removal arrives first; the older put that follows is absorbed.
        assert_eq!(
            w.apply(&map_live(&rm, w.prefix())),
            vec![MapChange::Removed {
                key: b"room/1".to_vec()
            }]
        );
        assert_eq!(w.apply(&map_live(&put, w.prefix())), vec![]);
        // A removal of a key the watcher never saw holding a value is no
        // change it reports.
        let map::MapMessage::Delta(gone) = r.remove(b"room/2".to_vec()) else {
            panic!()
        };
        assert_eq!(w.apply(&map_live(&gone, w.prefix())), vec![]);
        assert_eq!(w.digest(), r.map().project(b"room/").digest());
        // In sync: the answer to the digest is empty.
        assert!(serve_map(r.map(), w.prefix(), &w.digest()).delta.is_empty());
    }

    fn concat(state: &mut Vec<u8>, e: &log::Entry) {
        state.extend(e.writer.to_le_bytes());
        state.extend(e.seq.to_le_bytes());
    }

    #[test]
    fn a_log_watch_waits_for_gaps_and_ignores_repeats() {
        let mut r = log::LogReplica::new(1, concat);
        let mut entries = Vec::new();
        for i in 0..3 {
            let log::LogMessage::Delta(e) = r.append(vec![i]).unwrap() else {
                panic!()
            };
            entries.extend(e);
        }
        let mut w = LogWatch::new();
        assert_eq!(w.apply(&log_live(&entries[2..])), vec![], "past a gap");
        assert_eq!(w.apply(&log_live(&entries[1..2])), vec![]);
        let got = w.apply(&log_live(&entries[..1]));
        assert_eq!(
            got,
            entries
                .iter()
                .cloned()
                .map(LogChange::Appended)
                .collect::<Vec<_>>()
        );
        assert_eq!(w.apply(&log_live(&entries)), vec![]);
        assert_eq!(w.cursor(), r.log().digest());
        let again = serve_log(r.log(), &w.cursor()).unwrap();
        assert!(again.entries.is_empty() && again.synced && again.reset.is_none());
    }
}
