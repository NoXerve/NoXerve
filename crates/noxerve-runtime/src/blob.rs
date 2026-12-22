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
//! let id = files.put_reader(file).await?.id(); // stored here, pinned on the replicas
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
//! The write returns once each member confirmed the pin or was lost, and
//! says, as [`Written`], whether any confirmed. The writer keeps its own
//! copy as long as it pins the blob.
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
//! ranking. A worker that lacks an item answers with the workers that may
//! have it, its own sources and pinners for it, and the read asks those
//! too. It asks each worker at most once for an item, and fails with
//! `not-found` once each one it knows answered that it lacks the item or
//! could not be reached: no time limit ends a read. What it fetched stays
//! for the grace period after the read, as a cache. Every chunk is checked
//! against its hash when it arrives and when it is read from storage; a
//! chunk that fails is dropped and fetched again.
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

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use noxerve_placement::{GroupSalt, WorkerId};
use noxerve_replication::Incarnation;
use noxerve_replication::blob::{
    BlobConfig, BlobId, BlobMessage, CHUNK_SIZE, Checked, Hash, ItemState, Manifest, Pinner,
    chunk_hash,
};
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::sync::{mpsc, watch};

use crate::hold::hex;
use crate::machines::blobs::{
    Blobs, Input, MAX_ITEM, MyPin, Output, Pins, READ_HOLDER, ROUND, Restored, Settings,
};
use crate::mesh::{Link, Mesh};
use crate::storage::StoragePath;
use crate::wire::{self, BlobFrame, Failure, FailureKind, Frame};

/// The largest piece of an item in one frame: 64 KiB.
pub const PIECE: usize = 64 << 10;

/// Options of a declared `blob` object. Every worker of the service
/// declares it with the same options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobOptions {
    replicas: Option<usize>,
    chunk_size: u32,
    grace: Duration,
}

impl Default for BlobOptions {
    /// `[workers].replicas` replicas, chunks of 1 MiB and 10 minutes of
    /// grace.
    fn default() -> Self {
        Self {
            replicas: None,
            chunk_size: CHUNK_SIZE,
            grace: Duration::from_secs(600),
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
        Ok(())
    }

    fn config(&self) -> BlobConfig {
        BlobConfig {
            grace_ticks: ticks(self.grace),
            ..BlobConfig::default()
        }
    }
}

/// Where [`Blob::put`] left a blob when it returned.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    /// Stored here and pinned on the replica set: another worker of the
    /// set confirmed the pin, and each of the others confirmed it or was
    /// lost.
    Replicated(BlobId),
    /// Stored on this worker only: no other worker of the replica set
    /// confirmed the pin, because each was lost or declares no such
    /// `blob` object, or the set holds only this worker. This worker keeps pinning the blob on the set as the
    /// view changes; until a member pulls it, the blob is only in this
    /// worker's storage.
    WriterOnly(BlobId),
}

impl Written {
    /// The blob's id.
    pub fn id(self) -> BlobId {
        match self {
            Written::Replicated(id) | Written::WriterOnly(id) => id,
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
    /// Whether a collection may run now: no write holds it off.
    #[cfg(test)]
    pub(crate) fn may_collect(&self) -> bool {
        self.rt.collecting.try_write().is_ok()
    }

    pub(crate) fn new(mesh: Arc<Mesh>, rt: Arc<BlobRt>) -> Self {
        Self { mesh, rt }
    }

    /// The object's name.
    pub fn name(&self) -> &str {
        &self.rt.name
    }

    /// Stores `bytes` as a blob, pins it for this worker, and returns its
    /// id and where it is. See [`Blob::put_reader`].
    pub async fn put(&self, bytes: &[u8]) -> Result<Written, Failure> {
        self.put_reader(bytes).await
    }

    /// Stores what `reader` gives, up to its end, as a blob, and pins it
    /// for this worker. Holds one chunk in memory at a time. Returns once
    /// the blob is stored here and each other worker of its replica set
    /// has confirmed the pin, answered that it declares no such `blob`
    /// object, or been lost: the pin could not be sent to it, or
    /// membership declared it dead or gone. The members of
    /// the replica set pull the blob in the background; a read on any
    /// worker after this returns finds it while this worker or one of
    /// them holds it. [`Written`] says whether another worker confirmed.
    /// Fails with `unavailable` if the worker leaves meanwhile.
    pub async fn put_reader<R: AsyncRead + Unpin>(
        &self,
        mut reader: R,
    ) -> Result<Written, Failure> {
        self.mesh.takes_writes()?;
        // No collection runs while items are stored that no pin keeps yet.
        let writing = self.rt.collecting.read().await;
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
            let write = move || {
                let hash = chunk_hash(&buf);
                items.rewrite(&hash, &buf).map(|()| hash)
            };
            let written = self.mesh.driver.block(write).await.flatten();
            let hash = written.map_err(storage_failure)?;
            self.rt.step(&self.mesh, Input::Stored(hash));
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
        let items = self.rt.items.clone();
        let bytes = manifest.encode();
        let write = move || items.rewrite(&id.0, &bytes);
        let written = self.mesh.driver.block(write).await.flatten();
        written.map_err(storage_failure)?;
        self.rt.step(&self.mesh, Input::Stored(id.0));
        let mut write = Writing::start(&self.mesh, &self.rt, manifest)?;
        while self.rt.ask(&self.mesh, Blobs::is_busy) {
            self.rt.step(&self.mesh, Input::Continue);
            tokio::task::yield_now().await;
        }
        // The pin keeps every item now: collections go on while the
        // replicas answer.
        drop(writing);
        let replicated = self.rt.placed(&self.mesh, write.write).await?;
        if !write.over(true) {
            // A read found a chunk damaged since it was stored, and dropped
            // it.
            return Err(Failure::new(
                FailureKind::Failed,
                format!("blob storage: a chunk of blob {id} was damaged as it was written"),
            ));
        }
        Ok(if replicated {
            Written::Replicated(id)
        } else {
            Written::WriterOnly(id)
        })
    }

    /// Opens blob `id` for reading. Waits until its manifest is known,
    /// from this worker's storage or from a worker that has it; fails with
    /// `not-found` once every worker it knows to ask has answered that it
    /// lacks it or could not be reached. It asks the replica set and the
    /// next workers in the ranking, and the workers their answers name.
    /// The reader gives the chunks in order, as they arrive, and ends with
    /// `not-found` the same way for a chunk.
    pub async fn get(&self, id: BlobId) -> Result<BlobReader, Failure> {
        let mut read = Reading::start(&self.mesh, &self.rt, id);
        let manifest = read.manifest().await?;
        let (tx, rx) = mpsc::channel(2);
        let size = manifest.size();
        self.mesh.driver.spawn(read.feed(manifest, tx));
        Ok(BlobReader {
            size,
            rx,
            current: Bytes::new(),
        })
    }

    /// Whether every chunk of blob `id` is stored on this worker.
    pub fn has(&self, id: BlobId) -> bool {
        self.rt.ask(&self.mesh, |b| b.store().is_settled(id))
    }

    /// The manifest of blob `id`, if this worker knows it.
    pub fn manifest(&self, id: BlobId) -> Option<Manifest> {
        self.rt.ask(&self.mesh, |b| b.store().manifest(id).cloned())
    }

    /// Pins blob `id` for this worker: on its replica set, and here.
    pub fn pin(&self, id: BlobId) -> Result<(), Failure> {
        self.mesh.takes_writes()?;
        self.rt.pin_mine(&self.mesh, id, &self.rt.holder)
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
        self.mesh.takes_writes()?;
        self.rt.pin_mine(&self.mesh, id, holder)
    }

    /// Unpins blob `id` for this worker, everywhere this worker pinned it.
    pub fn unpin(&self, id: BlobId) -> Result<(), Failure> {
        self.mesh.takes_writes()?;
        self.rt.unpin_mine(&self.mesh, id, &self.rt.holder)
    }

    /// Unpins blob `id` for `holder`, everywhere this worker pinned it for
    /// that holder.
    pub fn unpin_as(&self, id: BlobId, holder: &[u8]) -> Result<(), Failure> {
        self.mesh.takes_writes()?;
        self.rt.unpin_mine(&self.mesh, id, holder)
    }

    /// The blobs this worker keeps: pinned here, read here, or within
    /// their grace period.
    pub fn ids(&self) -> Vec<BlobId> {
        self.rt.ask(&self.mesh, |b| b.store().blobs().collect())
    }

    /// The replica set of blob `id` in the current view.
    pub fn replicas(&self, id: BlobId) -> Vec<WorkerId> {
        self.rt.ask(&self.mesh, |b| b.replica_set(id))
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

/// A write whose items are all stored: the pin it made, until it is over.
/// Dropped, it fails, and takes back that pin.
struct Writing {
    mesh: Arc<Mesh>,
    rt: Arc<BlobRt>,
    id: BlobId,
    write: u64,
    over: bool,
}

impl Writing {
    /// Pins the blob for the write, here and on its replica set.
    fn start(mesh: &Arc<Mesh>, rt: &Arc<BlobRt>, manifest: Manifest) -> Result<Self, Failure> {
        mesh.takes_writes()?;
        let mut write = Self {
            mesh: mesh.clone(),
            rt: rt.clone(),
            id: manifest.id(),
            write: rt.writes.fetch_add(1, Ordering::Relaxed),
            over: false,
        };
        let written = Input::Written {
            write: write.write,
            manifest,
            holder: rt.holder.clone(),
        };
        match rt.step_stored(mesh, written) {
            Ok(()) => Ok(write),
            Err(e) => {
                write.over(false);
                Err(e)
            }
        }
    }

    /// Ends the write, and returns whether it left the blob whole and
    /// pinned. `stored`: whether its pin was stored.
    fn over(&mut self, stored: bool) -> bool {
        self.over = true;
        let over = Input::WriteOver {
            write: self.write,
            blob: self.id,
            holder: self.rt.holder.clone(),
            stored,
        };
        let unpinned = self.rt.step_stored(&self.mesh, over);
        if let Err(f) = unpinned {
            // The pins are written again at the next repair.
            self.mesh.fault(f.message);
        }
        let mut ended = self.rt.ended.lock().expect("ended writes lock");
        ended.remove(&self.write).unwrap_or(false)
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        if !self.over {
            self.over(false);
        }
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
        let manifest = rt.stored_manifest(mesh, id);
        rt.step(mesh, Input::Read(id, manifest));
        Self {
            mesh: mesh.clone(),
            rt: rt.clone(),
            id,
            changed,
        }
    }

    /// Waits until `here` holds, or until every source of item `hash`
    /// failed it once since this wait began: answered `missing`, sent it
    /// corrupt or could not be reached. `Ok(false)` then.
    async fn wait(&mut self, hash: Hash, here: impl Fn(&Self) -> bool) -> Result<bool, Failure> {
        let waiting = Waiting::new(&self.rt, hash);
        self.rt.step(&self.mesh, Input::Wait(hash));
        loop {
            self.changed.borrow_and_update();
            if here(self) {
                return Ok(true);
            }
            if waiting.reported() {
                return Ok(false);
            }
            if self.rt.stopped.load(Ordering::Relaxed) {
                return Err(left());
            }
            // The sender lives as long as `self.rt`.
            let _ = self.changed.changed().await;
        }
    }

    async fn manifest(&mut self) -> Result<Manifest, Failure> {
        let id = self.id;
        let known = |r: &Self| r.rt.ask(&r.mesh, |b| b.store().manifest(id).cloned());
        if self.wait(id.0, |r| known(r).is_some()).await?
            && let Some(m) = known(self)
        {
            return Ok(m);
        }
        Err(Failure::new(
            FailureKind::NotFound,
            format!("no worker holds blob {id}"),
        ))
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
                self.rt.missing(&self.mesh, hash);
                match self.wait(hash, |r| r.rt.items.has(&hash)).await {
                    Ok(true) => {}
                    Ok(false) => {
                        break Err(Failure::new(
                            FailureKind::NotFound,
                            format!("no worker holds a chunk of blob {}", self.id),
                        ));
                    }
                    Err(f) => break Err(f),
                }
            };
            let failed = chunk.is_err();
            if tx.send(chunk).await.is_err() || failed {
                return;
            }
        }
    }
}

/// A read's wait for one item, counted in [`BlobRt`] while it lasts.
struct Waiting {
    rt: Arc<BlobRt>,
    hash: Hash,
    /// How many times the item was reported before the wait began.
    from: u64,
}

impl Waiting {
    fn new(rt: &Arc<BlobRt>, hash: Hash) -> Self {
        let mut waits = rt.waits.lock().expect("blob waits lock");
        let (readers, reports) = waits.entry(hash).or_default();
        *readers += 1;
        let from = *reports;
        Self {
            rt: rt.clone(),
            hash,
            from,
        }
    }

    /// Whether the item was reported unavailable since the wait began.
    fn reported(&self) -> bool {
        let waits = self.rt.waits.lock().expect("blob waits lock");
        waits.get(&self.hash).is_some_and(|&(_, n)| n > self.from)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waits = self.rt.waits.lock().expect("blob waits lock");
        if let Some((readers, _)) = waits.get_mut(&self.hash) {
            *readers -= 1;
            if *readers == 0 {
                waits.remove(&self.hash);
            }
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.rt.step(&self.mesh, Input::ReadOver(self.id));
    }
}

/// What one step of the object's state machine gave, to carry out.
struct Batch {
    outputs: Vec<Output>,
    /// The link the input came on: answers to its worker go back over it.
    link: Option<Arc<Link>>,
    /// Where a failure to store goes, for a caller that waits for it.
    failed: Option<Arc<OnceLock<Failure>>>,
}

/// What an object is declared in: the worker and its group.
pub(crate) struct Place<'a> {
    /// This worker.
    pub(crate) me: WorkerId,
    /// Its incarnation.
    pub(crate) incarnation: Incarnation,
    /// The service.
    pub(crate) service: &'a str,
    /// The group's seed.
    pub(crate) seed: &'a [u8],
    /// The replicas the service declares.
    pub(crate) replicas: usize,
}

/// One declared `blob` object on one worker: the driver of its
/// [state machine](Blobs), which lives in the worker's core.
pub(crate) struct BlobRt {
    name: String,
    options: BlobOptions,
    /// The holder [`Blob::put`] and [`Blob::pin`] pin for.
    holder: Vec<u8>,
    items: Items,
    /// Where the pins live, with a data directory.
    pins: Option<StoragePath>,
    /// What the state machine gave and nobody carried out yet, in the order
    /// of its steps.
    queue: Mutex<VecDeque<Batch>>,
    /// Held while the queue is carried out, so that the outputs take
    /// effect in order. Keeps the blobs whose pins are not on stable
    /// storage as the state machine gave them: no message about them goes
    /// out.
    carrying: Mutex<BTreeSet<BlobId>>,
    /// Members a request or a pin could not be sent to, for the next
    /// round.
    unreachable: Arc<Mutex<BTreeSet<WorkerId>>>,
    /// Members a link to which closed, for the next round.
    closed: Mutex<BTreeSet<WorkerId>>,
    /// Bumped whenever an item is stored, an item is reported unavailable,
    /// a write is placed or the worker leaves, for reads and writes.
    changed: watch::Sender<u64>,
    /// The items reads wait for: how many reads wait, and how many times
    /// the item was reported unavailable while one waited.
    waits: Mutex<BTreeMap<Hash, (usize, u64)>>,
    /// The worker left: what waits ends.
    stopped: AtomicBool,
    /// Writes hold it shared, collection exclusive, so that a collection
    /// never removes a chunk a write stored and has not pinned yet.
    collecting: tokio::sync::RwLock<()>,
    /// The number of the next write.
    writes: AtomicU64,
    /// The writes that are over and not told yet: whether each left its
    /// blob whole and pinned.
    ended: Mutex<BTreeMap<u64, bool>>,
    corrupt: AtomicU64,
}

/// A blob's pins on disk.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct PinRecord {
    /// The other workers' holders that pin it on this worker. In a record
    /// without them, their workers pin it here again as the view changes.
    #[serde(default)]
    pinners: Vec<PinnerRecord>,
    sources: Vec<WorkerId>,
    /// This worker's own pins.
    #[serde(default)]
    mine: Vec<MineRecord>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct PinnerRecord {
    worker: WorkerId,
    #[serde(with = "crate::wire::plain_bytes")]
    holder: Vec<u8>,
    number: wire::PinNumber,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct MineRecord {
    #[serde(with = "crate::wire::plain_bytes")]
    holder: Vec<u8>,
    #[serde(default)]
    number: wire::PinNumber,
    unpinning: bool,
    #[serde(default)]
    pinned_on: Vec<(WorkerId, wire::PinNumber)>,
}

impl From<PinRecord> for Pins {
    fn from(record: PinRecord) -> Self {
        let pinner = |p: PinnerRecord| Pinner {
            worker: p.worker,
            holder: p.holder,
            number: p.number.into(),
        };
        let mine = |m: MineRecord| MyPin {
            holder: m.holder,
            number: m.number.into(),
            unpinning: m.unpinning,
            sent: (m.pinned_on.into_iter())
                .map(|(w, n)| (w, n.into()))
                .collect(),
        };
        Self {
            pinners: record.pinners.into_iter().map(pinner).collect(),
            sources: record.sources,
            mine: record.mine.into_iter().map(mine).collect(),
        }
    }
}

impl From<Pins> for PinRecord {
    fn from(pins: Pins) -> Self {
        let pinner = |p: Pinner| PinnerRecord {
            worker: p.worker,
            holder: p.holder,
            number: p.number.into(),
        };
        let mine = |m: MyPin| MineRecord {
            holder: m.holder,
            number: m.number.into(),
            unpinning: m.unpinning,
            pinned_on: (m.sent.into_iter()).map(|(w, n)| (w, n.into())).collect(),
        };
        Self {
            pinners: pins.pinners.into_iter().map(pinner).collect(),
            sources: pins.sources,
            mine: pins.mine.into_iter().map(mine).collect(),
        }
    }
}

impl BlobRt {
    /// The object's driver, and its state machine for the worker's core,
    /// from what an earlier start left in the data directory.
    pub(crate) fn new(
        name: &str,
        options: BlobOptions,
        place: &Place<'_>,
        data_dir: Option<&StoragePath>,
    ) -> std::io::Result<(Self, Blobs)> {
        let root = data_dir.map(|d| d.join("blobs").join(hex(name.as_bytes())));
        let items = match &root {
            Some(root) => Items::open(root.join("items"))?,
            None => Items::memory(),
        };
        let pins = root.as_ref().map(|r| r.join("pins"));
        let mut restored = Restored {
            items: items.hashes().into_iter().collect(),
            pins: BTreeMap::new(),
        };
        if let Some(dir) = &pins {
            for name in dir.open()? {
                let Ok(id) = name.parse::<BlobId>() else {
                    continue;
                };
                let Some(bytes) = dir.join(name).read()? else {
                    continue;
                };
                let record: PinRecord = wire::from_cbor(&bytes)
                    .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))?;
                restored
                    .pins
                    .insert(id, (record.into(), items.manifest(id)));
            }
        }
        let settings = Settings {
            me: place.me,
            incarnation: place.incarnation,
            salt: GroupSalt::derive(place.seed),
            domain: format!("{}/state/{name}", place.service).into_bytes(),
            replicas: options.replicas.unwrap_or(place.replicas),
            config: options.config(),
        };
        let (blobs, removed) = Blobs::new(settings, restored);
        for o in removed {
            if let Output::Remove(hash) = o {
                items.delete(&hash);
            }
        }
        let rt = Self {
            name: name.to_string(),
            options,
            holder: format!("worker {}", place.me).into_bytes(),
            items,
            pins,
            queue: Mutex::default(),
            writes: AtomicU64::new(0),
            ended: Mutex::default(),
            carrying: Mutex::default(),
            unreachable: Arc::default(),
            closed: Mutex::default(),
            changed: watch::channel(0).0,
            waits: Mutex::default(),
            stopped: AtomicBool::new(false),
            collecting: tokio::sync::RwLock::new(()),
            corrupt: AtomicU64::new(0),
        };
        Ok((rt, blobs))
    }

    /// Asks the object's state machine.
    fn ask<R>(&self, mesh: &Mesh, f: impl FnOnce(&Blobs) -> R) -> R {
        mesh.with_blobs(&self.name, f)
    }

    /// Takes the outputs of one step, under the lock the step ran under:
    /// the queue is in the order of the steps. [`carry`](Self::carry)
    /// follows once that lock is released.
    pub(crate) fn queue(&self, outputs: Vec<Output>) {
        self.queue_batch(Batch {
            outputs,
            link: None,
            failed: None,
        });
    }

    fn queue_batch(&self, batch: Batch) {
        if !batch.outputs.is_empty() {
            self.queue.lock().expect("blob queue").push_back(batch);
        }
    }

    /// Feeds `input` to the state machine and queues what it gives.
    fn feed(
        &self,
        mesh: &Arc<Mesh>,
        input: Input,
        link: Option<Arc<Link>>,
        failed: Option<Arc<OnceLock<Failure>>>,
    ) {
        mesh.step_blobs(&self.name, input, |outputs| {
            self.queue_batch(Batch {
                outputs,
                link,
                failed,
            });
        });
    }

    /// Feeds `input` to the state machine and carries out what it gives.
    fn step(&self, mesh: &Arc<Mesh>, input: Input) {
        self.feed(mesh, input, None, None);
        self.carry(mesh);
    }

    /// Like [`step`](Self::step), and returns once what the input led to
    /// is carried out; fails if it could not be stored.
    fn step_stored(&self, mesh: &Arc<Mesh>, input: Input) -> Result<(), Failure> {
        let failed = Arc::new(OnceLock::new());
        self.feed(mesh, input, None, Some(failed.clone()));
        self.finish(mesh);
        match failed.get() {
            Some(f) => Err(f.clone()),
            None => Ok(()),
        }
    }

    /// Returns once everything queued before is carried out.
    fn finish(&self, mesh: &Arc<Mesh>) {
        let mut unsaved = self.carrying.lock().expect("blob lock");
        self.drain(mesh, &mut unsaved);
        drop(unsaved);
        self.carry(mesh);
    }

    /// Goes on with the scans of large blobs in a task of its own, so that
    /// what else the core has to do comes between.
    fn go_on(&self, mesh: &Arc<Mesh>) {
        let Some(rt) = mesh.blobs.get(&self.name).cloned() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            while rt.ask(&mesh, Blobs::is_busy) {
                rt.step(&mesh, Input::Continue);
                tokio::task::yield_now().await;
            }
        });
    }

    /// Collects in a task of its own, unless a write is under way: the next
    /// round asks again then. A write waits until the items are removed.
    fn collect(&self, mesh: &Arc<Mesh>) {
        let Some(rt) = mesh.blobs.get(&self.name).cloned() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let Ok(_alone) = rt.collecting.try_write() else {
                return;
            };
            loop {
                rt.feed(&mesh, Input::Collect, None, None);
                rt.finish(&mesh);
                if !rt.ask(&mesh, Blobs::is_collecting) {
                    return;
                }
                tokio::task::yield_now().await;
            }
        });
    }

    /// Carries out what is queued, unless another thread does: that one
    /// looks at the queue again once it is done.
    pub(crate) fn carry(&self, mesh: &Arc<Mesh>) {
        while !self.queue.lock().expect("blob queue").is_empty() {
            let Ok(mut unsaved) = self.carrying.try_lock() else {
                return;
            };
            self.drain(mesh, &mut unsaved);
        }
    }

    fn drain(&self, mesh: &Arc<Mesh>, unsaved: &mut BTreeSet<BlobId>) {
        loop {
            let Some(batch) = self.queue.lock().expect("blob queue").pop_front() else {
                return;
            };
            for output in batch.outputs {
                let stored = match output {
                    Output::Store(hash, bytes) => {
                        let id = BlobId(hash);
                        Some((id, self.items.write(&hash, &bytes), Input::Unstored(id)))
                    }
                    Output::Remove(hash) => {
                        self.items.delete(&hash);
                        None
                    }
                    Output::Persist(id, pins) => {
                        let written = self.persist(id, pins);
                        if written.is_ok() {
                            unsaved.remove(&id);
                        }
                        Some((id, written, Input::Unsaved(id)))
                    }
                    Output::WriteOver(write, whole) => {
                        let mut ended = self.ended.lock().expect("ended writes lock");
                        ended.insert(write, whole);
                        None
                    }
                    Output::Send(to, message) => {
                        if about(&message).is_none_or(|id| !unsaved.contains(&id)) {
                            let message = self.to_wire(message);
                            self.send(mesh, batch.link.as_ref(), to, message);
                        }
                        None
                    }
                    Output::Arrived(from, hash, pieces) => {
                        self.arrived(mesh, from, hash, pieces);
                        None
                    }
                    Output::Corrupt(from) => {
                        self.corrupt.fetch_add(1, Ordering::Relaxed);
                        mesh.fault(format!(
                            "blob {}: worker {from} sent an item that did not match its hash",
                            self.name
                        ));
                        None
                    }
                    Output::Changed => {
                        self.changed.send_modify(|n| *n += 1);
                        None
                    }
                    Output::Unavailable(hash) => {
                        let mut waits = self.waits.lock().expect("blob waits lock");
                        if let Some((_, reports)) = waits.get_mut(&hash) {
                            *reports += 1;
                            self.changed.send_modify(|n| *n += 1);
                        }
                        None
                    }
                    Output::Continue => {
                        self.go_on(mesh);
                        None
                    }
                    Output::Collect => {
                        self.collect(mesh);
                        None
                    }
                };
                if let Some((id, Err(e), again)) = stored {
                    let f = storage_failure(e);
                    mesh.fault(format!("blob {}: {}", self.name, f.message));
                    if let Some(failed) = &batch.failed {
                        let _ = failed.set(f);
                    }
                    unsaved.insert(id);
                    self.feed(mesh, again, None, None);
                }
            }
        }
    }

    /// The manifest of `id` in storage, unless the state machine knows it.
    fn stored_manifest(&self, mesh: &Mesh, id: BlobId) -> Option<Manifest> {
        if self.ask(mesh, |b| b.store().manifest(id).is_some()) {
            return None;
        }
        self.items.manifest(id)
    }

    /// Pins `id` for `holder` here and on the replica set.
    fn pin_mine(&self, mesh: &Arc<Mesh>, id: BlobId, holder: &[u8]) -> Result<(), Failure> {
        let manifest = self.stored_manifest(mesh, id);
        self.step_stored(
            mesh,
            Input::Pin {
                blob: id,
                manifest,
                holder: holder.to_vec(),
            },
        )
    }

    /// Unpins `id` for `holder` here and wherever this worker pinned it.
    fn unpin_mine(&self, mesh: &Arc<Mesh>, id: BlobId, holder: &[u8]) -> Result<(), Failure> {
        self.step_stored(mesh, Input::Unpin(id, holder.to_vec()))
    }

    /// Writes the pins of `id` to the data directory, or removes them.
    fn persist(&self, id: BlobId, pins: Option<Pins>) -> std::io::Result<()> {
        let Some(dir) = &self.pins else {
            return Ok(());
        };
        let path = dir.join(id.to_string());
        match pins {
            Some(pins) => path.write(&wire::to_cbor(&PinRecord::from(pins))),
            None => path.remove(),
        }
    }

    /// Reads chunk `hash` from storage and checks it. A damaged one is
    /// dropped, so that it is fetched again, and `None` comes back.
    async fn read_checked(&self, mesh: &Arc<Mesh>, hash: Hash) -> Result<Option<Bytes>, Failure> {
        let items = self.items.clone();
        let read = move || {
            items
                .read(&hash)
                .map(|b| b.map(|b| (chunk_hash(&b) == hash, b)))
        };
        let read = mesh.driver.block(read).await.flatten();
        let read = read.map_err(storage_failure)?;
        match read {
            Some((true, bytes)) => Ok(Some(bytes)),
            Some((false, _)) => {
                self.damaged(mesh, hash);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// An item is not in storage: if the state machine thinks it is, it is
    /// fetched again.
    fn missing(&self, mesh: &Arc<Mesh>, hash: Hash) {
        let have = |b: &Blobs| b.store().item(&hash) == ItemState::Have;
        if self.ask(mesh, have) && !self.items.has(&hash) {
            self.step(mesh, Input::Lost(hash));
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
        self.step(mesh, Input::Lost(hash));
    }

    /// A link to member `worker` closed: what was asked over it is asked
    /// again at the next round.
    pub(crate) fn closed(&self, worker: WorkerId) {
        self.closed.lock().expect("blob lock").insert(worker);
    }

    /// The worker left: every read and write that waits ends.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.changed.send_modify(|n| *n += 1);
    }

    /// Waits until write `write` is placed: whether another worker of the
    /// replica set confirmed its pin.
    async fn placed(&self, mesh: &Arc<Mesh>, write: u64) -> Result<bool, Failure> {
        let mut changed = self.changed.subscribe();
        loop {
            changed.borrow_and_update();
            if let Some(placed) = self.ask(mesh, |b| b.placed(write)) {
                return Ok(placed);
            }
            if self.stopped.load(Ordering::Relaxed) {
                return Err(left());
            }
            // The sender lives as long as `self`.
            let _ = changed.changed().await;
        }
    }

    /// Hands the members a request could not be sent to since the last
    /// round to the state machine.
    pub(crate) fn unreachable(&self, mesh: &Arc<Mesh>) {
        let workers = std::mem::take(&mut *self.unreachable.lock().expect("blob lock"));
        if !workers.is_empty() {
            self.step(mesh, Input::Unreachable(workers.into_iter().collect()));
        }
        let closed = std::mem::take(&mut *self.closed.lock().expect("blob lock"));
        if !closed.is_empty() {
            self.step(mesh, Input::Closed(closed.into_iter().collect()));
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
        // A request or a pin that cannot go out makes its worker
        // unreachable for the store, and lost for a write that waits for
        // its pin, at the next round.
        let asks = matches!(
            frame.message,
            wire::BlobMessage::Get { .. } | wire::BlobMessage::Pin { .. }
        );
        let failed = asks.then(|| {
            let unreachable = self.unreachable.clone();
            Box::new(move || {
                unreachable.lock().expect("blob lock").insert(to);
            }) as crate::mesh::post::Failed
        });
        // The link a message came in on answers it, if it still takes
        // frames; if not, as when it closes, another link to the worker
        // does.
        if let Some(link) = link.filter(|l| l.worker == to)
            && link.post(&Frame::Blob(frame.clone())).is_ok()
        {
            return;
        }
        mesh.send_blob(to, frame, failed);
    }

    fn to_wire(&self, message: BlobMessage) -> wire::BlobMessage {
        match message {
            BlobMessage::Pin {
                blob,
                manifest,
                holder,
                number,
                sources,
            } => wire::BlobMessage::Pin {
                blob: blob.0.to_vec(),
                manifest: manifest.map(|m| m.encode()),
                holder,
                number: number.into(),
                sources,
            },
            BlobMessage::Unpin {
                blob,
                holder,
                number,
            } => wire::BlobMessage::Unpin {
                blob: blob.0.to_vec(),
                holder,
                number: number.into(),
            },
            BlobMessage::Pinned {
                blob,
                holder,
                number,
            } => wire::BlobMessage::Pinned {
                blob: blob.0.to_vec(),
                holder,
                number: number.into(),
            },
            BlobMessage::Unpinned {
                blob,
                holder,
                number,
            } => wire::BlobMessage::Unpinned {
                blob: blob.0.to_vec(),
                holder,
                number: number.into(),
            },
            BlobMessage::Get(hash) => wire::BlobMessage::Get {
                hash: hash.to_vec(),
            },
            // The store never answers a `get` itself: `serve` does.
            BlobMessage::Item { hash, .. } | BlobMessage::Missing { hash, .. } => {
                wire::BlobMessage::Missing {
                    hash: hash.to_vec(),
                    sources: Vec::new(),
                }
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
            wire::BlobMessage::Get { hash } => {
                if let Some(hash) = hash32(&hash) {
                    mesh.driver
                        .spawn(self.clone().serve(mesh.clone(), link.clone(), hash));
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
                    let piece = Input::Piece {
                        from,
                        hash,
                        offset,
                        size,
                        data,
                    };
                    self.step(mesh, piece);
                }
                return;
            }
            wire::BlobMessage::Pin {
                blob,
                manifest,
                holder,
                number,
                sources,
            } => {
                let Some(blob) = hash32(&blob).map(BlobId) else {
                    return;
                };
                // A manifest that does not decode is left out: the replica
                // fetches it.
                let manifest = manifest
                    .and_then(|m| Manifest::decode(&m).ok())
                    .or_else(|| self.stored_manifest(mesh, blob));
                BlobMessage::Pin {
                    blob,
                    manifest,
                    holder,
                    number: number.into(),
                    sources,
                }
            }
            wire::BlobMessage::Unpin {
                blob,
                holder,
                number,
            } => match hash32(&blob) {
                Some(blob) => BlobMessage::Unpin {
                    blob: BlobId(blob),
                    holder,
                    number: number.into(),
                },
                None => return,
            },
            wire::BlobMessage::Pinned {
                blob,
                holder,
                number,
            } => match hash32(&blob) {
                Some(blob) => BlobMessage::Pinned {
                    blob: BlobId(blob),
                    holder,
                    number: number.into(),
                },
                None => return,
            },
            wire::BlobMessage::Unpinned {
                blob,
                holder,
                number,
            } => match hash32(&blob) {
                Some(blob) => BlobMessage::Unpinned {
                    blob: BlobId(blob),
                    holder,
                    number: number.into(),
                },
                None => return,
            },
            wire::BlobMessage::Missing { hash, sources } => match hash32(&hash) {
                Some(hash) => BlobMessage::Missing { hash, sources },
                None => return,
            },
        };
        self.feed(
            mesh,
            Input::Receive(from, message),
            Some(link.clone()),
            None,
        );
        self.carry(mesh);
    }

    /// Answers a `get`: the item in pieces on the link's bulk queue, or
    /// `missing` with the members that may have it.
    async fn serve(self: Arc<Self>, mesh: Arc<Mesh>, link: Arc<Link>, hash: Hash) {
        let items = self.items.clone();
        let read = mesh.driver.block(move || items.read(&hash)).await;
        let bytes = match read {
            Ok(Ok(Some(bytes))) => Some(bytes),
            Ok(Err(e)) => {
                mesh.fault(format!("blob {}: reading an item: {e}", self.name));
                None
            }
            Ok(Ok(None)) => {
                self.missing(&mesh, hash);
                None
            }
            Err(_) => None,
        };
        let bytes = bytes.filter(|b| {
            let good = Checked::of(&hash, b) != Checked::Corrupt;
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
            link.post_bulk(&frames).is_ok()
        });
        if !sent {
            let sources = self.ask(&mesh, |b| b.named(&hash));
            let _ = link.post(&Frame::Blob(BlobFrame {
                name: self.name.clone(),
                message: wire::BlobMessage::Missing {
                    hash: hash.to_vec(),
                    sources,
                },
            }));
        }
    }

    /// An item arrived whole: checks it and stores it, away from the core,
    /// then tells the state machine.
    fn arrived(&self, mesh: &Arc<Mesh>, from: WorkerId, hash: Hash, pieces: Vec<Vec<u8>>) {
        let Some(rt) = mesh.blobs.get(&self.name).cloned() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let items = rt.items.clone();
            let check = move || {
                let bytes = pieces.concat();
                let item = Checked::of(&hash, &bytes);
                if item != Checked::Corrupt {
                    items.write(&hash, &bytes)?;
                }
                Ok::<_, std::io::Error>(item)
            };
            let checked = mesh.driver.block(check).await;
            match checked {
                Ok(Ok(item)) => rt.step(&mesh, Input::Checked(from, hash, item)),
                Ok(Err(e)) => {
                    mesh.fault(format!("blob {}: storing an item: {e}", rt.name));
                    rt.step(&mesh, Input::Unkept(from, hash));
                }
                Err(_) => {}
            }
        });
    }
}

/// Answers a member that sent `message` to a `blob` object this worker
/// does not declare, so the sender does not wait for an answer that would
/// never come: a `get` or a `pin` gets `missing`, naming no source, and an
/// `unpin` gets `unpinned`, as no pin is here.
pub(crate) fn undeclared(link: &Arc<Link>, name: String, message: wire::BlobMessage) {
    let sources = Vec::new();
    let message = match message {
        wire::BlobMessage::Get { hash } => wire::BlobMessage::Missing { hash, sources },
        wire::BlobMessage::Pin { blob, .. } => wire::BlobMessage::Missing {
            hash: blob,
            sources,
        },
        wire::BlobMessage::Unpin {
            blob,
            holder,
            number,
        } => wire::BlobMessage::Unpinned {
            blob,
            holder,
            number,
        },
        _ => return,
    };
    let _ = link.post(&Frame::Blob(BlobFrame { name, message }));
}

/// The blob whose pins `message` is about.
pub(crate) fn about(message: &BlobMessage) -> Option<BlobId> {
    match message {
        BlobMessage::Pin { blob, .. }
        | BlobMessage::Unpin { blob, .. }
        | BlobMessage::Pinned { blob, .. }
        | BlobMessage::Unpinned { blob, .. } => Some(*blob),
        BlobMessage::Get(_) | BlobMessage::Item { .. } | BlobMessage::Missing { .. } => None,
    }
}

/// Where a worker keeps the items of one `blob` object: in memory, or in
/// files under a directory. Clones share the same items.
#[derive(Clone)]
pub(crate) struct Items(Arc<ItemsInner>);

enum ItemsInner {
    Memory(Mutex<BTreeMap<Hash, Bytes>>),
    Disk {
        root: StoragePath,
        present: Mutex<BTreeSet<Hash>>,
    },
}

impl Items {
    fn memory() -> Self {
        Self(Arc::new(ItemsInner::Memory(Mutex::new(BTreeMap::new()))))
    }

    /// The items stored under `root`.
    fn open(root: StoragePath) -> std::io::Result<Self> {
        let mut present = BTreeSet::new();
        for dir in root.open()? {
            if u8::from_str_radix(&dir, 16).is_err() {
                continue;
            }
            let dir = root.join(dir);
            for name in dir.open()? {
                if let Ok(hash) = name.parse::<BlobId>() {
                    present.insert(hash.0);
                }
            }
        }
        Ok(Self(Arc::new(ItemsInner::Disk {
            root,
            present: Mutex::new(present),
        })))
    }

    fn path(root: &StoragePath, hash: &Hash) -> StoragePath {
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
                let bytes = Self::path(root, hash).read()?;
                if bytes.is_none() {
                    present.lock().expect("items lock").remove(hash);
                }
                Ok(bytes.map(Bytes::from))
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
                Self::path(root, hash).write(bytes)?;
                present.lock().expect("items lock").insert(*hash);
            }
        }
        Ok(())
    }

    /// Stores `bytes` under `hash`, also over an item there that was
    /// damaged: a write is stored whole when it returns.
    fn rewrite(&self, hash: &Hash, bytes: &[u8]) -> std::io::Result<()> {
        if self.read(hash)?.is_some_and(|stored| stored != bytes) {
            self.delete(hash);
        }
        self.write(hash, bytes)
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

impl Items {
    /// The manifest of `id`, if it is stored.
    fn manifest(&self, id: BlobId) -> Option<Manifest> {
        let bytes = self.read(&id.0).ok().flatten()?;
        Manifest::decode(&bytes).ok().filter(|m| m.id() == id)
    }

    fn delete(&self, hash: &Hash) {
        match &*self.0 {
            ItemsInner::Memory(items) => {
                items.lock().expect("items lock").remove(hash);
            }
            ItemsInner::Disk { root, present } => {
                present.lock().expect("items lock").remove(hash);
                let _ = Self::path(root, hash).remove();
            }
        }
    }
}

fn hash32(bytes: &[u8]) -> Option<Hash> {
    bytes.try_into().ok()
}

/// `d` in rounds of the object, at least one.
fn ticks(d: Duration) -> u64 {
    let n = d.as_nanos().div_ceil(ROUND.as_nanos());
    u64::try_from(n).unwrap_or(u64::MAX).max(1)
}

/// The worker left while a read or a write waited.
fn left() -> Failure {
    Failure::new(FailureKind::Unavailable, "the worker left")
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
    }

    #[test]
    fn items_on_disk_survive_and_temporary_files_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoragePath::files(dir.path()).join("items");
        let items = Items::open(root.clone()).unwrap();
        let hash = chunk_hash(b"hello");
        items.write(&hash, b"hello").unwrap();
        assert!(items.has(&hash));
        let stray = root.join(format!("{:02x}", hash[0])).join(".x.tmp");
        std::fs::write(stray.path(), b"half").unwrap();
        let again = Items::open(root.clone()).unwrap();
        assert_eq!(again.read(&hash).unwrap().unwrap().as_ref(), b"hello");
        assert_eq!(again.hashes(), vec![hash]);
        assert!(!stray.path().exists());
        Items::path(&root, &hash).write(b"hellp").unwrap();
        again.rewrite(&hash, b"hello").unwrap();
        assert_eq!(again.read(&hash).unwrap().unwrap().as_ref(), b"hello");
        again.delete(&hash);
        assert!(!again.has(&hash));
        assert!(again.read(&hash).unwrap().is_none());
    }
}
