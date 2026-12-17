//! Blobs: the state kind `blob`, run by the runtime library between the
//! workers of a service.
//!
//! A program declares a `blob` object with [`WorkerBuilder::blob`] or
//! [`WorkerBuilder::blob_with`], or in its manifest
//! (`[state] files = { kind = "blob", replicas = 3 }`), and opens it with
//! [`Worker::blob`]. A blob is an immutable byte string, addressed by its
//! [`BlobId`]: the hash of its manifest, which lists the hash of every
//! chunk (see `noxerve-replication`'s [`blob`](noxerve_replication::blob)
//! module).
//!
//! ```no_run
//! use noxerve_runtime::Worker;
//! use tokio::io::AsyncReadExt;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let worker = Worker::builder("org.example.files")
//!     .admit_any() // for a closed network; see WorkerBuilder::admit
//!     .key_file("files.key")
//!     .data_dir("files-data")
//!     .blob("files")
//!     .start()
//!     .await?;
//! let files = worker.blob("files")?;
//! let file = tokio::fs::File::open("checkpoint.bin").await?;
//! let id = files.put_reader(file).await?;     // stored here, then on the replicas
//! let mut reader = files.get(id).await?;       // from here, or from the replicas
//! let mut bytes = Vec::new();
//! reader.read_to_end(&mut bytes).await?;
//! files.unpin(id)?;                            // collected after the grace period
//! # Ok(())
//! # }
//! ```
//!
//! # Replicas
//!
//! A blob's **replica set** is the `k` workers placement ranks first for
//! its id, in the domain `<service>/state/<name>`, with `k` from
//! [`BlobOptions::replicas`] or `[workers].replicas`. A write is stored on
//! the writer first, then the writer pins the blob on every member of the
//! replica set, which pull its chunks from the writer and from each other.
//! The writer keeps its own copy as long as it pins the blob.
//!
//! **Holders.** A blob is kept while a holder pins it. [`Blob::put`] and
//! [`Blob::pin`] pin it for this worker; [`Blob::pin_as`] names another
//! holder, such as the record that references the blob. The worker that
//! pins a blob keeps it on the blob's replica set: when the view changes,
//! it pins the blob on the members that joined the set. When it unpins the
//! blob, it unpins it on every member it pinned it on, and resends until
//! each one confirms. Once no holder pins a blob on a worker, the worker
//! removes it after the grace period.
//!
//! **Reads.** [`Blob::get`] reads from this worker's storage what it holds,
//! and fetches the rest from the replica set and the next workers in the
//! ranking. What it fetched stays for the grace period after the read, as
//! a cache. Every chunk is checked against its hash when it arrives and
//! when it is read from storage; a chunk that fails is dropped and fetched
//! again.
//!
//! **Repair.** Every worker keeps pulling the chunks of the blobs pinned on
//! it until it holds them all, from the blob's sources and from the
//! members of its replica set in the current view.
//!
//! # Storage
//!
//! With a data directory ([`WorkerBuilder::data_dir`]), the chunks and
//! manifests of the object `name` live in `blobs/<name in hex>/items/`,
//! one file per item named by its hash in hex, under a subdirectory named
//! by the hash's first byte. Each blob's pins live in
//! `blobs/<name in hex>/pins/<blob id in hex>`. Every file is written to a
//! temporary file, synced and renamed. A worker that starts again reads
//! the pins back, pulls what its pinned blobs lack, and removes the items
//! no blob it keeps uses. Without a data directory, everything lives in
//! memory.
//!
//! # On the wire
//!
//! The messages are `blob` frames ([protocol.md, section
//! 9.5](../../docs/protocol.md)). An item is sent as pieces of at most
//! [`PIECE`] bytes on the link's bulk queue: a piece goes out only when no
//! other frame waits, so a large transfer never holds up calls on the
//! link.
//!
//! [`WorkerBuilder::blob`]: crate::WorkerBuilder::blob
//! [`WorkerBuilder::blob_with`]: crate::WorkerBuilder::blob_with
//! [`WorkerBuilder::data_dir`]: crate::WorkerBuilder::data_dir
//! [`Worker::blob`]: crate::Worker::blob

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use noxerve_placement::WorkerId;
use noxerve_replication::blob::{
    BlobConfig, BlobEvent, BlobId, BlobMessage, BlobOutput, BlobStore, CHUNK_SIZE, Hash, ItemState,
    Manifest, Storage, chunk_hash,
};
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::sync::{mpsc, watch};

use crate::hold::hex;
use crate::mesh::{Link, Mesh};
use crate::wire::{self, BlobFrame, Failure, FailureKind, Frame};

/// The largest piece of an item in one frame: 64 KiB.
pub const PIECE: usize = 64 << 10;

/// The largest item: a chunk, or a manifest of up to 16 MiB (a blob of up
/// to 512 GiB in chunks of 1 MiB).
pub const MAX_ITEM: usize = 16 << 20;

/// The largest manifest sent inside a `pin` message; a larger one is
/// fetched like a chunk.
const INLINE_MANIFEST: usize = 256 << 10;

/// The pace of the store's loop: one tick every 100 ms. It paces only:
/// the store counts its ticks, and the options' durations become tick
/// counts at this pace.
const TICK: Duration = Duration::from_millis(100);

/// Every this many ticks, and on every view change, a worker pins its
/// holders' blobs on the members of their replica sets that have not
/// confirmed, and resends unpins.
const REPAIR_TICKS: u64 = 10;

/// How many workers past the replica set a read also asks.
const SPARE: usize = 2;

/// The holder of the pins a read makes on the reading worker.
const READ_HOLDER: &[u8] = b"noxerve/read";

/// Options of a declared `blob` object. Every worker of the service
/// declares it with the same options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobOptions {
    replicas: Option<usize>,
    chunk_size: u32,
    grace: Duration,
    timeout: Duration,
    wait: Duration,
}

impl Default for BlobOptions {
    /// `[workers].replicas` replicas, chunks of 1 MiB, 10 minutes of grace,
    /// a request timeout of 2 s, and 30 s for a read to make progress.
    fn default() -> Self {
        Self {
            replicas: None,
            chunk_size: CHUNK_SIZE,
            grace: Duration::from_secs(600),
            timeout: Duration::from_secs(2),
            wait: Duration::from_secs(30),
        }
    }
}

impl BlobOptions {
    /// The default options.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many workers keep each blob; by default `[workers].replicas`.
    pub fn replicas(mut self, replicas: usize) -> Self {
        self.replicas = Some(replicas);
        self
    }

    /// The size of the chunks a write cuts, from 1 byte to 1 MiB (the
    /// default).
    pub fn chunk_size(mut self, size: u32) -> Self {
        self.chunk_size = size;
        self
    }

    /// How long a blob nobody pins is kept before it is removed, counted
    /// in ticks of the store's loop.
    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// The last resort for a request for an item: how long it may go
    /// without an answer, or a piece of one, before it goes to another
    /// worker, counted in ticks of the store's loop. A request moves on
    /// sooner when its worker answers later requests first, its link fails
    /// or membership suspects it. Also sent to the serving worker as the
    /// request's deadline.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How long a read waits for the manifest, or for the next chunk,
    /// before it fails.
    pub fn wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        if self.replicas == Some(0) {
            return Err("a blob needs at least one replica".into());
        }
        if self.chunk_size == 0 || self.chunk_size > CHUNK_SIZE {
            return Err(format!(
                "chunk size {}: need 1 to {CHUNK_SIZE} bytes",
                self.chunk_size
            ));
        }
        if self.timeout.is_zero() || self.wait.is_zero() {
            return Err("the timeout and the wait must be positive".into());
        }
        Ok(())
    }

    fn config(&self) -> BlobConfig {
        BlobConfig {
            timeout_ticks: ticks(self.timeout),
            grace_ticks: ticks(self.grace),
            ..BlobConfig::default()
        }
    }
}

/// A declared `blob` object, opened with [`Worker::blob`](crate::Worker::blob).
#[derive(Clone)]
pub struct Blob {
    mesh: Arc<Mesh>,
    rt: Arc<BlobRt>,
}

impl std::fmt::Debug for Blob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blob")
            .field("name", &self.rt.name)
            .finish_non_exhaustive()
    }
}

impl Blob {
    pub(crate) fn new(mesh: Arc<Mesh>, rt: Arc<BlobRt>) -> Self {
        Self { mesh, rt }
    }

    /// The object's name.
    pub fn name(&self) -> &str {
        &self.rt.name
    }

    /// Stores `bytes` as a blob, pins it for this worker, and returns its
    /// id. See [`Blob::put_reader`].
    pub async fn put(&self, bytes: &[u8]) -> Result<BlobId, Failure> {
        self.put_reader(bytes).await
    }

    /// Stores what `reader` gives, up to its end, as a blob, and pins it
    /// for this worker. Holds one chunk in memory at a time. The blob is
    /// stored here when this returns; the members of its replica set pull
    /// it in the background.
    pub async fn put_reader<R: AsyncRead + Unpin>(&self, mut reader: R) -> Result<BlobId, Failure> {
        let _writing = self.rt.collecting.read().await;
        let chunk_size = self.rt.options.chunk_size;
        let mut hashes = Vec::new();
        let mut size = 0u64;
        loop {
            let mut buf = vec![0; chunk_size as usize];
            let mut n = 0;
            while n < buf.len() {
                let got = reader.read(&mut buf[n..]).await.map_err(|e| {
                    Failure::new(FailureKind::Failed, format!("reading the blob: {e}"))
                })?;
                if got == 0 {
                    break;
                }
                n += got;
            }
            if n == 0 {
                break;
            }
            buf.truncate(n);
            size += n as u64;
            let items = self.rt.items.clone();
            let hash = tokio::task::spawn_blocking(move || {
                let hash = chunk_hash(&buf);
                items.write(&hash, &buf).map(|()| hash)
            })
            .await
            .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?
            .map_err(storage_failure)?;
            hashes.push(hash);
            if (hashes.len() as u64).saturating_mul(32) > (MAX_ITEM - 12) as u64 {
                return Err(Failure::new(
                    FailureKind::Invalid,
                    format!("a blob's manifest holds at most {MAX_ITEM} bytes"),
                ));
            }
            if n < chunk_size as usize {
                break;
            }
        }
        let manifest = Manifest::from_parts(size, chunk_size, hashes)
            .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?;
        let id = manifest.id();
        self.rt
            .pin_mine(&self.mesh, id, Some(manifest), &self.rt.holder)?;
        Ok(id)
    }

    /// Opens blob `id` for reading. Waits until its manifest is known,
    /// from this worker's storage or from a worker that has it; fails with
    /// `not-found` if none answers within the wait
    /// ([`BlobOptions::wait`]). The reader gives the chunks in order, as
    /// they arrive.
    pub async fn get(&self, id: BlobId) -> Result<BlobReader, Failure> {
        let mut read = Reading::start(&self.mesh, &self.rt, id);
        let manifest = read.manifest().await?;
        let (tx, rx) = mpsc::channel(2);
        let size = manifest.size();
        tokio::spawn(read.feed(manifest, tx));
        Ok(BlobReader {
            size,
            rx,
            current: Bytes::new(),
        })
    }

    /// Whether every chunk of blob `id` is stored on this worker.
    pub fn has(&self, id: BlobId) -> bool {
        self.rt.lock().store.is_complete(id)
    }

    /// The manifest of blob `id`, if this worker knows it.
    pub fn manifest(&self, id: BlobId) -> Option<Manifest> {
        self.rt.lock().store.manifest(id).cloned()
    }

    /// Pins blob `id` for this worker: on its replica set, and here.
    pub fn pin(&self, id: BlobId) -> Result<(), Failure> {
        self.rt.pin_mine(&self.mesh, id, None, &self.rt.holder)
    }

    /// Pins blob `id` for `holder`, which names whatever references it:
    /// on its replica set, and here. A holder may pin a blob on several
    /// workers; each pin is kept until the same worker unpins it.
    pub fn pin_as(&self, id: BlobId, holder: &[u8]) -> Result<(), Failure> {
        if holder == READ_HOLDER {
            return Err(Failure::new(
                FailureKind::Invalid,
                "that holder name is used by the runtime library",
            ));
        }
        self.rt.pin_mine(&self.mesh, id, None, holder)
    }

    /// Unpins blob `id` for this worker, everywhere this worker pinned it.
    pub fn unpin(&self, id: BlobId) -> Result<(), Failure> {
        self.rt.unpin_mine(&self.mesh, id, &self.rt.holder)
    }

    /// Unpins blob `id` for `holder`, everywhere this worker pinned it for
    /// that holder.
    pub fn unpin_as(&self, id: BlobId, holder: &[u8]) -> Result<(), Failure> {
        self.rt.unpin_mine(&self.mesh, id, holder)
    }

    /// The blobs this worker keeps: pinned here, read here, or within
    /// their grace period.
    pub fn ids(&self) -> Vec<BlobId> {
        self.rt.lock().store.blobs().collect()
    }

    /// The replica set of blob `id` in the current view.
    pub fn replicas(&self, id: BlobId) -> Vec<WorkerId> {
        self.rt.replica_set(&self.mesh, id)
    }

    /// How many chunks or manifests other workers sent that did not match
    /// their hash, and how many this worker found damaged in its own
    /// storage, since it started. Each was dropped and fetched again.
    pub fn corrupt(&self) -> u64 {
        self.rt.corrupt.load(Ordering::Relaxed)
    }
}

/// A blob being read: its chunks in order, as [`AsyncRead`] or one chunk
/// at a time with [`BlobReader::chunk`].
#[derive(Debug)]
pub struct BlobReader {
    size: u64,
    rx: mpsc::Receiver<Result<Bytes, Failure>>,
    current: Bytes,
}

impl BlobReader {
    /// The blob's size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The next chunk, checked against its hash; `None` after the last.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, Failure>> {
        if !self.current.is_empty() {
            return Some(Ok(std::mem::take(&mut self.current)));
        }
        self.rx.recv().await
    }

    /// The whole blob, in memory.
    pub async fn bytes(mut self) -> Result<Vec<u8>, Failure> {
        let mut out = Vec::with_capacity(usize::try_from(self.size).unwrap_or(0));
        while let Some(chunk) = self.chunk().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }
}

impl AsyncRead for BlobReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        while self.current.is_empty() {
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Ok(chunk))) => self.current = chunk,
                Poll::Ready(Some(Err(f))) => {
                    return Poll::Ready(Err(std::io::Error::other(f.to_string())));
                }
            }
        }
        let n = self.current.len().min(buf.remaining());
        let piece = self.current.split_to(n);
        buf.put_slice(&piece);
        Poll::Ready(Ok(()))
    }
}

/// A read in progress: a pin on this worker for [`READ_HOLDER`], dropped
/// when the read ends.
struct Reading {
    mesh: Arc<Mesh>,
    rt: Arc<BlobRt>,
    id: BlobId,
    changed: watch::Receiver<u64>,
}

impl Reading {
    fn start(mesh: &Arc<Mesh>, rt: &Arc<BlobRt>, id: BlobId) -> Self {
        let changed = rt.changed.subscribe();
        let sources = rt.read_sources(mesh, id);
        let out = {
            let mut st = rt.lock();
            let count = st.reads.entry(id).or_default();
            *count += 1;
            if *count == 1 {
                let _ = st.store.pin(id, None, READ_HOLDER, &sources);
            } else {
                st.store.add_sources(id, &sources);
            }
            st.store.poll()
        };
        rt.run(mesh, None, out);
        Self {
            mesh: mesh.clone(),
            rt: rt.clone(),
            id,
            changed,
        }
    }

    /// Waits until something changes, or the wait runs out.
    async fn changed(&mut self) -> Result<(), Failure> {
        match tokio::time::timeout(self.rt.options.wait, self.changed.changed()).await {
            Ok(_) => Ok(()),
            Err(_) => Err(Failure::new(
                FailureKind::Timeout,
                format!("no part of blob {} arrived in time", self.id),
            )),
        }
    }

    async fn manifest(&mut self) -> Result<Manifest, Failure> {
        loop {
            if let Some(m) = self.rt.lock().store.manifest(self.id) {
                return Ok(m.clone());
            }
            if self.changed().await.is_err() {
                return Err(Failure::new(
                    FailureKind::NotFound,
                    format!("no worker answered with blob {}", self.id),
                ));
            }
        }
    }

    /// Sends the chunks, in order, as they are stored here.
    async fn feed(mut self, manifest: Manifest, tx: mpsc::Sender<Result<Bytes, Failure>>) {
        for &hash in manifest.chunks() {
            let chunk = loop {
                if self.rt.items.has(&hash) {
                    match self.rt.read_checked(&self.mesh, hash).await {
                        Ok(Some(bytes)) => break Ok(bytes),
                        Ok(None) => continue,
                        Err(f) => break Err(f),
                    }
                }
                if let Err(f) = self.changed().await {
                    break Err(f);
                }
            };
            let failed = chunk.is_err();
            if tx.send(chunk).await.is_err() || failed {
                return;
            }
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut st = self.rt.lock();
        if let Some(count) = st.reads.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                st.reads.remove(&self.id);
                st.store.unpin(self.id, READ_HOLDER);
            }
        }
    }
}

/// A pin this worker made for one of its holders.
#[derive(Clone, Debug, Default)]
struct Mine {
    /// The holder unpinned it; the unpins are still going out.
    unpinning: bool,
    /// The workers the pin went to, that have not confirmed an unpin.
    sent: BTreeSet<WorkerId>,
    /// The workers that confirmed the pin in the current view.
    confirmed: BTreeSet<WorkerId>,
}

/// An item arriving in pieces.
struct Assembly {
    size: usize,
    bytes: Vec<u8>,
    /// The store's tick at which the last piece arrived.
    last: u64,
}

struct State {
    store: BlobStore<Items>,
    /// This worker's pins, by blob and holder.
    mine: BTreeMap<(BlobId, Vec<u8>), Mine>,
    /// Reads in progress, by blob.
    reads: HashMap<BlobId, usize>,
    /// Items arriving, by sender and hash.
    arriving: HashMap<(WorkerId, Hash), Assembly>,
    /// The members of the view the confirmations belong to.
    view: Vec<WorkerId>,
    /// The store's ticks at the last repair and the last collection.
    repaired: u64,
    collected: u64,
}

/// One declared `blob` object on one worker.
pub(crate) struct BlobRt {
    name: String,
    options: BlobOptions,
    me: WorkerId,
    /// The holder [`Blob::put`] and [`Blob::pin`] pin for.
    holder: Vec<u8>,
    items: Items,
    /// Where the pins live, with a data directory.
    pins: Option<PathBuf>,
    state: Mutex<State>,
    /// Members a request could not be sent to, for the next tick.
    unreachable: Arc<Mutex<BTreeSet<WorkerId>>>,
    /// Bumped whenever an item is stored, for reads.
    changed: watch::Sender<u64>,
    /// Writes hold it shared, collection exclusive, so that a collection
    /// never removes a chunk a write stored and has not pinned yet.
    collecting: tokio::sync::RwLock<()>,
    corrupt: AtomicU64,
}

/// A blob's pins on disk.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct PinRecord {
    /// The holders that pin it on this worker.
    holders: Vec<serde_bytes_vec::Bytes>,
    sources: Vec<WorkerId>,
    /// This worker's own pins.
    #[serde(default)]
    mine: Vec<MineRecord>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct MineRecord {
    holder: serde_bytes_vec::Bytes,
    unpinning: bool,
    sent: Vec<WorkerId>,
}

/// Byte strings in CBOR records.
mod serde_bytes_vec {
    /// A byte string.
    #[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(transparent)]
    pub(super) struct Bytes(#[serde(with = "crate::wire::plain_bytes")] pub(super) Vec<u8>);
}

impl BlobRt {
    pub(crate) fn new(
        name: &str,
        options: BlobOptions,
        me: WorkerId,
        data_dir: Option<&Path>,
    ) -> std::io::Result<Self> {
        let root = data_dir.map(|d| d.join("blobs").join(hex(name.as_bytes())));
        let items = match &root {
            Some(root) => Items::open(&root.join("items"))?,
            None => Items::memory(),
        };
        let mut store = BlobStore::new(me, options.config(), items.clone());
        let mut mine = BTreeMap::new();
        let pins = root.as_ref().map(|r| r.join("pins"));
        if let Some(dir) = &pins {
            std::fs::create_dir_all(dir)?;
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let Some(id) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<BlobId>().ok())
                else {
                    continue;
                };
                let bytes = std::fs::read(entry.path())?;
                let record: PinRecord = wire::from_cbor(&bytes)
                    .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))?;
                if record.holders.is_empty() {
                    // Within its grace period when the worker stopped: the
                    // grace period starts again.
                    let _ = store.pin(id, None, READ_HOLDER, &record.sources);
                    store.unpin(id, READ_HOLDER);
                }
                for holder in &record.holders {
                    let _ = store.pin(id, None, &holder.0, &record.sources);
                }
                for m in record.mine {
                    mine.insert(
                        (id, m.holder.0),
                        Mine {
                            unpinning: m.unpinning,
                            sent: m.sent.into_iter().collect(),
                            confirmed: BTreeSet::new(),
                        },
                    );
                }
            }
            // Remove what no blob kept here uses: chunks of a write that
            // did not finish, and copies kept for reads.
            let mut used: HashSet<Hash> = HashSet::new();
            for id in store.blobs().collect::<Vec<_>>() {
                used.insert(id.0);
                if let Some(m) = store.manifest(id) {
                    used.extend(m.chunks().iter().copied());
                }
            }
            for hash in items.hashes() {
                if !used.contains(&hash) {
                    items.delete(&hash);
                }
            }
        }
        Ok(Self {
            name: name.to_string(),
            options,
            me,
            holder: format!("worker {me}").into_bytes(),
            items,
            pins,
            unreachable: Arc::new(Mutex::new(BTreeSet::new())),
            state: Mutex::new(State {
                store,
                mine,
                reads: HashMap::new(),
                arriving: HashMap::new(),
                view: Vec::new(),
                repaired: 0,
                collected: 0,
            }),
            changed: watch::channel(0).0,
            collecting: tokio::sync::RwLock::new(()),
            corrupt: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("blob lock")
    }

    fn domain(&self, mesh: &Mesh) -> String {
        format!("{}/state/{}", mesh.service(), self.name)
    }

    fn replica_count(&self, mesh: &Mesh) -> usize {
        self.options.replicas.unwrap_or(mesh.replica_count()).max(1)
    }

    pub(crate) fn replica_set(&self, mesh: &Mesh, id: BlobId) -> Vec<WorkerId> {
        mesh.place_in(
            self.domain(mesh).as_bytes(),
            &id.0,
            self.replica_count(mesh),
        )
    }

    /// The workers a read asks: the replica set, then the next ones in the
    /// ranking, which held the blob before the view changed.
    fn read_sources(&self, mesh: &Mesh, id: BlobId) -> Vec<WorkerId> {
        mesh.place_in(
            self.domain(mesh).as_bytes(),
            &id.0,
            self.replica_count(mesh) + SPARE,
        )
    }

    /// Pins `id` for `holder` here and on the replica set.
    fn pin_mine(
        &self,
        mesh: &Arc<Mesh>,
        id: BlobId,
        manifest: Option<Manifest>,
        holder: &[u8],
    ) -> Result<(), Failure> {
        let mut sources = self.replica_set(mesh, id);
        sources.push(self.me);
        let out = {
            let mut st = self.lock();
            st.store
                .pin(id, manifest, holder, &sources)
                .map_err(|e| Failure::new(FailureKind::Invalid, e.to_string()))?;
            let m = st.mine.entry((id, holder.to_vec())).or_default();
            m.unpinning = false;
            m.confirmed.clear();
            self.persist(&st, id)?;
            st.store.poll()
        };
        self.run(mesh, None, out);
        self.repair_blob(mesh, id);
        Ok(())
    }

    /// Unpins `id` for `holder` here and wherever this worker pinned it.
    fn unpin_mine(&self, mesh: &Arc<Mesh>, id: BlobId, holder: &[u8]) -> Result<(), Failure> {
        {
            let mut st = self.lock();
            st.store.unpin(id, holder);
            let key = (id, holder.to_vec());
            if let Some(m) = st.mine.get_mut(&key) {
                m.unpinning = true;
                m.confirmed.clear();
                if m.sent.is_empty() {
                    st.mine.remove(&key);
                }
            }
            self.persist(&st, id)?;
        }
        self.repair_blob(mesh, id);
        Ok(())
    }

    /// Stores the pins of `id`, or removes them once nothing pins it and
    /// it was collected.
    fn persist(&self, st: &State, id: BlobId) -> Result<(), Failure> {
        let Some(dir) = &self.pins else {
            return Ok(());
        };
        let path = dir.join(id.to_string());
        let holders: Vec<_> = st
            .store
            .holders(id)
            .filter(|h| *h != READ_HOLDER)
            .map(|h| serde_bytes_vec::Bytes(h.to_vec()))
            .collect();
        let mine: Vec<MineRecord> = st
            .mine
            .range((id, Vec::new())..)
            .take_while(|((b, _), _)| *b == id)
            .map(|((_, holder), m)| MineRecord {
                holder: serde_bytes_vec::Bytes(holder.clone()),
                unpinning: m.unpinning,
                sent: m.sent.iter().copied().collect(),
            })
            .collect();
        let kept = st.store.blobs().any(|b| b == id);
        let result = if mine.is_empty() && (!kept || (holders.is_empty() && !path.exists())) {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            let record = PinRecord {
                holders,
                sources: st.store.sources(id).collect(),
                mine,
            };
            write_file(&path, &wire::to_cbor(&record))
        };
        result.map_err(storage_failure)
    }

    /// Reads chunk `hash` from storage and checks it. A damaged one is
    /// dropped, so that it is fetched again, and `None` comes back.
    async fn read_checked(&self, mesh: &Arc<Mesh>, hash: Hash) -> Result<Option<Bytes>, Failure> {
        let items = self.items.clone();
        let read = tokio::task::spawn_blocking(move || {
            items
                .read(&hash)
                .map(|b| b.map(|b| (chunk_hash(&b) == hash, b)))
        })
        .await
        .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?
        .map_err(storage_failure)?;
        match read {
            Some((true, bytes)) => Ok(Some(bytes)),
            Some((false, _)) => {
                self.damaged(mesh, hash);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// An item in storage does not match its hash: drop it, so that it is
    /// fetched again.
    fn damaged(&self, mesh: &Arc<Mesh>, hash: Hash) {
        self.corrupt.fetch_add(1, Ordering::Relaxed);
        mesh.fault(format!(
            "blob {}: a stored item did not match its hash; fetching it again",
            self.name
        ));
        let out = {
            let mut st = self.lock();
            st.store.lost(&hash);
            st.store.poll()
        };
        self.run(mesh, None, out);
    }

    /// Runs the timers. Returns when the mesh is gone.
    pub(crate) async fn drive(self: Arc<Self>, mesh: Weak<Mesh>) {
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            let Some(mesh) = mesh.upgrade() else { break };
            self.tick(&mesh);
        }
    }

    fn tick(&self, mesh: &Arc<Mesh>) {
        // Sources the links could not reach, and sources membership
        // suspects: their requests go elsewhere at once.
        let mut unreachable = std::mem::take(&mut *self.unreachable.lock().expect("blob lock"));
        mesh.with_membership(|m| {
            unreachable.extend(
                m.members()
                    .filter(|x| x.status == noxerve_membership::Status::Suspect)
                    .map(|x| x.id),
            );
        });
        let (out, repair, collect) = {
            let mut st = self.lock();
            let mut out = st.store.tick();
            let now = st.store.ticks();
            let stale = 2 * ticks(self.options.timeout);
            st.arriving
                .retain(|_, a| now.saturating_sub(a.last) < stale);
            let members = mesh.view().members().to_vec();
            let moved = members != st.view;
            if moved {
                // Sources that left the view are unreachable too.
                unreachable.extend(st.view.iter().filter(|w| !members.contains(w)));
                st.view = members;
                for m in st.mine.values_mut() {
                    m.confirmed.clear();
                }
                out.extend(st.store.view_changed());
            }
            for w in unreachable {
                out.extend(st.store.unreachable(w));
            }
            let repair = moved || now >= st.repaired + REPAIR_TICKS;
            if repair {
                st.repaired = now;
            }
            let every = (ticks(self.options.grace) / 2).clamp(1, 50);
            let collect = now >= st.collected + every;
            if collect {
                st.collected = now;
            }
            (out, repair, collect)
        };
        self.run(mesh, None, out);
        if repair {
            self.repair(mesh);
        }
        if collect && let Ok(_alone) = self.collecting.try_write() {
            let mut st = self.lock();
            for id in st.store.collect() {
                if let Err(f) = self.persist(&st, id) {
                    mesh.fault(format!("blob {}: {}", self.name, f.message));
                }
            }
        }
    }

    /// Pins this worker's blobs on the members of their replica sets that
    /// have not confirmed, sends unpins that are still unconfirmed, and
    /// adds the current replica sets to the sources of every blob kept
    /// here.
    fn repair(&self, mesh: &Arc<Mesh>) {
        let ids: BTreeSet<BlobId> = {
            let st = self.lock();
            st.mine.keys().map(|(id, _)| *id).collect()
        };
        for id in ids {
            self.repair_blob(mesh, id);
        }
        let kept: Vec<BlobId> = self.lock().store.blobs().collect();
        let sets: Vec<(BlobId, Vec<WorkerId>)> = kept
            .into_iter()
            .map(|id| (id, self.replica_set(mesh, id)))
            .collect();
        let mut st = self.lock();
        for (id, set) in sets {
            st.store.add_sources(id, &set);
        }
    }

    fn repair_blob(&self, mesh: &Arc<Mesh>, id: BlobId) {
        let set = self.replica_set(mesh, id);
        let members: BTreeSet<WorkerId> = mesh.view().members().iter().copied().collect();
        let mut sources = set.clone();
        sources.push(self.me);
        let mut sends = Vec::new();
        {
            let mut st = self.lock();
            let manifest = st
                .store
                .manifest(id)
                .map(Manifest::encode)
                .filter(|m| m.len() <= INLINE_MANIFEST);
            let mut changed = false;
            let keys: Vec<(BlobId, Vec<u8>)> = st
                .mine
                .range((id, Vec::new())..)
                .take_while(|((b, _), _)| *b == id)
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                let m = st.mine.get_mut(&key).expect("pin");
                let holder = key.1.clone();
                if m.unpinning {
                    let targets: Vec<WorkerId> = m
                        .sent
                        .iter()
                        .chain(&set)
                        .copied()
                        .filter(|w| *w != self.me && members.contains(w))
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    for to in targets {
                        changed |= m.sent.insert(to);
                        sends.push((
                            to,
                            wire::BlobMessage::Unpin {
                                blob: id.0.to_vec(),
                                holder: holder.clone(),
                            },
                        ));
                    }
                } else {
                    for &to in &set {
                        if to == self.me || m.confirmed.contains(&to) {
                            continue;
                        }
                        changed |= m.sent.insert(to);
                        sends.push((
                            to,
                            wire::BlobMessage::Pin {
                                blob: id.0.to_vec(),
                                manifest: manifest.clone(),
                                holder: holder.clone(),
                                sources: sources.clone(),
                            },
                        ));
                    }
                }
            }
            if changed && let Err(f) = self.persist(&st, id) {
                mesh.fault(format!("blob {}: {}", self.name, f.message));
            }
        }
        for (to, message) in sends {
            self.send(mesh, None, to, message);
        }
    }

    fn send(
        &self,
        mesh: &Arc<Mesh>,
        link: Option<&Arc<Link>>,
        to: WorkerId,
        message: wire::BlobMessage,
    ) {
        let frame = BlobFrame {
            name: self.name.clone(),
            message,
        };
        // A request that cannot go out makes its source unreachable for
        // the store at the next tick.
        let failed = matches!(frame.message, wire::BlobMessage::Get { .. }).then(|| {
            let unreachable = self.unreachable.clone();
            Box::new(move || {
                unreachable.lock().expect("blob lock").insert(to);
            }) as Box<dyn FnOnce() + Send>
        });
        match link {
            Some(link) if link.worker == to => {
                if link.post(&Frame::Blob(frame)).is_err()
                    && let Some(failed) = failed
                {
                    failed();
                }
            }
            _ => mesh.send_blob(to, frame, failed),
        }
    }

    /// Carries out what the store asks: answers go back over `link`.
    fn run(&self, mesh: &Arc<Mesh>, link: Option<&Arc<Link>>, out: Vec<BlobOutput>) {
        let mut stored = false;
        for o in out {
            match o {
                BlobOutput::Send(to, message) => {
                    let message = self.to_wire(message);
                    self.send(mesh, link, to, message);
                }
                BlobOutput::Event(BlobEvent::Complete(_)) => stored = true,
                BlobOutput::Event(BlobEvent::Corrupt { from, .. }) => {
                    self.corrupt.fetch_add(1, Ordering::Relaxed);
                    mesh.fault(format!(
                        "blob {}: worker {from} sent an item that did not match its hash",
                        self.name
                    ));
                }
                BlobOutput::Event(BlobEvent::Pinned { by, blob, holder }) => {
                    let mut st = self.lock();
                    if let Some(m) = st.mine.get_mut(&(blob, holder))
                        && !m.unpinning
                    {
                        m.confirmed.insert(by);
                        if m.sent.insert(by)
                            && let Err(f) = self.persist(&st, blob)
                        {
                            mesh.fault(format!("blob {}: {}", self.name, f.message));
                        }
                    }
                }
                BlobOutput::Event(BlobEvent::Unpinned { by, blob, holder }) => {
                    let mut st = self.lock();
                    let key = (blob, holder);
                    if let Some(m) = st.mine.get_mut(&key)
                        && m.unpinning
                    {
                        m.sent.remove(&by);
                        if m.sent.is_empty() {
                            st.mine.remove(&key);
                        }
                        if let Err(f) = self.persist(&st, blob) {
                            mesh.fault(format!("blob {}: {}", self.name, f.message));
                        }
                    }
                }
            }
        }
        if stored {
            self.changed.send_modify(|n| *n += 1);
        }
    }

    fn to_wire(&self, message: BlobMessage) -> wire::BlobMessage {
        match message {
            BlobMessage::Pin {
                blob,
                manifest,
                holder,
                sources,
            } => wire::BlobMessage::Pin {
                blob: blob.0.to_vec(),
                manifest: manifest.map(|m| m.encode()),
                holder,
                sources,
            },
            BlobMessage::Unpin { blob, holder } => wire::BlobMessage::Unpin {
                blob: blob.0.to_vec(),
                holder,
            },
            BlobMessage::Pinned { blob, holder } => wire::BlobMessage::Pinned {
                blob: blob.0.to_vec(),
                holder,
            },
            BlobMessage::Unpinned { blob, holder } => wire::BlobMessage::Unpinned {
                blob: blob.0.to_vec(),
                holder,
            },
            BlobMessage::Get(hash) => wire::BlobMessage::Get {
                hash: hash.to_vec(),
                deadline_ms: millis(self.options.timeout),
            },
            // The store never sends items itself: `serve` does, in pieces.
            BlobMessage::Item { hash, .. } | BlobMessage::Missing(hash) => {
                wire::BlobMessage::Missing(hash.to_vec())
            }
        }
    }

    /// Takes in a message from a member.
    pub(crate) fn receive(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        message: wire::BlobMessage,
    ) {
        let from = link.worker;
        let message = match message {
            wire::BlobMessage::Get { hash, deadline_ms } => {
                if let Some(hash) = hash32(&hash) {
                    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
                    tokio::spawn(
                        self.clone()
                            .serve(mesh.clone(), link.clone(), hash, deadline),
                    );
                }
                return;
            }
            wire::BlobMessage::Item {
                hash,
                offset,
                size,
                data,
            } => {
                if let Some(hash) = hash32(&hash) {
                    self.piece(mesh, from, hash, offset, size, data);
                }
                return;
            }
            wire::BlobMessage::Pin {
                blob,
                manifest,
                holder,
                sources,
            } => {
                let Some(blob) = hash32(&blob).map(BlobId) else {
                    return;
                };
                // A manifest that does not decode is left out: the replica
                // fetches it.
                let manifest = manifest.and_then(|m| Manifest::decode(&m).ok());
                BlobMessage::Pin {
                    blob,
                    manifest,
                    holder,
                    sources,
                }
            }
            wire::BlobMessage::Unpin { blob, holder } => match hash32(&blob) {
                Some(blob) => BlobMessage::Unpin {
                    blob: BlobId(blob),
                    holder,
                },
                None => return,
            },
            wire::BlobMessage::Pinned { blob, holder } => match hash32(&blob) {
                Some(blob) => BlobMessage::Pinned {
                    blob: BlobId(blob),
                    holder,
                },
                None => return,
            },
            wire::BlobMessage::Unpinned { blob, holder } => match hash32(&blob) {
                Some(blob) => BlobMessage::Unpinned {
                    blob: BlobId(blob),
                    holder,
                },
                None => return,
            },
            wire::BlobMessage::Missing(hash) => match hash32(&hash) {
                Some(hash) => BlobMessage::Missing(hash),
                None => return,
            },
        };
        let changes = match &message {
            BlobMessage::Pin { blob, .. } | BlobMessage::Unpin { blob, .. } => Some(*blob),
            _ => None,
        };
        let out = {
            let mut st = self.lock();
            let out = st.store.handle(from, message);
            // Pins are stored before they are confirmed.
            if let Some(blob) = changes
                && let Err(f) = self.persist(&st, blob)
            {
                mesh.fault(format!("blob {}: {}", self.name, f.message));
                return;
            }
            out
        };
        self.run(mesh, Some(link), out);
    }

    /// Answers a `get`: the item in pieces on the link's bulk queue, or
    /// `missing`.
    async fn serve(
        self: Arc<Self>,
        mesh: Arc<Mesh>,
        link: Arc<Link>,
        hash: Hash,
        deadline: Instant,
    ) {
        let items = self.items.clone();
        let read = tokio::task::spawn_blocking(move || items.read(&hash)).await;
        let bytes = match read {
            Ok(Ok(Some(bytes))) => Some(bytes),
            Ok(Err(e)) => {
                mesh.fault(format!("blob {}: reading an item: {e}", self.name));
                None
            }
            _ => None,
        };
        let bytes = bytes.filter(|b| {
            let good = chunk_hash(b) == hash || Manifest::decode(b).is_ok_and(|m| m.id().0 == hash);
            if !good {
                self.damaged(&mesh, hash);
            }
            good
        });
        let sent = bytes.is_some_and(|bytes| {
            let size = bytes.len() as u64;
            let mut frames = Vec::with_capacity(bytes.len().div_ceil(PIECE).max(1));
            let mut offset = 0;
            loop {
                let end = (offset + PIECE).min(bytes.len());
                frames.push(Frame::Blob(BlobFrame {
                    name: self.name.clone(),
                    message: wire::BlobMessage::Item {
                        hash: hash.to_vec(),
                        offset: offset as u64,
                        size,
                        data: bytes[offset..end].to_vec(),
                    },
                }));
                offset = end;
                if offset >= bytes.len() {
                    break;
                }
            }
            link.post_bulk(&frames, deadline).is_ok()
        });
        if !sent {
            let _ = link.post(&Frame::Blob(BlobFrame {
                name: self.name.clone(),
                message: wire::BlobMessage::Missing(hash.to_vec()),
            }));
        }
    }

    /// Takes in a piece of an item this worker asked `from` for.
    fn piece(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        hash: Hash,
        offset: u64,
        size: u64,
        data: Vec<u8>,
    ) {
        let whole = {
            let mut st = self.lock();
            let now = st.store.ticks();
            let asked = matches!(
                st.store.item(&hash),
                ItemState::Fetching { from: f, .. } if f == from
            );
            let key = (from, hash);
            if offset == 0 {
                if !asked || size > MAX_ITEM as u64 {
                    st.arriving.remove(&key);
                    return;
                }
                st.arriving.insert(
                    key,
                    Assembly {
                        size: size as usize,
                        bytes: Vec::with_capacity(size as usize),
                        last: now,
                    },
                );
            }
            let Some(a) = st.arriving.get_mut(&key) else {
                return;
            };
            if a.bytes.len() as u64 != offset
                || a.size as u64 != size
                || a.bytes.len() + data.len() > a.size
            {
                st.arriving.remove(&key);
                return;
            }
            a.bytes.extend_from_slice(&data);
            a.last = now;
            let done = a.bytes.len() == a.size;
            st.store.touch(from, &hash);
            if !done {
                return;
            }
            st.arriving.remove(&key).map(|a| a.bytes)
        };
        let Some(bytes) = whole else { return };
        let rt = self.clone();
        let mesh = mesh.clone();
        tokio::spawn(async move {
            // Check the item and store it outside the lock; the store
            // checks it again and keeps what is already stored.
            let items = rt.items.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let good = chunk_hash(&bytes) == hash
                    || Manifest::decode(&bytes).is_ok_and(|m| m.id().0 == hash);
                if good && let Err(e) = items.write(&hash, &bytes) {
                    return Err(e);
                }
                Ok(bytes)
            })
            .await;
            let bytes = match bytes {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(e)) => {
                    mesh.fault(format!("blob {}: storing an item: {e}", rt.name));
                    return;
                }
                Err(_) => return,
            };
            let out = {
                let mut st = rt.lock();
                st.store.handle(from, BlobMessage::Item { hash, bytes })
            };
            rt.run(&mesh, None, out);
            rt.changed.send_modify(|n| *n += 1);
        });
    }
}

/// Where a worker keeps the items of one `blob` object: in memory, or in
/// files under a directory. Clones share the same items.
#[derive(Clone)]
pub(crate) struct Items(Arc<ItemsInner>);

enum ItemsInner {
    Memory(Mutex<HashMap<Hash, Bytes>>),
    Disk {
        root: PathBuf,
        present: Mutex<HashSet<Hash>>,
    },
}

impl Items {
    fn memory() -> Self {
        Self(Arc::new(ItemsInner::Memory(Mutex::new(HashMap::new()))))
    }

    /// The items stored under `root`.
    fn open(root: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(root)?;
        let mut present = HashSet::new();
        for dir in std::fs::read_dir(root)? {
            let dir = dir?;
            if !dir.file_type()?.is_dir() {
                continue;
            }
            for file in std::fs::read_dir(dir.path())? {
                let file = file?;
                match file.file_name().to_str().map(str::parse::<BlobId>) {
                    Some(Ok(hash)) => {
                        present.insert(hash.0);
                    }
                    // A temporary file of a write that did not finish.
                    _ => {
                        let _ = std::fs::remove_file(file.path());
                    }
                }
            }
        }
        Ok(Self(Arc::new(ItemsInner::Disk {
            root: root.to_path_buf(),
            present: Mutex::new(present),
        })))
    }

    fn path(root: &Path, hash: &Hash) -> PathBuf {
        root.join(format!("{:02x}", hash[0]))
            .join(BlobId(*hash).to_string())
    }

    pub(crate) fn has(&self, hash: &Hash) -> bool {
        match &*self.0 {
            ItemsInner::Memory(items) => items.lock().expect("items lock").contains_key(hash),
            ItemsInner::Disk { present, .. } => present.lock().expect("items lock").contains(hash),
        }
    }

    fn read(&self, hash: &Hash) -> std::io::Result<Option<Bytes>> {
        match &*self.0 {
            ItemsInner::Memory(items) => Ok(items.lock().expect("items lock").get(hash).cloned()),
            ItemsInner::Disk { root, present } => {
                if !present.lock().expect("items lock").contains(hash) {
                    return Ok(None);
                }
                match std::fs::read(Self::path(root, hash)) {
                    Ok(bytes) => Ok(Some(Bytes::from(bytes))),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        present.lock().expect("items lock").remove(hash);
                        Ok(None)
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// Stores `bytes` under `hash`, unless something is stored there.
    fn write(&self, hash: &Hash, bytes: &[u8]) -> std::io::Result<()> {
        if self.has(hash) {
            return Ok(());
        }
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items
                    .lock()
                    .expect("items lock")
                    .insert(*hash, Bytes::copy_from_slice(bytes));
            }
            ItemsInner::Disk { root, present } => {
                write_file(&Self::path(root, hash), bytes)?;
                present.lock().expect("items lock").insert(*hash);
            }
        }
        Ok(())
    }

    fn hashes(&self) -> Vec<Hash> {
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items.lock().expect("items lock").keys().copied().collect()
            }
            ItemsInner::Disk { present, .. } => present
                .lock()
                .expect("items lock")
                .iter()
                .copied()
                .collect(),
        }
    }
}

impl Storage for Items {
    fn get(&self, hash: &Hash) -> Option<Vec<u8>> {
        self.read(hash).ok().flatten().map(|b| b.to_vec())
    }

    fn contains(&self, hash: &Hash) -> bool {
        self.has(hash)
    }

    fn put(&mut self, hash: Hash, bytes: Vec<u8>) {
        // A failed write leaves the item missing; the store wants it again.
        let _ = self.write(&hash, &bytes);
    }

    fn remove(&mut self, hash: &Hash) {
        self.delete(hash);
    }
}

impl Items {
    fn delete(&self, hash: &Hash) {
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items.lock().expect("items lock").remove(hash);
            }
            ItemsInner::Disk { root, present } => {
                present.lock().expect("items lock").remove(hash);
                let _ = std::fs::remove_file(Self::path(root, hash));
            }
        }
    }
}

/// Writes `bytes` to `path` through a temporary file of its own, synced
/// and renamed, so that a crash leaves the old contents or the new ones,
/// and two writes of the same file do not meet.
pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}-{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("item"),
        std::process::id(),
        crate::serve::next_temp()
    ));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    crate::hold::sync_dir(dir)
}

fn hash32(bytes: &[u8]) -> Option<Hash> {
    bytes.try_into().ok()
}

fn millis(d: Duration) -> u64 {
    d.as_millis().try_into().unwrap_or(u64::MAX)
}

/// `d` in ticks of the store's loop, at least one.
fn ticks(d: Duration) -> u64 {
    let n = d.as_nanos().div_ceil(TICK.as_nanos());
    u64::try_from(n).unwrap_or(u64::MAX).max(1)
}

fn storage_failure(e: std::io::Error) -> Failure {
    Failure::new(FailureKind::Failed, format!("blob storage: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_checked() {
        assert!(BlobOptions::new().check().is_ok());
        assert!(BlobOptions::new().replicas(0).check().is_err());
        assert!(BlobOptions::new().chunk_size(0).check().is_err());
        assert!(
            BlobOptions::new()
                .chunk_size(CHUNK_SIZE + 1)
                .check()
                .is_err()
        );
        assert!(BlobOptions::new().timeout(Duration::ZERO).check().is_err());
    }

    #[test]
    fn items_on_disk_survive_and_temporary_files_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("items");
        let items = Items::open(&root).unwrap();
        let hash = chunk_hash(b"hello");
        items.write(&hash, b"hello").unwrap();
        assert!(items.has(&hash));
        let stray = root.join(format!("{:02x}", hash[0])).join(".x.tmp");
        std::fs::write(&stray, b"half").unwrap();
        let again = Items::open(&root).unwrap();
        assert_eq!(again.read(&hash).unwrap().unwrap().as_ref(), b"hello");
        assert_eq!(again.hashes(), vec![hash]);
        assert!(!stray.exists());
        again.delete(&hash);
        assert!(!again.has(&hash));
        assert!(again.read(&hash).unwrap().is_none());
    }
}
