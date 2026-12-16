//! State kind `log`: one append-only log per writer, folded by readers in
//! one deterministic order.
//!
//! Each writer appends only to its own log, so writers never contend and an
//! append never waits for anyone. An [`Entry`] carries its writer, a
//! sequence number (1, 2, 3... per writer), the writer's hybrid logical
//! time and opaque payload bytes.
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
//! to its high-water mark and merges them by (time, writer, sequence). The
//! order depends only on the entries, never on the order they arrived in, so
//! every replica with the same digest yields the same sequence. A writer's
//! times grow with its sequence numbers, so the fold keeps each writer's own
//! order; and an entry appended after its writer received another entry has
//! a larger time, so the fold also keeps that order.
//!
//! Entries beyond a gap are kept but not folded until the gap is filled, so
//! a reader never sees a writer's entry without the ones before it.
//!
//! A writer must not reuse a sequence number: its own log must survive a
//! restart, or the writer must come back under a new id.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use crate::hlc::{Clock, Timestamp};

/// One entry of one writer's log.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    /// The writer.
    pub writer: WorkerId,
    /// The entry's position in its writer's log, from 1.
    pub seq: u64,
    /// The writer's hybrid logical time when it appended the entry.
    pub time: Timestamp,
    /// The payload.
    pub payload: Vec<u8>,
}

impl Entry {
    /// The key the fold orders entries by.
    pub fn order(&self) -> (Timestamp, WorkerId, u64) {
        (self.time, self.writer, self.seq)
    }

    /// Whether `self` replaces `other`, an entry at the same position. Only
    /// a writer that reused a sequence number produces two; the larger time,
    /// then the larger payload, wins, so merging stays deterministic.
    fn beats(&self, other: &Entry) -> bool {
        (self.time, &self.payload) > (other.time, &other.payload)
    }
}

/// A replica's high-water marks: per writer, the largest sequence number up
/// to which it holds every entry. Writers it has no entry of are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Digest {
    marks: BTreeMap<WorkerId, u64>,
}

impl Digest {
    /// The high-water mark for `writer`; 0 if none.
    pub fn mark(&self, writer: WorkerId) -> u64 {
        self.marks.get(&writer).copied().unwrap_or(0)
    }

    /// The marks, ordered by writer.
    pub fn marks(&self) -> impl Iterator<Item = (WorkerId, u64)> + '_ {
        self.marks.iter().map(|(&w, &m)| (w, m))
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
    Digest(Digest),
    /// The answer to a [`Digest`](Self::Digest): the entries above the
    /// asker's marks, and the answerer's own digest, so the asker can send
    /// back what the answerer lacks.
    Repair {
        /// Entries the asker lacks.
        entries: Vec<Entry>,
        /// The answerer's digest.
        digest: Digest,
    },
}

/// One writer's log as a replica holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WriterLog {
    entries: BTreeMap<u64, Entry>,
    /// Every entry `1..=mark` is held.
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
        while self.entries.contains_key(&(self.mark + 1)) {
            self.mark += 1;
        }
        true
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
}

/// The replicated state of one log: every writer's entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Log {
    writers: BTreeMap<WorkerId, WriterLog>,
}

impl Log {
    /// An empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Merges one entry. Returns whether it changed the log. Sequence
    /// number 0 is not valid and is ignored.
    pub fn insert(&mut self, entry: &Entry) -> bool {
        entry.seq != 0 && self.writers.entry(entry.writer).or_default().insert(entry)
    }

    /// The high-water mark of `writer`.
    pub fn mark(&self, writer: WorkerId) -> u64 {
        self.writers.get(&writer).map_or(0, |w| w.mark)
    }

    /// The largest sequence number held for `writer`, gaps or not.
    pub fn last(&self, writer: WorkerId) -> u64 {
        self.writers
            .get(&writer)
            .and_then(|w| w.entries.keys().next_back().copied())
            .unwrap_or(0)
    }

    /// Number of entries held, including those beyond a gap.
    pub fn len(&self) -> usize {
        self.writers.values().map(|w| w.entries.len()).sum()
    }

    /// Whether no entry is held.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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

    /// Every writer's entries up to its high-water mark, merged by (time,
    /// writer, sequence). Replicas with the same digest return the same
    /// sequence.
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
}

/// One worker's replica of a log: a [`Log`] plus the worker's clock. The
/// worker appends only to its own log. A plain state machine: appends and
/// incoming messages return the messages to send; which peers to send them
/// to is the caller's choice.
#[derive(Clone, Debug)]
pub struct LogReplica {
    id: WorkerId,
    clock: Clock,
    log: Log,
}

impl LogReplica {
    /// An empty replica on worker `id`.
    pub fn new(id: WorkerId) -> Self {
        Self {
            id,
            clock: Clock::new(),
            log: Log::new(),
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

    /// Appends `payload` to this worker's own log at physical time `now`.
    /// Returns the delta to send to the other replicas. Never waits for
    /// anyone.
    pub fn append(&mut self, payload: Vec<u8>, now: u64) -> LogMessage {
        let entry = Entry {
            writer: self.id,
            seq: self.log.last(self.id) + 1,
            time: self.clock.tick(now),
            payload,
        };
        self.log.insert(&entry);
        LogMessage::Delta(vec![entry])
    }

    /// Starts anti-entropy with one peer: send this to it.
    pub fn sync(&self) -> LogMessage {
        LogMessage::Digest(self.log.digest())
    }

    fn merge(&mut self, entries: &[Entry]) {
        for e in entries.iter().filter(|e| e.seq != 0) {
            self.clock.observe(e.time);
            self.log.insert(e);
        }
    }

    /// Handles a message from a peer. Returns the reply to send back to that
    /// peer, if any.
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
                let mine = self.log.digest();
                let entries = self.log.since(&digest);
                (mine != digest || !entries.is_empty()).then_some(LogMessage::Repair {
                    entries,
                    digest: mine,
                })
            }
            LogMessage::Repair { entries, digest } => {
                self.merge(&entries);
                let back = self.log.since(&digest);
                (!back.is_empty()).then_some(LogMessage::Delta(back))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn payloads(log: &Log) -> Vec<(WorkerId, u64)> {
        log.fold().iter().map(|e| (e.writer, e.seq)).collect()
    }

    #[test]
    fn writers_append_to_their_own_logs() {
        let mut a = LogReplica::new(1);
        let mut b = LogReplica::new(2);
        let LogMessage::Delta(da) = a.append(b"a1".to_vec(), 10) else {
            panic!()
        };
        let LogMessage::Delta(db) = b.append(b"b1".to_vec(), 10) else {
            panic!()
        };
        assert_eq!((da[0].writer, da[0].seq), (1, 1));
        assert_eq!((db[0].writer, db[0].seq), (2, 1));
        a.append(b"a2".to_vec(), 11);
        assert_eq!(a.log().mark(1), 2);
        assert_eq!(a.log().mark(2), 0);
    }

    #[test]
    fn fold_orders_by_time_writer_and_sequence() {
        let mut a = LogReplica::new(1);
        let mut b = LogReplica::new(2);
        let d1 = a.append(b"x".to_vec(), 5);
        let d2 = b.append(b"y".to_vec(), 5);
        let d3 = b.append(b"z".to_vec(), 3); // clock behind: still after y
        for d in [d2.clone(), d3.clone()] {
            assert_eq!(a.handle(d), None);
        }
        assert_eq!(b.handle(d1), None);
        assert_eq!(payloads(a.log()), vec![(1, 1), (2, 1), (2, 2)]);
        assert_eq!(a.log().fold(), b.log().fold());
    }

    #[test]
    fn an_append_after_reading_sorts_after_what_was_read() {
        let mut a = LogReplica::new(1);
        let mut b = LogReplica::new(2);
        let d = a.append(b"first".to_vec(), 1_000);
        b.handle(d);
        // b's physical clock is far behind, but it has seen a's entry.
        b.append(b"reply".to_vec(), 1);
        assert_eq!(payloads(b.log()), vec![(1, 1), (2, 1)]);
    }

    #[test]
    fn a_gap_is_pulled_and_hides_later_entries() {
        let mut a = LogReplica::new(1);
        let mut b = LogReplica::new(2);
        let first = a.append(b"1".to_vec(), 1);
        let second = a.append(b"2".to_vec(), 2);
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
        let mut a = LogReplica::new(1);
        let mut b = LogReplica::new(2);
        a.append(b"a".to_vec(), 1);
        b.append(b"b".to_vec(), 2);
        let repair = b.handle(a.sync()).expect("b has what a lacks");
        let back = a.handle(repair).expect("a has what b lacks");
        assert_eq!(b.handle(back), None);
        assert_eq!(a.log().fold(), b.log().fold());
        assert_eq!(a.log().digest(), b.log().digest());
        assert_eq!(b.handle(a.sync()), None, "nothing left to exchange");
    }

    #[test]
    fn duplicates_change_nothing() {
        let mut a = LogReplica::new(1);
        let mut b = LogReplica::new(2);
        let d = a.append(b"once".to_vec(), 1);
        b.handle(d.clone());
        let before = b.log().clone();
        b.handle(d);
        assert_eq!(b.log(), &before);
        let mut log = Log::new();
        let zero = Entry {
            writer: 1,
            seq: 0,
            time: Timestamp::default(),
            payload: vec![],
        };
        assert!(!log.insert(&zero), "sequence 0 is not valid");
    }

    #[derive(Clone, Debug)]
    enum Step {
        Append { writer: usize, now: u64 },
        Deliver { pick: usize, duplicate: bool },
        Drop { pick: usize },
        Sync { from: usize, to: usize },
    }

    fn step(replicas: usize) -> impl Strategy<Value = Step> {
        prop_oneof![
            3 => (0..replicas, 0u64..50).prop_map(|(writer, now)| Step::Append { writer, now }),
            5 => (any::<usize>(), any::<bool>())
                .prop_map(|(pick, duplicate)| Step::Deliver { pick, duplicate }),
            1 => any::<usize>().prop_map(|pick| Step::Drop { pick }),
            1 => (0..replicas, 0..replicas).prop_map(|(from, to)| Step::Sync { from, to }),
        ]
    }

    /// Runs random appends and deliveries (in any order, lost or
    /// duplicated), then reliable anti-entropy between every pair.
    fn run(n: usize, steps: &[Step]) -> (Vec<LogReplica>, usize) {
        let mut rs: Vec<LogReplica> = (0..n).map(|i| LogReplica::new(i as u64 + 1)).collect();
        // In flight: (to, from, message).
        let mut net: Vec<(usize, usize, LogMessage)> = Vec::new();
        let mut appended = 0;
        for s in steps {
            match *s {
                Step::Append { writer, now } => {
                    appended += 1;
                    let d = rs[writer].append(vec![appended as u8], now);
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
                    if let Some(reply) = rs[to].handle(msg) {
                        net.push((from, to, reply));
                    }
                }
                Step::Drop { pick } if !net.is_empty() => {
                    net.swap_remove(pick % net.len());
                }
                Step::Sync { from, to } if from != to => {
                    net.push((to, from, rs[from].sync()));
                }
                _ => {}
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
        // Reliable anti-entropy, every pair, until nothing changes.
        loop {
            let before: Vec<Digest> = rs.iter().map(|r| r.log().digest()).collect();
            for i in 0..n {
                for j in (0..n).filter(|&j| j != i) {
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
        (rs, appended)
    }

    proptest! {
        #[test]
        fn replicas_converge_to_one_fold(
            n in 2usize..5,
            steps in prop::collection::vec(step(4), 0..120),
        ) {
            let steps: Vec<Step> = steps
                .into_iter()
                .map(|s| match s {
                    Step::Append { writer, now } => Step::Append { writer: writer % n, now },
                    Step::Sync { from, to } => Step::Sync { from: from % n, to: to % n },
                    s => s,
                })
                .collect();
            let (rs, appended) = run(n, &steps);
            let first = rs[0].log().fold();
            prop_assert_eq!(first.len(), appended);
            for r in &rs[1..] {
                prop_assert_eq!(r.log().fold(), first.clone());
                prop_assert_eq!(r.log().len(), appended);
            }
            // The fold is sorted, and keeps each writer's own order.
            prop_assert!(first.windows(2).all(|w| w[0].order() < w[1].order()));
            let mut next = BTreeMap::new();
            for e in &first {
                let seq = next.entry(e.writer).or_insert(1u64);
                prop_assert_eq!(e.seq, *seq);
                *seq += 1;
            }
        }
    }
}
