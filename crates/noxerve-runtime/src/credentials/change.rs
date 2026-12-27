//! What a change of the trust set touches, and since which version, so
//! that a worker checks again, and decides again about, only that.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;

use noxerve_credential::{CredentialId, MAX_SUBJECT_EPOCH, TrustSet, Verified};

/// What a change of the trust set touches, by subject or by revoked id,
/// and what a worker finds the links it decides about again by.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Subject(Arc<str>),
    Id(CredentialId),
}

impl Key {
    /// The keys of `verified`, its subject and each id of its chain.
    pub(super) fn of(verified: &Verified) -> Vec<Key> {
        let ids = verified.chain().iter().cloned().map(Key::Id);
        std::iter::once(Key::Subject(verified.subject().into()))
            .chain(ids)
            .collect()
    }
}

/// The version at which each subject's floor last rose and each id was
/// revoked, and the same by version. Its size is that of the floors and
/// revoked ids held, whatever the number of changes.
#[derive(Default)]
pub(super) struct Stamps {
    floors: BTreeMap<Arc<str>, u64>,
    revoked: BTreeMap<CredentialId, u64>,
    by_version: BTreeMap<u64, BTreeSet<Key>>,
}

impl Stamps {
    /// `key` changed at version `now`.
    pub(super) fn stamp(&mut self, key: Key, now: u64) {
        let before = match &key {
            Key::Subject(s) => self.floors.insert(s.clone(), now),
            Key::Id(id) => self.revoked.insert(id.clone(), now),
        };
        if let Some(at) = before {
            self.unlist(at, &key);
        }
        self.by_version.entry(now).or_default().insert(key);
    }

    /// `key` left the trust set.
    pub(super) fn forget(&mut self, key: &Key) {
        let before = match key {
            Key::Subject(s) => self.floors.remove(&**s),
            Key::Id(id) => self.revoked.remove(id),
        };
        if let Some(at) = before {
            self.unlist(at, key);
        }
    }

    fn unlist(&mut self, at: u64, key: &Key) {
        if let Some(keys) = self.by_version.get_mut(&at) {
            keys.remove(key);
            if keys.is_empty() {
                self.by_version.remove(&at);
            }
        }
    }

    /// Whether a change after version `since` touches `verified`, by
    /// raising its subject's floor or revoking one of its ids. Reads one
    /// entry per key of the credential.
    pub(super) fn touches(&self, verified: &Verified, since: u64) -> bool {
        let after = |at: Option<&u64>| at.is_some_and(|at| *at > since);
        after(self.floors.get(verified.subject()))
            || verified
                .chain()
                .iter()
                .any(|id| after(self.revoked.get(id)))
    }

    /// The keys that the changes after version `since` touched, read in
    /// proportion to them.
    pub(super) fn since(&self, since: u64) -> Vec<Key> {
        let later = self
            .by_version
            .range((Bound::Excluded(since), Bound::Unbounded));
        later.flat_map(|(_, keys)| keys.iter().cloned()).collect()
    }
}

/// Why a worker refuses a trust set, or a change of one, and keeps the one
/// it holds.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RefusedTrust {
    /// Its revocation epoch is below the one held.
    #[error("the trust set's epoch {offered} is below the epoch {held} already held")]
    Epoch {
        /// The epoch held.
        held: u64,
        /// The epoch offered.
        offered: u64,
    },
    /// It lowers a subject's floor, or drops a floor above 0.
    #[error("the trust set's floor {offered} of {subject} is below the floor {held} already held")]
    Floor {
        /// Whose floor.
        subject: String,
        /// The floor held.
        held: u64,
        /// The floor offered, 0 for one it drops.
        offered: u64,
    },
    /// It lifts a revocation, of a credential id or of an issuer key, at
    /// the epoch held. Revocations only grow within an epoch, and only a
    /// higher epoch, which revokes every credential below it anyway, may
    /// drop them.
    #[error("the trust set lifts a revocation at the epoch {epoch} already held")]
    Unrevokes {
        /// The epoch held and offered.
        epoch: u64,
    },
    /// It gives a subject a floor above the largest subject epoch a
    /// credential states.
    #[error("the trust set's floor {floor} of {subject} is above {MAX_SUBJECT_EPOCH}")]
    TooHigh {
        /// Whose floor.
        subject: String,
        /// The floor offered.
        floor: u64,
    },
}

/// Whether a subject's floor may go from `held` to `offered`. Keeping it
/// is always allowed.
pub(super) fn may_raise(subject: &str, held: u64, offered: u64) -> Result<(), RefusedTrust> {
    if offered == held {
        return Ok(());
    }
    if offered > MAX_SUBJECT_EPOCH {
        return Err(RefusedTrust::TooHigh {
            subject: subject.to_owned(),
            floor: offered,
        });
    }
    if offered < held {
        return Err(RefusedTrust::Floor {
            subject: subject.to_owned(),
            held,
            offered,
        });
    }
    Ok(())
}

/// What a whole new trust set changes, against the one held.
#[derive(Debug, Default)]
pub(super) struct Change {
    /// It may touch any credential.
    pub every: bool,
    /// Raised floors and newly revoked ids.
    pub touched: Vec<Key>,
    /// Floors of 0 dropped, and revoked ids no longer listed.
    pub forgotten: Vec<Key>,
}

impl Change {
    /// What `offered` changes against `held`, or why it is refused. A
    /// whole trust set says nothing of what changed, so this reads each
    /// floor and each revoked id of both once, in order.
    pub(super) fn between(held: &TrustSet, offered: &TrustSet) -> Result<Change, RefusedTrust> {
        // Every part of a trust set is named, so that a new one is not
        // left out.
        let TrustSet {
            epoch,
            issuers,
            revoked_issuers,
            revoked,
            thresholds: _,
            floors,
        } = offered;
        if *epoch < held.epoch {
            return Err(RefusedTrust::Epoch {
                held: held.epoch,
                offered: *epoch,
            });
        }
        let mut change = Change::default();
        for (subject, floor) in floors {
            let before = held.floor(subject);
            may_raise(subject, before, *floor)?;
            if *floor > before {
                change.touched.push(Key::Subject(subject.as_str().into()));
            }
        }
        for (subject, floor) in &held.floors {
            if !floors.contains_key(subject) {
                may_raise(subject, *floor, 0)?;
                change.forgotten.push(Key::Subject(subject.as_str().into()));
            }
        }
        // Within an epoch, revocations only grow, since a set given again
        // after a newer one replaced it would lift those made since.
        let lifts =
            !held.revoked.is_subset(revoked) || !held.revoked_issuers.is_subset(revoked_issuers);
        if *epoch == held.epoch && lifts {
            return Err(RefusedTrust::Unrevokes { epoch: *epoch });
        }
        let added = revoked.difference(&held.revoked).cloned().map(Key::Id);
        change.touched.extend(added);
        let unlisted = held.revoked.difference(revoked).cloned().map(Key::Id);
        change.forgotten.extend(unlisted);
        change.every = *epoch > held.epoch
            || *issuers != held.issuers
            || *revoked_issuers != held.revoked_issuers
            || change.forgotten.iter().any(|k| matches!(k, Key::Id(_)));
        Ok(change)
    }
}
