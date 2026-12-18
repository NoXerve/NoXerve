//! Pins: which holders keep a blob, who pinned it for them, and in what
//! order their changes count.

use noxerve_placement::WorkerId;

use super::BlobStore;
use super::manifest::{BlobId, Hash, Manifest};
use super::messages::{BlobMessage, BlobOutput};
use super::storage::Storage;
use crate::{Error, Incarnation};

/// Names whoever pins a blob. Opaque to the store.
pub type Holder = Vec<u8>;

/// Numbers the pins that one worker makes for one holder of one blob: the
/// worker's incarnation, and a count that only rises within it. A pin keeps
/// its number until it is unpinned, and the next one has a larger count.
///
/// A replica and the worker that pins may have two links between them, so
/// messages may overtake each other. The number says which pin a message is
/// about. Numbers of two incarnations have no order: an incarnation may be
/// random.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PinNumber {
    /// The incarnation of the worker that pins.
    pub incarnation: Incarnation,
    /// Rises with every pin of the incarnation.
    pub count: u64,
}

impl PinNumber {
    /// Whether this number is `other`, or a later one of the same
    /// incarnation.
    pub fn covers(self, other: Self) -> bool {
        self.incarnation == other.incarnation && self.count >= other.count
    }
}

/// Who pins a blob on a store: a worker, for one of its holders, under a
/// number. Two workers that pin for holders of the same name are two
/// pinners.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinner {
    /// The worker that pins.
    pub worker: WorkerId,
    /// Its holder.
    pub holder: Holder,
    /// The pin's number.
    pub number: PinNumber,
}

impl<S: Storage> BlobStore<S> {
    /// Pins `blob` for `holder`, a holder of this worker, and pulls whatever
    /// of it is missing from `sources`. The manifest, if given, must hash to
    /// `blob`; without it, the manifest is pulled first.
    pub fn pin(
        &mut self,
        blob: BlobId,
        manifest: Option<Manifest>,
        holder: &[u8],
        sources: &[WorkerId],
    ) -> Result<(), Error> {
        let pinner = Pinner {
            worker: self.id,
            holder: holder.to_vec(),
            number: PinNumber::default(),
        };
        self.pin_for(pinner, blob, manifest, sources)
    }

    /// [`pin`](Self::pin) for any worker's holder. A pin of the same holder
    /// with a later number of the same incarnation stays.
    pub fn pin_for(
        &mut self,
        pinner: Pinner,
        blob: BlobId,
        manifest: Option<Manifest>,
        sources: &[WorkerId],
    ) -> Result<(), Error> {
        if manifest.as_ref().is_some_and(|m| m.id() != blob) {
            return Err(Error::ManifestMismatch);
        }
        if let Some(back) = self.leaving.remove(&blob) {
            // Its removal had begun: what is left of it is looked at again.
            self.blobs.insert(blob, back);
        }
        let b = self.blobs.entry(blob).or_default();
        let Pinner {
            worker,
            holder,
            number,
        } = pinner;
        let held = b.holders.entry((worker, holder)).or_insert(number);
        if !held.covers(number) {
            *held = number;
        }
        b.idle_since = None;
        b.sources
            .extend(sources.iter().copied().filter(|&s| s != self.id));
        if b.manifest.is_none() {
            b.manifest = manifest.or_else(|| {
                self.storage
                    .get(&blob.0)
                    .and_then(|bytes| Manifest::decode(&bytes).ok())
                    .filter(|m| m.id() == blob)
            });
        }
        if let Some(m) = &b.manifest
            && !self.storage.contains(&blob.0)
        {
            self.storage.put(blob.0, m.encode());
        }
        if b.manifest.is_some() && !b.is_scanned() {
            self.scans.insert(blob);
        }
        self.update(blob);
        if self.need(&blob.0).is_none() {
            self.forget(&blob.0);
        }
        Ok(())
    }

    /// Unpins `blob` for `holder`, a holder of this worker. Returns whether
    /// the holder had pinned it. Once nobody pins the blob, it is collected
    /// after the grace period.
    pub fn unpin(&mut self, blob: BlobId, holder: &[u8]) -> bool {
        self.unpin_for(blob, (self.id, holder.to_vec()), |_| true)
    }

    /// Unpins `blob` for a worker's holder if its number is one that `ends`
    /// picks. Returns whether it was pinned and is not any more.
    pub(super) fn unpin_for(
        &mut self,
        blob: BlobId,
        key: (WorkerId, Holder),
        ends: impl FnOnce(PinNumber) -> bool,
    ) -> bool {
        let Some(b) = self.blobs.get_mut(&blob) else {
            return false;
        };
        let had = b.holders.get(&key).is_some_and(|&n| ends(n));
        if had {
            b.holders.remove(&key);
        }
        if had && b.holders.is_empty() {
            b.idle_since = Some(self.ticks);
            self.update(blob);
            // Requests no pinned blob needs any more.
            let asked: Vec<Hash> = self.asked.iter().copied().collect();
            for h in asked {
                if self.need(&h).is_none() {
                    self.forget(&h);
                }
            }
        }
        had
    }

    /// Whether anyone pins `blob` here.
    pub fn is_pinned(&self, blob: BlobId) -> bool {
        self.blobs.get(&blob).is_some_and(|b| !b.holders.is_empty())
    }

    /// The holders pinning `blob` here, of any worker.
    pub fn holders(&self, blob: BlobId) -> impl Iterator<Item = &[u8]> {
        self.blobs
            .get(&blob)
            .into_iter()
            .flat_map(|b| b.holders.keys().map(|(_, h)| h.as_slice()))
    }

    /// What this store answers worker `to` about its holder's pin, asked
    /// under `number`: the pin it keeps, or that it keeps none.
    pub(super) fn says(
        &self,
        to: WorkerId,
        blob: BlobId,
        holder: Holder,
        number: PinNumber,
    ) -> BlobOutput {
        let held = self.blobs.get(&blob);
        let key = (to, holder);
        let held = held.and_then(|b| b.holders.get(&key).copied());
        let (_, holder) = key;
        let answer = match held {
            Some(number) => BlobMessage::Pinned {
                blob,
                holder,
                number,
            },
            None => BlobMessage::Unpinned {
                blob,
                holder,
                number,
            },
        };
        BlobOutput::Send(to, answer)
    }

    /// Who pins `blob` here.
    pub fn pinners(&self, blob: BlobId) -> impl Iterator<Item = Pinner> + '_ {
        let holders = self.blobs.get(&blob).map(|b| &b.holders);
        holders
            .into_iter()
            .flatten()
            .map(|((worker, holder), &number)| Pinner {
                worker: *worker,
                holder: holder.clone(),
                number,
            })
    }

    /// Blob `id` changed: notes whether it is complete, and whether it is
    /// to be pulled.
    pub(super) fn update(&mut self, id: BlobId) {
        let Some(b) = self.blobs.get_mut(&id) else {
            self.pulling.remove(&id);
            return;
        };
        let complete = b.is_scanned() && b.missing.is_empty();
        if complete && !b.complete {
            self.completed.insert(id);
        } else if !complete {
            self.completed.remove(&id);
        }
        b.complete = complete;
        if complete || b.holders.is_empty() {
            self.pulling.remove(&id);
        } else {
            self.pulling.insert(id);
        }
    }
}
