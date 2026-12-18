//! Removing the items no pinned blob uses, and finding the items stored
//! before a restart.

use super::BlobStore;
use super::manifest::{BlobId, Hash};
use super::storage::Storage;

impl<S: Storage> BlobStore<S> {
    /// Removes every blob nobody has pinned for `grace_ticks` ticks, and
    /// the items no remaining blob uses. Returns the blobs removed: their
    /// items go over this call and, for a large blob, the next ones
    /// ([`collecting`](Self::collecting)). Never removes a pinned blob or
    /// anything it uses.
    pub fn collect(&mut self) -> Vec<BlobId> {
        let (now, grace) = (self.ticks, self.config.grace_ticks);
        self.ended
            .retain(|_, (_, at)| now < at.saturating_add(grace));
        let gone: Vec<BlobId> = self
            .blobs
            .iter()
            .filter(|(_, b)| {
                b.holders.is_empty() && b.idle_since.is_some_and(|t| now >= t.saturating_add(grace))
            })
            .map(|(&id, _)| id)
            .collect();
        for id in &gone {
            if let Some(b) = self.blobs.remove(id) {
                self.leaving.insert(*id, b);
                self.scans.remove(id);
                self.completed.remove(id);
            }
        }
        if !self.leaving.is_empty() {
            // An item goes only once every blob kept here told that it does
            // not use it.
            let left = self.scan();
            if !self.busy() {
                self.remove(left);
            }
        }
        gone
    }

    /// Removes up to `left` chunks of the collected blobs from the uses,
    /// each blob's from the last, and the items nothing uses any more.
    fn remove(&mut self, mut left: usize) {
        while let Some((id, mut b)) = self.leaving.pop_first() {
            let chunks = b.manifest.clone().map(|m| m.chunks).unwrap_or_default();
            while b.scanned > 0 && left > 0 {
                left -= 1;
                b.scanned -= 1;
                let (position, hash) = (b.scanned, chunks[b.scanned]);
                b.missing.remove(&(position, hash));
                if self.uses.remove(&(hash, id, position)) && self.is_unused(&hash) {
                    self.storage.remove(&hash);
                    self.forget(&hash);
                }
            }
            if b.scanned > 0 {
                self.leaving.insert(id, b);
                return;
            }
            if self.is_unused(&id.0) {
                self.storage.remove(&id.0);
                self.forget(&id.0);
            }
        }
    }

    /// The blobs, kept or leaving, that use `hash` as a chunk, and its
    /// first position in each, as far as they are scanned.
    pub(super) fn users(&self, hash: &Hash) -> Vec<(BlobId, usize)> {
        let (first, last) = (BlobId([0; 32]), BlobId([255; 32]));
        self.uses
            .range((*hash, first, 0)..=(*hash, last, usize::MAX))
            .map(|&(_, id, position)| (id, position))
            .collect()
    }

    /// Looks at the chunks of the blobs whose scan is not done, up to
    /// `step` of them: records what each blob uses and lacks. Returns how
    /// many more it might have looked at. The next output reports what it
    /// found.
    pub fn scan(&mut self) -> usize {
        let mut left = self.config.step.max(1);
        while left > 0
            && let Some(&id) = self.scans.first()
        {
            let Some(b) = self.blobs.get_mut(&id) else {
                self.scans.remove(&id);
                continue;
            };
            let chunks = b.manifest.clone().map(|m| m.chunks).unwrap_or_default();
            let end = chunks.len().min(b.scanned + left);
            for (position, hash) in chunks.iter().enumerate().take(end).skip(b.scanned) {
                let seen = self
                    .uses
                    .range((*hash, id, 0)..=(*hash, id, usize::MAX))
                    .next()
                    .is_some();
                if !seen {
                    self.uses.insert((*hash, id, position));
                    if !self.storage.contains(hash) {
                        b.missing.insert((position, *hash));
                    }
                }
            }
            left -= end - b.scanned;
            b.scanned = end;
            if end == chunks.len() {
                self.scans.remove(&id);
            }
            self.update(id);
        }
        left
    }
}
