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
//! - **Retries.** A request unanswered after `timeout` counts as a failure
//!   of its source and goes to another. A source that failed waits out a
//!   back-off that doubles with every failure in a row. A source that
//!   answered [`Missing`](BlobMessage::Missing), or sent an item that does
//!   not match its hash, is not asked for that item again for `recheck`.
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
//! a blob, [`BlobStore::collect`] removes it after a grace period, and with
//! it every item no remaining blob uses (chunks are shared between blobs
//! with equal chunks). A pinned blob is never removed, and pinning it again
//! within the grace period keeps it.
//!
//! Nothing here reads a clock or sends a message: every call takes the
//! caller's time, in one unit, and returns the messages to send.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use noxerve_placement::WorkerId;

use crate::Error;

/// The chunk size: 1 MiB. Also the largest chunk size a manifest may use.
pub const CHUNK_SIZE: u32 = 1 << 20;

/// BLAKE3 key-derivation context for blob ids.
const MANIFEST_CONTEXT: &str = "noxerve 2026 blob manifest";

/// A 32-byte BLAKE3 hash.
pub type Hash = [u8; 32];

/// Names whoever pins a blob. Opaque to the store.
pub type Holder = Vec<u8>;

/// A blob's address: the BLAKE3 hash of its manifest, derived with the
/// context `"noxerve 2026 blob manifest"`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobId(pub Hash);

impl fmt::Debug for BlobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobId(")?;
        for b in &self.0[..6] {
            write!(f, "{b:02x}")?;
        }
        write!(f, "..)")
    }
}

impl fmt::Display for BlobId {
    /// The id as 64 lowercase hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl std::str::FromStr for BlobId {
    type Err = Error;

    /// Reads 64 hexadecimal digits, in either case.
    fn from_str(text: &str) -> Result<Self, Error> {
        let text = text.as_bytes();
        if text.len() != 64 {
            return Err(Error::BadBlobId);
        }
        let digit = |c: u8| (c as char).to_digit(16).ok_or(Error::BadBlobId);
        let mut id = [0u8; 32];
        for (i, pair) in text.as_chunks::<2>().0.iter().enumerate() {
            id[i] = u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).expect("two hex digits");
        }
        Ok(BlobId(id))
    }
}

/// The hash of one chunk: plain BLAKE3.
pub fn chunk_hash(bytes: &[u8]) -> Hash {
    *blake3::hash(bytes).as_bytes()
}

fn check_chunk_size(size: u32) -> Result<(), Error> {
    if size == 0 || size > CHUNK_SIZE {
        return Err(Error::ChunkSize {
            size,
            max: CHUNK_SIZE,
        });
    }
    Ok(())
}

/// What a blob is made of: its size, its chunk size and the hash of every
/// chunk, in order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Manifest {
    size: u64,
    chunk_size: u32,
    chunks: Vec<Hash>,
}

impl Manifest {
    /// Cuts `data` into chunks of `chunk_size` bytes (the last may be
    /// shorter), and returns the manifest and the chunks.
    pub fn split(data: &[u8], chunk_size: u32) -> Result<(Self, Vec<Vec<u8>>), Error> {
        check_chunk_size(chunk_size)?;
        let chunks: Vec<Vec<u8>> = data
            .chunks(chunk_size as usize)
            .map(<[u8]>::to_vec)
            .collect();
        let manifest = Self {
            size: data.len() as u64,
            chunk_size,
            chunks: chunks.iter().map(|c| chunk_hash(c)).collect(),
        };
        Ok((manifest, chunks))
    }

    /// A manifest from its parts, for a writer that hashed the chunks as
    /// they went by. Refuses the parts [`Manifest::decode`] refuses.
    pub fn from_parts(size: u64, chunk_size: u32, chunks: Vec<Hash>) -> Result<Self, Error> {
        check_chunk_size(chunk_size)?;
        if chunks.len() as u64 != size.div_ceil(u64::from(chunk_size)) {
            return Err(Error::BadManifest);
        }
        Ok(Self {
            size,
            chunk_size,
            chunks,
        })
    }

    /// The blob's size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The size of every chunk but the last.
    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }

    /// The chunks' hashes, in order.
    pub fn chunks(&self) -> &[Hash] {
        &self.chunks
    }

    /// The blob's id.
    pub fn id(&self) -> BlobId {
        let mut h = blake3::Hasher::new_derive_key(MANIFEST_CONTEXT);
        h.update(&self.encode());
        BlobId(*h.finalize().as_bytes())
    }

    /// The manifest's bytes: the size (8 bytes, little-endian), the chunk
    /// size (4 bytes, little-endian), then the chunk hashes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + 32 * self.chunks.len());
        out.extend(self.size.to_le_bytes());
        out.extend(self.chunk_size.to_le_bytes());
        for c in &self.chunks {
            out.extend(c);
        }
        out
    }

    /// Reads a manifest. Refuses a chunk size of 0 or above [`CHUNK_SIZE`],
    /// and a number of hashes that is not `⌈size / chunk size⌉`.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let (size, rest) = bytes.split_first_chunk::<8>().ok_or(Error::BadManifest)?;
        let (chunk_size, rest) = rest.split_first_chunk::<4>().ok_or(Error::BadManifest)?;
        let size = u64::from_le_bytes(*size);
        let chunk_size = u32::from_le_bytes(*chunk_size);
        check_chunk_size(chunk_size).map_err(|_| Error::BadManifest)?;
        let (chunks, tail) = rest.as_chunks::<32>();
        if !tail.is_empty() || chunks.len() as u64 != size.div_ceil(u64::from(chunk_size)) {
            return Err(Error::BadManifest);
        }
        Ok(Self {
            size,
            chunk_size,
            chunks: chunks.to_vec(),
        })
    }
}

/// Where a replica keeps manifests and chunks, by hash: a manifest under
/// its blob's id, a chunk under its own hash. Everything put here has been
/// checked against its hash.
pub trait Storage {
    /// The bytes stored under `hash`.
    fn get(&self, hash: &Hash) -> Option<Vec<u8>>;
    /// Whether anything is stored under `hash`.
    fn contains(&self, hash: &Hash) -> bool;
    /// Stores `bytes` under `hash`.
    fn put(&mut self, hash: Hash, bytes: Vec<u8>);
    /// Removes what is stored under `hash`, if anything.
    fn remove(&mut self, hash: &Hash);
}

/// A [`Storage`] in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryStorage {
    items: BTreeMap<Hash, Vec<u8>>,
}

impl MemoryStorage {
    /// An empty storage.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of items stored.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The hashes stored.
    pub fn hashes(&self) -> impl Iterator<Item = &Hash> {
        self.items.keys()
    }
}

impl Storage for MemoryStorage {
    fn get(&self, hash: &Hash) -> Option<Vec<u8>> {
        self.items.get(hash).cloned()
    }
    fn contains(&self, hash: &Hash) -> bool {
        self.items.contains_key(hash)
    }
    fn put(&mut self, hash: Hash, bytes: Vec<u8>) {
        self.items.insert(hash, bytes);
    }
    fn remove(&mut self, hash: &Hash) {
        self.items.remove(hash);
    }
}

/// Timing and limits of a [`BlobStore`], in the caller's time unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobConfig {
    /// How long a request may go unanswered before it counts as a failure
    /// of its source and goes to another.
    pub timeout: u64,
    /// The back-off after a source's first failure in a row; it doubles
    /// with every further one.
    pub backoff: u64,
    /// The longest back-off.
    pub max_backoff: u64,
    /// How long a source that lacked an item, or sent it corrupt, is not
    /// asked for that item again.
    pub recheck: u64,
    /// Most requests in flight in all.
    pub window: usize,
    /// Most requests in flight to one source.
    pub per_source: usize,
    /// How long a blob nobody pins is kept before it may be collected.
    pub grace: u64,
}

impl Default for BlobConfig {
    /// In milliseconds: a 2 s timeout, back-off from 250 ms to 30 s, 5 s
    /// before asking a source again for an item it lacked, 16 requests in
    /// flight and 4 per source, and 10 minutes of grace.
    fn default() -> Self {
        Self {
            timeout: 2_000,
            backoff: 250,
            max_backoff: 30_000,
            recheck: 5_000,
            window: 16,
            per_source: 4,
            grace: 600_000,
        }
    }
}

/// Messages between blob replicas, and from holders to replicas.
/// Provisional: the wire format is defined by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobMessage {
    /// From a holder: "keep this blob for me". Carries the manifest if the
    /// holder has it, and the sources to pull from. Answered with
    /// [`Pinned`](Self::Pinned).
    Pin {
        /// The blob.
        blob: BlobId,
        /// Its manifest, if known.
        manifest: Option<Manifest>,
        /// The holder.
        holder: Holder,
        /// Where to pull the blob from: its replica set, and the writer.
        sources: Vec<WorkerId>,
    },
    /// From a holder: "I no longer need this blob". Answered with
    /// [`Unpinned`](Self::Unpinned).
    Unpin {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
    },
    /// The answer to a [`Pin`](Self::Pin).
    Pinned {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
    },
    /// The answer to an [`Unpin`](Self::Unpin).
    Unpinned {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
    },
    /// "Send me the item stored under this hash": a manifest under its
    /// blob's id, or a chunk. Answered with [`Item`](Self::Item) or
    /// [`Missing`](Self::Missing).
    Get(Hash),
    /// An item.
    Item {
        /// The hash it is stored under.
        hash: Hash,
        /// Its bytes.
        bytes: Vec<u8>,
    },
    /// "I do not have this item."
    Missing(Hash),
}

/// Something the caller should know about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobEvent {
    /// Every chunk of the blob is stored here.
    Complete(BlobId),
    /// A source sent an item that does not match its hash. It was dropped.
    Corrupt {
        /// The source.
        from: WorkerId,
        /// The item's hash.
        hash: Hash,
    },
    /// A replica confirmed a pin.
    Pinned {
        /// The replica.
        by: WorkerId,
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
    },
    /// A replica confirmed an unpin.
    Unpinned {
        /// The replica.
        by: WorkerId,
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
    },
}

/// What a [`BlobStore`] asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobOutput {
    /// Send a message to a peer.
    Send(WorkerId, BlobMessage),
    /// Report an event.
    Event(BlobEvent),
}

/// Where an item stands on one replica.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    /// Stored and checked.
    Have,
    /// Needed by a pinned blob; not asked for right now.
    Want,
    /// Asked for from a source.
    Fetching {
        /// The source.
        from: WorkerId,
        /// When it was asked.
        since: u64,
    },
    /// Neither stored nor needed.
    None,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Blob {
    manifest: Option<Manifest>,
    holders: BTreeSet<Holder>,
    /// When the last holder unpinned it.
    idle_since: Option<u64>,
    sources: BTreeSet<WorkerId>,
    complete: bool,
}

/// An item a pinned blob needs and this replica lacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Want {
    /// A manifest, rather than a chunk.
    manifest: bool,
    sources: BTreeSet<WorkerId>,
    /// The source asked, and when.
    asked: Option<(WorkerId, u64)>,
    /// Sources asked for it before.
    tried: BTreeSet<WorkerId>,
    /// The lowest position of the chunk in a blob that needs it, so that
    /// chunks are fetched roughly in order and a reader can start early.
    position: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Source {
    /// Failures in a row.
    failures: u32,
    /// Not asked before this time.
    until: u64,
    in_flight: usize,
}

/// One replica's blobs: which it keeps, for whom, and which items it has,
/// wants or is fetching. A plain state machine over a [`Storage`].
#[derive(Clone, Debug)]
pub struct BlobStore<S> {
    id: WorkerId,
    config: BlobConfig,
    storage: S,
    blobs: BTreeMap<BlobId, Blob>,
    wants: BTreeMap<Hash, Want>,
    sources: BTreeMap<WorkerId, Source>,
    /// (source, item) pairs not to ask for, until the time given.
    lacks: BTreeMap<(WorkerId, Hash), u64>,
    /// Whether pins, manifests or stored items changed since the wants
    /// were last brought up to date.
    dirty: bool,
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
            wants: BTreeMap::new(),
            sources: BTreeMap::new(),
            lacks: BTreeMap::new(),
            dirty: false,
        }
    }

    /// The worker this store belongs to.
    pub fn id(&self) -> WorkerId {
        self.id
    }

    /// The storage.
    pub fn storage(&self) -> &S {
        &self.storage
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
            .zip(&manifest.chunks)
            .position(|(c, h)| chunk_hash(c) != *h)
        {
            return Err(Error::CorruptChunk { index });
        }
        for (c, h) in chunks.into_iter().zip(&manifest.chunks) {
            self.storage.put(*h, c);
        }
        let id = manifest.id();
        self.pin(id, Some(manifest.clone()), holder, sources)?;
        Ok(id)
    }

    /// Pins `blob` for `holder`, and pulls whatever of it is missing from
    /// `sources`. The manifest, if given, must hash to `blob`; without it,
    /// the manifest is pulled first.
    pub fn pin(
        &mut self,
        blob: BlobId,
        manifest: Option<Manifest>,
        holder: &[u8],
        sources: &[WorkerId],
    ) -> Result<(), Error> {
        if manifest.as_ref().is_some_and(|m| m.id() != blob) {
            return Err(Error::ManifestMismatch);
        }
        let b = self.blobs.entry(blob).or_default();
        b.holders.insert(holder.to_vec());
        self.dirty = true;
        b.idle_since = None;
        b.sources
            .extend(sources.iter().copied().filter(|&s| s != self.id));
        if b.manifest.is_none() {
            let m = manifest.or_else(|| {
                self.storage
                    .get(&blob.0)
                    .and_then(|bytes| Manifest::decode(&bytes).ok())
                    .filter(|m| m.id() == blob)
            });
            if let Some(m) = m {
                self.storage.put(blob.0, m.encode());
                b.manifest = Some(m);
            }
        }
        Ok(())
    }

    /// Unpins `blob` for `holder`. Returns whether the holder had pinned
    /// it. Once nobody pins the blob, it is collected after the grace
    /// period.
    pub fn unpin(&mut self, blob: BlobId, holder: &[u8], now: u64) -> bool {
        let Some(b) = self.blobs.get_mut(&blob) else {
            return false;
        };
        let had = b.holders.remove(holder);
        self.dirty = true;
        if had && b.holders.is_empty() {
            b.idle_since = Some(now);
        }
        had
    }

    /// Whether anyone pins `blob` here.
    pub fn is_pinned(&self, blob: BlobId) -> bool {
        self.blobs.get(&blob).is_some_and(|b| !b.holders.is_empty())
    }

    /// The holders pinning `blob` here.
    pub fn holders(&self, blob: BlobId) -> impl Iterator<Item = &[u8]> {
        self.blobs
            .get(&blob)
            .into_iter()
            .flat_map(|b| b.holders.iter().map(Vec::as_slice))
    }

    /// The blobs this store keeps, pinned or within their grace period.
    pub fn blobs(&self) -> impl Iterator<Item = BlobId> + '_ {
        self.blobs.keys().copied()
    }

    /// The manifest of `blob`, once known.
    pub fn manifest(&self, blob: BlobId) -> Option<&Manifest> {
        self.blobs.get(&blob)?.manifest.as_ref()
    }

    /// Whether every chunk of `blob` is stored here.
    pub fn is_complete(&self, blob: BlobId) -> bool {
        self.manifest(blob)
            .is_some_and(|m| m.chunks.iter().all(|h| self.storage.contains(h)))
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
        match self.wants.get(hash) {
            Some(Want {
                asked: Some((from, since)),
                ..
            }) => ItemState::Fetching {
                from: *from,
                since: *since,
            },
            Some(_) => ItemState::Want,
            None => ItemState::None,
        }
    }

    /// The whole blob, if every chunk is stored here.
    pub fn read(&self, blob: BlobId) -> Option<Vec<u8>> {
        let m = self.manifest(blob)?;
        let mut out = Vec::with_capacity(usize::try_from(m.size).ok()?);
        for h in &m.chunks {
            out.extend(self.storage.get(h)?);
        }
        Some(out)
    }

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
            let before = b.sources.len();
            b.sources
                .extend(sources.iter().copied().filter(|&s| s != me));
            if b.sources.len() != before {
                self.dirty = true;
            }
        }
    }

    /// Notes that part of an answer from `from` to the request for `hash`
    /// arrived: the request's timeout starts again, so a large item on a
    /// slow link is not taken for a lost one.
    pub fn touch(&mut self, from: WorkerId, hash: &Hash, now: u64) {
        if let Some(w) = self.wants.get_mut(hash)
            && let Some((asked, since)) = &mut w.asked
            && *asked == from
        {
            *since = (*since).max(now);
        }
    }

    /// Forgets the item stored under `hash`, which turned out to be lost or
    /// damaged in the storage. Every pinned blob that uses it wants it
    /// again, and pulls it from its sources.
    pub fn lost(&mut self, hash: &Hash) {
        self.storage.remove(hash);
        for (id, b) in &mut self.blobs {
            if id.0 == *hash {
                // The manifest is known here: store it again.
                if let Some(m) = &b.manifest {
                    self.storage.put(*hash, m.encode());
                }
            } else if b.manifest.as_ref().is_some_and(|m| m.chunks.contains(hash)) {
                b.complete = false;
            }
        }
        self.dirty = true;
    }

    /// Times out unanswered requests and sends new ones. Call it
    /// regularly, for example every `timeout / 4`.
    pub fn tick(&mut self, now: u64) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        self.schedule(now, &mut out);
        out
    }

    /// Handles a message from `from`. Returns the messages to send and the
    /// events to report.
    pub fn handle(&mut self, from: WorkerId, msg: BlobMessage, now: u64) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        match msg {
            BlobMessage::Pin {
                blob,
                manifest,
                holder,
                sources,
            } => {
                if self.pin(blob, manifest, &holder, &sources).is_ok() {
                    out.push(BlobOutput::Send(from, BlobMessage::Pinned { blob, holder }));
                }
            }
            BlobMessage::Unpin { blob, holder } => {
                self.unpin(blob, &holder, now);
                out.push(BlobOutput::Send(
                    from,
                    BlobMessage::Unpinned { blob, holder },
                ));
            }
            BlobMessage::Pinned { blob, holder } => {
                out.push(BlobOutput::Event(BlobEvent::Pinned {
                    by: from,
                    blob,
                    holder,
                }));
            }
            BlobMessage::Unpinned { blob, holder } => {
                out.push(BlobOutput::Event(BlobEvent::Unpinned {
                    by: from,
                    blob,
                    holder,
                }));
            }
            BlobMessage::Get(hash) => {
                let reply = match self.storage.get(&hash) {
                    Some(bytes) => BlobMessage::Item { hash, bytes },
                    None => BlobMessage::Missing(hash),
                };
                out.push(BlobOutput::Send(from, reply));
            }
            BlobMessage::Item { hash, bytes } => self.receive(from, hash, bytes, now, &mut out),
            BlobMessage::Missing(hash) => {
                self.lacks.insert((from, hash), now + self.config.recheck);
                self.unask(&hash, Some(from));
            }
        }
        self.schedule(now, &mut out);
        out
    }

    /// Removes every blob nobody has pinned for the grace period, and the
    /// items no remaining blob uses. Returns the blobs removed. Never
    /// removes a pinned blob or anything it uses.
    pub fn collect(&mut self, now: u64) -> Vec<BlobId> {
        let grace = self.config.grace;
        let gone: Vec<BlobId> = self
            .blobs
            .iter()
            .filter(|(_, b)| {
                b.holders.is_empty() && b.idle_since.is_some_and(|t| now >= t.saturating_add(grace))
            })
            .map(|(&id, _)| id)
            .collect();
        let removed: Vec<(BlobId, Blob)> = gone
            .iter()
            .filter_map(|id| Some((*id, self.blobs.remove(id)?)))
            .collect();
        let kept: BTreeSet<Hash> = self
            .blobs
            .iter()
            .flat_map(|(id, b)| {
                std::iter::once(id.0).chain(b.manifest.iter().flat_map(|m| m.chunks.clone()))
            })
            .collect();
        for (id, b) in &removed {
            for h in std::iter::once(id.0).chain(b.manifest.iter().flat_map(|m| m.chunks.clone())) {
                if !kept.contains(&h) {
                    self.storage.remove(&h);
                }
            }
        }
        self.dirty = true;
        gone
    }

    /// Takes in an item from `from`: stores it if it is wanted and matches
    /// its hash, or drops it.
    fn receive(
        &mut self,
        from: WorkerId,
        hash: Hash,
        bytes: Vec<u8>,
        now: u64,
        out: &mut Vec<BlobOutput>,
    ) {
        let Some(want) = self.wants.get(&hash) else {
            return;
        };
        let manifest = if want.manifest {
            match Manifest::decode(&bytes) {
                Ok(m) if m.id().0 == hash => Some(m),
                _ => {
                    self.corrupt(from, hash, now, out);
                    return;
                }
            }
        } else {
            if chunk_hash(&bytes) != hash {
                self.corrupt(from, hash, now, out);
                return;
            }
            None
        };
        self.unask(&hash, None);
        self.wants.remove(&hash);
        self.storage.put(hash, bytes);
        self.dirty = true;
        if let Some(s) = self.sources.get_mut(&from) {
            s.failures = 0;
            s.until = 0;
        }
        if let Some(m) = manifest
            && let Some(b) = self.blobs.get_mut(&BlobId(hash))
        {
            b.manifest = Some(m);
        }
    }

    fn corrupt(&mut self, from: WorkerId, hash: Hash, now: u64, out: &mut Vec<BlobOutput>) {
        out.push(BlobOutput::Event(BlobEvent::Corrupt { from, hash }));
        self.lacks.insert((from, hash), now + self.config.recheck);
        self.unask(&hash, Some(from));
        self.fail(from, now);
    }

    /// Counts a failure of `source` and starts its back-off.
    fn fail(&mut self, source: WorkerId, now: u64) {
        let c = self.config;
        let s = self.sources.entry(source).or_default();
        s.failures = s.failures.saturating_add(1);
        let backoff = c
            .backoff
            .saturating_mul(1 << (s.failures - 1).min(32))
            .min(c.max_backoff);
        s.until = now.saturating_add(backoff);
    }

    /// Forgets the request for `hash`, if it went to `only` (or to anyone,
    /// for `None`).
    fn unask(&mut self, hash: &Hash, only: Option<WorkerId>) {
        let Some(w) = self.wants.get_mut(hash) else {
            return;
        };
        if let Some((from, _)) = w.asked
            && only.is_none_or(|o| o == from)
        {
            w.asked = None;
            if let Some(s) = self.sources.get_mut(&from) {
                s.in_flight = s.in_flight.saturating_sub(1);
            }
        }
    }

    /// Brings the wants up to date with the pinned blobs and the storage,
    /// and reports blobs that became complete.
    fn refresh(&mut self) -> Vec<BlobId> {
        let mut needed: BTreeMap<Hash, (bool, BTreeSet<WorkerId>, usize)> = BTreeMap::new();
        let mut complete = Vec::new();
        for (&id, b) in &mut self.blobs {
            if b.complete {
                continue;
            }
            match &b.manifest {
                Some(m) => {
                    let mut missing = m
                        .chunks
                        .iter()
                        .enumerate()
                        .filter(|(_, h)| !self.storage.contains(h))
                        .peekable();
                    if missing.peek().is_none() {
                        b.complete = true;
                        complete.push(id);
                        continue;
                    }
                    if b.holders.is_empty() {
                        continue;
                    }
                    for (i, h) in missing {
                        let n = needed.entry(*h).or_insert((false, BTreeSet::new(), i));
                        n.1.extend(&b.sources);
                        n.2 = n.2.min(i);
                    }
                }
                None if !b.holders.is_empty() => {
                    let n = needed.entry(id.0).or_default();
                    n.0 = true;
                    n.1.extend(&b.sources);
                }
                None => {}
            }
        }
        let stale: Vec<Hash> = self
            .wants
            .keys()
            .filter(|h| !needed.contains_key(*h))
            .copied()
            .collect();
        for h in stale {
            self.unask(&h, None);
            self.wants.remove(&h);
        }
        for (h, (manifest, sources, position)) in needed {
            let w = self.wants.entry(h).or_default();
            w.manifest = manifest;
            w.sources = sources;
            w.position = position;
        }
        complete
    }

    /// Times out requests, then asks sources for wanted items, manifests
    /// first, up to the window.
    fn schedule(&mut self, now: u64, out: &mut Vec<BlobOutput>) {
        self.lacks.retain(|_, until| *until > now);
        if std::mem::take(&mut self.dirty) {
            for id in self.refresh() {
                out.push(BlobOutput::Event(BlobEvent::Complete(id)));
            }
        }
        let timeout = self.config.timeout;
        let late: Vec<(Hash, WorkerId)> = self
            .wants
            .iter()
            .filter_map(|(h, w)| {
                let (from, at) = w.asked?;
                (now >= at.saturating_add(timeout)).then_some((*h, from))
            })
            .collect();
        for (h, from) in late {
            self.unask(&h, Some(from));
            self.fail(from, now);
        }
        let mut in_flight = self.wants.values().filter(|w| w.asked.is_some()).count();
        if in_flight >= self.config.window {
            return;
        }
        let mut order: Vec<(bool, usize, Hash)> = self
            .wants
            .iter()
            .filter(|(_, w)| w.asked.is_none())
            .map(|(h, w)| (!w.manifest, w.position, *h))
            .collect();
        order.sort_unstable();
        let order = order.into_iter().map(|(_, _, h)| h);
        for h in order {
            if in_flight >= self.config.window {
                break;
            }
            let Some(source) = self.pick(&h, now) else {
                continue;
            };
            let w = self.wants.get_mut(&h).expect("wanted");
            w.asked = Some((source, now));
            w.tried.insert(source);
            self.sources.entry(source).or_default().in_flight += 1;
            in_flight += 1;
            out.push(BlobOutput::Send(source, BlobMessage::Get(h)));
        }
    }

    /// The source to ask for `hash` now, if any is free: untried before
    /// tried, then fewest failures, then least busy, then spread by hash.
    fn pick(&self, hash: &Hash, now: u64) -> Option<WorkerId> {
        let w = self.wants.get(hash)?;
        let spread = u64::from_le_bytes(*hash.first_chunk::<8>()?);
        w.sources
            .iter()
            .copied()
            .filter(|&p| p != self.id && !self.lacks.contains_key(&(p, *hash)))
            .filter(|p| {
                self.sources
                    .get(p)
                    .is_none_or(|s| s.until <= now && s.in_flight < self.config.per_source)
            })
            .min_by_key(|&p| {
                let s = self.sources.get(&p).copied().unwrap_or_default();
                (w.tried.contains(&p), s.failures, s.in_flight, p ^ spread)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: u32 = 1024;

    fn config() -> BlobConfig {
        BlobConfig {
            timeout: 100,
            backoff: 50,
            max_backoff: 1_000,
            recheck: 200,
            window: 4,
            per_source: 2,
            grace: 1_000,
        }
    }

    fn store(id: WorkerId) -> BlobStore<MemoryStorage> {
        BlobStore::new(id, config(), MemoryStorage::new())
    }

    fn data(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8)
            .collect()
    }

    fn sends(out: &[BlobOutput]) -> Vec<(WorkerId, BlobMessage)> {
        out.iter()
            .filter_map(|o| match o {
                BlobOutput::Send(to, m) => Some((*to, m.clone())),
                BlobOutput::Event(_) => None,
            })
            .collect()
    }

    fn events(out: &[BlobOutput]) -> Vec<BlobEvent> {
        out.iter()
            .filter_map(|o| match o {
                BlobOutput::Event(e) => Some(e.clone()),
                BlobOutput::Send(..) => None,
            })
            .collect()
    }

    /// Delivers every message at once until none is left. Returns the
    /// events, by the store that reported them.
    fn pump(
        stores: &mut BTreeMap<WorkerId, BlobStore<MemoryStorage>>,
        from: WorkerId,
        out: Vec<BlobOutput>,
        now: u64,
    ) -> Vec<(WorkerId, BlobEvent)> {
        let mut queue: Vec<(WorkerId, WorkerId, BlobMessage)> = sends(&out)
            .into_iter()
            .map(|(to, m)| (from, to, m))
            .collect();
        let mut seen: Vec<(WorkerId, BlobEvent)> =
            events(&out).into_iter().map(|e| (from, e)).collect();
        while !queue.is_empty() {
            let (from, to, msg) = queue.remove(0);
            let Some(s) = stores.get_mut(&to) else {
                continue;
            };
            let out = s.handle(from, msg, now);
            seen.extend(events(&out).into_iter().map(|e| (to, e)));
            queue.extend(sends(&out).into_iter().map(|(t, m)| (to, t, m)));
        }
        seen
    }

    #[test]
    fn manifests_round_trip_and_name_the_blob() {
        let d = data(5_000, 1);
        let (m, chunks) = Manifest::split(&d, SMALL).unwrap();
        assert_eq!(m.size(), 5_000);
        assert_eq!(m.chunks().len(), 5);
        assert_eq!(chunks.concat(), d);
        assert_eq!(chunks[4].len(), 5_000 - 4 * 1024);
        assert_eq!(Manifest::decode(&m.encode()), Ok(m.clone()));
        let (m2, _) = Manifest::split(&data(5_000, 2), SMALL).unwrap();
        assert_ne!(m.id(), m2.id());
        // The id is not the hash of the manifest's bytes or of a chunk.
        assert_ne!(m.id().0, chunk_hash(&m.encode()));
        let (empty, none) = Manifest::split(&[], SMALL).unwrap();
        assert!(none.is_empty() && empty.chunks().is_empty());
        assert_eq!(Manifest::decode(&empty.encode()), Ok(empty));
    }

    #[test]
    fn bad_manifests_are_refused() {
        let (m, _) = Manifest::split(&data(3_000, 1), SMALL).unwrap();
        let bytes = m.encode();
        assert_eq!(Manifest::decode(&bytes[..11]), Err(Error::BadManifest));
        assert_eq!(
            Manifest::decode(&bytes[..bytes.len() - 1]),
            Err(Error::BadManifest)
        );
        assert_eq!(
            Manifest::decode(&bytes[..bytes.len() - 32]),
            Err(Error::BadManifest),
            "too few hashes for the size"
        );
        let mut big = bytes.clone();
        big[8..12].copy_from_slice(&(CHUNK_SIZE + 1).to_le_bytes());
        assert_eq!(Manifest::decode(&big), Err(Error::BadManifest));
        assert_eq!(
            Manifest::split(&[1], 0),
            Err(Error::ChunkSize {
                size: 0,
                max: CHUNK_SIZE
            })
        );
    }

    #[test]
    fn one_mebibyte_chunks() {
        let d = data(2 * CHUNK_SIZE as usize + 17, 3);
        let (m, chunks) = Manifest::split(&d, CHUNK_SIZE).unwrap();
        assert_eq!(m.chunks().len(), 3);
        assert_eq!(chunks[0].len(), CHUNK_SIZE as usize);
        assert_eq!(chunks[2].len(), 17);
        let mut a = store(1);
        let mut stores = BTreeMap::from([(2, store(2))]);
        let id = a.put(&d, CHUNK_SIZE, b"w", &[2]).unwrap().id();
        stores.insert(1, a);
        let pin = stores.get_mut(&2).unwrap().handle(
            1,
            BlobMessage::Pin {
                blob: id,
                manifest: None,
                holder: b"w".to_vec(),
                sources: vec![1, 2],
            },
            0,
        );
        let seen = pump(&mut stores, 2, pin, 0);
        assert!(seen.contains(&(2, BlobEvent::Complete(id))));
        assert!(seen.contains(&(
            1,
            BlobEvent::Pinned {
                by: 2,
                blob: id,
                holder: b"w".to_vec()
            }
        )));
        assert_eq!(stores[&2].read(id), Some(d));
    }

    #[test]
    fn a_replica_pulls_a_blob_and_rejects_corrupt_chunks() {
        let d = data(4_000, 7);
        let mut a = store(1);
        let m = a.put(&d, SMALL, b"w", &[2]).unwrap();
        let id = m.id();
        assert!(a.is_complete(id));
        let mut b = store(2);
        b.pin(id, Some(m.clone()), b"w", &[1]).unwrap();
        assert_eq!(b.progress(id), Some((0, 4)));
        let out = b.tick(0);
        let asked = sends(&out);
        assert_eq!(asked.len(), 2, "two per source");
        assert!(asked.iter().all(|(to, _)| *to == 1));
        // The first answer is corrupt: refused, reported, asked again later.
        let (_, BlobMessage::Get(h)) = asked[0].clone() else {
            panic!()
        };
        let out = b.handle(
            1,
            BlobMessage::Item {
                hash: h,
                bytes: vec![0; 10],
            },
            1,
        );
        assert_eq!(events(&out), vec![BlobEvent::Corrupt { from: 1, hash: h }]);
        assert!(!b.storage().contains(&h));
        assert_eq!(b.item(&h), ItemState::Want);
        // Deliver honestly from now on.
        let mut stores = BTreeMap::from([(1, a), (2, b)]);
        for now in (0..2_000).step_by(50) {
            let out = stores.get_mut(&2).unwrap().tick(now);
            pump(&mut stores, 2, out, now);
        }
        assert_eq!(stores[&2].read(id), Some(d));
    }

    #[test]
    fn a_missing_or_silent_source_is_replaced() {
        let d = data(3_000, 9);
        let mut a = store(1);
        let m = a.put(&d, SMALL, b"w", &[]).unwrap();
        let id = m.id();
        // Source 3 has nothing; source 4 never answers.
        let mut stores = BTreeMap::from([(1, a), (3, store(3))]);
        let mut b = store(2);
        b.pin(id, None, b"r", &[1, 3, 4]).unwrap();
        stores.insert(2, b);
        for now in (0..3_000).step_by(25) {
            let out = stores.get_mut(&2).unwrap().tick(now);
            pump(&mut stores, 2, out, now);
            if stores[&2].is_complete(id) {
                break;
            }
        }
        assert_eq!(stores[&2].read(id), Some(d));
        assert!(stores[&2].sources[&4].failures > 0, "4 timed out");
    }

    #[test]
    fn a_wrong_manifest_is_refused() {
        let (m, _) = Manifest::split(&data(100, 1), SMALL).unwrap();
        let (other, _) = Manifest::split(&data(100, 2), SMALL).unwrap();
        let mut b = store(2);
        assert_eq!(
            b.pin(m.id(), Some(other.clone()), b"r", &[1]),
            Err(Error::ManifestMismatch)
        );
        b.pin(m.id(), None, b"r", &[1]).unwrap();
        let out = b.tick(0);
        assert_eq!(sends(&out), vec![(1, BlobMessage::Get(m.id().0))]);
        let out = b.handle(
            1,
            BlobMessage::Item {
                hash: m.id().0,
                bytes: other.encode(),
            },
            1,
        );
        assert!(matches!(
            events(&out)[..],
            [BlobEvent::Corrupt { from: 1, .. }]
        ));
        assert_eq!(b.manifest(m.id()), None);
        let out = b.handle(
            1,
            BlobMessage::Item {
                hash: m.id().0,
                bytes: m.encode(),
            },
            2,
        );
        assert_eq!(b.manifest(m.id()), Some(&m));
        assert!(
            sends(&out)
                .iter()
                .any(|(_, msg)| *msg == BlobMessage::Get(m.chunks()[0])),
            "chunks are asked for once the manifest is in"
        );
    }

    #[test]
    fn collection_waits_for_the_grace_period_and_spares_shared_chunks() {
        let shared = data(1024, 5);
        let mut one = shared.clone();
        one.extend(data(1024, 6));
        let mut two = shared.clone();
        two.extend(data(1024, 8));
        let mut s = store(1);
        let a = s.put(&one, SMALL, b"x", &[]).unwrap().id();
        let b = s.put(&two, SMALL, b"y", &[]).unwrap().id();
        assert_eq!(s.storage().len(), 2 + 3, "two manifests, three chunks");
        assert!(s.unpin(a, b"x", 100));
        assert!(!s.unpin(a, b"x", 100), "already unpinned");
        assert_eq!(s.collect(1_099), vec![]);
        // Pinned again within the grace period: kept.
        s.pin(a, None, b"z", &[]).unwrap();
        assert_eq!(s.collect(5_000), vec![]);
        s.unpin(a, b"z", 5_000);
        assert_eq!(s.collect(6_000), vec![a]);
        assert_eq!(s.storage().len(), 1 + 2, "b's manifest and chunks");
        assert_eq!(s.read(b), Some(two));
        assert_eq!(s.read(a), None);
    }

    #[derive(Clone, Debug)]
    enum Op {
        Put { blob: usize, holder: u8 },
        Pin { blob: usize, holder: u8 },
        Unpin { blob: usize, holder: u8 },
        Wait(u64),
        Collect,
    }

    #[test]
    fn blob_ids_read_and_print_as_hex() {
        let (m, _) = Manifest::split(&data(3_000, 9), SMALL).unwrap();
        let id = m.id();
        let text = id.to_string();
        assert_eq!(text.len(), 64);
        assert_eq!(text.parse::<BlobId>().unwrap(), id);
        assert_eq!(text.to_uppercase().parse::<BlobId>().unwrap(), id);
        assert_eq!("ab".parse::<BlobId>(), Err(Error::BadBlobId));
        assert_eq!("zz".repeat(32).parse::<BlobId>(), Err(Error::BadBlobId));
        let parts = Manifest::from_parts(m.size(), m.chunk_size(), m.chunks().to_vec()).unwrap();
        assert_eq!(parts, m);
        assert_eq!(
            Manifest::from_parts(m.size() + 5_000, m.chunk_size(), m.chunks().to_vec()),
            Err(Error::BadManifest)
        );
        assert!(Manifest::from_parts(0, 0, Vec::new()).is_err());
    }

    #[test]
    fn chunks_are_fetched_in_order_and_lost_ones_again() {
        let (a, b) = (1, 2);
        let d = data(20 * SMALL as usize, 4);
        let mut stores = BTreeMap::new();
        stores.insert(a, store(a));
        stores.insert(b, store(b));
        let m = stores
            .get_mut(&a)
            .unwrap()
            .put(&d, SMALL, b"h", &[b])
            .unwrap();
        let id = m.id();
        stores
            .get_mut(&b)
            .unwrap()
            .pin(id, Some(m.clone()), b"h", &[a])
            .unwrap();
        // The first requests ask for the first chunks.
        let out = stores.get_mut(&b).unwrap().tick(0);
        let asked: Vec<Hash> = sends(&out)
            .into_iter()
            .filter_map(|(_, msg)| match msg {
                BlobMessage::Get(h) => Some(h),
                _ => None,
            })
            .collect();
        assert_eq!(asked, m.chunks()[..2].to_vec());
        // Progress keeps a slow request alive past its timeout.
        stores.get_mut(&b).unwrap().touch(a, &asked[0], 90);
        let out = stores.get_mut(&b).unwrap().tick(150);
        assert!(
            !sends(&out).contains(&(a, BlobMessage::Get(asked[0]))),
            "a request that made progress is not sent again yet"
        );
        let mut now = 200;
        for _ in 0..40 {
            let out = stores.get_mut(&b).unwrap().tick(now);
            pump(&mut stores, b, out, now);
            now += 10;
        }
        assert_eq!(stores[&b].read(id).unwrap(), d);
        // A chunk lost from the storage is fetched again.
        let s = stores.get_mut(&b).unwrap();
        s.lost(&m.chunks()[7]);
        assert!(!s.is_complete(id));
        assert_eq!(s.item(&m.chunks()[7]), ItemState::None);
        let out = s.tick(now);
        let events = pump(&mut stores, b, out, now);
        assert!(events.contains(&(b, BlobEvent::Complete(id))));
        assert_eq!(stores[&b].read(id).unwrap(), d);
        // A lost manifest is stored again from memory.
        let s = stores.get_mut(&b).unwrap();
        s.lost(&id.0);
        assert!(s.is_complete(id));
        // New sources are used for the blob.
        s.add_sources(id, &[3]);
        assert_eq!(s.sources(id).collect::<Vec<_>>(), vec![a, 3]);
    }

    fn op() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            2 => (0..6usize, 0..3u8).prop_map(|(blob, holder)| Op::Put { blob, holder }),
            2 => (0..6usize, 0..3u8).prop_map(|(blob, holder)| Op::Pin { blob, holder }),
            3 => (0..6usize, 0..3u8).prop_map(|(blob, holder)| Op::Unpin { blob, holder }),
            2 => (0..1_500u64).prop_map(Op::Wait),
            3 => Just(Op::Collect),
        ]
    }

    /// Six blobs made of four shared chunk contents, and a byte of their
    /// own: most chunks are used by several blobs.
    fn blob_data(k: usize) -> Vec<u8> {
        let pool = |i: usize| vec![i as u8; SMALL as usize];
        let mut d = pool(k % 4);
        d.extend(pool((k + 1) % 4));
        d.push(k as u8);
        d
    }

    proptest::proptest! {
        #[test]
        fn collection_never_removes_a_pinned_blob(
            ops in proptest::collection::vec(op(), 0..80),
        ) {
            let grace = config().grace;
            let mut s = store(1);
            let manifests: Vec<Manifest> = (0..6)
                .map(|k| Manifest::split(&blob_data(k), SMALL).unwrap().0)
                .collect();
            // The model: per blob, its holders, since when nobody pins it,
            // and whether all its chunks were put.
            let mut holders: Vec<BTreeSet<u8>> = vec![BTreeSet::new(); 6];
            let mut idle: Vec<Option<u64>> = vec![None; 6];
            let mut whole = [false; 6];
            let mut known = [false; 6];
            let mut now = 0;
            for o in ops {
                match o {
                    Op::Put { blob, holder } => {
                        s.put(&blob_data(blob), SMALL, &[holder], &[]).unwrap();
                        holders[blob].insert(holder);
                        idle[blob] = None;
                        whole[blob] = true;
                        known[blob] = true;
                    }
                    Op::Pin { blob, holder } => {
                        let m = &manifests[blob];
                        s.pin(m.id(), Some(m.clone()), &[holder], &[]).unwrap();
                        holders[blob].insert(holder);
                        idle[blob] = None;
                        known[blob] = true;
                    }
                    Op::Unpin { blob, holder } => {
                        let had = s.unpin(manifests[blob].id(), &[holder], now);
                        proptest::prop_assert_eq!(had, holders[blob].remove(&holder));
                        if had && holders[blob].is_empty() {
                            idle[blob] = Some(now);
                        }
                    }
                    Op::Wait(dt) => now += dt,
                    Op::Collect => {
                        let gone = s.collect(now);
                        for (k, m) in manifests.iter().enumerate() {
                            let id = m.id();
                            let expired = idle[k].is_some_and(|t| now >= t + grace);
                            proptest::prop_assert_eq!(gone.contains(&id), known[k] && expired);
                            if known[k] && expired {
                                known[k] = false;
                                whole[k] = false;
                                idle[k] = None;
                            }
                        }
                    }
                }
                for (k, m) in manifests.iter().enumerate() {
                    let id = m.id();
                    proptest::prop_assert_eq!(s.is_pinned(id), !holders[k].is_empty());
                    proptest::prop_assert_eq!(s.blobs().any(|b| b == id), known[k]);
                    if whole[k] {
                        proptest::prop_assert_eq!(s.read(id), Some(blob_data(k)));
                    }
                }
            }
            // Everything stored is used by a blob still kept.
            let used: BTreeSet<Hash> = s
                .blobs()
                .flat_map(|b| {
                    let m = s.manifest(b).unwrap();
                    std::iter::once(b.0).chain(m.chunks().iter().copied())
                })
                .collect();
            proptest::prop_assert!(s.storage().hashes().all(|h| used.contains(h)));
        }
    }
}
