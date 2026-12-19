//! Blobs on the bus: every worker declares one `blob` object, and the bus
//! is its driver and its storage.
//!
//! A worker's storage survives its crashes: the items, and the pins as its
//! machine last gave them. While faults last, a write of either may fail,
//! a worker may crash between two outputs of one step, a stored item may be
//! damaged, an item may be damaged on its way, and a link may break, which
//! loses what is in flight on it. A link keeps the order of its messages,
//! but two workers may have a second link, over which a message about a pin
//! comes late or early.
//!
//! One step of a worker looks at a few chunks only, how few differs from
//! seed to seed, so that the scan and the removal of a blob take many steps
//! with other inputs, and crashes, between them.
//!
//! The programs put, pin, unpin and read a few blobs, some of which share
//! chunks. A program may write one blob twice at once, and pin or unpin it
//! meanwhile. The programs of all workers pin for holders of one name. The bus remembers every pin a worker was told is stored, and
//! every unpin, so that a test can compare the storage with them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::OnceLock;

use noxerve_machine::Machine;
use noxerve_placement::{GroupSalt, View, WorkerId, place};
use noxerve_replication::blob::{
    BlobConfig, BlobId, BlobMessage, Checked, Hash, ItemState, Manifest, PinNumber,
};

use super::{Bus, Event as BusEvent, Input as CoreInput, Rng};
use crate::machines::blobs::{Blobs, Input, Output, Pins, Restored, Settings};

/// The declared object.
pub(super) const NAME: &str = "files";

/// The group's seed, the object's placement domain and its replicas.
const GROUP: &[u8] = b"core bus";
const DOMAIN: &[u8] = b"bus/state/files";
const REPLICAS: usize = 3;

/// The blobs the programs use.
const BLOBS: u8 = 7;

/// The chunks of the last one.
const LARGE: u8 = 40;

/// The bytes of a chunk, and of a piece of an item.
const CHUNK: u32 = 8;
const PIECE: usize = 50;

/// The rounds a blob nobody pins is kept.
const GRACE: u64 = 40;

/// The bus time a read may take once the faults are over.
const READ: u64 = 6_000;

/// The start of a worker.
type Start = (WorkerId, u64);

#[derive(Debug)]
pub(super) enum Event {
    /// A message of a link's `.2`-th life reaches its worker.
    Deliver(WorkerId, WorkerId, u64, BlobMessage),
    /// A piece of an item does: its offset, the item's size, the piece.
    Piece(WorkerId, WorkerId, u64, Hash, (u64, u64), Vec<u8>),
    /// An item that arrived is checked and stored.
    Arrived(Start, WorkerId, Hash, Vec<u8>),
    /// A program's write of a blob stores its chunk with this number, or,
    /// after the last, pins the blob.
    Write(Start, u8, usize),
    /// A program's write with this number, which pinned its blob, is over.
    /// Last: whether the pin was stored.
    Over(Start, u8, u64, bool),
    /// A program pins a blob, or unpins it.
    Pin(Start, u8, bool),
    /// A worker goes on with its scans.
    Continue(Start),
    /// A worker goes on with a collection.
    Collect(Start),
    /// A read is looked at, begun at this time.
    Look(Start, u8, u64),
}

/// What one worker keeps in stable storage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Disk {
    items: BTreeMap<Hash, Vec<u8>>,
    pins: BTreeMap<BlobId, Pins>,
}

/// What a program knows of its pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Told {
    /// Stored, and not unpinned since.
    Pinned,
    /// A pin or an unpin failed, or its worker crashed within it.
    Unsure,
}

/// The blobs of every worker. See the module documentation.
pub(super) struct Field {
    rng: Rng,
    disks: BTreeMap<WorkerId, Disk>,
    /// What each program was told of its pins.
    told: BTreeMap<(WorkerId, u8), Told>,
    /// The writes under way on each worker.
    writing: BTreeMap<WorkerId, usize>,
    /// The writes that pin a blob for a program and are not over.
    pinning: BTreeMap<(WorkerId, u8), BTreeSet<u64>>,
    /// The number of the last such write.
    writes: u64,
    /// The blobs that a program wrote to the end.
    written: BTreeSet<u8>,
    /// The workers on which a collection is under way: a write waits.
    collecting: BTreeSet<WorkerId>,
    /// The starts of workers so far.
    starts: u64,
    /// The most chunks one step of a worker looks at.
    step: usize,
    /// The blobs whose pins a worker's storage failed to take.
    unsaved: BTreeSet<(WorkerId, BlobId)>,
    /// The life each link is in, and the time its last message arrives.
    links: BTreeMap<(WorkerId, WorkerId), (u64, u64)>,
    /// Whether the step being carried out failed to store something.
    failed: bool,
    /// Whether the last write to end left its blob whole.
    whole: bool,
    /// Reads that ended with the whole blob, and those that did not though
    /// the faults were over and a pin was told stored.
    read: usize,
    unread: Vec<String>,
    /// What happened, by kind: a test checks that each did.
    seen: BTreeMap<&'static str, usize>,
}

/// Blob `n`: one to four chunks, or [`LARGE`] ones, the first of which comes
/// twice. Blobs `n` and `n + 1` share chunks.
fn content(n: u8) -> (Manifest, Vec<Vec<u8>>) {
    let mut bytes = Vec::new();
    let last = if n + 1 == BLOBS { LARGE } else { n % 4 };
    for c in 0..=last {
        bytes.extend([n + c % LARGE; CHUNK as usize]);
    }
    Manifest::split(&bytes, CHUNK).expect("a manifest")
}

fn blob(n: u8) -> BlobId {
    content(n).0.id()
}

/// The holder each program pins for: one name on every worker.
const HOLDER: &[u8] = b"program";

impl Field {
    pub(super) fn new(seed: u64, n: u64) -> Self {
        Field {
            rng: Rng(seed ^ 0xB10B),
            disks: (1..=n).map(|id| (id, Disk::default())).collect(),
            told: BTreeMap::new(),
            writing: BTreeMap::new(),
            pinning: BTreeMap::new(),
            writes: 0,
            written: BTreeSet::new(),
            collecting: BTreeSet::new(),
            starts: 0,
            step: 1 + (seed % 8) as usize,
            unsaved: BTreeSet::new(),
            links: BTreeMap::new(),
            failed: false,
            whole: false,
            read: 0,
            unread: Vec::new(),
            seen: BTreeMap::new(),
        }
    }

    fn saw(&mut self, what: &'static str) {
        *self.seen.entry(what).or_default() += 1;
    }

    /// A start of worker `id`, from its storage.
    pub(super) fn open(&mut self, id: WorkerId) -> Blobs {
        let disk = self.disks.get_mut(&id).expect("a disk");
        let manifest = |id: &BlobId| Manifest::decode(disk.items.get(&id.0)?).ok();
        let restored = Restored {
            items: disk.items.keys().copied().collect(),
            pins: disk
                .pins
                .iter()
                .map(|(id, p)| (*id, (p.clone(), manifest(id))))
                .collect(),
        };
        let settings = Settings {
            me: id,
            // Larger at each start of the worker.
            incarnation: {
                self.starts += 1;
                self.starts
            },
            salt: GroupSalt::derive(GROUP),
            domain: DOMAIN.to_vec(),
            replicas: REPLICAS,
            config: BlobConfig {
                grace_ticks: GRACE,
                step: self.step,
                ..BlobConfig::default()
            },
        };
        let (blobs, removed) = Blobs::new(settings, restored);
        for o in removed {
            let Output::Remove(hash) = o else {
                panic!("a start gave {o:?}")
            };
            disk.items.remove(&hash);
        }
        blobs
    }

    /// Worker `id` crashes: its links break, its writes end.
    pub(super) fn reset(&mut self, id: WorkerId) {
        for ((a, b), (life, _)) in &mut self.links {
            if *a == id || *b == id {
                *life += 1;
            }
        }
        self.writing.remove(&id);
        // What a write had pinned stays pinned, and nobody was told.
        for n in 0..BLOBS {
            if self.pinning.remove(&(id, n)).is_some() {
                self.told.entry((id, n)).or_insert(Told::Unsure);
            }
        }
        self.collecting.remove(&id);
        self.unsaved.retain(|(w, _)| *w != id);
    }

    /// The link between two workers breaks, in both directions.
    fn break_link(&mut self, a: WorkerId, b: WorkerId) {
        self.saw("a link broke");
        for pair in [(a, b), (b, a)] {
            self.links.entry(pair).or_default().0 += 1;
        }
    }

    /// Whether `hash` is stored undamaged on worker `id`.
    fn good(&self, id: WorkerId, hash: &Hash) -> bool {
        self.disks[&id]
            .items
            .get(hash)
            .is_some_and(|b| Checked::of(hash, b) != Checked::Corrupt)
    }

    /// Whether the whole of blob `n` is stored undamaged on worker `id`.
    fn whole(&self, id: WorkerId, n: u8) -> bool {
        let (manifest, _) = content(n);
        self.good(id, &manifest.id().0) && manifest.chunks().iter().all(|h| self.good(id, h))
    }
}

impl Bus {
    fn faulty(&self) -> bool {
        self.now < self.calm
    }

    fn blob_chance(&mut self, per_mille: u64) -> bool {
        self.faulty() && self.blobs.rng.chance(per_mille)
    }

    fn blobs_input(&mut self, id: WorkerId, input: Input) {
        self.input(id, CoreInput::Blobs(NAME.to_string(), input));
    }

    /// Feeds an input of worker `id`'s program, and gives whether what it
    /// led to was stored.
    fn blobs_stored(&mut self, id: WorkerId, input: Input) -> bool {
        self.blobs.failed = false;
        self.blobs_input(id, input);
        !self.blobs.failed && self.workers[&id].up
    }

    /// When a message sent now from `from` to `to` arrives: after the one
    /// before it. Also the link's life, or `None` if the link breaks.
    fn on_link(&mut self, from: WorkerId, to: WorkerId) -> Option<(u64, u64)> {
        if self.blob_chance(15) {
            self.blobs.break_link(from, to);
            return None;
        }
        let delay = 1 + self.blobs.rng.below(30);
        let (life, last) = self.blobs.links.entry((from, to)).or_default();
        *last = (*last + 1).max(self.now + delay);
        Some((*last - self.now, *life))
    }

    fn send_blob(&mut self, from: WorkerId, to: WorkerId, message: BlobMessage) {
        // A `get` that cannot go out makes its source unreachable.
        if matches!(message, BlobMessage::Get(_)) && !self.workers[&to].up {
            self.blobs.saw("a get could not go out");
            self.blobs_input(from, Input::Unreachable(vec![to]));
            return;
        }
        let pins = crate::blob::about(&message).is_some();
        let path = if pins && self.blob_chance(150) {
            self.blobs.saw("a message took a second link");
            let life = self.blobs.links.entry((from, to)).or_default().0;
            Some((1 + self.blobs.rng.below(400), life))
        } else {
            self.on_link(from, to)
        };
        if let Some((after, life)) = path {
            let event = Event::Deliver(from, to, life, message);
            self.at(after, BusEvent::Blob(event));
        }
    }

    /// Carries out what one step of worker `id`'s machine gave, in order.
    pub(super) fn carry_blobs(&mut self, id: WorkerId, outputs: Vec<Output>) {
        for o in outputs {
            if !self.workers[&id].up {
                return;
            }
            if id != 1 && self.blob_chance(1) && self.blobs.rng.chance(300) {
                self.blobs.saw("a crash between two outputs");
                self.handle(BusEvent::Crash(id));
                return;
            }
            let disk = self.blobs.disks.get_mut(&id).expect("a disk");
            match o {
                Output::Store(hash, bytes) => {
                    if self.blob_chance(20) {
                        self.unsaved(id, BlobId(hash), Input::Unstored(BlobId(hash)));
                    } else {
                        let disk = self.blobs.disks.get_mut(&id).expect("a disk");
                        disk.items.entry(hash).or_insert(bytes);
                    }
                }
                Output::Remove(hash) => {
                    disk.items.remove(&hash);
                }
                Output::Persist(blob, pins) => {
                    if self.blob_chance(20) {
                        self.unsaved(id, blob, Input::Unsaved(blob));
                        continue;
                    }
                    let disk = self.blobs.disks.get_mut(&id).expect("a disk");
                    match pins {
                        Some(pins) => disk.pins.insert(blob, pins),
                        None => disk.pins.remove(&blob),
                    };
                    self.blobs.unsaved.remove(&(id, blob));
                }
                Output::Send(to, message) => {
                    let about = crate::blob::about(&message);
                    if about.is_none_or(|b| !self.blobs.unsaved.contains(&(id, b))) {
                        self.send_blob(id, to, message);
                    }
                }
                Output::Arrived(from, hash, pieces) => {
                    let after = 1 + self.blobs.rng.below(20);
                    let event = Event::Arrived(self.start(id), from, hash, pieces.concat());
                    self.at(after, BusEvent::Blob(event));
                }
                Output::WriteOver(_, whole) => self.blobs.whole = whole,
                Output::Corrupt(_) => self.blobs.saw("a corrupt item came"),
                Output::Changed => {}
                Output::Continue => {
                    let event = Event::Continue(self.start(id));
                    self.at(1, BusEvent::Blob(event));
                }
                Output::Collect => {
                    if self.blobs.writing.get(&id).is_some_and(|n| *n > 0) {
                        self.blobs.saw("a collection waited for a write");
                    } else if self.blobs.collecting.insert(id) {
                        self.collect_blobs(id);
                    }
                }
            }
        }
    }

    /// One step of a collection on worker `id`.
    fn collect_blobs(&mut self, id: WorkerId) {
        self.blobs_input(id, Input::Collect);
        if !self.workers[&id].up {
            return;
        }
        if self.files(id).is_collecting() {
            self.blobs.saw("a removal took another step");
            let event = Event::Collect(self.start(id));
            self.at(1, BusEvent::Blob(event));
        } else {
            self.blobs.collecting.remove(&id);
        }
    }

    fn unsaved(&mut self, id: WorkerId, blob: BlobId, again: Input) {
        self.blobs.saw("a write to storage failed");
        self.blobs.failed = true;
        self.blobs.unsaved.insert((id, blob));
        self.blobs_input(id, again);
    }

    /// Writes each blob that programs pinned and that none wrote to the end,
    /// as every one that began ended with its worker: a pin may be older than
    /// the blob, which nobody can have before it was written once.
    fn write_the_unwritten(&mut self) {
        for n in (0..BLOBS)
            .filter(|n| !self.blobs.written.contains(n))
            .collect::<Vec<_>>()
        {
            let ids: Vec<WorkerId> = self.workers.keys().copied().collect();
            if !ids.iter().any(|&id| self.pins(id, n)) {
                continue;
            }
            self.blobs.saw("a blob was written after its pins");
            let free = |id: &&WorkerId| !self.blobs.collecting.contains(id);
            let id = *ids
                .iter()
                .find(free)
                .expect("a worker that collects nothing");
            *self.blobs.writing.entry(id).or_default() += 1;
            let at = self.start(id);
            self.blob_event(Event::Write(at, n, 0));
        }
    }

    /// The manifest of a blob in worker `id`'s storage.
    fn blob_manifest(&self, id: WorkerId, blob: BlobId) -> Option<Manifest> {
        let bytes = self.blobs.disks[&id].items.get(&blob.0)?;
        Manifest::decode(bytes).ok().filter(|m| m.id() == blob)
    }

    /// What worker `id`'s program does with blobs at a tick.
    pub(super) fn use_blobs(&mut self, id: WorkerId) {
        if self.now >= self.calm + 2_000 || !self.blobs.rng.chance(8) || !self.workers[&id].up {
            return;
        }
        let n = self.blobs.rng.below(BLOBS.into()) as u8;
        match self.blobs.rng.below(10) {
            0..=1 => {
                // A write, unless it has to wait for a collection.
                if !self.blobs.collecting.contains(&id) {
                    *self.blobs.writing.entry(id).or_default() += 1;
                    let at = self.start(id);
                    self.blob_event(Event::Write(at, n, 0));
                    // The program writes it again meanwhile, or pins or
                    // unpins it.
                    let after = 1 + self.blobs.rng.below(200);
                    match self.blobs.rng.below(4) {
                        0 => {
                            *self.blobs.writing.entry(id).or_default() += 1;
                            self.at(after, BusEvent::Blob(Event::Write(at, n, 0)));
                        }
                        1 => {
                            let pin = self.blobs.rng.chance(700);
                            self.at(after, BusEvent::Blob(Event::Pin(at, n, pin)));
                        }
                        _ => {}
                    }
                }
            }
            2 => {
                // A pin of a blob some worker keeps for its program.
                if self
                    .blobs
                    .told
                    .iter()
                    .any(|((_, b), t)| *b == n && *t == Told::Pinned)
                {
                    let manifest = self.blob_manifest(id, blob(n));
                    self.pin_blob(id, n, manifest);
                }
            }
            3..=5 => {
                let pinned = self.pins(id, n);
                self.unpin_blob(id, n);
                // The program pins it again at once, while messages about
                // the pin that ended are still under way.
                if pinned && self.workers[&id].up && self.blobs.rng.chance(500) {
                    let after = 1 + self.blobs.rng.below(100);
                    let at = self.start(id);
                    self.at(after, BusEvent::Blob(Event::Pin(at, n, true)));
                }
            }
            6..=7 => {
                let manifest = self.blob_manifest(id, blob(n));
                self.blobs_input(id, Input::Read(blob(n), manifest));
                let at = self.start(id);
                self.at(50, BusEvent::Blob(Event::Look(at, n, self.now)));
            }
            _ => self.damage(id, n),
        }
    }

    /// Pins blob `n` for worker `id`'s program, and tells it so.
    fn pin_blob(&mut self, id: WorkerId, n: u8, manifest: Option<Manifest>) {
        self.blobs.told.insert((id, n), Told::Unsure);
        let pin = Input::Pin {
            blob: blob(n),
            manifest,
            holder: HOLDER.to_vec(),
        };
        if self.blobs_stored(id, pin) {
            self.blobs.told.insert((id, n), Told::Pinned);
        }
    }

    /// Unpins blob `n` for worker `id`'s program, and tells it so.
    fn unpin_blob(&mut self, id: WorkerId, n: u8) {
        self.blobs.told.insert((id, n), Told::Unsure);
        let unpinned = self.blobs_stored(id, Input::Unpin(blob(n), HOLDER.to_vec()));
        if unpinned {
            self.blobs.told.remove(&(id, n));
        }
    }

    /// Whether worker `id` keeps blob `n` for its program.
    fn pins(&self, id: WorkerId, n: u8) -> bool {
        let mut pinners = self.files(id).store().pinners(blob(n));
        pinners.any(|p| p.worker == id && p.holder == HOLDER)
    }

    /// Stores chunk `k` of a program's write of blob `n`; after the last,
    /// the manifest, and pins the blob.
    fn write_blob(&mut self, at: Start, n: u8, k: usize) {
        let id = at.0;
        let (manifest, mut chunks) = content(n);
        let disk = self.blobs.disks.get_mut(&id).expect("a disk");
        if k < chunks.len() {
            let hash = manifest.chunks()[k];
            disk.items.insert(hash, chunks.swap_remove(k));
            self.blobs_input(id, Input::Stored(hash));
            let unused = self.files(id).store().is_unused(&hash);
            if unused && self.blob_chance(20) {
                let disk = self.blobs.disks.get_mut(&id).expect("a disk");
                disk.items.get_mut(&hash).expect("a chunk")[0] ^= 1;
                self.blobs.saw("a stored item was damaged");
                self.check(id, &hash);
            }
            let after = 1 + self.blobs.rng.below(60);
            return self.at(after, BusEvent::Blob(Event::Write(at, n, k + 1)));
        }
        disk.items.insert(manifest.id().0, manifest.encode());
        self.blobs_input(id, Input::Stored(manifest.id().0));
        self.blobs.writes += 1;
        self.blobs.written.insert(n);
        let write = self.blobs.writes;
        let writes = self.blobs.pinning.entry((id, n)).or_default();
        writes.insert(write);
        if writes.len() > 1 {
            self.blobs.saw("two writes of a blob pinned it at once");
        }
        let written = Input::Written {
            write,
            manifest,
            holder: HOLDER.to_vec(),
        };
        let stored = self.blobs_stored(id, written);
        if self.workers[&id].up {
            let after = 1 + self.blobs.rng.below(60);
            self.at(after, BusEvent::Blob(Event::Over(at, n, write, stored)));
        }
    }

    /// A program's write is over, once every chunk of the blob was looked
    /// at.
    fn end_write(&mut self, at: Start, n: u8, write: u64, stored: bool) {
        let id = at.0;
        // A chunk stored by the write is found damaged by a read.
        if self.blob_chance(150) {
            let hash = content(n).0.chunks()[0];
            let disk = self.blobs.disks.get_mut(&id).expect("a disk");
            if let Some(bytes) = disk.items.get_mut(&hash) {
                bytes[0] ^= 1;
                self.blobs.saw("a stored item was damaged");
                self.check(id, &hash);
            }
        }
        while self.workers[&id].up && self.files(id).is_busy() {
            self.blobs_input(id, Input::Continue);
        }
        if !self.workers[&id].up {
            return;
        }
        let before = self.pins(id, n);
        let over = Input::WriteOver {
            write,
            blob: blob(n),
            holder: HOLDER.to_vec(),
            stored,
        };
        let saved = self.blobs_stored(id, over);
        if !self.workers[&id].up {
            return;
        }
        let others = {
            let writes = self.blobs.pinning.entry((id, n)).or_default();
            writes.remove(&write);
            !writes.is_empty()
        };
        assert!(before, "the write kept its blob pinned");
        if self.blobs.whole {
            self.blobs.told.insert((id, n), Told::Pinned);
        } else {
            // The write failed, and is not why the blob stays pinned.
            self.blobs.saw("a write failed");
            if others {
                self.blobs.saw("a write failed during another of the blob");
            } else if self.blobs.told.get(&(id, n)) == Some(&Told::Pinned) {
                self.blobs
                    .saw("a write failed after its program pinned the blob");
            } else if !saved {
                self.blobs.told.insert((id, n), Told::Unsure);
            }
        }
        if let Some(writes) = self.blobs.writing.get_mut(&id) {
            *writes = writes.saturating_sub(1);
        }
    }

    /// Reads an item as its machine knows it: one that is gone or damaged
    /// is lost.
    fn check(&mut self, id: WorkerId, hash: &Hash) {
        let have = self.files(id).store().item(hash) == ItemState::Have;
        if have && !self.blobs.good(id, hash) {
            self.blobs.saw("a damaged item was found");
            self.blobs_input(id, Input::Lost(*hash));
        }
    }

    /// Damages an item of blob `n` in worker `id`'s storage, if two other
    /// workers of its replica set keep it whole and pinned. A copy nobody
    /// pins, or only the program of a worker outside the set, does not
    /// count: it may go before the damage is found.
    fn damage(&mut self, id: WorkerId, n: u8) {
        let all = View::new(0, self.workers.keys().copied());
        let set = place(
            &GroupSalt::derive(GROUP),
            &all,
            DOMAIN,
            &blob(n).0,
            REPLICAS,
        );
        let kept = |w: &WorkerId| {
            *w != id && self.blobs.whole(*w, n) && self.files(*w).store().is_pinned(blob(n))
        };
        if !self.faulty() || set.iter().filter(|w| kept(w)).count() < 2 {
            return;
        }
        let (manifest, _) = content(n);
        let k = self.blobs.rng.below(manifest.chunks().len() as u64) as usize;
        let disk = self.blobs.disks.get_mut(&id).expect("a disk");
        if let Some(bytes) = disk.items.get_mut(&manifest.chunks()[k]) {
            bytes[0] ^= 1;
            self.blobs.saw("a stored item was damaged");
        }
    }

    /// Answers a `get`: the item in pieces, or `missing`.
    fn serve_blob(&mut self, id: WorkerId, to: WorkerId, hash: Hash) {
        self.check(id, &hash);
        let stored = self.blobs.disks[&id].items.get(&hash).cloned();
        if let Some(mut bytes) = stored.filter(|_| self.blobs.good(id, &hash)) {
            if self.blob_chance(20) {
                bytes[0] ^= 1;
            }
            let size = bytes.len() as u64;
            for (i, piece) in bytes.chunks(PIECE).enumerate() {
                let Some((after, life)) = self.on_link(id, to) else {
                    return;
                };
                let offset = (i * PIECE) as u64;
                let event = Event::Piece(id, to, life, hash, (offset, size), piece.to_vec());
                self.at(after, BusEvent::Blob(event));
            }
            return;
        }
        self.send_blob(id, to, BlobMessage::Missing(hash));
    }

    /// Whether what was sent in life `life` of the link still arrives.
    fn arrives(&self, from: WorkerId, to: WorkerId, life: u64) -> bool {
        self.workers[&to].up && self.blobs.links[&(from, to)].0 == life
    }

    pub(super) fn blob_event(&mut self, event: Event) {
        match event {
            Event::Deliver(from, to, life, message) => {
                if !self.arrives(from, to, life) {
                    return;
                }
                let message = match message {
                    BlobMessage::Get(hash) => return self.serve_blob(to, from, hash),
                    BlobMessage::Pin {
                        blob,
                        manifest,
                        holder,
                        number,
                        sources,
                    } => BlobMessage::Pin {
                        blob,
                        manifest: manifest.or_else(|| self.blob_manifest(to, blob)),
                        holder,
                        number,
                        sources,
                    },
                    message => message,
                };
                self.blobs_input(to, Input::Receive(from, message));
            }
            Event::Piece(from, to, life, hash, (offset, size), data) => {
                if self.arrives(from, to, life) {
                    let piece = Input::Piece {
                        from,
                        hash,
                        offset,
                        size,
                        data,
                    };
                    self.blobs_input(to, piece);
                }
            }
            Event::Arrived(at, from, hash, bytes) => {
                if !self.live(at) {
                    return;
                }
                let item = Checked::of(&hash, &bytes);
                if item != Checked::Corrupt {
                    if self.blob_chance(20) {
                        // Asked for again once the request is overdue.
                        return;
                    }
                    let disk = self.blobs.disks.get_mut(&at.0).expect("a disk");
                    disk.items.entry(hash).or_insert(bytes);
                }
                self.blobs_input(at.0, Input::Checked(from, hash, item));
            }
            Event::Write(at, n, k) => {
                if self.live(at) {
                    self.write_blob(at, n, k);
                }
            }
            Event::Over(at, n, write, stored) => {
                if self.live(at) {
                    self.end_write(at, n, write, stored);
                }
            }
            Event::Pin(at, n, pin) => {
                if self.live(at) && pin {
                    let manifest = self.blob_manifest(at.0, blob(n));
                    self.pin_blob(at.0, n, manifest);
                } else if self.live(at) {
                    self.unpin_blob(at.0, n);
                }
            }
            Event::Continue(at) => {
                if self.live(at) && self.files(at.0).is_busy() {
                    self.blobs.saw("a scan took another step");
                    self.blobs_input(at.0, Input::Continue);
                    self.at(1, BusEvent::Blob(Event::Continue(at)));
                }
            }
            Event::Collect(at) => {
                if self.live(at) {
                    self.collect_blobs(at.0);
                }
            }
            Event::Look(at, n, began) => self.look(at, n, began),
        }
    }

    /// Looks at a read: it ends once the blob is whole here, or after a
    /// while.
    fn look(&mut self, at: Start, n: u8, began: u64) {
        if !self.live(at) {
            return;
        }
        let (manifest, _) = content(n);
        for hash in manifest.chunks() {
            self.check(at.0, hash);
        }
        if self.blobs.whole(at.0, n) {
            self.blobs.read += 1;
        } else if self.now < began + READ {
            return self.at(50, BusEvent::Blob(Event::Look(at, n, began)));
        } else if began >= self.calm {
            let kept = |t: &Told| *t == Told::Pinned;
            if let Some((w, _)) = (self.blobs.told.iter())
                .find(|((_, b), t)| *b == n && kept(t))
                .map(|(k, _)| k)
            {
                let line = format!("blob {n}, pinned by {w}, read on {at:?} from {began}");
                self.blobs.unread.push(line);
            }
        }
        self.blobs_input(at.0, Input::ReadOver(blob(n)));
    }

    /// The machine of worker `id`.
    fn files(&self, id: WorkerId) -> &Blobs {
        &self.workers[&id].core.machine.blobs[NAME]
    }
}

const CALM: u64 = 20_000;

/// Time for every read, repair and grace period after the programs stop.
const SETTLED: u64 = CALM + 16_000;

/// A run for each of a few seeds, settled. A damaged item is found when it
/// is read, so every item is read once before the end.
fn runs() -> &'static [Bus] {
    static RUNS: OnceLock<Vec<Bus>> = OnceLock::new();
    RUNS.get_or_init(|| {
        let run = |seed| {
            let mut bus = Bus::new(seed, 5, CALM);
            let ids: Vec<WorkerId> = bus.workers.keys().copied().collect();
            // Once the programs stop, they unpin two blobs everywhere.
            bus.run(CALM);
            bus.write_the_unwritten();
            bus.run(CALM + 3_000);
            for n in [seed, seed + 3].map(|n| (n % u64::from(BLOBS)) as u8) {
                for &id in &ids {
                    bus.unpin_blob(id, n);
                }
            }
            bus.run(SETTLED);
            for id in ids {
                let stored: Vec<Hash> = bus.blobs.disks[&id].items.keys().copied().collect();
                for hash in stored {
                    bus.check(id, &hash);
                }
            }
            bus.run(SETTLED + 6_000);
            bus
        };
        (0..16).map(run).collect()
    })
}

#[test]
fn a_pin_told_stored_keeps_its_blob_whole_on_its_replica_set() {
    let mut pins = 0;
    for (seed, bus) in runs().iter().enumerate() {
        for (&(id, n), &told) in &bus.blobs.told {
            let machine = bus.files(id);
            let pinned = bus.pins(id, n);
            if told == Told::Pinned {
                pins += 1;
                assert!(pinned, "seed {seed}: worker {id} lost its pin of {n}");
            }
            if !pinned {
                continue;
            }
            let mut set = machine.replica_set(blob(n));
            assert_eq!(set.len(), 3, "seed {seed}");
            set.push(id);
            for w in set {
                assert!(
                    bus.blobs.whole(w, n),
                    "seed {seed}: blob {n}, pinned by {id} ({told:?}), is not whole on {w}"
                );
                let mut pinners = bus.files(w).store().pinners(blob(n));
                assert!(
                    pinners.any(|p| p.worker == id),
                    "seed {seed}: {w} does not keep the pin of blob {n} by {id} ({told:?})"
                );
            }
        }
    }
    assert!(pins > 50, "{pins} pins");
    // What no program was told it pins, none pins.
    for (seed, bus) in runs().iter().enumerate() {
        for &id in bus.workers.keys() {
            for n in 0..BLOBS {
                let pinned = bus.pins(id, n) && !bus.blobs.told.contains_key(&(id, n));
                assert!(!pinned, "seed {seed}: worker {id} pins {n}, untold");
            }
        }
    }
}

#[test]
fn a_blob_nobody_pins_leaves_no_item_and_no_pin_behind() {
    let mut gone = 0;
    for (seed, bus) in runs().iter().enumerate() {
        for n in 0..BLOBS {
            let ids = bus.workers.keys().copied();
            let pinners: Vec<WorkerId> = ids.filter(|id| bus.pins(*id, n)).collect();
            for (id, disk) in &bus.blobs.disks {
                if pinners.is_empty() {
                    gone += 1;
                    assert!(
                        !disk.pins.contains_key(&blob(n)) && !disk.items.contains_key(&blob(n).0),
                        "seed {seed}: worker {id} keeps blob {n}: {:?}",
                        disk.pins.get(&blob(n))
                    );
                }
                for p in disk.pins.get(&blob(n)).iter().flat_map(|p| &p.pinners) {
                    assert!(
                        pinners.contains(&p.worker),
                        "seed {seed}: worker {id} pins blob {n} for worker {}, which does not",
                        p.worker
                    );
                }
            }
        }
        // Every item stored belongs to a blob kept there.
        for (id, disk) in &bus.blobs.disks {
            let used: BTreeSet<Hash> = (bus.files(*id).store().blobs())
                .flat_map(|b| {
                    let n = (0..BLOBS).find(|&n| blob(n) == b).expect("a blob");
                    let chunks = content(n).0.chunks().to_vec();
                    chunks.into_iter().chain([b.0])
                })
                .collect();
            for hash in disk.items.keys() {
                assert!(
                    used.contains(hash),
                    "seed {seed}: worker {id} leaks an item"
                );
            }
        }
    }
    assert!(gone >= 160, "{gone} blobs gone");
}

#[test]
fn once_the_faults_are_over_every_read_of_a_pinned_blob_ends_with_it() {
    let mut read = 0;
    for (seed, bus) in runs().iter().enumerate() {
        assert_eq!(bus.blobs.unread, Vec::<String>::new(), "seed {seed}");
        read += bus.blobs.read;
    }
    assert!(read > 100, "{read} reads");
}

#[test]
fn the_bus_meets_every_fault_of_blobs() {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for bus in runs() {
        for (&what, n) in &bus.blobs.seen {
            *seen.entry(what).or_default() += n;
        }
    }
    for what in [
        "a link broke",
        "a get could not go out",
        "a crash between two outputs",
        "a corrupt item came",
        "a collection waited for a write",
        "a write to storage failed",
        "a blob was written after its pins",
        "a stored item was damaged",
        "a damaged item was found",
        "a message took a second link",
        "two writes of a blob pinned it at once",
        "a write failed",
        "a write failed during another of the blob",
        "a write failed after its program pinned the blob",
        "a scan took another step",
        "a removal took another step",
    ] {
        assert!(seen.contains_key(what), "never: {what}; {seen:?}");
    }
}

/// One worker, its storage and one source that has everything and answers
/// at once, in order: the driver of a run in which only the size of a step
/// differs.
struct Alone {
    field: Field,
    machine: Blobs,
    /// The inputs to give, in order.
    inputs: VecDeque<Input>,
    /// Whether a collection is under way.
    collecting: bool,
    /// The chunks asked for, in order.
    asked: Vec<Hash>,
    steps: usize,
    /// The step after which the worker crashes.
    crash: Option<usize>,
}

impl Alone {
    const ME: WorkerId = 1;

    fn new(step: usize, crash: Option<usize>) -> Self {
        let mut field = Field::new(0, 1);
        field.step = step;
        let machine = field.open(Self::ME);
        let mut alone = Alone {
            field,
            machine,
            inputs: VecDeque::new(),
            collecting: false,
            asked: Vec::new(),
            steps: 0,
            crash,
        };
        alone.run(Input::View(vec![1, 2]));
        alone
    }

    fn disk(&mut self) -> &mut Disk {
        self.field.disks.get_mut(&Self::ME).expect("a disk")
    }

    /// Gives `input` and whatever follows from it. Returns whether the
    /// worker crashed on the way, and started again.
    fn run(&mut self, input: Input) -> bool {
        self.inputs.push_back(input);
        while let Some(input) = self.inputs.pop_front() {
            let mut out = Vec::new();
            self.machine.step(input, &mut out);
            for o in out {
                self.carry(o);
            }
            self.steps += 1;
            if self.crash == Some(self.steps) {
                self.machine = self.field.open(Self::ME);
                self.inputs.clear();
                self.collecting = false;
                self.run(Input::View(vec![1, 2]));
                return true;
            }
            if self.inputs.is_empty() && self.machine.is_busy() {
                self.inputs.push_back(Input::Continue);
            }
            if self.inputs.is_empty() && self.collecting {
                self.collecting = self.machine.is_collecting();
                self.inputs
                    .extend(self.collecting.then_some(Input::Collect));
            }
        }
        false
    }

    fn carry(&mut self, o: Output) {
        match o {
            Output::Store(hash, bytes) => {
                self.disk().items.insert(hash, bytes);
            }
            Output::Remove(hash) => {
                self.disk().items.remove(&hash);
            }
            Output::Persist(id, Some(pins)) => {
                self.disk().pins.insert(id, pins);
            }
            Output::Persist(id, None) => {
                self.disk().pins.remove(&id);
            }
            Output::Send(2, BlobMessage::Get(hash)) => {
                self.asked.push(hash);
                let all = (0..BLOBS).flat_map(|n| {
                    let (manifest, chunks) = content(n);
                    let hashes = manifest.chunks().to_vec();
                    let items = hashes.into_iter().zip(chunks);
                    items.chain([(manifest.id().0, manifest.encode())])
                });
                let bytes = all
                    .into_iter()
                    .find(|(h, _)| *h == hash)
                    .expect("an item")
                    .1;
                let item = Checked::of(&hash, &bytes);
                self.disk().items.insert(hash, bytes);
                self.inputs.push_back(Input::Checked(2, hash, item));
            }
            Output::Send(
                2,
                BlobMessage::Pin {
                    blob,
                    holder,
                    number,
                    ..
                },
            ) => {
                let pinned = BlobMessage::Pinned {
                    blob,
                    holder,
                    number,
                };
                self.inputs.push_back(Input::Receive(2, pinned));
            }
            Output::Send(
                2,
                BlobMessage::Unpin {
                    blob,
                    holder,
                    number,
                },
            ) => {
                let unpinned = BlobMessage::Unpinned {
                    blob,
                    holder,
                    number,
                };
                self.inputs.push_back(Input::Receive(2, unpinned));
            }
            Output::Collect if !self.collecting => {
                self.collecting = true;
                self.inputs.push_back(Input::Collect);
            }
            _ => {}
        }
    }

    /// Gives `input`, again if the worker crashed within it, as a program
    /// does that was not told.
    fn program(&mut self, input: &Input) {
        if self.run(input.clone()) {
            self.run(input.clone());
        }
    }

    fn rounds(&mut self, n: u64) {
        for _ in 0..n {
            self.run(Input::Tick);
        }
    }

    /// Pulls the large blob and one that shares chunks with it, then drops
    /// the large one. Returns the storage after each.
    fn life(&mut self) -> [Disk; 2] {
        let pin = |n| Input::Pin {
            blob: blob(n),
            manifest: None,
            holder: b"a".to_vec(),
        };
        self.program(&pin(BLOBS - 1));
        self.program(&pin(BLOBS - 2));
        self.rounds(GRACE);
        let pulled = self.kept();
        self.program(&Input::Unpin(blob(BLOBS - 1), b"a".to_vec()));
        self.rounds(3 * GRACE);
        [pulled, self.kept()]
    }

    /// The storage, without the numbers of the pins: a start after a crash
    /// numbers its pins anew.
    fn kept(&mut self) -> Disk {
        let mut disk = self.disk().clone();
        for pins in disk.pins.values_mut() {
            for p in &mut pins.pinners {
                p.number = PinNumber::default();
            }
            for m in &mut pins.mine {
                m.number = PinNumber::default();
                for (_, number) in &mut m.sent {
                    *number = PinNumber::default();
                }
            }
        }
        disk
    }
}

#[test]
fn work_split_over_many_steps_gives_what_it_gives_at_once() {
    let mut whole = Alone::new(usize::MAX, None);
    let expected = whole.life();
    let items = |n: u8| content(n).0.chunks().iter().collect::<BTreeSet<_>>().len() + 1;
    let shared = content(BLOBS - 2).0;
    let shared = (shared.chunks().iter().collect::<BTreeSet<_>>().into_iter())
        .filter(|h| content(BLOBS - 1).0.chunks().contains(h))
        .count();
    assert!(shared > 0);
    assert_eq!(
        expected[0].items.len(),
        items(BLOBS - 1) + items(BLOBS - 2) - shared
    );
    assert_eq!(expected[1].items.len(), items(BLOBS - 2));
    for step in [1, 2, 3, 7, 16] {
        let mut split = Alone::new(step, None);
        assert_eq!(split.life(), expected, "{step} chunks a step");
        assert_eq!(split.asked, whole.asked, "{step} chunks a step");
        assert!(split.steps > whole.steps);
        // A crash after any step, the start that follows, and the program
        // that asks again end in the same storage.
        for crash in 1..=split.steps {
            let mut crashed = Alone::new(step, Some(crash));
            let end = crashed.life();
            assert_eq!(end, expected, "{step} chunks a step, a crash after {crash}");
        }
    }
}
