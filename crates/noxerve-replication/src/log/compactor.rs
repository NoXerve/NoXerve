//! Deciding a cut: the [`Compactor`] gathers what every replica holds.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::Log;
use super::messages::{Ack, Key, LogMessage, ceiling};
use crate::{Error, Stamp};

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
