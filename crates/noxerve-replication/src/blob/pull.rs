//! Pulling a blob: which items are missing, which source is asked for
//! each, and what happens when a source fails.

use std::collections::BTreeSet;
use std::ops::Bound;

use noxerve_placement::WorkerId;

use super::BlobStore;
use super::manifest::{BlobId, Hash};
use super::messages::{BlobEvent, BlobMessage, BlobOutput, Checked};
use super::storage::Storage;

/// An item asked for, now or before, and not stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Want {
    /// The request out for it, if any.
    pub(super) asked: Option<Asked>,
    /// Sources asked for it before.
    tried: BTreeSet<WorkerId>,
}

/// What a pinned blob needs under a hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Need {
    Manifest,
    Chunk,
}

/// The place of an item in the order of requests: manifests first, then
/// chunks by their position, so that they are fetched roughly in order and
/// a reader can start early.
type Rank = (bool, usize, Hash);

/// A request out to a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Asked {
    pub(super) from: WorkerId,
    /// The tick it went out, or at which the last piece of its answer
    /// arrived.
    pub(super) since: u64,
    /// Its number among this store's requests.
    pub(super) order: u64,
    /// Answers from the same source to requests sent after it, since it
    /// went out or since the last piece of its answer.
    overtaken: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Source {
    /// Failures in a row.
    pub(super) failures: u32,
    /// Not asked before this tick.
    until: u64,
    in_flight: usize,
}

impl<S: Storage> BlobStore<S> {
    /// The sources this store pulls `blob` from.
    pub fn sources(&self, blob: BlobId) -> impl Iterator<Item = WorkerId> + '_ {
        self.blobs
            .get(&blob)
            .into_iter()
            .flat_map(|b| b.sources.iter().copied())
    }

    /// Adds sources to pull `blob` from, such as the members of its replica
    /// set in a newer view. Does nothing for a blob this store does not
    /// keep.
    pub fn add_sources(&mut self, blob: BlobId, sources: &[WorkerId]) {
        let me = self.id;
        if let Some(b) = self.blobs.get_mut(&blob) {
            b.sources
                .extend(sources.iter().copied().filter(|&s| s != me));
        }
    }

    /// A piece of the answer to the request for `hash` came from `from`:
    /// the request starts over its counts, so that a large item on a slow
    /// link is not taken for a lost one.
    pub fn touch(&mut self, from: WorkerId, hash: &Hash) {
        let now = self.ticks;
        if let Some(w) = self.wants.get_mut(hash)
            && let Some(a) = &mut w.asked
            && a.from == from
        {
            a.since = now;
            a.overtaken = 0;
        }
    }

    /// The caller could not reach `source`: its link closed or failed to
    /// open, or membership suspects it. Every request out to it is overdue
    /// and goes to another source.
    pub fn unreachable(&mut self, source: WorkerId) -> Vec<BlobOutput> {
        let late: Vec<Hash> = self
            .requests()
            .filter(|(_, a)| a.from == source)
            .map(|(h, _)| h)
            .collect();
        if !late.is_empty() {
            for h in &late {
                self.unask(h, Some(source));
            }
            self.fail(source);
        }
        let mut out = Vec::new();
        self.schedule(&mut out);
        out
    }

    /// What a pinned blob needs under `hash`, if it is not stored.
    pub(super) fn need(&self, hash: &Hash) -> Option<Need> {
        let manifest = self
            .blobs
            .get(&BlobId(*hash))
            .is_some_and(|b| !b.holders.is_empty() && b.manifest.is_none());
        if manifest {
            return Some(Need::Manifest);
        }
        let chunk = !self.storage.contains(hash)
            && (self.users(hash).iter()).any(|(id, _)| self.pulling.contains(id));
        chunk.then_some(Need::Chunk)
    }

    /// Like [`need`](Self::need), also for a chunk asked for that the
    /// caller has stored already.
    pub(super) fn need_or_asked(&self, hash: &Hash) -> Option<Need> {
        self.need(hash)
            .or(self.asked.contains(hash).then_some(Need::Chunk))
    }

    /// Takes in an item from `from`: stores it if it is wanted and matches
    /// its hash, or drops it.
    pub(super) fn receive(
        &mut self,
        from: WorkerId,
        hash: Hash,
        bytes: Vec<u8>,
        out: &mut Vec<BlobOutput>,
    ) {
        let Some(need) = self.need(&hash) else {
            return;
        };
        let item = Checked::of(&hash, &bytes);
        if item.is(need) {
            self.storage.put(hash, bytes);
        }
        self.take(from, hash, need, item, out);
    }

    pub(super) fn take(
        &mut self,
        from: WorkerId,
        hash: Hash,
        need: Need,
        item: Checked,
        out: &mut Vec<BlobOutput>,
    ) {
        if !item.is(need) {
            self.corrupt(from, hash, out);
            return;
        }
        self.forget(&hash);
        self.fetched += 1;
        if let Some(s) = self.sources.get_mut(&from) {
            s.failures = 0;
            s.until = 0;
        }
        match item {
            Checked::Manifest(m) => {
                let id = BlobId(hash);
                if let Some(b) = self.blobs.get_mut(&id) {
                    b.manifest = Some(m);
                    if !b.is_scanned() {
                        self.scans.insert(id);
                    }
                    self.update(id);
                }
            }
            _ => self.stored(&hash),
        }
    }

    fn corrupt(&mut self, from: WorkerId, hash: Hash, out: &mut Vec<BlobOutput>) {
        out.push(BlobOutput::Event(BlobEvent::Corrupt { from, hash }));
        self.lack(from, hash);
        self.unask(&hash, Some(from));
        self.fail(from);
    }

    /// `from` lacks `hash`, or sent it corrupt: not asked for it again for
    /// a while.
    pub(super) fn lack(&mut self, from: WorkerId, hash: Hash) {
        let c = self.config;
        self.lacks.insert(
            (from, hash),
            (
                self.fetched + c.recheck_fetches,
                self.ticks + c.recheck_ticks,
            ),
        );
    }

    /// The requests out, by hash.
    fn requests(&self) -> impl Iterator<Item = (Hash, Asked)> + '_ {
        self.asked
            .iter()
            .filter_map(|h| Some((*h, self.wants.get(h)?.asked?)))
    }

    /// `from` answered the request for `hash`: every request out to it
    /// that was sent before is overtaken once more, and overdue once
    /// overtaken `overtaken` times.
    pub(super) fn overtake(&mut self, from: WorkerId, hash: &Hash) {
        let Some(order) = self
            .wants
            .get(hash)
            .and_then(|w| w.asked)
            .filter(|a| a.from == from)
            .map(|a| a.order)
        else {
            return;
        };
        let limit = self.config.overtaken.max(1);
        let mut late = Vec::new();
        for h in &self.asked {
            if let Some(a) = self.wants.get_mut(h).and_then(|w| w.asked.as_mut())
                && a.from == from
                && a.order < order
            {
                a.overtaken += 1;
                if a.overtaken >= limit {
                    late.push(*h);
                }
            }
        }
        if !late.is_empty() {
            for h in &late {
                self.unask(h, Some(from));
            }
            self.fail(from);
        }
    }

    /// Counts a failure of `source` and starts its back-off.
    fn fail(&mut self, source: WorkerId) {
        let c = self.config;
        let now = self.ticks;
        let s = self.sources.entry(source).or_default();
        s.failures = s.failures.saturating_add(1);
        let backoff = c
            .backoff_ticks
            .saturating_mul(1 << (s.failures - 1).min(32))
            .min(c.max_backoff_ticks);
        s.until = now.saturating_add(backoff);
    }

    /// Forgets the request for `hash`, if it went to `only` (or to anyone,
    /// for `None`).
    pub(super) fn unask(&mut self, hash: &Hash, only: Option<WorkerId>) {
        let Some(w) = self.wants.get_mut(hash) else {
            return;
        };
        if let Some(Asked { from, .. }) = w.asked
            && only.is_none_or(|o| o == from)
        {
            w.asked = None;
            self.asked.remove(hash);
            if let Some(s) = self.sources.get_mut(&from) {
                s.in_flight = s.in_flight.saturating_sub(1);
            }
        }
    }

    /// Nothing pinned needs `hash` any more: forgets its request, and who
    /// was asked for it.
    pub(super) fn forget(&mut self, hash: &Hash) {
        self.unask(hash, None);
        self.wants.remove(hash);
    }

    /// The first item of blob `id` to ask for past `after`: its manifest,
    /// or a missing chunk with no request out.
    fn next_wanted(&self, id: BlobId, after: Option<Rank>) -> Option<Rank> {
        let b = self.blobs.get(&id)?;
        if b.manifest.is_none() {
            return (after.is_none() && !self.asked.contains(&id.0)).then_some((false, 0, id.0));
        }
        let from = match after {
            Some((true, position, hash)) => Bound::Excluded((position, hash)),
            _ => Bound::Unbounded,
        };
        b.missing
            .range((from, Bound::Unbounded))
            .find(|(_, h)| !self.asked.contains(h))
            .map(|&(position, hash)| (true, position, hash))
    }

    /// Reports blobs that became complete, moves on overdue requests, then
    /// asks sources for wanted items, manifests first, up to the window.
    pub(super) fn schedule(&mut self, out: &mut Vec<BlobOutput>) {
        let now = self.ticks;
        let fetched = self.fetched;
        self.lacks
            .retain(|_, (fetches, ticks)| *fetches > fetched && *ticks > now);
        for id in std::mem::take(&mut self.completed) {
            out.push(BlobOutput::Event(BlobEvent::Complete(id)));
        }
        let timeout = self.config.timeout_ticks;
        let late: Vec<(Hash, WorkerId)> = self
            .requests()
            .filter(|(_, a)| now >= a.since.saturating_add(timeout))
            .map(|(h, a)| (h, a.from))
            .collect();
        for (h, from) in late {
            self.unask(&h, Some(from));
            self.fail(from);
        }
        if self.asked.len() >= self.config.window {
            return;
        }
        // The first wanted item of every blob, the next of one blob taking
        // the place of the one before. Sources only get busier here, so a
        // blob none of whose sources is free stays so: it is stuck. An item
        // is passed over only while a free source lacks it, which few do.
        let mut stuck: BTreeSet<BlobId> = BTreeSet::new();
        let mut first: BTreeSet<(Rank, BlobId)> = self
            .pulling
            .iter()
            .filter_map(|&id| Some((self.next_wanted(id, None)?, id)))
            .collect();
        while self.asked.len() < self.config.window
            && let Some((rank, id)) = first.pop_first()
        {
            let h = rank.2;
            if !self.asked.contains(&h)
                && let Some(source) = self.pick(&h, &mut stuck)
            {
                self.requests += 1;
                let w = self.wants.entry(h).or_default();
                w.asked = Some(Asked {
                    from: source,
                    since: now,
                    order: self.requests,
                    overtaken: 0,
                });
                w.tried.insert(source);
                self.asked.insert(h);
                self.sources.entry(source).or_default().in_flight += 1;
                out.push(BlobOutput::Send(source, BlobMessage::Get(h)));
            }
            if !stuck.contains(&id)
                && let Some(next) = self.next_wanted(id, Some(rank))
            {
                first.insert((next, id));
            }
        }
    }

    /// Whether `source` may be asked for something now.
    fn is_free(&self, source: WorkerId) -> bool {
        source != self.id
            && self
                .sources
                .get(&source)
                .is_none_or(|s| s.until <= self.ticks && s.in_flight < self.config.per_source)
    }

    /// The source to ask for `hash` now, if any is free: untried before
    /// tried, then fewest failures, then least busy, then spread by hash.
    /// Notes in `stuck` the blobs none of whose sources is free.
    fn pick(&self, hash: &Hash, stuck: &mut BTreeSet<BlobId>) -> Option<WorkerId> {
        let spread = u64::from_le_bytes(*hash.first_chunk::<8>()?);
        let users = self.users(hash).into_iter().map(|(id, _)| id);
        let mut free: BTreeSet<WorkerId> = BTreeSet::new();
        for id in users.chain([BlobId(*hash)]) {
            if !self.pulling.contains(&id) || stuck.contains(&id) {
                continue;
            }
            let sources = self.blobs.get(&id).map(|b| &b.sources);
            let mut any = false;
            for &p in sources.into_iter().flatten() {
                if self.is_free(p) {
                    any = true;
                    free.insert(p);
                }
            }
            if !any {
                stuck.insert(id);
            }
        }
        let tried = self.wants.get(hash).map(|w| &w.tried);
        free.into_iter()
            .filter(|&p| !self.lacks.contains_key(&(p, *hash)))
            .min_by_key(|&p| {
                let s = self.sources.get(&p).copied().unwrap_or_default();
                let tried = tried.is_some_and(|t| t.contains(&p));
                (tried, s.failures, s.in_flight, p ^ spread)
            })
    }
}
