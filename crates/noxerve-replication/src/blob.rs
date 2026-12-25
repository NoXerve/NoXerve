//! State kind `blob`: large immutable objects, addressed by a BLAKE3 hash
//! and cut into chunks that replicas pull from each other.
//!
//! A blob is cut into chunks of a fixed size ([`CHUNK_SIZE`], 1 MiB, unless
//! the writer chose a smaller size); the last chunk may be shorter. Its
//! [`Manifest`] lists the blob's size, the chunk size and the BLAKE3 hash
//! of every chunk. The blob's address, its [`BlobId`], is the hash of the
//! manifest. So a reader that knows the id checks the manifest against it,
//! and every chunk against the manifest, and never accepts a byte it has
//! not checked. Fixed-size chunks keep this simple: chunk `i` starts at
//! `i × chunk size`, and the manifest costs 32 bytes per chunk.
//!
//! A blob never changes, so replicas never disagree about its contents:
//! they only differ in which chunks they hold. That makes `blob` a
//! coordination-free kind.
//!
//! # Replicas
//!
//! A blob is kept by a replica set chosen by placement on its id; the set
//! is passed in, as the blob's **sources**. Each replica runs a
//! [`BlobStore`]: it holds a [`Storage`] of manifests and chunks, keyed by
//! hash, and knows of every item whether it has it, wants it or is
//! fetching it ([`ItemState`]). It pulls what it wants with
//! [`Get`](BlobMessage::Get) requests:
//!
//! - **Sources.** Any source that has an item may serve it. A replica
//!   prefers sources it has not yet asked for that item, then those with the
//!   fewest failures in a row, then the least busy, and spreads items over
//!   equal sources.
//! - **Retries.** A request is **overdue** when its source answered
//!   `overtaken` requests sent after it, or when the caller reports the
//!   source [unreachable](BlobStore::unreachable): a request could not
//!   be sent to it, or membership declared it dead or gone. A request whose link closed is [asked again](BlobStore::resend).
//!   Each request has a number that its answers carry back: an answer to
//!   any request but the one out ends nothing and spends no source.
//!   No time makes a request overdue: a source that is reachable
//!   answers. An overdue request counts as a failure of its source and
//!   goes to another. A source that was only overtaken may still answer,
//!   as it serves requests in parallel: it stays a source for the item. A source that failed `f`
//!   times in a row is skipped for `backoff_ticks × 2^(f-1)` ticks: the
//!   back-off paces the asks, and decides nothing else. A
//!   source that answered [`Missing`](BlobMessage::Missing), or sent an
//!   item that does not match its hash, is not asked for that item again
//!   until `recheck_fetches` other items arrived, the view changed, or, as
//!   a last resort, `recheck_ticks` ticks passed. A `missing` answer names
//!   where the item may still be: the answering replica's own sources and
//!   pinners for it, which become sources too.
//! - **Unavailable.** Each source is asked for an item at most once until
//!   the item is [unavailable](BlobEvent::Unavailable): every source the
//!   store knows for it answered the request for it `missing`, sent it
//!   corrupt, or could not be sent it. A source that backs off is not
//!   spent: the item waits until it is asked. A member that membership
//!   declared gone is no source ([`BlobStore::gone`]). The store reports
//!   the item, and a read that waits for it ends there if every source
//!   failed it since the wait began ([`BlobStore::renew`],
//!   [`BlobStore::reported`]): each failure has a number, so a wait that
//!   begins later does not undo the progress of one before it. A
//!   pinned blob goes on pulling it, as the back-offs and rechecks allow.
//!   The sources are finite, so this ends on answers alone, also when
//!   replicas that lack the item name each other.
//! - **Checks.** Every item is checked against its hash before it is
//!   stored. A corrupt one is dropped and reported
//!   ([`BlobEvent::Corrupt`]).
//!
//! # Pins and garbage collection
//!
//! A replica keeps a blob while a **holder** pins it: anything that
//! references the blob, named by opaque bytes. Pins are per holder and per
//! replica: a holder pins the blob on every replica of the set, and unpins
//! it there when it drops its reference. Once the last holder has unpinned
//! a blob, [`BlobStore::collect`] removes it after a grace period of
//! `grace_ticks` ticks, and with it every item no remaining blob uses
//! (chunks are shared between blobs with equal chunks). A pinned blob is
//! never removed, and pinning it again within the grace period keeps it.
//!
//! Nothing here reads a clock or sends a message: the caller calls
//! [`BlobStore::tick`] at a pace of its choosing, a tick carrying no value,
//! and sends the messages every call returns. Every wait is a count of
//! ticks, answers or fetches.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use crate::Error;

mod collect;
mod manifest;
mod messages;
mod pins;
mod pull;
mod storage;

use pull::{Source, Want};

pub use manifest::{BlobId, CHUNK_SIZE, Hash, Manifest, chunk_hash};
pub use messages::{BlobEvent, BlobMessage, BlobOutput, Checked, ItemState};
pub use pins::{Holder, PinNumber, Pinner};
pub use storage::{MemoryStorage, Storage};

/// The most workers a `missing` answer names. It names the sources and
/// the pinners of the blobs that use the item on the answering replica:
/// a replica set of `[workers] replicas` workers and the writer that pins
/// the blob, with room for the workers that pin it later. The rest of
/// them are named by the workers named.
pub const MISSING_SOURCES: usize = 16;

/// Limits of a [`BlobStore`], in ticks of the store's own loop and in
/// counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobConfig {
    /// A request whose source answered this many requests sent after it,
    /// with no piece of its own answer since, is overdue.
    pub overtaken: u32,
    /// The back-off after a source's first failure in a row, in ticks; it
    /// doubles with every further one.
    pub backoff_ticks: u64,
    /// The longest back-off, in ticks.
    pub max_backoff_ticks: u64,
    /// A source that lacked an item, or sent it corrupt, is not asked for
    /// that item again until this many other items arrived, or the view
    /// changed.
    pub recheck_fetches: u64,
    /// The last resort: or until this many ticks passed.
    pub recheck_ticks: u64,
    /// Most requests in flight in all.
    pub window: usize,
    /// Most requests in flight to one source.
    pub per_source: usize,
    /// How many ticks a blob nobody pins is kept before it may be
    /// collected.
    pub grace_ticks: u64,
    /// The most chunks of manifests one call looks at
    /// ([`BlobStore`]).
    pub step: usize,
}

impl Default for BlobConfig {
    /// For a loop that ticks every 100 ms: overdue after 4 later answers,
    /// back-off from 2 to 256 ticks, a lacking source asked again
    /// after 16 other fetches or 50 ticks, 16 requests in flight and 4 per
    /// source, 6000 ticks of grace, and 1024 chunks a call.
    fn default() -> Self {
        Self {
            overtaken: 4,
            backoff_ticks: 2,
            max_backoff_ticks: 256,
            recheck_fetches: 16,
            recheck_ticks: 50,
            window: 16,
            per_source: 4,
            grace_ticks: 6_000,
            step: 1_024,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Blob {
    manifest: Option<Manifest>,
    /// Who pins it: a worker and its holder, with the pin's number.
    holders: BTreeMap<(WorkerId, Holder), PinNumber>,
    /// The store's tick at which the last holder unpinned it.
    idle_since: Option<u64>,
    sources: BTreeSet<WorkerId>,
    /// How many chunks of the manifest, from the first, are looked at:
    /// their uses are recorded, and they are missing or stored.
    scanned: usize,
    /// The missing ones, each at its first position.
    missing: BTreeSet<(usize, Hash)>,
    /// Whether it was reported complete, and is so still.
    complete: bool,
}

impl Blob {
    /// Whether every chunk is looked at.
    fn is_scanned(&self) -> bool {
        self.manifest
            .as_ref()
            .is_some_and(|m| self.scanned == m.chunks.len())
    }
}

/// One replica's blobs: which it keeps, for whom, and which items it has,
/// wants or is fetching. A plain state machine over a [`Storage`].
///
/// **The work of one call is bounded.** Only two things walk over the
/// chunks of a blob: the scan of a new manifest, which records what the
/// blob uses and what it lacks, and the removal of a collected blob. Each
/// looks at no more than [`BlobConfig::step`] chunks in one call and goes
/// on where it stopped: [`busy`](Self::busy) tells that the scan has more
/// to do, with the next [`poll`](Self::poll), and
/// [`collecting`](Self::collecting) that the removal has, with the next
/// [`collect`](Self::collect). Every other input looks its items up.
#[derive(Clone, Debug)]
pub struct BlobStore<S> {
    id: WorkerId,
    config: BlobConfig,
    storage: S,
    blobs: BTreeMap<BlobId, Blob>,
    /// Collected blobs, whose last `scanned` chunks are yet to be removed
    /// from the uses, from the end.
    leaving: BTreeMap<BlobId, Blob>,
    /// The pins of other workers' holders that ended within the last
    /// `grace_ticks` ticks: the number, and the tick. A pin that comes late,
    /// over another link than its unpin, finds that it ended.
    ended: BTreeMap<(BlobId, WorkerId, Holder), (PinNumber, u64)>,
    /// Which blobs, kept or leaving, use an item as a chunk, and the first
    /// position of each, as far as they are scanned.
    uses: BTreeSet<(Hash, BlobId, usize)>,
    /// The blobs kept whose scan is not done.
    scans: BTreeSet<BlobId>,
    /// The pinned blobs that are not complete.
    pulling: BTreeSet<BlobId>,
    /// The blobs that became complete, to report.
    completed: BTreeSet<BlobId>,
    wants: BTreeMap<Hash, Want>,
    /// The items with a request out.
    asked: BTreeSet<Hash>,
    sources: BTreeMap<WorkerId, Source>,
    /// (source, item) pairs not to ask for, until the count of fetched
    /// items, or of ticks, reaches the numbers given.
    lacks: BTreeMap<(WorkerId, Hash), (u64, u64)>,
    /// The ticks run so far.
    ticks: u64,
    /// Items fetched so far.
    fetched: u64,
    /// Requests sent so far.
    requests: u64,
    /// Failures of a source for an item so far, each of which has its
    /// number: see [`BlobStore::failures`].
    failures: u64,
}

impl<S: Storage> BlobStore<S> {
    /// A store on worker `id` over `storage`. Items already in `storage`
    /// are served, and kept only while a pinned blob uses them.
    pub fn new(id: WorkerId, config: BlobConfig, storage: S) -> Self {
        Self {
            id,
            config,
            storage,
            blobs: BTreeMap::new(),
            leaving: BTreeMap::new(),
            ended: BTreeMap::new(),
            uses: BTreeSet::new(),
            scans: BTreeSet::new(),
            pulling: BTreeSet::new(),
            completed: BTreeSet::new(),
            wants: BTreeMap::new(),
            asked: BTreeSet::new(),
            sources: BTreeMap::new(),
            lacks: BTreeMap::new(),
            ticks: 0,
            fetched: 0,
            requests: 0,
            failures: 0,
        }
    }

    /// The ticks run so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// The storage.
    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// The storage, for a caller that stores items itself: it tells this
    /// store of each with [`stored`](Self::stored) or
    /// [`checked`](Self::checked).
    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.storage
    }

    /// Cuts `data` into chunks of `chunk_size` bytes, stores it and pins it
    /// for `holder`. `sources` are the blob's other replicas. Returns the
    /// manifest; the caller pins the blob on the other replicas
    /// ([`BlobMessage::Pin`]).
    pub fn put(
        &mut self,
        data: &[u8],
        chunk_size: u32,
        holder: &[u8],
        sources: &[WorkerId],
    ) -> Result<Manifest, Error> {
        let (manifest, chunks) = Manifest::split(data, chunk_size)?;
        self.put_chunks(&manifest, chunks, holder, sources)?;
        Ok(manifest)
    }

    /// Stores a blob given as its manifest and its chunks, checking each
    /// chunk, and pins it for `holder`.
    pub fn put_chunks(
        &mut self,
        manifest: &Manifest,
        chunks: Vec<Vec<u8>>,
        holder: &[u8],
        sources: &[WorkerId],
    ) -> Result<BlobId, Error> {
        if chunks.len() != manifest.chunks.len() {
            return Err(Error::CorruptChunk {
                index: chunks.len().min(manifest.chunks.len()),
            });
        }
        if let Some(index) = chunks
            .iter()
            .zip(manifest.chunks.iter())
            .position(|(c, h)| chunk_hash(c) != *h)
        {
            return Err(Error::CorruptChunk { index });
        }
        for (c, h) in chunks.into_iter().zip(manifest.chunks.iter()) {
            self.storage.put(*h, c);
            self.stored(h);
        }
        let id = manifest.id();
        self.pin(id, Some(manifest.clone()), holder, sources)?;
        Ok(id)
    }

    /// The caller stored the item under `hash` in the
    /// [`storage`](Self::storage_mut): no blob lacks it any more.
    pub fn stored(&mut self, hash: &Hash) {
        if !self.storage.contains(hash) {
            return;
        }
        for (id, position) in self.users(hash) {
            let Some(b) = self.blobs.get_mut(&id).or(self.leaving.get_mut(&id)) else {
                continue;
            };
            if b.missing.remove(&(position, *hash)) {
                self.update(id);
            }
        }
        if self.need(hash).is_none() {
            self.forget(hash);
        }
    }

    /// The blobs this store keeps, pinned or within their grace period.
    pub fn blobs(&self) -> impl Iterator<Item = BlobId> + '_ {
        self.blobs.keys().copied()
    }

    /// Whether this store keeps `blob`.
    pub fn keeps(&self, blob: BlobId) -> bool {
        self.blobs.contains_key(&blob)
    }

    /// The manifest of `blob`, once known.
    pub fn manifest(&self, blob: BlobId) -> Option<&Manifest> {
        self.blobs.get(&blob)?.manifest.as_ref()
    }

    /// Whether every chunk of `blob` is stored here. Looks at each chunk
    /// while the blob's scan is not done.
    pub fn is_complete(&self, blob: BlobId) -> bool {
        self.blobs.get(&blob).is_some_and(|b| {
            b.complete
                || (!b.is_scanned()
                    && b.manifest
                        .as_ref()
                        .is_some_and(|m| m.chunks.iter().all(|h| self.storage.contains(h))))
        })
    }

    /// Whether `blob` is scanned and every chunk of it is stored here.
    pub fn is_settled(&self, blob: BlobId) -> bool {
        self.blobs.get(&blob).is_some_and(|b| b.complete)
    }

    /// The chunks of `blob` stored here, and how many it has; `None` until
    /// the manifest is known.
    pub fn progress(&self, blob: BlobId) -> Option<(usize, usize)> {
        let m = self.manifest(blob)?;
        let have = m.chunks.iter().filter(|h| self.storage.contains(h)).count();
        Some((have, m.chunks.len()))
    }

    /// Where the item stored under `hash` stands.
    pub fn item(&self, hash: &Hash) -> ItemState {
        if self.storage.contains(hash) {
            return ItemState::Have;
        }
        match self.wants.get(hash).and_then(|w| w.asked) {
            Some(a) => ItemState::Fetching {
                from: a.from,
                since: a.since,
                request: a.order,
            },
            None if self.need(hash).is_some() => ItemState::Want,
            None => ItemState::None,
        }
    }

    /// Whether no blob kept here, or still being removed, uses the item
    /// stored under `hash`, as far as the blobs are scanned.
    pub fn is_unused(&self, hash: &Hash) -> bool {
        let id = BlobId(*hash);
        !self.blobs.contains_key(&id)
            && !self.leaving.contains_key(&id)
            && self.users(hash).is_empty()
    }

    /// The whole blob, if every chunk is stored here.
    pub fn read(&self, blob: BlobId) -> Option<Vec<u8>> {
        let m = self.manifest(blob)?;
        let mut out = Vec::with_capacity(usize::try_from(m.size).ok()?);
        for h in m.chunks.iter() {
            out.extend(self.storage.get(h)?);
        }
        Some(out)
    }

    /// The view changed: every source may be asked again for the items it
    /// lacked.
    pub fn view_changed(&mut self) -> Vec<BlobOutput> {
        self.lacks.clear();
        let mut out = Vec::new();
        self.schedule(&mut out);
        out
    }

    /// Forgets the item stored under `hash`, which turned out to be lost or
    /// damaged in the storage. Every pinned blob that uses it wants it
    /// again, and pulls it from its sources.
    pub fn lost(&mut self, hash: &Hash) {
        self.storage.remove(hash);
        if let Some(m) = self.manifest(BlobId(*hash)).map(Manifest::encode) {
            // The manifest is known here: store it again.
            self.storage.put(*hash, m);
        }
        for (id, position) in self.users(hash) {
            if let Some(b) = self.blobs.get_mut(&id).or(self.leaving.get_mut(&id)) {
                b.missing.insert((position, *hash));
                self.update(id);
            }
        }
    }

    /// Runs one tick: sends the requests that the back-offs and rechecks
    /// held back. Call it at a steady pace, such as every 100 ms.
    pub fn tick(&mut self) -> Vec<BlobOutput> {
        self.ticks += 1;
        self.poll()
    }

    /// Goes on with the scan, and sends the requests that can go out now,
    /// without counting a tick: after pins or losses, so that fetches start
    /// at once.
    pub fn poll(&mut self) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        self.scan();
        self.schedule(&mut out);
        out
    }

    /// Whether a blob kept here is not scanned to its end: the next
    /// [`poll`](Self::poll) goes on.
    pub fn busy(&self) -> bool {
        !self.scans.is_empty()
    }

    /// Whether a collected blob is not removed to its end: the next
    /// [`collect`](Self::collect) goes on.
    pub fn collecting(&self) -> bool {
        !self.leaving.is_empty()
    }

    /// Handles a message from `from`. Returns the messages to send and the
    /// events to report.
    pub fn handle(&mut self, from: WorkerId, msg: BlobMessage) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        if let BlobMessage::Item { hash, request, .. }
        | BlobMessage::Missing { hash, request, .. } = &msg
        {
            self.overtake(from, hash, *request);
        }
        match msg {
            BlobMessage::Pin {
                blob,
                manifest,
                holder,
                number,
                sources,
            } => {
                let pinner = Pinner {
                    worker: from,
                    holder: holder.clone(),
                    number,
                };
                let ended = self.ended.get(&(blob, from, holder.clone()));
                let late = ended.is_some_and(|(n, _)| n.covers(number));
                if late || self.pin_for(pinner, blob, manifest, &sources).is_ok() {
                    out.push(self.says(from, blob, holder, number));
                }
            }
            BlobMessage::Unpin {
                blob,
                holder,
                number,
            } => {
                self.unpin_for(blob, (from, holder.clone()), |n| number.covers(n));
                let end = (number, self.ticks);
                let ended = self.ended.entry((blob, from, holder.clone()));
                let ended = ended.or_insert(end);
                if !ended.0.covers(number) {
                    *ended = end;
                }
                out.push(self.says(from, blob, holder, number));
            }
            BlobMessage::Pinned {
                blob,
                holder,
                number,
            } => {
                out.push(BlobOutput::Event(BlobEvent::Pinned {
                    by: from,
                    blob,
                    holder,
                    number,
                }));
            }
            BlobMessage::Unpinned {
                blob,
                holder,
                number,
            } => {
                out.push(BlobOutput::Event(BlobEvent::Unpinned {
                    by: from,
                    blob,
                    holder,
                    number,
                }));
            }
            BlobMessage::Get { hash, request } => {
                let reply = match self.storage.get(&hash) {
                    Some(bytes) => BlobMessage::Item {
                        hash,
                        request,
                        bytes,
                    },
                    None => BlobMessage::Missing {
                        hash,
                        request,
                        sources: self.named(&hash, |_| true),
                    },
                };
                out.push(BlobOutput::Send(from, reply));
            }
            BlobMessage::Item {
                hash,
                request,
                bytes,
            } => self.receive((from, request), hash, bytes, &mut out),
            BlobMessage::Missing {
                hash,
                request,
                sources,
            } => {
                // An answer to an earlier request only names sources.
                if self.answers(&hash, (from, request)) {
                    self.lack(from, hash);
                    self.spend(from, &hash);
                    self.unask(&hash, Some(request));
                }
                self.learn(&hash, &sources);
            }
        }
        self.scan();
        self.schedule(&mut out);
        out
    }

    /// The item `from` sent for `hash`, answering request `request`, could
    /// not be stored here: the request ends, and `from` is not asked for
    /// the item again for a while, as after `missing`.
    pub fn unkept(&mut self, from: WorkerId, hash: Hash, request: u64) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        if self.answers(&hash, (from, request)) {
            self.lack(from, hash);
            self.spend(from, &hash);
            self.unask(&hash, Some(request));
        }
        self.schedule(&mut out);
        out
    }

    /// Takes in the answer of `from` to its request `request` for `hash`,
    /// whose item the caller checked against its hash and, unless it is
    /// corrupt, put in the [`storage`](Self::storage_mut). For a caller
    /// that checks and stores items away from this state machine;
    /// [`handle`](Self::handle) with [`BlobMessage::Item`] does both here.
    pub fn checked(
        &mut self,
        from: WorkerId,
        hash: Hash,
        request: u64,
        item: Checked,
    ) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        self.overtake(from, &hash, request);
        match self.need_or_asked(&hash) {
            Some(need) => self.take((from, request), hash, need, item, &mut out),
            // It came too late for the one who wanted it.
            None => self.stored(&hash),
        }
        self.scan();
        self.schedule(&mut out);
        out
    }
}

#[cfg(test)]
mod tests;
