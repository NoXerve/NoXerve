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
//!   `overtaken` requests sent after it, when the caller reports the source
//!   [unreachable](BlobStore::unreachable) (its link closed, or membership
//!   suspects it), or, as a last resort, after `timeout_ticks` ticks of the
//!   store without a piece of the answer. An overdue request counts as a
//!   failure of its source and goes to another. A source that failed `f`
//!   times in a row is skipped for `backoff_ticks × 2^(f-1)` ticks. A
//!   source that answered [`Missing`](BlobMessage::Missing), or sent an
//!   item that does not match its hash, is not asked for that item again
//!   until `recheck_fetches` other items arrived, the view changed, or, as
//!   a last resort, `recheck_ticks` ticks passed.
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
use std::fmt;
use std::ops::Bound;
use std::sync::Arc;

use noxerve_placement::WorkerId;

use crate::{Error, Incarnation};

/// The chunk size: 1 MiB. Also the largest chunk size a manifest may use.
pub const CHUNK_SIZE: u32 = 1 << 20;

/// BLAKE3 key-derivation context for blob ids.
const MANIFEST_CONTEXT: &str = "noxerve 2026 blob manifest";

/// A 32-byte BLAKE3 hash.
pub type Hash = [u8; 32];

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
/// chunk, in order. A clone shares the list, and the id is computed once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Manifest {
    id: BlobId,
    size: u64,
    chunk_size: u32,
    chunks: Arc<[Hash]>,
}

impl Manifest {
    fn new(size: u64, chunk_size: u32, chunks: Arc<[Hash]>) -> Self {
        let mut manifest = Self {
            id: BlobId([0; 32]),
            size,
            chunk_size,
            chunks,
        };
        let mut h = blake3::Hasher::new_derive_key(MANIFEST_CONTEXT);
        h.update(&manifest.encode());
        manifest.id = BlobId(*h.finalize().as_bytes());
        manifest
    }

    /// Cuts `data` into chunks of `chunk_size` bytes (the last may be
    /// shorter), and returns the manifest and the chunks.
    pub fn split(data: &[u8], chunk_size: u32) -> Result<(Self, Vec<Vec<u8>>), Error> {
        check_chunk_size(chunk_size)?;
        let chunks: Vec<Vec<u8>> = data
            .chunks(chunk_size as usize)
            .map(<[u8]>::to_vec)
            .collect();
        let hashes = chunks.iter().map(|c| chunk_hash(c)).collect();
        let manifest = Self::new(data.len() as u64, chunk_size, hashes);
        Ok((manifest, chunks))
    }

    /// A manifest from its parts, for a writer that hashed the chunks as
    /// they went by. Refuses the parts [`Manifest::decode`] refuses.
    pub fn from_parts(size: u64, chunk_size: u32, chunks: Vec<Hash>) -> Result<Self, Error> {
        check_chunk_size(chunk_size)?;
        if chunks.len() as u64 != size.div_ceil(u64::from(chunk_size)) {
            return Err(Error::BadManifest);
        }
        Ok(Self::new(size, chunk_size, chunks.into()))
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
        self.id
    }

    /// The manifest's bytes: the size (8 bytes, little-endian), the chunk
    /// size (4 bytes, little-endian), then the chunk hashes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + 32 * self.chunks.len());
        out.extend(self.size.to_le_bytes());
        out.extend(self.chunk_size.to_le_bytes());
        for c in self.chunks.iter() {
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
        Ok(Self::new(size, chunk_size, chunks.into()))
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

/// Limits of a [`BlobStore`], in ticks of the store's own loop and in
/// counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobConfig {
    /// A request whose source answered this many requests sent after it,
    /// with no piece of its own answer since, is overdue.
    pub overtaken: u32,
    /// The last resort: a request with no piece of its answer for this many
    /// ticks is overdue.
    pub timeout_ticks: u64,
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
    /// For a loop that ticks every 100 ms: overdue after 4 later answers or
    /// 20 ticks, back-off from 2 to 256 ticks, a lacking source asked again
    /// after 16 other fetches or 50 ticks, 16 requests in flight and 4 per
    /// source, 6000 ticks of grace, and 1024 chunks a call.
    fn default() -> Self {
        Self {
            overtaken: 4,
            timeout_ticks: 20,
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

/// Messages between blob replicas, and from holders to replicas.
/// Provisional: the wire format is defined by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobMessage {
    /// From a holder: "keep this blob for me". Carries the manifest if the
    /// holder has it, and the sources to pull from. The pinner is the
    /// sender, for `holder`. Answered with [`Pinned`](Self::Pinned).
    Pin {
        /// The blob.
        blob: BlobId,
        /// Its manifest, if known.
        manifest: Option<Manifest>,
        /// The holder.
        holder: Holder,
        /// The pin's number.
        number: PinNumber,
        /// Where to pull the blob from: its replica set, and the writer.
        sources: Vec<WorkerId>,
    },
    /// From a holder: "I no longer need this blob". Ends the pin with this
    /// number and those before it. Answered with
    /// [`Unpinned`](Self::Unpinned), or with [`Pinned`](Self::Pinned) if
    /// another pin of the holder stays.
    Unpin {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The number of the pin that ends.
        number: PinNumber,
    },
    /// The replica pins the blob for the holder.
    Pinned {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The number of the pin it keeps.
        number: PinNumber,
    },
    /// The replica does not pin the blob for the holder.
    Unpinned {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The number of the [`Unpin`](Self::Unpin) it answers.
        number: PinNumber,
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
        /// The pin's number.
        number: PinNumber,
    },
    /// A replica confirmed an unpin.
    Unpinned {
        /// The replica.
        by: WorkerId,
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The pin's number.
        number: PinNumber,
    },
}

/// What checking an item against its hash found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// A chunk.
    Chunk,
    /// The manifest of the blob whose id is the hash.
    Manifest(Manifest),
    /// Neither.
    Corrupt,
}

impl Checked {
    /// Whether it is what is needed.
    fn is(&self, need: Need) -> bool {
        match self {
            Self::Chunk => need == Need::Chunk,
            Self::Manifest(_) => need == Need::Manifest,
            Self::Corrupt => false,
        }
    }

    /// Checks `bytes` against `hash`.
    pub fn of(hash: &Hash, bytes: &[u8]) -> Self {
        if chunk_hash(bytes) == *hash {
            return Self::Chunk;
        }
        match Manifest::decode(bytes) {
            Ok(m) if m.id().0 == *hash => Self::Manifest(m),
            _ => Self::Corrupt,
        }
    }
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
        /// The store's tick at which it was asked, or at which the last
        /// piece of the answer arrived.
        since: u64,
    },
    /// Neither stored nor needed.
    None,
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

/// An item asked for, now or before, and not stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Want {
    /// The request out for it, if any.
    asked: Option<Asked>,
    /// Sources asked for it before.
    tried: BTreeSet<WorkerId>,
}

/// What a pinned blob needs under a hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Need {
    Manifest,
    Chunk,
}

/// The place of an item in the order of requests: manifests first, then
/// chunks by their position, so that they are fetched roughly in order and
/// a reader can start early.
type Rank = (bool, usize, Hash);

/// A request out to a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    from: WorkerId,
    /// The tick it went out, or at which the last piece of its answer
    /// arrived.
    since: u64,
    /// Its number among this store's requests.
    order: u64,
    /// Answers from the same source to requests sent after it, since it
    /// went out or since the last piece of its answer.
    overtaken: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Source {
    /// Failures in a row.
    failures: u32,
    /// Not asked before this tick.
    until: u64,
    in_flight: usize,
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
    fn unpin_for(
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
    fn says(&self, to: WorkerId, blob: BlobId, holder: Holder, number: PinNumber) -> BlobOutput {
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

    /// Runs one tick: moves on requests overdue for `timeout_ticks`, and
    /// sends new ones. Call it at a steady pace, such as every 100 ms.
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
        if let BlobMessage::Item { hash, .. } | BlobMessage::Missing(hash) = &msg {
            self.overtake(from, hash);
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
            BlobMessage::Get(hash) => {
                let reply = match self.storage.get(&hash) {
                    Some(bytes) => BlobMessage::Item { hash, bytes },
                    None => BlobMessage::Missing(hash),
                };
                out.push(BlobOutput::Send(from, reply));
            }
            BlobMessage::Item { hash, bytes } => self.receive(from, hash, bytes, &mut out),
            BlobMessage::Missing(hash) => {
                self.lack(from, hash);
                self.unask(&hash, Some(from));
            }
        }
        self.scan();
        self.schedule(&mut out);
        out
    }

    /// Takes in an answer from `from` to the request for `hash`, whose
    /// item the caller checked against its hash and, unless it is corrupt,
    /// put in the [`storage`](Self::storage_mut). For a caller that checks
    /// and stores items away from this state machine; [`handle`](Self::handle)
    /// with [`BlobMessage::Item`] does both here.
    pub fn checked(&mut self, from: WorkerId, hash: Hash, item: Checked) -> Vec<BlobOutput> {
        let mut out = Vec::new();
        self.overtake(from, &hash);
        match self.need_or_asked(&hash) {
            Some(need) => self.take(from, hash, need, item, &mut out),
            // It came too late for the one who wanted it.
            None => self.stored(&hash),
        }
        self.scan();
        self.schedule(&mut out);
        out
    }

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
    fn users(&self, hash: &Hash) -> Vec<(BlobId, usize)> {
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

    /// Blob `id` changed: notes whether it is complete, and whether it is
    /// to be pulled.
    fn update(&mut self, id: BlobId) {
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

    /// What a pinned blob needs under `hash`, if it is not stored.
    fn need(&self, hash: &Hash) -> Option<Need> {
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
    fn need_or_asked(&self, hash: &Hash) -> Option<Need> {
        self.need(hash)
            .or(self.asked.contains(hash).then_some(Need::Chunk))
    }

    /// Takes in an item from `from`: stores it if it is wanted and matches
    /// its hash, or drops it.
    fn receive(&mut self, from: WorkerId, hash: Hash, bytes: Vec<u8>, out: &mut Vec<BlobOutput>) {
        let Some(need) = self.need(&hash) else {
            return;
        };
        let item = Checked::of(&hash, &bytes);
        if item.is(need) {
            self.storage.put(hash, bytes);
        }
        self.take(from, hash, need, item, out);
    }

    fn take(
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
    fn lack(&mut self, from: WorkerId, hash: Hash) {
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
    fn overtake(&mut self, from: WorkerId, hash: &Hash) {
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
    fn unask(&mut self, hash: &Hash, only: Option<WorkerId>) {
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
    fn forget(&mut self, hash: &Hash) {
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
    fn schedule(&mut self, out: &mut Vec<BlobOutput>) {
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

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: u32 = 1024;

    fn config() -> BlobConfig {
        BlobConfig {
            overtaken: 3,
            timeout_ticks: 10,
            backoff_ticks: 2,
            max_backoff_ticks: 64,
            recheck_fetches: 4,
            recheck_ticks: 30,
            window: 4,
            per_source: 2,
            grace_ticks: 100,
            step: 1_024,
        }
    }

    /// Runs `n` ticks of store `at`, delivering everything after each.
    fn run(stores: &mut BTreeMap<WorkerId, BlobStore<MemoryStorage>>, at: WorkerId, n: usize) {
        for _ in 0..n {
            let out = stores.get_mut(&at).unwrap().tick();
            pump(stores, at, out);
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
            let out = s.handle(from, msg);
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
                number: PinNumber::default(),
                sources: vec![1, 2],
            },
        );
        let seen = pump(&mut stores, 2, pin);
        assert!(seen.contains(&(2, BlobEvent::Complete(id))));
        assert!(seen.contains(&(
            1,
            BlobEvent::Pinned {
                by: 2,
                blob: id,
                holder: b"w".to_vec(),
                number: PinNumber::default(),
            }
        )));
        assert_eq!(stores[&2].read(id), Some(d));
    }

    /// A message about an earlier pin changes nothing of a later one, two
    /// workers' holders of one name do not meet, and every answer says what
    /// the replica keeps.
    #[test]
    fn a_pin_ends_only_under_its_own_number() {
        let id = BlobId([7; 32]);
        let number = |incarnation, count| PinNumber { incarnation, count };
        let pin = |number| BlobMessage::Pin {
            blob: id,
            manifest: None,
            holder: b"h".to_vec(),
            number,
            sources: vec![1],
        };
        let unpin = |number| BlobMessage::Unpin {
            blob: id,
            holder: b"h".to_vec(),
            number,
        };
        let mut s = store(3);
        let mut tell = |from, message| {
            let answer = s.handle(from, message).into_iter().find_map(|o| match o {
                BlobOutput::Send(_, BlobMessage::Pinned { number, .. }) => Some((true, number)),
                BlobOutput::Send(_, BlobMessage::Unpinned { number, .. }) => Some((false, number)),
                _ => None,
            });
            (answer.expect("an answer"), s.pinners(id).count())
        };
        assert_eq!(tell(1, pin(number(5, 1))), ((true, number(5, 1)), 1));
        assert_eq!(tell(1, pin(number(5, 2))), ((true, number(5, 2)), 1));
        // Late messages of the first pin.
        assert_eq!(tell(1, unpin(number(5, 1))), ((true, number(5, 2)), 1));
        assert_eq!(tell(1, pin(number(5, 1))), ((true, number(5, 2)), 1));
        // The same name on another worker.
        assert_eq!(tell(2, pin(number(9, 1))), ((true, number(9, 1)), 2));
        assert_eq!(tell(1, unpin(number(5, 2))), ((false, number(5, 2)), 1));
        assert_eq!(tell(1, pin(number(5, 2))), ((false, number(5, 2)), 1));
        // Another incarnation's number ends nothing, and its pin counts,
        // unless it ended before it came.
        assert_eq!(tell(2, unpin(number(8, 4))), ((true, number(9, 1)), 1));
        assert_eq!(tell(2, pin(number(8, 4))), ((true, number(9, 1)), 1));
        assert_eq!(tell(2, pin(number(8, 5))), ((true, number(8, 5)), 1));
        assert_eq!(tell(2, unpin(number(8, 5))), ((false, number(8, 5)), 0));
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
        let out = b.tick();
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
        );
        assert_eq!(events(&out), vec![BlobEvent::Corrupt { from: 1, hash: h }]);
        assert!(!b.storage().contains(&h));
        assert_eq!(b.item(&h), ItemState::Want);
        // Deliver honestly from now on.
        let mut stores = BTreeMap::from([(1, a), (2, b)]);
        run(&mut stores, 2, 200);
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
        for _ in 0..300 {
            run(&mut stores, 2, 1);
            if stores[&2].is_complete(id) {
                break;
            }
        }
        assert_eq!(stores[&2].read(id), Some(d));
        assert!(stores[&2].sources[&4].failures > 0, "4 was overdue");
    }

    /// A source that answers later requests and not an earlier one has
    /// overtaken it: the request is overdue without waiting for ticks.
    #[test]
    fn a_request_overtaken_by_later_answers_is_overdue() {
        let d = data(8 * SMALL as usize, 3);
        let mut a = store(1);
        let m = a.put(&d, SMALL, b"w", &[]).unwrap();
        let mut b = BlobStore::new(
            2,
            BlobConfig {
                per_source: 8,
                window: 8,
                ..config()
            },
            MemoryStorage::new(),
        );
        b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
        let asked: Vec<Hash> = sends(&b.tick())
            .into_iter()
            .filter_map(|(_, msg)| match msg {
                BlobMessage::Get(h) => Some(h),
                _ => None,
            })
            .collect();
        assert_eq!(asked.len(), 8);
        // 1 answers every request but the first.
        let mut again = Vec::new();
        for (i, h) in asked.iter().enumerate().skip(1) {
            let out = b.handle(
                1,
                BlobMessage::Item {
                    hash: *h,
                    bytes: a.storage().get(h).unwrap(),
                },
            );
            if i < 3 {
                assert!(matches!(b.item(&asked[0]), ItemState::Fetching { .. }));
            }
            again.extend(sends(&out));
        }
        // Overdue after three later answers, and asked for again at once:
        // the source answers, so it is not backing off.
        assert_eq!(
            again
                .iter()
                .filter(|m| **m == (1, BlobMessage::Get(asked[0])))
                .count(),
            1
        );
        assert_eq!(b.ticks(), 1, "no tick passed");
        let Some(Asked { order, .. }) = b.wants[&asked[0]].asked else {
            panic!("asked again");
        };
        assert_eq!(order, 9, "a new request");
    }

    #[test]
    fn requests_to_an_unreachable_source_move_on_at_once() {
        let d = data(2 * SMALL as usize, 5);
        let mut a = store(1);
        let m = a.put(&d, SMALL, b"w", &[]).unwrap();
        let mut b = store(2);
        b.pin(m.id(), Some(m.clone()), b"r", &[1, 3]).unwrap();
        let first = sends(&b.tick());
        let to: BTreeSet<WorkerId> = first.iter().map(|(to, _)| *to).collect();
        assert_eq!(to.len(), 2, "{first:?}");
        let out = b.unreachable(3);
        assert!(
            sends(&out).iter().all(|(to, _)| *to == 1),
            "{:?}",
            sends(&out)
        );
        assert_eq!(b.sources[&3].failures, 1);
        assert!(b.unreachable(3).is_empty(), "nothing more to move");
        assert_eq!(b.sources[&3].failures, 1);
    }

    #[test]
    fn a_lacking_source_is_asked_again_after_other_fetches_or_a_view_change() {
        let d = data(SMALL as usize, 6);
        let mut a = store(1);
        let m = a.put(&d, SMALL, b"w", &[]).unwrap();
        let h = m.chunks()[0];
        let mut b = store(2);
        b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
        assert_eq!(sends(&b.tick()), vec![(1, BlobMessage::Get(h))]);
        let out = b.handle(1, BlobMessage::Missing(h));
        assert!(sends(&out).is_empty(), "the only source lacks it");
        for _ in 0..10 {
            assert!(sends(&b.tick()).is_empty(), "not asked again yet");
        }
        assert_eq!(sends(&b.view_changed()), vec![(1, BlobMessage::Get(h))]);
        // Lacking again: asked again after the last resort.
        b.handle(1, BlobMessage::Missing(h));
        let at = (0..100).find(|_| !sends(&b.tick()).is_empty());
        assert_eq!(at, Some(config().recheck_ticks as usize - 1));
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
        let out = b.tick();
        assert_eq!(sends(&out), vec![(1, BlobMessage::Get(m.id().0))]);
        let out = b.handle(
            1,
            BlobMessage::Item {
                hash: m.id().0,
                bytes: other.encode(),
            },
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
        let grace = config().grace_ticks;
        assert!(s.unpin(a, b"x"));
        assert!(!s.unpin(a, b"x"), "already unpinned");
        for _ in 0..grace - 1 {
            s.tick();
        }
        assert_eq!(s.collect(), vec![]);
        // Pinned again within the grace period: kept.
        s.pin(a, None, b"z", &[]).unwrap();
        for _ in 0..grace * 2 {
            s.tick();
        }
        assert_eq!(s.collect(), vec![]);
        s.unpin(a, b"z");
        for _ in 0..grace {
            s.tick();
        }
        assert_eq!(s.collect(), vec![a]);
        assert_eq!(s.storage().len(), 1 + 2, "b's manifest and chunks");
        assert_eq!(s.read(b), Some(two));
        assert_eq!(s.read(a), None);
    }

    #[derive(Clone, Debug)]
    enum Op {
        Put { blob: usize, holder: u8 },
        Pin { blob: usize, holder: u8 },
        Unpin { blob: usize, holder: u8 },
        Ticks(u64),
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
        let out = stores.get_mut(&b).unwrap().tick();
        let asked: Vec<Hash> = sends(&out)
            .into_iter()
            .filter_map(|(_, msg)| match msg {
                BlobMessage::Get(h) => Some(h),
                _ => None,
            })
            .collect();
        assert_eq!(asked, m.chunks()[..2].to_vec());
        // Progress keeps a slow request alive past its timeout.
        let timeout = config().timeout_ticks;
        let s = stores.get_mut(&b).unwrap();
        for _ in 0..timeout - 1 {
            s.tick();
        }
        s.touch(a, &asked[0]);
        let out: Vec<_> = (0..timeout - 1).flat_map(|_| s.tick()).collect();
        assert!(
            !sends(&out).contains(&(a, BlobMessage::Get(asked[0]))),
            "a request that made progress is not sent again yet"
        );
        run(&mut stores, b, 60);
        assert_eq!(stores[&b].read(id).unwrap(), d);
        // A chunk lost from the storage is fetched again.
        let s = stores.get_mut(&b).unwrap();
        s.lost(&m.chunks()[7]);
        assert!(!s.is_complete(id));
        assert_eq!(s.item(&m.chunks()[7]), ItemState::Want);
        let out = s.tick();
        let events = pump(&mut stores, b, out);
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
            2 => (0..150u64).prop_map(Op::Ticks),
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
            let grace = config().grace_ticks;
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
                        let had = s.unpin(manifests[blob].id(), &[holder]);
                        proptest::prop_assert_eq!(had, holders[blob].remove(&holder));
                        if had && holders[blob].is_empty() {
                            idle[blob] = Some(now);
                        }
                    }
                    Op::Ticks(n) => {
                        for _ in 0..n {
                            s.tick();
                        }
                        now += n;
                    }
                    Op::Collect => {
                        let gone = s.collect();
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
