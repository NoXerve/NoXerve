//! Pulling a blob: which items are missing, which source is asked for
//! each, and what happens when a source fails.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use noxerve_placement::WorkerId;

use super::manifest::{BlobId, Hash};
use super::messages::{BlobEvent, BlobMessage, BlobOutput, Checked};
use super::storage::Storage;
use super::{BlobStore, MISSING_SOURCES};

/// An item asked for, now or before, and not stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Want {
    /// The request out for it, if any.
    pub(super) asked: Option<Asked>,
    /// Sources asked for it before.
    pub(super) tried: BTreeSet<WorkerId>,
    /// Sources not to ask for it again until it is reported unavailable
    /// or a new wait for it begins: they failed it since the last of
    /// these. They pace the asks, and decide nothing else.
    spent: BTreeSet<WorkerId>,
    /// The [failure](BlobStore::failures) of each source that failed it
    /// last: answered the request for it `missing`, sent it corrupt, or
    /// could not be sent it.
    failed: BTreeMap<WorkerId, u64>,
    /// The failure it was reported unavailable after: every source had
    /// failed it after this one.
    reported: u64,
    /// The number of failures when the last wait for it began.
    waited: u64,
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

    /// A piece of the answer of `from` to its request `request` for
    /// `hash` came: the request starts over its counts, so that a large
    /// item on a slow link is not taken for a lost one.
    pub fn touch(&mut self, from: WorkerId, hash: &Hash, request: u64) {
        let now = self.ticks;
        if let Some(w) = self.wants.get_mut(hash)
            && let Some(a) = &mut w.asked
            && (a.from, a.order) == (from, request)
        {
            a.since = now;
            a.overtaken = 0;
        }
    }

    /// A request could not be sent to `source`. Every request out to it
    /// failed: it is spent for those items, which go to other sources, and
    /// it backs off. It is spent for no other item: each is asked of it in
    /// turn, once the back-off allows, and spends it only if that fails.
    pub fn unreachable(&mut self, source: WorkerId) -> Vec<BlobOutput> {
        let late: Vec<(Hash, u64)> = self
            .requests()
            .filter(|(_, a)| a.from == source)
            .map(|(h, a)| (h, a.order))
            .collect();
        if !late.is_empty() {
            for (h, request) in &late {
                self.spend(source, h);
                self.unask(h, Some(*request));
            }
            self.fail(source);
        }
        let mut out = Vec::new();
        self.schedule(&mut out);
        out
    }

    /// The answers of `source` may not come: a link to it closed, or
    /// membership began to suspect it. Each request out to it is asked again, of
    /// whichever source is best now, `source` included: it may still be
    /// reached over another link. If it cannot, sending fails and the
    /// caller reports it [unreachable](Self::unreachable).
    pub fn resend(&mut self, source: WorkerId) -> Vec<BlobOutput> {
        let out_to: Vec<(Hash, u64)> = (self.requests())
            .filter(|(_, a)| a.from == source)
            .map(|(h, a)| (h, a.order))
            .collect();
        for (h, request) in &out_to {
            self.unask(h, Some(*request));
        }
        let mut out = Vec::new();
        self.schedule(&mut out);
        out
    }

    /// The workers a `missing` answer for `hash` names: the pinners, then
    /// the sources, of the blobs here that use it, other than this one and
    /// those `keep` refuses, at most [`MISSING_SOURCES`].
    pub fn named(&self, hash: &Hash, keep: impl Fn(WorkerId) -> bool) -> Vec<WorkerId> {
        let mut named: Vec<WorkerId> = Vec::new();
        let blobs: Vec<BlobId> = (self.users(hash).into_iter().map(|(id, _)| id))
            .chain([BlobId(*hash)])
            .collect();
        let pinners = blobs
            .iter()
            .flat_map(|id| self.pinners(*id).map(|p| p.worker));
        let sources = blobs.iter().flat_map(|id| self.sources(*id));
        for w in pinners.chain(sources) {
            if named.len() == MISSING_SOURCES {
                break;
            }
            if w != self.id && keep(w) && !named.contains(&w) {
                named.push(w);
            }
        }
        named
    }

    /// Takes the workers a `missing` answer for `hash` named as sources of
    /// the blobs here that pull it.
    pub(super) fn learn(&mut self, hash: &Hash, named: &[WorkerId]) {
        let blobs: Vec<BlobId> = (self.users(hash).into_iter().map(|(id, _)| id))
            .chain([BlobId(*hash)])
            .filter(|id| self.pulling.contains(id))
            .collect();
        let named = &named[..named.len().min(MISSING_SOURCES)];
        for id in blobs {
            self.add_sources(id, named);
        }
    }

    /// Membership declared `source` dead or gone: it is no source of any
    /// blob any more, and every request out to it goes to another. A
    /// repair adds it again if it comes back in a replica set.
    pub fn gone(&mut self, source: WorkerId) -> Vec<BlobOutput> {
        for b in self.blobs.values_mut() {
            b.sources.remove(&source);
        }
        self.unreachable(source)
    }

    /// A read begins to wait for `hash`: each of its sources is asked once
    /// more, at once, the ones that failed it or lacked it before
    /// included. The wait ends unavailable once every source failed it
    /// after [`failures`](Self::failures) as it is now: see
    /// [`reported`](Self::reported). Waits do not undo each other's
    /// progress: a failure counts for every wait that began before it.
    pub fn renew(&mut self, hash: &Hash) {
        if let Some(w) = self.wants.get_mut(hash) {
            w.spent.clear();
            w.waited = self.failures;
        }
        self.lacks.retain(|(_, l), _| l != hash);
    }

    /// How many times a source failed an item, in all, since this store
    /// began: each failure has its number.
    pub fn failures(&self) -> u64 {
        self.failures
    }

    /// The failure after which `hash` was last reported unavailable: every
    /// source had failed it after that one. A wait that began when
    /// [`failures`](Self::failures) was at most this ends there. 0 if it
    /// was not reported.
    pub fn reported(&self, hash: &Hash) -> u64 {
        self.wants.get(hash).map_or(0, |w| w.reported)
    }

    /// Whether `(from, request)` is the request out for `hash`. An answer to
    /// any other, such as a copy of an earlier one, ends no request and
    /// spends no source: the item is asked again only after it was
    /// reported, and a source spent then would never be.
    pub(super) fn answers(&self, hash: &Hash, (from, request): (WorkerId, u64)) -> bool {
        (self.wants.get(hash).and_then(|w| w.asked))
            .is_some_and(|a| (a.from, a.order) == (from, request))
    }

    /// `source` cannot give `hash` for now: it answered the request out to
    /// it so, or the request could not be sent to it. The failure takes
    /// the next number.
    pub(super) fn spend(&mut self, source: WorkerId, hash: &Hash) {
        if let Some(w) = self.wants.get_mut(hash) {
            self.failures += 1;
            w.spent.insert(source);
            w.failed.insert(source, self.failures);
        }
    }

    /// The sources of the blobs here that pull `hash`, other than this one.
    fn sources_of(&self, hash: &Hash) -> BTreeSet<WorkerId> {
        (self.users(hash).into_iter().map(|(id, _)| id))
            .chain([BlobId(*hash)])
            .filter(|id| self.pulling.contains(id))
            .flat_map(|id| self.sources(id).collect::<Vec<_>>())
            .filter(|&w| w != self.id)
            .collect()
    }

    /// The failure to report `hash` unavailable after, if it is to be
    /// reported: the earliest of the last failures of its sources, if every
    /// source failed it and that failure came after the one it was last
    /// reported after. A source that backs off, or was not asked, has not
    /// failed it: the item waits for it. An item with no source fails at
    /// once, as a new failure, if a wait began since it was last reported.
    fn exhausted(&mut self, hash: &Hash) -> Option<u64> {
        let sources = self.sources_of(hash);
        let w = self.wants.get(hash);
        let (waited, reported) = w.map_or((0, 0), |w| (w.waited, w.reported));
        if sources.is_empty() {
            if waited < reported {
                return None;
            }
            self.failures += 1;
            return Some(self.failures);
        }
        let failed = &w?.failed;
        let mut first = u64::MAX;
        for s in sources {
            first = first.min(*failed.get(&s)?);
        }
        (first > reported).then_some(first)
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

    /// Takes in an item from `from`, answering its request `request`:
    /// stores it if it is wanted and matches its hash, or drops it.
    pub(super) fn receive(
        &mut self,
        from: (WorkerId, u64),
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

    /// Takes in what `from` answered to its request: an item checked
    /// against its hash.
    pub(super) fn take(
        &mut self,
        (from, request): (WorkerId, u64),
        hash: Hash,
        need: Need,
        item: Checked,
        out: &mut Vec<BlobOutput>,
    ) {
        if !item.is(need) {
            self.corrupt((from, request), hash, out);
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

    /// `from` sent `hash` corrupt. Only an answer to the request out for
    /// it counts against `from`: a copy of an earlier answer may come on
    /// a link that damaged it, and says nothing of the source now.
    fn corrupt(&mut self, (from, request): (WorkerId, u64), hash: Hash, out: &mut Vec<BlobOutput>) {
        out.push(BlobOutput::Event(BlobEvent::Corrupt { from, hash }));
        if self.answers(&hash, (from, request)) {
            self.lack(from, hash);
            self.spend(from, &hash);
            self.unask(&hash, Some(request));
            self.fail(from);
        }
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

    /// `from` answered its request `request` for `hash`: if that is the
    /// request out, every request out to `from` that was sent before is
    /// overtaken once more, and overdue once overtaken `overtaken` times.
    pub(super) fn overtake(&mut self, from: WorkerId, hash: &Hash, request: u64) {
        if !self.answers(hash, (from, request)) {
            return;
        }
        let order = request;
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
        // The answer may still come, as answers are served in parallel:
        // the source is not spent for the item, only asked last.
        if !late.is_empty() {
            for h in &late {
                self.unask(h, None);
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

    /// Forgets the request for `hash`, if it is request `only` (or any,
    /// for `None`).
    pub(super) fn unask(&mut self, hash: &Hash, only: Option<u64>) {
        let Some(w) = self.wants.get_mut(hash) else {
            return;
        };
        if let Some(Asked { from, order, .. }) = w.asked
            && only.is_none_or(|o| o == order)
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

    /// Reports blobs that became complete, then asks sources for wanted
    /// items, manifests first, up to the window, and reports each item
    /// whose every source is spent as unavailable.
    pub(super) fn schedule(&mut self, out: &mut Vec<BlobOutput>) {
        let now = self.ticks;
        let fetched = self.fetched;
        self.lacks
            .retain(|_, (fetches, ticks)| *fetches > fetched && *ticks > now);
        for id in std::mem::take(&mut self.completed) {
            out.push(BlobOutput::Event(BlobEvent::Complete(id)));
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
            let picked = if self.asked.contains(&h) {
                None
            } else {
                self.pick(&h, &mut stuck)
            };
            if let Some(source) = picked {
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
                let request = self.requests;
                out.push(BlobOutput::Send(
                    source,
                    BlobMessage::Get { hash: h, request },
                ));
            }
            // Whether or not a source was asked again, as a new wait has
            // them asked: a report must not wait for a round of asks.
            if let Some(first) = self.exhausted(&h) {
                // Every source failed it since it was last reported: report
                // it, and let the back-offs and rechecks pace the next
                // round of asks.
                let w = self.wants.entry(h).or_default();
                w.spent.clear();
                w.reported = first;
                out.push(BlobOutput::Event(BlobEvent::Unavailable(h)));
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
        let spent = self.wants.get(hash).map(|w| &w.spent);
        free.into_iter()
            .filter(|&p| !self.lacks.contains_key(&(p, *hash)))
            .filter(|p| spent.is_none_or(|s| !s.contains(p)))
            .min_by_key(|&p| {
                let s = self.sources.get(&p).copied().unwrap_or_default();
                let tried = tried.is_some_and(|t| t.contains(&p));
                (tried, s.failures, s.in_flight, p ^ spread)
            })
    }
}
