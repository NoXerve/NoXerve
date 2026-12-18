//! One worker's copy of a log, with its clock and the messages it handles.

use noxerve_placement::WorkerId;

use super::Log;
use super::compactor::Compactor;
use super::messages::{Ack, Cut, Digest, Entry, Fold, LogMessage, Range};
use crate::lamport::Clock;
use crate::{Error, Stamp};

/// One worker's replica of a log: a [`Log`] plus the worker's clock and the
/// [`Fold`] that makes snapshots. The worker appends only to its own log. A
/// plain state machine: appends and incoming messages return the messages
/// to send; which peers to send them to is the caller's choice.
#[derive(Clone, Debug)]
pub struct LogReplica {
    id: WorkerId,
    clock: Clock,
    pub(super) log: Log,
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
